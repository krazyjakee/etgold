//! On-demand VFS `.wav` / `.ogg` sound cache backed by `etgold-vfs`, [`Assets<AudioSample>`]
//! (direct [`StreamedWav`] insertion for PCM `.wav` files), and temporary
//! [`EmbeddedAssetRegistry`] staging for non-PCM formats decoded via `bevy_seedling`'s Symphonia
//! loader.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;

use bevy::asset::io::embedded::EmbeddedAssetRegistry;
use bevy::asset::{AssetId, LoadState};
use bevy::prelude::*;
use bevy_seedling::prelude::AudioSample;
use etgold_vfs::{Vfs, VfsError};

use crate::audio::scripts::{SoundScripts, has_sound_extension};
use crate::audio::speakers::parse_speaker_script;
use crate::audio::stream::{StreamedWav, parse_wav_header};
use crate::bridge::net_loop::raw_map_name;

/// Virtual prefix inside Bevy's `embedded://` asset source for VFS-loaded audio buffers.
const EMBEDDED_VFS_PREFIX: &str = "etgold_vfs";

/// Hard upper bound on non-PCM WAV header/metadata bytes scanned before the `data` chunk during
/// header-only duration probes so hostile/malformed streams never read unbounded data (#111).
const MAX_WAV_HEADER_SCAN_BYTES: usize = 64 * 1024;

/// Maximum size of a single sound file accepted by background map precaching (16 MiB, #111).
const MAX_PRECACHE_SOUND_FILE_BYTES: usize = 16 * 1024 * 1024;

/// Maximum total raw bytes read across one background map sound precache batch (64 MiB, #111).
const MAX_PRECACHE_SOUND_TOTAL_BYTES: usize = 64 * 1024 * 1024;

/// Resource holding a shared mounted [`Vfs`] handle so [`SoundCache`] can load `.wav` and
/// `.ogg` byte buffers lazily from `.pk3` archives and mod directories.
#[derive(Resource, Clone, Debug)]
pub struct AudioVfs(pub Arc<Vfs>);

impl AudioVfs {
    /// Wraps a shared [`Vfs`] reference for audio loading.
    #[must_use]
    pub fn new(vfs: Arc<Vfs>) -> Self {
        Self(vfs)
    }
}

/// Returns `true` if `raw` is already in canonical [`normalize_sound_path`] form.
#[inline]
#[must_use]
pub fn is_normalized_sound_path(raw: &str) -> bool {
    raw.trim().len() == raw.len()
        && !raw.starts_with(['/', '\\'])
        && !raw.bytes().any(|b| b == b'\\' || b.is_ascii_uppercase())
}

/// Normalizes a Wolfenstein: Enemy Territory VFS audio path to lowercase forward-slash form
/// with no leading slashes.
#[must_use]
pub fn normalize_sound_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches(['/', '\\']);
    let mut out = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        if ch == '\\' {
            out.push('/');
        } else {
            out.push(ch.to_ascii_lowercase());
        }
    }
    out
}

/// [`normalize_sound_path`] that borrows `raw` when it is already canonical.
#[must_use]
pub fn normalize_sound_path_cow(raw: &str) -> Cow<'_, str> {
    if is_normalized_sound_path(raw) {
        Cow::Borrowed(raw)
    } else {
        Cow::Owned(normalize_sound_path(raw))
    }
}

/// The `.wav` VFS path of a sound file: `.wav` names as-is, extensionless names with `.wav`
/// appended, `None` for other formats and empty paths.
#[must_use]
pub(crate) fn wav_vfs_path(file: &str) -> Option<Cow<'_, str>> {
    let norm = normalize_sound_path_cow(file);
    if norm.is_empty() {
        None
    } else if norm.ends_with(".wav") {
        Some(norm)
    } else if has_sound_extension(&norm) {
        None
    } else {
        Some(Cow::Owned(format!("{norm}.wav")))
    }
}

/// Reads a sound file from the VFS; menu sounds ([`is_menu_sound_path`]) only from base assets.
pub(crate) fn read_sound_bytes(vfs: &Vfs, path: &str) -> Result<Vec<u8>, VfsError> {
    if is_menu_sound_path(path) {
        vfs.read_base_bytes(path)
    } else {
        vfs.read_bytes(path)
    }
}

/// Candidate VFS paths to probe for a requested sound path: `.wav` / `.ogg` names first as
/// written, then with the alternate extension (common with custom ET sound packs); other names
/// with `.wav` then `.ogg` appended.
fn candidate_vfs_paths(normalized: &str) -> [String; 2] {
    if let Some(stem) = normalized.strip_suffix(".wav") {
        [normalized.to_owned(), format!("{stem}.ogg")]
    } else if let Some(stem) = normalized.strip_suffix(".ogg") {
        [normalized.to_owned(), format!("{stem}.wav")]
    } else {
        [format!("{normalized}.wav"), format!("{normalized}.ogg")]
    }
}

/// Returns `true` for menu UI cues (`sound/menu/*`) and the main-menu music track
/// (`sound/music/menu_server`), which must always load from base `etmain` assets so game mods
/// cannot override ETGold's menu audio.
#[must_use]
pub fn is_menu_sound_path(raw: &str) -> bool {
    let norm = normalize_sound_path_cow(raw);
    norm.starts_with("sound/menu/")
        || matches!(
            norm.as_ref(),
            "sound/music/menu_server"
                | "sound/music/menu_server.wav"
                | "sound/music/menu_server.ogg"
        )
}

/// Canonical key for [`SoundCache::durations_ms`]: PCM `.wav` and extensionless names share the
/// `<normalized>.wav` key, while other extensions (e.g. `.ogg`) use `<normalized>`.
fn duration_cache_key(raw_path: &str) -> Option<Cow<'_, str>> {
    let norm = normalize_sound_path_cow(raw_path);
    if norm.is_empty() {
        return None;
    }
    if let Some(wav) = wav_vfs_path(norm.as_ref()) {
        if wav.as_ref() == norm.as_ref() {
            Some(norm)
        } else {
            Some(Cow::Owned(wav.into_owned()))
        }
    } else {
        Some(norm)
    }
}

/// Computes PCM WAV duration in milliseconds from its `fmt ` parameters and `data` chunk byte
/// length.
fn pcm_wav_duration_ms(channels: u16, sample_rate: u32, bits: u16, data_len: usize) -> Option<f64> {
    if sample_rate == 0 || !(1..=2).contains(&channels) || !matches!(bits, 8 | 16) {
        return None;
    }
    let frame_bytes = usize::from(channels) * usize::from(bits / 8);
    let frames = (data_len / frame_bytes.max(1)) as u64;
    Some(frames as f64 * 1000.0 / f64::from(sample_rate))
}

/// Parses a PCM WAV duration (ms) from a header prefix slice without requiring or clamping to the
/// full `data` chunk payload (#111).
#[must_use]
pub fn parse_wav_header_duration_ms(bytes: &[u8]) -> Option<f64> {
    if bytes.get(0..4)? != b"RIFF" || bytes.get(8..12)? != b"WAVE" {
        return None;
    }
    let mut pos = 12usize;
    let mut fmt = None;
    while pos.checked_add(8).is_some_and(|end| end <= bytes.len()) {
        let id = &bytes[pos..pos + 4];
        let len = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().ok()?) as usize;
        let body = pos + 8;
        if id == b"fmt " {
            if body.checked_add(16).is_none_or(|end| end > bytes.len()) {
                return None;
            }
            let format = u16::from_le_bytes(bytes[body..body + 2].try_into().ok()?);
            let channels = u16::from_le_bytes(bytes[body + 2..body + 4].try_into().ok()?);
            let sample_rate = u32::from_le_bytes(bytes[body + 4..body + 8].try_into().ok()?);
            let bits = u16::from_le_bytes(bytes[body + 14..body + 16].try_into().ok()?);
            if format != 1 || !(1..=2).contains(&channels) || !matches!(bits, 8 | 16) {
                return None;
            }
            fmt = Some((channels, sample_rate, bits));
        } else if id == b"data" {
            let (channels, sample_rate, bits) = fmt?;
            return pcm_wav_duration_ms(channels, sample_rate, bits, len);
        }
        let padded = len.checked_add(len & 1)?;
        pos = body.checked_add(padded)?;
    }
    None
}

/// Header-only PCM WAV duration probe from any [`Read`] stream (#111): reads RIFF/chunk headers
/// up to the 8-byte `data` chunk header (bounded by [`MAX_WAV_HEADER_SCAN_BYTES`]) and returns
/// immediately without reading any PCM sample payload.
pub fn probe_wav_duration_ms_from_reader<R: Read>(reader: &mut R) -> Option<f64> {
    let mut riff = [0u8; 12];
    reader.read_exact(&mut riff).ok()?;
    if &riff[0..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
        return None;
    }
    let mut scanned = riff.len();
    let mut fmt = None;
    let mut skip_buf = [0u8; 256];

    loop {
        scanned = scanned.checked_add(8)?;
        if scanned > MAX_WAV_HEADER_SCAN_BYTES {
            return None;
        }
        let mut hdr = [0u8; 8];
        reader.read_exact(&mut hdr).ok()?;
        let id = &hdr[0..4];
        let len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
        if id == b"data" {
            let (channels, sample_rate, bits) = fmt?;
            return pcm_wav_duration_ms(channels, sample_rate, bits, len);
        }
        let padded = len.checked_add(len & 1)?;
        scanned = scanned.checked_add(padded)?;
        if scanned > MAX_WAV_HEADER_SCAN_BYTES {
            return None;
        }
        if id == b"fmt " {
            if len < 16 {
                return None;
            }
            let mut fmt_buf = [0u8; 16];
            reader.read_exact(&mut fmt_buf).ok()?;
            let format = u16::from_le_bytes([fmt_buf[0], fmt_buf[1]]);
            let channels = u16::from_le_bytes([fmt_buf[2], fmt_buf[3]]);
            let sample_rate = u32::from_le_bytes([fmt_buf[4], fmt_buf[5], fmt_buf[6], fmt_buf[7]]);
            let bits = u16::from_le_bytes([fmt_buf[14], fmt_buf[15]]);
            if format != 1 || !(1..=2).contains(&channels) || !matches!(bits, 8 | 16) {
                return None;
            }
            fmt = Some((channels, sample_rate, bits));
            let mut rem = padded - 16;
            while rem > 0 {
                let take = rem.min(skip_buf.len());
                reader.read_exact(&mut skip_buf[..take]).ok()?;
                rem -= take;
            }
        } else {
            let mut rem = padded;
            while rem > 0 {
                let take = rem.min(skip_buf.len());
                reader.read_exact(&mut skip_buf[..take]).ok()?;
                rem -= take;
            }
        }
    }
}

/// One sound payload read off the main thread during map load (#111).
#[derive(Debug, Clone)]
pub enum PrefetchedSoundPayload {
    /// Valid 8/16-bit PCM `.wav` bytes ready to wrap in [`StreamedWav`] without copying, plus its
    /// parsed duration in milliseconds.
    PcmWav {
        wav_path: String,
        bytes: Arc<[u8]>,
        duration_ms: f64,
    },
    /// Non-PCM format (`.ogg`, compressed `.wav`) awaiting temporary [`EmbeddedAssetRegistry`]
    /// staging for Symphonia decoding.
    Encoded { vfs_path: String, bytes: Vec<u8> },
}

/// Batch of server-registered (`CS_SOUNDS`) and map-speaker sounds read from [`Vfs`] off the main
/// thread (#111).
#[derive(Debug, Default)]
pub struct PrefetchedSounds {
    /// Pointer identity of the [`Vfs`] this batch was read from.
    pub vfs_ptr: usize,
    /// Active-layer content signature of the [`Vfs`] this batch was read from (#108).
    pub vfs_sig: u64,
    /// Normalized lookup key -> pre-read payload.
    pub entries: Vec<(String, PrefetchedSoundPayload)>,
    /// Normalized lookup keys confirmed absent in the VFS.
    pub missing: Vec<String>,
}

impl PrefetchedSounds {
    /// Returns `true` when no prefetched sound entries or missing tombstones were produced.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.missing.is_empty()
    }
}

/// Collects and expands the deduplicated sound file paths to precache for `map_name` from
/// gamestate `CS_SOUNDS` entries, `.sounds` script variants, and `sound/maps/<map>.sps` ambient
/// speakers (#111).
#[must_use]
pub fn collect_map_precache_sound_paths(
    vfs: &Vfs,
    map_name: &str,
    cs_sounds: &[String],
    loaded_scripts: Option<&SoundScripts>,
) -> Vec<String> {
    let raw_map = raw_map_name(map_name);
    let mut raw_entries: Vec<String> = Vec::with_capacity(cs_sounds.len());
    for entry in cs_sounds {
        let trimmed = entry.trim();
        if !trimmed.is_empty() {
            raw_entries.push(trimmed.to_owned());
        }
    }

    if !raw_map.is_empty() {
        let sps_path = format!("sound/maps/{raw_map}.sps");
        if let Ok(text) = vfs.read_string(&sps_path)
            && let Ok(defs) = parse_speaker_script(&text)
        {
            for def in defs {
                let noise = def.noise.trim();
                if !noise.is_empty() {
                    raw_entries.push(noise.to_owned());
                }
            }
        }
    }

    if raw_entries.is_empty() {
        return Vec::new();
    }

    let needs_script_lookup = raw_entries.iter().any(|entry| !has_sound_extension(entry));
    let owned_scripts = (needs_script_lookup && loaded_scripts.is_none()).then(|| {
        let mut scripts = SoundScripts::default();
        scripts.load_for_map(vfs, &raw_map);
        scripts
    });
    let scripts = loaded_scripts.or(owned_scripts.as_ref());

    let mut out = Vec::with_capacity(raw_entries.len());
    for entry in raw_entries {
        if !has_sound_extension(&entry)
            && let Some(script) = scripts.and_then(|s| s.get(&entry))
        {
            for variant in &script.sounds {
                let norm = normalize_sound_path(variant);
                if !norm.is_empty() {
                    out.push(norm);
                }
            }
            continue;
        }
        let norm = normalize_sound_path(&entry);
        if !norm.is_empty() {
            out.push(norm);
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Reads and classifies `raw_paths` from `vfs` off the main thread (bounded by
/// [`MAX_PRECACHE_SOUND_FILE_BYTES`] and [`MAX_PRECACHE_SOUND_TOTAL_BYTES`] so untrusted servers
/// cannot OOM the client) so first play never blocks the main thread on `.pk3` inflate (#111).
#[must_use]
pub fn prefetch_sounds_from_vfs(vfs: &Arc<Vfs>, raw_paths: &[String]) -> PrefetchedSounds {
    let vfs_ptr = Arc::as_ptr(vfs) as usize;
    let vfs_sig = vfs.active_layer_signature();
    if raw_paths.is_empty() {
        return PrefetchedSounds {
            vfs_ptr,
            vfs_sig,
            ..PrefetchedSounds::default()
        };
    }

    let mut keys: Vec<String> = raw_paths
        .iter()
        .map(|raw| normalize_sound_path(raw))
        .filter(|k| !k.is_empty())
        .collect();
    keys.sort_unstable();
    keys.dedup();

    let mut entries = Vec::with_capacity(keys.len());
    let mut missing = Vec::new();
    let mut total_bytes = 0usize;

    for key in keys {
        if total_bytes >= MAX_PRECACHE_SOUND_TOTAL_BYTES {
            break;
        }
        let mut found = false;
        let mut skipped_for_budget = false;
        for candidate in candidate_vfs_paths(&key) {
            match read_sound_bytes(vfs, &candidate) {
                Ok(bytes) if !bytes.is_empty() => {
                    found = true;
                    let byte_len = bytes.len();
                    if byte_len > MAX_PRECACHE_SOUND_FILE_BYTES
                        || total_bytes.saturating_add(byte_len) > MAX_PRECACHE_SOUND_TOTAL_BYTES
                    {
                        skipped_for_budget = true;
                        break;
                    }
                    total_bytes = total_bytes.saturating_add(byte_len);
                    if candidate.ends_with(".wav")
                        && let Some(info) = parse_wav_header(&bytes)
                    {
                        entries.push((
                            key.clone(),
                            PrefetchedSoundPayload::PcmWav {
                                wav_path: candidate,
                                bytes: Arc::from(bytes),
                                duration_ms: info.duration_ms(),
                            },
                        ));
                    } else {
                        entries.push((
                            key.clone(),
                            PrefetchedSoundPayload::Encoded {
                                vfs_path: candidate,
                                bytes,
                            },
                        ));
                    }
                    break;
                }
                Ok(_) => {
                    found = false;
                    break;
                }
                Err(_) => continue,
            }
        }
        if !found && !skipped_for_budget {
            missing.push(key);
        }
    }

    PrefetchedSounds {
        vfs_ptr,
        vfs_sig,
        entries,
        missing,
    }
}

/// Lazy on-demand cache of `bevy_seedling` [`AudioSample`] handles loaded from `etgold-vfs`.
///
/// - PCM `.wav` samples (both cached one-shots and `streaming` `.sounds` scripts) are inserted
///   directly into [`Assets<AudioSample>`] via [`StreamedWav`] so dropping handles on
///   [`Self::clear`] frees memory cleanly without leaking raw bytes in [`EmbeddedAssetRegistry`].
/// - Non-PCM formats (`.ogg`, compressed `.wav`) use temporary [`EmbeddedAssetRegistry`] entries
///   that are removed once decoding finishes ([`Self::reap_loaded_embedded`]) or on VFS remount
///   ([`Self::clear_with_embedded`]).
/// - Missing or unreadable audio paths are recorded once in [`Self::missing`] and logged with
///   a single deduplicated `tracing::warn!`, never panicking or spamming logs.
#[derive(Resource, Default, Debug)]
pub struct SoundCache {
    loaded: HashMap<String, Handle<AudioSample>>,
    /// Cached `StreamedWav` handles and parsed PCM durations (ms), grouped by output sample rate
    /// and normalized `.wav` VFS path for zero-allocation hits on repeated `streaming` plays.
    streamed: HashMap<NonZeroU32, HashMap<String, (Handle<AudioSample>, Option<f64>)>>,
    /// Output sample rate used to construct rate-dependent PCM WAV handles in [`Self::loaded`].
    loaded_rate: Option<NonZeroU32>,
    missing: HashSet<String>,
    durations_ms: HashMap<String, f64>,
    /// Shared raw PCM WAV bytes (`Arc<[u8]>`) and duration (ms) keyed by canonical `.wav` VFS
    /// path. Shares the exact same `Arc` allocation with [`StreamedWav`] handles so retaining it
    /// adds zero duplicate byte copies while avoiding VFS re-reads across sample-rate changes,
    /// `load_or_get` <-> `load_streamed_with_duration`, duration probes, and background map-load
    /// precaching before `SampleRate` is published (#111).
    wav_bytes: HashMap<String, (Arc<[u8]>, f64)>,
    /// Background-prefetched non-PCM payloads (`.ogg`, compressed `.wav`) awaiting staging into
    /// [`EmbeddedAssetRegistry`] once [`AssetServer`] is available (#111).
    prefetched_encoded: HashMap<String, (String, Vec<u8>)>,
    /// Pointer identity of the [`Vfs`] currently synced into this cache so map-commit installation
    /// and `clear_sound_cache_on_vfs_change` do not double-clear on the same mounted VFS.
    synced_vfs_ptr: Option<usize>,
    /// Active-layer content signature of the [`Vfs`] currently synced into this cache (`0` until
    /// first sync) so [`Vfs::rescoped`] map changes with identical active layers preserve cached
    /// sounds (#108).
    synced_vfs_sig: u64,
    /// Temporary `EmbeddedAssetRegistry` paths staged for non-PCM decoding; removed once loaded
    /// or failed, or on [`Self::clear_with_embedded`].
    pending_embedded: Vec<(PathBuf, AssetId<AudioSample>)>,
    /// Monotonic generation bumped on clear so temporary embedded URIs never collide across VFS
    /// remounts / mod switches.
    embedded_generation: u64,
}

impl SoundCache {
    /// Creates an empty [`SoundCache`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of cached [`AudioSample`] handles in the general lookup table.
    #[must_use]
    pub fn loaded_count(&self) -> usize {
        self.loaded.len()
    }

    /// Number of cached [`StreamedWav`] handles across all output sample rates.
    #[must_use]
    pub fn streamed_count(&self) -> usize {
        self.streamed.values().map(HashMap::len).sum()
    }

    /// Number of temporary [`EmbeddedAssetRegistry`] entries awaiting decode cleanup.
    #[cfg(test)]
    #[must_use]
    pub fn pending_embedded_count(&self) -> usize {
        self.pending_embedded.len()
    }

    /// Number of unique missing audio paths recorded.
    #[cfg(test)]
    #[must_use]
    pub fn missing_count(&self) -> usize {
        self.missing.len()
    }

    /// Number of cached shared PCM WAV byte buffers (`Arc<[u8]>`).
    #[cfg(test)]
    #[must_use]
    pub fn cached_wav_bytes_count(&self) -> usize {
        self.wav_bytes.len()
    }

    /// Returns `true` if shared PCM WAV bytes are cached for `raw_path`.
    #[cfg(test)]
    #[must_use]
    pub fn has_cached_wav_bytes(&self, raw_path: &str) -> bool {
        wav_vfs_path(raw_path).is_some_and(|p| self.wav_bytes.contains_key(p.as_ref()))
    }

    /// Returns `true` if `raw_path` was previously observed missing.
    #[cfg(test)]
    #[must_use]
    pub fn is_missing(&self, raw_path: &str) -> bool {
        self.missing
            .contains(normalize_sound_path_cow(raw_path).as_ref())
    }

    /// Returns the cached PCM WAV duration in milliseconds for `raw_path`, if known.
    #[must_use]
    pub fn duration_ms(&self, raw_path: &str) -> Option<f64> {
        let key = duration_cache_key(raw_path)?;
        self.durations_ms.get(key.as_ref()).copied()
    }

    /// Records a PCM WAV duration in milliseconds for `raw_path`.
    pub fn insert_duration_ms(&mut self, raw_path: &str, duration_ms: f64) {
        if let Some(key) = duration_cache_key(raw_path) {
            self.durations_ms.insert(key.into_owned(), duration_ms);
        }
    }

    /// Invalidates cached sounds whenever `AudioVfs`'s active-layer content signature changes
    /// (mod switch, `sv_pure` manifest change, custom map pak change), while preserving cached
    /// handles across [`Vfs::rescoped`] transitions with identical active layers (#108). Missing
    /// tombstones are always cleared on a new VFS instance so newly added files are retried.
    pub fn on_vfs_changed(&mut self, vfs: &Arc<Vfs>, embedded: Option<&EmbeddedAssetRegistry>) {
        let ptr = Arc::as_ptr(vfs) as usize;
        if self.synced_vfs_ptr == Some(ptr) {
            return;
        }
        let sig = vfs.active_layer_signature();
        if self.synced_vfs_sig != 0 && self.synced_vfs_sig != sig {
            self.clear_with_embedded(embedded);
        } else {
            self.missing.clear();
        }
        self.synced_vfs_ptr = Some(ptr);
        self.synced_vfs_sig = sig;
    }

    /// Installs a background-prefetched sound batch produced by [`prefetch_sounds_from_vfs`]
    /// for `vfs`, invalidating stale entries first only if the active layer stack changed
    /// (#108, #111).
    pub fn install_prefetched_for_vfs(
        &mut self,
        vfs: &Arc<Vfs>,
        prefetched: PrefetchedSounds,
        assets: Option<&mut Assets<AudioSample>>,
        out_rate: Option<NonZeroU32>,
        embedded: Option<&EmbeddedAssetRegistry>,
        asset_server: Option<&AssetServer>,
    ) -> usize {
        self.on_vfs_changed(vfs, embedded);
        self.install_prefetched(prefetched, assets, out_rate, embedded, asset_server)
    }

    /// Installs a background-prefetched sound batch produced by [`prefetch_sounds_from_vfs`]
    /// into [`Self::wav_bytes`], [`Self::durations_ms`], and (when audio storage is ready)
    /// [`Self::loaded`] so first play never touches the VFS on the main thread (#111).
    pub fn install_prefetched(
        &mut self,
        prefetched: PrefetchedSounds,
        mut assets: Option<&mut Assets<AudioSample>>,
        out_rate: Option<NonZeroU32>,
        embedded: Option<&EmbeddedAssetRegistry>,
        asset_server: Option<&AssetServer>,
    ) -> usize {
        let matches_synced = self.synced_vfs_ptr.is_none_or(|ptr| {
            ptr == prefetched.vfs_ptr
                || (self.synced_vfs_sig != 0
                    && prefetched.vfs_sig != 0
                    && self.synced_vfs_sig == prefetched.vfs_sig)
        });
        if !matches_synced {
            return 0;
        }
        if let (Some(embedded), Some(asset_server)) = (embedded, asset_server) {
            self.reap_loaded_embedded(embedded, asset_server);
        }
        if let Some(rate) = out_rate
            && self.loaded_rate.is_some_and(|prev| prev != rate)
        {
            self.loaded.clear();
            self.loaded_rate = Some(rate);
        }

        let mut installed = 0usize;
        for (key, payload) in prefetched.entries {
            match payload {
                PrefetchedSoundPayload::PcmWav {
                    wav_path,
                    bytes,
                    duration_ms,
                } => {
                    self.missing.remove(&key);
                    self.insert_duration_ms(&wav_path, duration_ms);
                    self.wav_bytes
                        .insert(wav_path, (Arc::clone(&bytes), duration_ms));
                    if !self.loaded.contains_key(&key)
                        && let (Some(assets), Some(rate)) = (assets.as_deref_mut(), out_rate)
                        && let Some(res) = StreamedWav::new(bytes, rate)
                    {
                        let handle = assets.add(AudioSample::new(res, rate));
                        self.loaded_rate = Some(rate);
                        self.loaded.insert(key, handle);
                    }
                    installed += 1;
                }
                PrefetchedSoundPayload::Encoded { vfs_path, bytes } => {
                    self.missing.remove(&key);
                    if !self.loaded.contains_key(&key) {
                        if let (Some(embedded), Some(asset_server)) = (embedded, asset_server) {
                            let handle =
                                self.stage_embedded(&vfs_path, bytes, embedded, asset_server);
                            self.loaded.insert(key, handle);
                        } else {
                            self.prefetched_encoded.insert(key, (vfs_path, bytes));
                        }
                    }
                    installed += 1;
                }
            }
        }
        for missing_key in prefetched.missing {
            if !self.loaded.contains_key(&missing_key)
                && !self.prefetched_encoded.contains_key(&missing_key)
            {
                self.missing.insert(missing_key);
            }
        }
        installed
    }

    /// Returns the cached duration in milliseconds for `raw_path`, or reads the PCM WAV once from
    /// `vfs`, caching both its duration and shared `Arc<[u8]>` bytes (so subsequent playback never
    /// performs a second VFS read, #111).
    pub fn probe_or_load_duration_ms(
        &mut self,
        raw_path: &str,
        vfs: Option<&Vfs>,
        assets: Option<&mut Assets<AudioSample>>,
        out_rate: Option<NonZeroU32>,
    ) -> Option<f64> {
        if let Some(dur) = self.duration_ms(raw_path) {
            return Some(dur);
        }
        let wav_path = wav_vfs_path(raw_path)?;
        if let Some(&(_, dur)) = self.wav_bytes.get(wav_path.as_ref()) {
            self.insert_duration_ms(wav_path.as_ref(), dur);
            return Some(dur);
        }
        let bytes = read_sound_bytes(vfs?, &wav_path).ok()?;
        let dur = parse_wav_header(&bytes)?.duration_ms();
        let arc_bytes: Arc<[u8]> = Arc::from(bytes);
        self.insert_duration_ms(wav_path.as_ref(), dur);
        self.wav_bytes
            .insert(wav_path.as_ref().to_owned(), (Arc::clone(&arc_bytes), dur));
        if let (Some(assets), Some(rate)) = (assets, out_rate)
            && !self.loaded.contains_key(wav_path.as_ref())
            && self.loaded_rate.is_none_or(|prev| prev == rate)
            && let Some(res) = StreamedWav::new(arc_bytes, rate)
        {
            let handle = assets.add(AudioSample::new(res, rate));
            self.loaded_rate = Some(rate);
            self.loaded.insert(wav_path.into_owned(), handle);
        }
        Some(dur)
    }

    /// Inserts a pre-loaded handle directly into the cache (useful for tests or procedural audio).
    pub fn insert_preloaded(&mut self, raw_path: &str, handle: Handle<AudioSample>) {
        let key = normalize_sound_path(raw_path);
        self.missing.remove(&key);
        self.loaded.insert(key, handle);
    }

    /// Removes temporary [`EmbeddedAssetRegistry`] raw buffers whose async Symphonia decode has
    /// finished (loaded or failed).
    pub fn reap_loaded_embedded(
        &mut self,
        embedded: &EmbeddedAssetRegistry,
        asset_server: &AssetServer,
    ) {
        if self.pending_embedded.is_empty() {
            return;
        }
        self.pending_embedded.retain(|(rel_path, id)| {
            let finished = matches!(
                asset_server.load_state(*id),
                LoadState::Loaded | LoadState::Failed(_)
            );
            if finished {
                embedded.remove_asset(rel_path);
            }
            !finished
        });
    }

    /// Clears all cached handles, streamed WAVs, durations, and missing-path tombstones
    /// (e.g., on VFS remount).
    pub fn clear(&mut self) {
        self.clear_with_embedded(None);
    }

    /// Clears all cached audio entries and removes any pending temporary entries from
    /// [`EmbeddedAssetRegistry`].
    pub fn clear_with_embedded(&mut self, embedded: Option<&EmbeddedAssetRegistry>) {
        self.loaded.clear();
        self.streamed.clear();
        self.loaded_rate = None;
        self.missing.clear();
        self.durations_ms.clear();
        self.wav_bytes.clear();
        self.prefetched_encoded.clear();
        self.synced_vfs_ptr = None;
        self.synced_vfs_sig = 0;
        self.embedded_generation = self.embedded_generation.wrapping_add(1);
        if let Some(embedded) = embedded {
            for (rel_path, _) in self.pending_embedded.drain(..) {
                embedded.remove_asset(&rel_path);
            }
        } else {
            self.pending_embedded.clear();
        }
    }

    /// Loads or returns a cached [`StreamedWav`] sample and its duration in milliseconds, keyed
    /// by `(normalized_wav_path, out_rate)`, so repeated plays of `streaming` `.sounds` scripts
    /// never synchronously re-decompress `.wav` bytes from `.pk3` archives on the main thread.
    pub fn load_streamed_with_duration(
        &mut self,
        raw_path: &str,
        vfs: Option<&Vfs>,
        assets: Option<&mut Assets<AudioSample>>,
        out_rate: Option<NonZeroU32>,
    ) -> Option<(Handle<AudioSample>, Option<f64>)> {
        let rate = out_rate?;
        let wav_path = wav_vfs_path(raw_path)?;
        if let Some((handle, dur)) = self
            .streamed
            .get(&rate)
            .and_then(|by_path| by_path.get(wav_path.as_ref()))
        {
            return Some((handle.clone(), *dur));
        }

        let assets = assets?;
        let (arc_bytes, duration_ms) =
            if let Some((cached, dur)) = self.wav_bytes.get(wav_path.as_ref()) {
                (Arc::clone(cached), Some(*dur))
            } else {
                let bytes = read_sound_bytes(vfs?, &wav_path).ok()?;
                let dur = parse_wav_header(&bytes).map(|info| info.duration_ms());
                let arc: Arc<[u8]> = Arc::from(bytes);
                if let Some(dur) = dur {
                    self.wav_bytes
                        .insert(wav_path.as_ref().to_owned(), (Arc::clone(&arc), dur));
                }
                (arc, dur)
            };
        let res = StreamedWav::new(arc_bytes, rate)?;
        let handle = assets.add(AudioSample::new(res, rate));
        if let Some(dur) = duration_ms {
            self.insert_duration_ms(wav_path.as_ref(), dur);
        }
        self.streamed
            .entry(rate)
            .or_default()
            .insert(wav_path.into_owned(), (handle.clone(), duration_ms));
        Some((handle, duration_ms))
    }

    /// Resolves `raw_path` to a cached [`Handle<AudioSample>`].
    ///
    /// PCM `.wav` files are wrapped in [`StreamedWav`] and inserted directly into
    /// [`Assets<AudioSample>`] (no [`EmbeddedAssetRegistry`] raw-byte retention). Non-PCM formats
    /// (`.ogg`, compressed `.wav`) stage raw bytes temporarily in [`EmbeddedAssetRegistry`] for
    /// Bevy's Symphonia loader and remove them once decoding finishes or on clear.
    ///
    /// Gracefully returns `None` and emits at most one deduplicated warning per missing path.
    pub fn load_or_get(
        &mut self,
        raw_path: &str,
        vfs: Option<&Vfs>,
        mut assets: Option<&mut Assets<AudioSample>>,
        out_rate: Option<NonZeroU32>,
        embedded: Option<&EmbeddedAssetRegistry>,
        asset_server: Option<&AssetServer>,
    ) -> Option<Handle<AudioSample>> {
        if let (Some(embedded), Some(asset_server)) = (embedded, asset_server) {
            self.reap_loaded_embedded(embedded, asset_server);
        }
        if let Some(rate) = out_rate
            && self.loaded_rate.is_some_and(|prev| prev != rate)
        {
            self.loaded.clear();
            self.loaded_rate = Some(rate);
        }

        let key = normalize_sound_path_cow(raw_path);
        let key = key.as_ref();
        if key.is_empty() || self.missing.contains(key) {
            return None;
        }
        if let Some(handle) = self.loaded.get(key) {
            return Some(handle.clone());
        }

        // Hit shared PCM WAV bytes already read by background precaching, streaming playback, or
        // a duration probe before touching the VFS (#111).
        if let Some(wav_path) = wav_vfs_path(key)
            && let Some((bytes, dur)) = self.wav_bytes.get(wav_path.as_ref()).cloned()
        {
            self.insert_duration_ms(wav_path.as_ref(), dur);
            if let (Some(assets), Some(rate)) = (assets.as_deref_mut(), out_rate)
                && let Some(res) = StreamedWav::new(bytes, rate)
            {
                let handle = assets.add(AudioSample::new(res, rate));
                self.loaded_rate = Some(rate);
                self.loaded.insert(key.to_owned(), handle.clone());
                return Some(handle);
            }
            if assets.is_some() && out_rate.is_none() {
                return None;
            }
            self.record_missing(key, "audio sample storage not initialized");
            return None;
        }

        // Hit background-prefetched non-PCM bytes before touching the VFS (#111).
        if let Some((candidate, bytes)) = self.prefetched_encoded.remove(key) {
            if let (Some(embedded), Some(asset_server)) = (embedded, asset_server) {
                let handle = self.stage_embedded(&candidate, bytes, embedded, asset_server);
                self.loaded.insert(key.to_owned(), handle.clone());
                return Some(handle);
            }
            self.prefetched_encoded
                .insert(key.to_owned(), (candidate, bytes));
            self.record_missing(key, "audio asset server not initialized for non-PCM format");
            return None;
        }

        let Some(vfs) = vfs else {
            self.record_missing(key, "audio VFS not initialized");
            return None;
        };

        for candidate in candidate_vfs_paths(key) {
            match read_sound_bytes(vfs, &candidate) {
                Ok(bytes) if !bytes.is_empty() => {
                    if candidate.ends_with(".wav")
                        && let Some(info) = parse_wav_header(&bytes)
                    {
                        let dur = info.duration_ms();
                        let arc_bytes: Arc<[u8]> = Arc::from(bytes);
                        self.insert_duration_ms(&candidate, dur);
                        self.wav_bytes
                            .insert(candidate, (Arc::clone(&arc_bytes), dur));
                        if let (Some(assets), Some(rate)) = (assets.as_deref_mut(), out_rate)
                            && let Some(res) = StreamedWav::new(arc_bytes, rate)
                        {
                            let handle = assets.add(AudioSample::new(res, rate));
                            self.loaded_rate = Some(rate);
                            self.loaded.insert(key.to_owned(), handle.clone());
                            return Some(handle);
                        }
                        // Output SampleRate not published yet: retry once the audio stream starts.
                        if assets.is_some() && out_rate.is_none() {
                            return None;
                        }
                        self.record_missing(key, "audio sample storage not initialized");
                        return None;
                    }

                    let (Some(embedded), Some(asset_server)) = (embedded, asset_server) else {
                        self.record_missing(
                            key,
                            "audio asset server not initialized for non-PCM format",
                        );
                        return None;
                    };
                    let handle = self.stage_embedded(&candidate, bytes, embedded, asset_server);
                    self.loaded.insert(key.to_owned(), handle.clone());
                    return Some(handle);
                }
                Ok(_) => {
                    self.record_missing(key, "audio file in VFS is empty");
                    return None;
                }
                Err(_) => continue,
            }
        }

        self.record_missing(key, "not found in VFS");
        None
    }

    /// Stages non-PCM audio bytes into [`EmbeddedAssetRegistry`] and schedules them for automatic
    /// removal once decoding finishes.
    fn stage_embedded(
        &mut self,
        candidate: &str,
        bytes: Vec<u8>,
        embedded: &EmbeddedAssetRegistry,
        asset_server: &AssetServer,
    ) -> Handle<AudioSample> {
        let rel_embedded = format!(
            "{EMBEDDED_VFS_PREFIX}/g{}/{candidate}",
            self.embedded_generation
        );
        let rel_path = PathBuf::from(&rel_embedded);
        embedded.insert_asset(PathBuf::from(candidate), &rel_path, bytes);
        let asset_uri = format!("embedded://{rel_embedded}");
        let handle: Handle<AudioSample> = asset_server.load(asset_uri);
        self.pending_embedded.push((rel_path, handle.id()));
        handle
    }

    /// Records a missing path once and emits a single deduplicated warning.
    fn record_missing(&mut self, normalized_key: &str, reason: &str) {
        if self.missing.insert(normalized_key.to_owned()) {
            tracing::warn!(
                path = %normalized_key,
                reason = %reason,
                "skipping missing audio asset"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::stream::test_pcm_wav;
    use etgold_vfs::VfsConfig;

    fn temp_cache_vfs(label: &str) -> (PathBuf, Vfs) {
        let dir =
            std::env::temp_dir().join(format!("etgold-audio-cache-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let base = dir.join("base");
        let home = dir.join("home");
        std::fs::create_dir_all(base.join("etmain/sound/weapons/mp40")).unwrap();
        std::fs::create_dir_all(base.join("etmain/sound/vo")).unwrap();
        std::fs::create_dir_all(home.join("etmain")).unwrap();
        std::fs::write(
            base.join("etmain/sound/weapons/mp40/mp40_fire.wav"),
            test_pcm_wav(1, 22_050, &[0i16; 2205]),
        )
        .unwrap();
        std::fs::write(
            base.join("etmain/sound/vo/news.wav"),
            test_pcm_wav(1, 22_050, &[0i16; 4410]),
        )
        .unwrap();
        let vfs = Vfs::mount(VfsConfig::new(&base, &home, "etmain")).unwrap();
        (dir, vfs)
    }

    #[test]
    fn sound_cache_normalizes_paths_and_deduplicates_missing_entries() {
        assert_eq!(
            normalize_sound_path("/Sound\\Weapons\\MP40\\MP40_Fire.WAV "),
            "sound/weapons/mp40/mp40_fire.wav"
        );

        let mut cache = SoundCache::new();
        assert!(
            cache
                .load_or_get("sound/missing/clip.wav", None, None, None, None, None)
                .is_none()
        );
        assert!(cache.is_missing("SOUND\\MISSING\\CLIP.WAV"));
        assert_eq!(cache.missing_count(), 1);

        // Subsequent lookups with different casing/slashes remain deduplicated.
        assert!(
            cache
                .load_or_get("/SOUND/missing/clip.wav", None, None, None, None, None)
                .is_none()
        );
        assert_eq!(cache.missing_count(), 1);
    }

    #[test]
    fn pcm_wav_loads_directly_into_audio_sample_assets_without_embedded_registry() {
        let (dir, vfs) = temp_cache_vfs("direct-pcm");
        let mut assets = Assets::<AudioSample>::default();
        let embedded = EmbeddedAssetRegistry::default();
        let mut cache = SoundCache::new();
        let rate = NonZeroU32::new(48_000).unwrap();

        let h1 = cache
            .load_or_get(
                "sound/weapons/mp40/mp40_fire.wav",
                Some(&vfs),
                Some(&mut assets),
                Some(rate),
                Some(&embedded),
                None,
            )
            .expect("PCM WAV should load directly into Assets<AudioSample>");
        let h2 = cache
            .load_or_get(
                "SOUND\\WEAPONS\\MP40\\MP40_FIRE.WAV",
                Some(&vfs),
                Some(&mut assets),
                Some(rate),
                Some(&embedded),
                None,
            )
            .expect("second lookup should hit cache");
        assert_eq!(h1.id(), h2.id());
        assert!(h1.is_strong());
        assert_eq!(assets.len(), 1);
        assert!(assets.get(h1.id()).is_some());
        assert_eq!(cache.loaded_count(), 1);
        assert_eq!(cache.pending_embedded_count(), 0);
        assert!(
            embedded
                .remove_asset(std::path::Path::new(
                    "etgold_vfs/g0/sound/weapons/mp40/mp40_fire.wav"
                ))
                .is_none(),
            "PCM WAV must not insert raw bytes into EmbeddedAssetRegistry"
        );
        assert!(
            cache
                .duration_ms("sound/weapons/mp40/mp40_fire.wav")
                .is_some_and(|d| (d - 100.0).abs() < 1.0)
        );

        cache.clear_with_embedded(Some(&embedded));
        assert_eq!(cache.loaded_count(), 0);
        assert_eq!(cache.pending_embedded_count(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn streamed_wav_cache_reuses_handles_by_normalized_path_and_rate() {
        let (dir, vfs) = temp_cache_vfs("streamed-cache");
        let mut assets = Assets::<AudioSample>::default();
        let mut cache = SoundCache::new();
        let rate_48k = NonZeroU32::new(48_000).unwrap();
        let rate_44k = NonZeroU32::new(44_100).unwrap();

        let (h1, d1) = cache
            .load_streamed_with_duration(
                "sound/vo/news.wav",
                Some(&vfs),
                Some(&mut assets),
                Some(rate_48k),
            )
            .expect("first streamed load should succeed");
        let (h2, d2) = cache
            .load_streamed_with_duration(
                "SOUND\\VO\\NEWS",
                Some(&vfs),
                Some(&mut assets),
                Some(rate_48k),
            )
            .expect("cached streamed load should succeed");
        assert_eq!(h1.id(), h2.id());
        assert_eq!(d1, d2);
        assert!(d1.is_some_and(|d| (d - 200.0).abs() < 1.0));
        assert_eq!(assets.len(), 1);
        assert_eq!(cache.streamed_count(), 1);

        // Different output sample rate gets its own resampled entry.
        let (h3, _) = cache
            .load_streamed_with_duration(
                "sound/vo/news.wav",
                Some(&vfs),
                Some(&mut assets),
                Some(rate_44k),
            )
            .expect("different rate should create separate StreamedWav");
        assert_ne!(h1.id(), h3.id());
        assert_eq!(assets.len(), 2);
        assert_eq!(cache.streamed_count(), 2);

        cache.clear();
        assert_eq!(cache.streamed_count(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn menu_sound_paths_are_classified_separately_from_gameplay_audio() {
        assert!(is_menu_sound_path("sound/menu/filter.wav"));
        assert!(is_menu_sound_path("\\SOUND\\Menu\\Select.WAV"));
        assert!(is_menu_sound_path("sound/menu/cancel.wav"));
        assert!(is_menu_sound_path("sound/music/menu_server.wav"));
        assert!(is_menu_sound_path("sound/music/menu_server"));
        assert!(!is_menu_sound_path("sound/music/axis_win.wav"));
        assert!(!is_menu_sound_path("sound/misc/talk.wav"));
        assert!(!is_menu_sound_path("sound/weapons/mp40/mp40_fire.wav"));
    }

    #[test]
    fn header_only_wav_duration_probe_never_reads_pcm_payload() {
        let pcm_samples = vec![0i16; 22_050]; // 1000 ms @ 22050 Hz mono 16-bit (44,100 bytes)
        let data_len = (pcm_samples.len() * 2) as u32;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + 16 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        // Insert an extra metadata chunk before `fmt ` to exercise chunk skipping.
        wav.extend_from_slice(b"JUNK");
        wav.extend_from_slice(&8u32.to_le_bytes());
        wav.extend_from_slice(&[0u8; 8]);
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&22_050u32.to_le_bytes());
        wav.extend_from_slice(&(22_050u32 * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        let header_end = wav.len();
        for s in pcm_samples {
            wav.extend_from_slice(&s.to_le_bytes());
        }

        // Prefix-slice parser reports full 1000 ms duration from only the header bytes.
        let prefix_dur = parse_wav_header_duration_ms(&wav[..header_end])
            .expect("header-only prefix slice should parse duration");
        assert!((prefix_dur - 1000.0).abs() < 0.5);

        // Stream reader stops right at the `data` chunk header without touching PCM bytes.
        let mut cursor = std::io::Cursor::new(&wav);
        let reader_dur = probe_wav_duration_ms_from_reader(&mut cursor)
            .expect("reader probe should parse duration");
        assert!((reader_dur - 1000.0).abs() < 0.5);
        assert_eq!(cursor.position() as usize, header_end);
        assert!(cursor.position() < 128);
    }

    #[test]
    fn background_sound_precache_populates_cache_and_durations_without_main_thread_vfs_reads() {
        let (dir, _) = temp_cache_vfs("precache-bg");
        let base = dir.join("base");
        std::fs::create_dir_all(base.join("etmain/sound/scripts")).unwrap();
        std::fs::create_dir_all(base.join("etmain/sound/maps")).unwrap();
        std::fs::write(
            base.join("etmain/sound/scripts/oasis.sounds"),
            "hq_news {\n  streaming\n  sound sound/vo/news.wav\n}\n",
        )
        .unwrap();
        let sps = concat!(
            "speakerScript {\n",
            "  speakerDef {\n",
            "    noise \"sound/weapons/mp40/mp40_fire.wav\"\n",
            "  }\n",
            "}\n",
        );
        std::fs::write(base.join("etmain/sound/maps/oasis.sps"), sps).unwrap();
        let vfs = Arc::new(Vfs::mount(VfsConfig::new(&base, dir.join("home"), "etmain")).unwrap());

        let paths = collect_map_precache_sound_paths(
            &vfs,
            "maps/oasis.bsp",
            &["hq_news".to_owned(), "sound/missing/absent.wav".to_owned()],
            None,
        );
        assert_eq!(
            paths,
            vec![
                "sound/missing/absent.wav".to_owned(),
                "sound/vo/news.wav".to_owned(),
                "sound/weapons/mp40/mp40_fire.wav".to_owned(),
            ]
        );

        let prefetched = prefetch_sounds_from_vfs(&vfs, &paths);
        assert_eq!(prefetched.entries.len(), 2);
        assert_eq!(prefetched.missing, vec!["sound/missing/absent.wav"]);

        // Install before SampleRate is ready: durations + shared Arc<[u8]> are immediately warm.
        let mut cache = SoundCache::new();
        let installed = cache.install_prefetched_for_vfs(&vfs, prefetched, None, None, None, None);
        assert_eq!(installed, 2);
        assert_eq!(cache.cached_wav_bytes_count(), 2);
        assert!(cache.has_cached_wav_bytes("sound/vo/news"));
        assert!(cache.is_missing("sound/missing/absent.wav"));
        assert!(
            cache
                .duration_ms("sound/vo/news")
                .is_some_and(|d| (d - 200.0).abs() < 1.0)
        );
        assert!(
            cache
                .duration_ms("sound/weapons/mp40/mp40_fire.wav")
                .is_some_and(|d| (d - 100.0).abs() < 1.0)
        );

        // First play AND streaming play succeed with `vfs = None` (zero main-thread VFS reads).
        let mut assets = Assets::<AudioSample>::default();
        let rate = NonZeroU32::new(48_000).unwrap();
        let h_fire = cache
            .load_or_get(
                "sound/weapons/mp40/mp40_fire.wav",
                None,
                Some(&mut assets),
                Some(rate),
                None,
                None,
            )
            .expect("precached PCM WAV must hit cache without VFS");
        assert!(assets.get(h_fire.id()).is_some());

        let (h_stream, dur_stream) = cache
            .load_streamed_with_duration("sound/vo/news", None, Some(&mut assets), Some(rate))
            .expect("precached streaming WAV must hit cache without VFS");
        assert!(assets.get(h_stream.id()).is_some());
        assert!(dur_stream.is_some_and(|d| (d - 200.0).abs() < 1.0));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn probe_or_load_duration_ms_caches_wav_bytes_for_subsequent_playback() {
        let (dir, vfs) = temp_cache_vfs("probe-caches-bytes");
        let mut assets = Assets::<AudioSample>::default();
        let mut cache = SoundCache::new();
        let rate = NonZeroU32::new(48_000).unwrap();

        let dur = cache
            .probe_or_load_duration_ms("sound/vo/news", Some(&vfs), None, None)
            .expect("duration probe should succeed");
        assert!((dur - 200.0).abs() < 1.0);
        assert!(cache.has_cached_wav_bytes("sound/vo/news.wav"));

        // Subsequent playback hits cached Arc<[u8]> with `vfs = None` (no second VFS read).
        let handle = cache
            .load_or_get(
                "sound/vo/news.wav",
                None,
                Some(&mut assets),
                Some(rate),
                None,
                None,
            )
            .expect("playback after duration probe must not re-read VFS");
        assert!(assets.get(handle.id()).is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sound_cache_retains_loaded_audio_across_rescoped_vfs_and_clears_on_layer_change() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        use zip::{CompressionMethod, ZipWriter};

        let (dir, _) = temp_cache_vfs("rescope-retain");
        let base = dir.join("base");
        let etmain = base.join("etmain");
        let wav_bytes = std::fs::read(etmain.join("sound/vo/news.wav")).unwrap();

        let write_pk3 = |name: &str, entries: &[(&str, &[u8])]| {
            let file = std::fs::File::create(etmain.join(name)).unwrap();
            let mut writer = ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            for &(entry, bytes) in entries {
                writer.start_file(entry, opts).unwrap();
                writer.write_all(bytes).unwrap();
            }
            writer.finish().unwrap();
        };
        write_pk3(
            "pak0.pk3",
            &[
                ("maps/oasis.bsp", b"oasis"),
                ("maps/goldrush.bsp", b"goldrush"),
                ("sound/vo/news.wav", &wav_bytes),
            ],
        );
        write_pk3("custom_map.pk3", &[("maps/custom.bsp", b"custom")]);

        let vfs_base = Vfs::mount(VfsConfig::new(&base, dir.join("home"), "etmain")).unwrap();
        let mut oasis = vfs_base.rescoped();
        oasis.set_local_map_scope(Some("oasis"));
        let vfs_oasis = Arc::new(oasis);

        let mut goldrush = vfs_base.rescoped();
        goldrush.set_local_map_scope(Some("goldrush"));
        let vfs_goldrush = Arc::new(goldrush);

        let mut custom = vfs_base.rescoped();
        custom.set_local_map_scope(Some("custom"));
        let vfs_custom = Arc::new(custom);

        let mut cache = SoundCache::new();
        let mut assets = Assets::<AudioSample>::default();
        let rate = NonZeroU32::new(48_000).unwrap();

        cache.on_vfs_changed(&vfs_oasis, None);
        let h1 = cache
            .load_or_get(
                "sound/vo/news.wav",
                Some(&vfs_oasis),
                Some(&mut assets),
                Some(rate),
                None,
                None,
            )
            .expect("initial load");
        let _ = cache.load_or_get(
            "sound/absent.wav",
            Some(&vfs_oasis),
            Some(&mut assets),
            Some(rate),
            None,
            None,
        );
        assert_eq!(cache.loaded_count(), 1);
        assert_eq!(cache.missing_count(), 1);

        // Rescoped VFS with identical active layers retains loaded sound + WAV bytes while
        // clearing missing tombstones.
        cache.on_vfs_changed(&vfs_goldrush, None);
        assert_eq!(cache.loaded_count(), 1);
        assert_eq!(cache.cached_wav_bytes_count(), 1);
        assert_eq!(cache.missing_count(), 0);
        let h2 = cache
            .load_or_get(
                "sound/vo/news.wav",
                None,
                Some(&mut assets),
                Some(rate),
                None,
                None,
            )
            .expect("cached sound survives rescoped VFS without re-reading");
        assert_eq!(h1, h2);

        // Changing active layers (custom_map.pk3 activated) clears all cached sounds.
        cache.on_vfs_changed(&vfs_custom, None);
        assert_eq!(cache.loaded_count(), 0);
        assert_eq!(cache.cached_wav_bytes_count(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
