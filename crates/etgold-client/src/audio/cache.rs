//! On-demand VFS `.wav` / `.ogg` sound cache backed by `etgold-vfs`, [`Assets<AudioSample>`]
//! (direct [`StreamedWav`] insertion for PCM `.wav` files), and temporary
//! [`EmbeddedAssetRegistry`] staging for non-PCM formats decoded via `bevy_seedling`'s Symphonia
//! loader.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;

use bevy::asset::io::embedded::EmbeddedAssetRegistry;
use bevy::asset::{AssetId, LoadState};
use bevy::prelude::*;
use bevy_seedling::prelude::AudioSample;
use etgold_vfs::{Vfs, VfsError};

use crate::audio::scripts::has_sound_extension;
use crate::audio::stream::{StreamedWav, parse_wav_header};

mod prefetch;
mod probe;

pub use prefetch::{
    PrefetchedSoundPayload, PrefetchedSounds, collect_map_precache_sound_paths,
    collect_weapon_script_sound_paths, prefetch_sounds_from_vfs,
};
pub(crate) use probe::check_encoded_sound_decode_budget;
pub use probe::{parse_wav_header_duration_ms, probe_wav_duration_ms_from_reader};

/// Virtual prefix inside Bevy's `embedded://` asset source for VFS-loaded audio buffers.
const EMBEDDED_VFS_PREFIX: &str = "etgold_vfs";

/// Maximum size of a single sound file read on demand (64 MiB). Larger than the background
/// precache file cap so legitimate long PCM music tracks (~6 min of 44.1 kHz stereo) still play,
/// while a hostile `.pk3` cannot make the client retain arbitrarily large buffers.
const MAX_SOUND_FILE_BYTES: usize = 64 * 1024 * 1024;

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

/// Original ETGold truck horn (`sound/etgold/vehicles/truck_horn.wav`, #180): stock `pak0` has
/// no vehicle horn.
const BUNDLED_TRUCK_HORN_WAV: &[u8] = include_bytes!("../../assets/sounds/truck_horn.wav");

/// Original ETGold sounds bundled in the client, used when no pack provides the path.
fn bundled_sound_bytes(path: &str) -> Option<&'static [u8]> {
    match normalize_sound_path_cow(path).as_ref() {
        "sound/etgold/vehicles/truck_horn.wav" => Some(BUNDLED_TRUCK_HORN_WAV),
        // Original synthesized cues for clients with only base ET assets.
        "sound/hitsounds/hit.wav" => Some(include_bytes!("../../assets/sounds/hit.wav")),
        "sound/hitsounds/hithead.wav" => Some(include_bytes!("../../assets/sounds/hithead.wav")),
        "sound/hitsounds/hitteam.wav" => Some(include_bytes!("../../assets/sounds/hitteam.wav")),
        path => super::hq::bytes(path),
    }
}

// ET:Legacy 2.83.2 PCM files. A native etmain game doesn't mount the sibling
// legacy mod. Accept only these exact UI samples from an inactive installation,
// without mounting a mod, adding a referenced pak or shipping any of its audio.
const LEGACY_HITS: [(&str, &str); 3] = [
    (
        "sound/hitsounds/hit.wav",
        "579f7226efda9fa4fba9d1edf3ec249bb133e81d32340af192926f58ca7ebaeb",
    ),
    (
        "sound/hitsounds/hithead.wav",
        "3a1903c214daeb7151863c44d42d39198cd9523e315eb2cedf3bfcc22d6baaa6",
    ),
    (
        "sound/hitsounds/hitteam.wav",
        "5dd03a5970068f7e6e6cfbcabd1f1feb713417b363048ddbf34b06e8936dbf20",
    ),
];

fn installed_hit_sound(vfs: &Vfs, path: &str) -> Option<Vec<u8>> {
    let path = normalize_sound_path_cow(path);
    let &(entry, digest) = LEGACY_HITS
        .iter()
        .find(|(name, _)| *name == path.as_ref())?;
    read_installed_cue(vfs, entry, digest)
}

fn read_installed_cue(vfs: &Vfs, entry: &str, digest: &str) -> Option<Vec<u8>> {
    use sha2::{Digest, Sha256};

    let cfg = vfs.config();
    for root in [&cfg.base_path, &cfg.home_path] {
        if root.as_os_str().is_empty() {
            continue;
        }
        let dir = root.join("legacy");
        let packs = [dir.clone(), dir.join("dlcache")]
            .into_iter()
            .filter_map(|path| std::fs::read_dir(path).ok())
            .flatten()
            .filter_map(Result::ok)
            .filter(|f| {
                let name = f.file_name().to_string_lossy().to_ascii_lowercase();
                name.starts_with("legacy_v") && name.ends_with(".pk3") && f.path().is_file()
            });
        for file in packs.take(8) {
            if let Ok(Some(bytes)) =
                etgold_vfs::vfs::read_pk3_archive_entry_capped(&file.path(), entry, 8192)
                && etgold_vfs::hex_lower(&Sha256::digest(&bytes)) == digest
            {
                return Some(bytes);
            }
        }
    }
    None
}

/// Reads a sound file from the VFS; menu sounds ([`is_menu_sound_path`]) only from base assets.
/// Missing hit cues can use a verified local ET:Legacy sample before the bundled fallback.
pub(crate) fn read_sound_bytes(vfs: &Vfs, path: &str) -> Result<Vec<u8>, VfsError> {
    let read = if is_menu_sound_path(path) {
        vfs.read_base_bytes(path)
    } else {
        vfs.read_bytes(path)
    };
    read.or_else(|err| {
        installed_hit_sound(vfs, path)
            .or_else(|| bundled_sound_bytes(path).map(<[u8]>::to_vec))
            .ok_or(err)
    })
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

/// Try the alternate extension only on read failure. An empty file shadows its fallback.
fn read_sound_candidate(vfs: &Vfs, key: &str) -> Result<(String, Vec<u8>), &'static str> {
    for candidate in candidate_vfs_paths(key) {
        if let Ok(bytes) = read_sound_bytes(vfs, &candidate) {
            if bytes.is_empty() {
                return Err("audio file in VFS is empty");
            }
            return Ok((candidate, bytes));
        }
    }
    Err("not found in VFS")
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
    /// precaching before `SampleRate` is published.
    wav_bytes: HashMap<String, (Arc<[u8]>, f64)>,
    /// Background-prefetched non-PCM payloads (`.ogg`, compressed `.wav`) awaiting staging into
    /// [`EmbeddedAssetRegistry`] once [`AssetServer`] is available.
    prefetched_encoded: HashMap<String, (String, Vec<u8>)>,
    /// Pointer identity of the [`Vfs`] currently synced into this cache so map-commit installation
    /// and `clear_sound_cache_on_vfs_change` do not double-clear on the same mounted VFS.
    synced_vfs_ptr: Option<usize>,
    /// Active-layer content signature of the [`Vfs`] currently synced into this cache (`0` until
    /// first sync) so [`Vfs::rescoped`] map changes with identical active layers preserve cached
    /// sounds.
    synced_vfs_sig: u64,
    /// Temporary `EmbeddedAssetRegistry` paths staged for non-PCM decoding; removed once loaded
    /// or failed, or on [`Self::clear_with_embedded`].
    pending_embedded: Vec<(PathBuf, AssetId<AudioSample>)>,
    /// Monotonic generation bumped on clear so temporary embedded URIs never collide across VFS
    /// remounts / mod switches.
    embedded_generation: u64,
    /// Cached [`read_installed_cue`] lookup results keyed by normalized cue path (`Some(bytes)`
    /// when a verified `legacy_v*.pk3` supplied it, `None` when absent), paired with the VFS
    /// active-layer signature they were probed under so main-thread combat loads never rescan
    /// `legacy/` / `legacy/dlcache/` or re-hash ZIP archives.
    installed_cues: HashMap<String, Option<Arc<[u8]>>>,
    installed_cues_vfs_sig: Option<u64>,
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

    /// Number of cached [`read_installed_cue`] lookup results (both present and absent).
    #[cfg(test)]
    #[must_use]
    pub fn installed_cues_cached_count(&self) -> usize {
        self.installed_cues.len()
    }

    /// Returns `true` when `normalized_key` already has a loaded handle, cached PCM WAV bytes, or
    /// a prefetched encoded payload so background prefetch can skip duplicate VFS work.
    #[must_use]
    pub(crate) fn is_warm(&self, normalized_key: &str) -> bool {
        self.loaded.contains_key(normalized_key)
            || self.prefetched_encoded.contains_key(normalized_key)
            || wav_vfs_path(normalized_key)
                .is_some_and(|wav| self.wav_bytes.contains_key(wav.as_ref()))
    }

    /// Cached lookup of verified local ET:Legacy hit cues (`LEGACY_HITS`), invalidated whenever
    /// `vfs.active_layer_signature()` changes.
    fn lookup_installed_hit_sound(&mut self, vfs: &Vfs, path: &str) -> Option<Vec<u8>> {
        let norm = normalize_sound_path_cow(path);
        let &(entry, digest) = LEGACY_HITS
            .iter()
            .find(|(name, _)| *name == norm.as_ref())?;
        let sig = vfs.active_layer_signature();
        if self.installed_cues_vfs_sig != Some(sig) {
            self.installed_cues.clear();
            self.installed_cues_vfs_sig = Some(sig);
        }
        if let Some(cached) = self.installed_cues.get(entry) {
            return cached.as_deref().map(<[u8]>::to_vec);
        }
        let probed = read_installed_cue(vfs, entry, digest).map(Arc::<[u8]>::from);
        let out = probed.as_deref().map(<[u8]>::to_vec);
        self.installed_cues.insert(entry.to_owned(), probed);
        out
    }

    fn read_sound_bytes_cached(&mut self, vfs: &Vfs, path: &str) -> Result<Vec<u8>, VfsError> {
        let read = if is_menu_sound_path(path) {
            vfs.read_base_bytes(path)
        } else {
            vfs.read_bytes(path)
        };
        read.or_else(|err| {
            self.lookup_installed_hit_sound(vfs, path)
                .or_else(|| bundled_sound_bytes(path).map(<[u8]>::to_vec))
                .ok_or(err)
        })
    }

    fn read_sound_bytes_capped_cached(&mut self, vfs: &Vfs, path: &str) -> Option<Vec<u8>> {
        let bytes = self.read_sound_bytes_cached(vfs, path).ok()?;
        if bytes.len() > MAX_SOUND_FILE_BYTES {
            tracing::warn!(
                path = %path,
                bytes = bytes.len(),
                max = MAX_SOUND_FILE_BYTES,
                "sound file exceeds size cap; ignoring"
            );
            return None;
        }
        Some(bytes)
    }

    fn read_sound_candidate_cached(
        &mut self,
        vfs: &Vfs,
        key: &str,
    ) -> Result<(String, Vec<u8>), &'static str> {
        for candidate in candidate_vfs_paths(key) {
            if let Ok(bytes) = self.read_sound_bytes_cached(vfs, &candidate) {
                if bytes.is_empty() {
                    return Err("audio file in VFS is empty");
                }
                return Ok((candidate, bytes));
            }
        }
        Err("not found in VFS")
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
    /// handles across [`Vfs::rescoped`] transitions with identical active layers. Missing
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
    /// handles across VFS layer changes.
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
    /// [`Self::loaded`] so first play never touches the VFS on the main thread.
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
                            match self.stage_embedded(
                                &vfs_path,
                                bytes,
                                out_rate,
                                embedded,
                                asset_server,
                            ) {
                                Ok(handle) => {
                                    self.loaded.insert(key, handle);
                                }
                                Err(reason) => self.record_missing(&key, reason),
                            }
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
    /// performs a second VFS read).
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
        let bytes = self.read_sound_bytes_capped_cached(vfs?, &wav_path)?;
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
        self.installed_cues.clear();
        self.installed_cues_vfs_sig = None;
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
                let bytes = self.read_sound_bytes_capped_cached(vfs?, &wav_path)?;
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
        assets: Option<&mut Assets<AudioSample>>,
        out_rate: Option<NonZeroU32>,
        embedded: Option<&EmbeddedAssetRegistry>,
        asset_server: Option<&AssetServer>,
    ) -> Option<Handle<AudioSample>> {
        self.load_or_get_inner(
            raw_path,
            vfs,
            assets,
            out_rate,
            embedded,
            asset_server,
            true,
        )
    }

    /// Optional variant of [`Self::load_or_get`] used when trying a preferred `*_far.wav` clip
    /// before falling back to the source sound: missing paths log at `debug` instead of `warn`,
    /// and when no VFS is mounted an uncached path returns `None` without recording a missing
    /// tombstone.
    pub fn load_optional(
        &mut self,
        raw_path: &str,
        vfs: Option<&Vfs>,
        assets: Option<&mut Assets<AudioSample>>,
        out_rate: Option<NonZeroU32>,
        embedded: Option<&EmbeddedAssetRegistry>,
        asset_server: Option<&AssetServer>,
    ) -> Option<Handle<AudioSample>> {
        self.load_or_get_inner(
            raw_path,
            vfs,
            assets,
            out_rate,
            embedded,
            asset_server,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn load_or_get_inner(
        &mut self,
        raw_path: &str,
        vfs: Option<&Vfs>,
        assets: Option<&mut Assets<AudioSample>>,
        out_rate: Option<NonZeroU32>,
        embedded: Option<&EmbeddedAssetRegistry>,
        asset_server: Option<&AssetServer>,
        warn_if_missing: bool,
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

        // Background precaching, streaming or a duration probe may already own the PCM bytes.
        let pcm = if let Some(wav_path) = wav_vfs_path(key)
            && let Some((bytes, dur)) = self.wav_bytes.get(wav_path.as_ref()).cloned()
        {
            self.insert_duration_ms(wav_path.as_ref(), dur);
            bytes
        } else {
            let prefetched = self.prefetched_encoded.remove(key);
            let was_prefetched = prefetched.is_some();
            let payload = if let Some((vfs_path, bytes)) = prefetched {
                PrefetchedSoundPayload::Encoded { vfs_path, bytes }
            } else {
                let Some(vfs) = vfs else {
                    if warn_if_missing {
                        self.record_missing(key, "audio VFS not initialized");
                    }
                    return None;
                };
                let (path, bytes) = match self.read_sound_candidate_cached(vfs, key) {
                    Ok(sound) => sound,
                    Err(reason) => {
                        self.record_missing_with_level(key, reason, warn_if_missing);
                        return None;
                    }
                };
                if bytes.len() > MAX_SOUND_FILE_BYTES {
                    self.record_missing_with_level(
                        key,
                        "audio file exceeds size cap",
                        warn_if_missing,
                    );
                    return None;
                }
                PrefetchedSoundPayload::from_bytes(path, bytes)
            };
            match payload {
                PrefetchedSoundPayload::PcmWav {
                    wav_path,
                    bytes,
                    duration_ms,
                } => {
                    self.insert_duration_ms(&wav_path, duration_ms);
                    self.wav_bytes
                        .insert(wav_path, (Arc::clone(&bytes), duration_ms));
                    bytes
                }
                PrefetchedSoundPayload::Encoded { vfs_path, bytes } => {
                    let (Some(embedded), Some(asset_server)) = (embedded, asset_server) else {
                        if was_prefetched {
                            self.prefetched_encoded
                                .insert(key.to_owned(), (vfs_path, bytes));
                        }
                        self.record_missing_with_level(
                            key,
                            "audio asset server not initialized for non-PCM format",
                            warn_if_missing,
                        );
                        return None;
                    };
                    return match self.stage_embedded(
                        &vfs_path,
                        bytes,
                        out_rate,
                        embedded,
                        asset_server,
                    ) {
                        Ok(handle) => {
                            self.loaded.insert(key.to_owned(), handle.clone());
                            Some(handle)
                        }
                        Err(reason) => {
                            self.record_missing_with_level(key, reason, warn_if_missing);
                            None
                        }
                    };
                }
            }
        };
        // Retry once the audio stream publishes its output rate.
        if assets.is_some() && out_rate.is_none() {
            return None;
        }
        if let (Some(assets), Some(rate)) = (assets, out_rate)
            && let Some(res) = StreamedWav::new(pcm, rate)
        {
            let handle = assets.add(AudioSample::new(res, rate));
            self.loaded_rate = Some(rate);
            self.loaded.insert(key.to_owned(), handle.clone());
            return Some(handle);
        }
        self.record_missing_with_level(
            key,
            "audio sample storage not initialized",
            warn_if_missing,
        );
        None
    }

    /// Stages non-PCM audio bytes into [`EmbeddedAssetRegistry`] and schedules them for automatic
    /// removal once decoding finishes. Rejects streams over budget or that cannot be probed.
    fn stage_embedded(
        &mut self,
        candidate: &str,
        bytes: Vec<u8>,
        out_rate: Option<NonZeroU32>,
        embedded: &EmbeddedAssetRegistry,
        asset_server: &AssetServer,
    ) -> Result<Handle<AudioSample>, &'static str> {
        check_encoded_sound_decode_budget(candidate, &bytes, out_rate)?;
        // `#` and `?` would be parsed as an asset label / query in the embedded asset path.
        let candidate: String = candidate
            .chars()
            .map(|c| if matches!(c, '#' | '?') { '_' } else { c })
            .collect();
        let candidate = candidate.as_str();
        let rel_embedded = format!(
            "{EMBEDDED_VFS_PREFIX}/g{}/{candidate}",
            self.embedded_generation
        );
        let rel_path = PathBuf::from(&rel_embedded);
        embedded.insert_asset(PathBuf::from(candidate), &rel_path, bytes);
        let asset_uri = format!("embedded://{rel_embedded}");
        let handle: Handle<AudioSample> = asset_server.load(asset_uri);
        self.pending_embedded.push((rel_path, handle.id()));
        Ok(handle)
    }

    /// Records a missing path once and emits a single deduplicated warning.
    fn record_missing(&mut self, normalized_key: &str, reason: &str) {
        self.record_missing_with_level(normalized_key, reason, true);
    }

    /// Records a missing path once, logging at `warn` (required) or `debug` (optional probe).
    fn record_missing_with_level(&mut self, normalized_key: &str, reason: &str, warn: bool) {
        if self.missing.insert(normalized_key.to_owned()) {
            if warn {
                tracing::warn!(
                    path = %normalized_key,
                    reason = %reason,
                    "skipping missing audio asset"
                );
            } else {
                tracing::debug!(
                    path = %normalized_key,
                    reason = %reason,
                    "optional audio variant unavailable"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests;
