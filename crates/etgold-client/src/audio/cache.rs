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
/// header-only duration probes so hostile/malformed streams never read unbounded data.
const MAX_WAV_HEADER_SCAN_BYTES: usize = 64 * 1024;

/// Maximum size of a single sound file accepted by background map precaching (16 MiB).
const MAX_PRECACHE_SOUND_FILE_BYTES: usize = 16 * 1024 * 1024;

/// Maximum total raw bytes read across one background map sound precache batch (64 MiB).
const MAX_PRECACHE_SOUND_TOTAL_BYTES: usize = 64 * 1024 * 1024;

/// Maximum size of a single sound file read on demand (64 MiB). Larger than
/// [`MAX_PRECACHE_SOUND_FILE_BYTES`] so legitimate long PCM music tracks (~6 min of 44.1 kHz
/// stereo) still play, while a hostile `.pk3` cannot make the client retain arbitrarily large
/// buffers.
const MAX_SOUND_FILE_BYTES: usize = 64 * 1024 * 1024;

/// Maximum decoded PCM footprint (128 MiB of interleaved `f32` samples at the output rate, about
/// 5.8 minutes of 48 kHz stereo, so long custom-map music still plays) of one compressed sound
/// (`.ogg`, non-PCM `.wav`). `bevy_seedling`'s Symphonia loader decodes whole files up front with
/// `symphonium`'s default 1 GB cap, so a few hundred KiB of near-silent Vorbis from an untrusted
/// `.pk3` could otherwise expand to ~1 GB of RAM.
const MAX_DECODED_SOUND_BYTES: u64 = 128 * 1024 * 1024;

/// Output rate assumed by the decode budget before the audio stream publishes one.
const DECODE_BUDGET_FALLBACK_RATE: u64 = 48_000;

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
        _ => None,
    }
}

/// Reads a sound file from the VFS; menu sounds ([`is_menu_sound_path`]) only from base assets.
/// Falls back to [`bundled_sound_bytes`] when the VFS has no such file.
pub(crate) fn read_sound_bytes(vfs: &Vfs, path: &str) -> Result<Vec<u8>, VfsError> {
    let read = if is_menu_sound_path(path) {
        vfs.read_base_bytes(path)
    } else {
        vfs.read_bytes(path)
    };
    read.or_else(|err| bundled_sound_bytes(path).map(<[u8]>::to_vec).ok_or(err))
}

/// [`read_sound_bytes`] for on-demand loads: rejects (with a warning) files larger than
/// [`MAX_SOUND_FILE_BYTES`].
fn read_sound_bytes_capped(vfs: &Vfs, path: &str) -> Option<Vec<u8>> {
    let bytes = read_sound_bytes(vfs, path).ok()?;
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

/// Interleaved `f32` byte size of `frames` source frames with `channels` channels once
/// resampled from `src_rate` (when known) to `out_rate`, rounded up and saturating.
fn decoded_f32_bytes(frames: u64, channels: u64, src_rate: Option<u32>, out_rate: u64) -> u64 {
    let frames = u128::from(frames);
    let out_frames = match src_rate {
        Some(src) if src > 0 => (frames * u128::from(out_rate)).div_ceil(u128::from(src)),
        _ => frames,
    };
    let bytes = out_frames
        .saturating_mul(u128::from(channels))
        .saturating_mul(4);
    u64::try_from(bytes).unwrap_or(u64::MAX)
}

/// Checks that compressed sound `bytes` decode to at most [`MAX_DECODED_SOUND_BYTES`] before they
/// are handed to `bevy_seedling`'s whole-file decoder. Only container/codec headers and packet
/// durations are read (no decoding); a malformed stream that panics inside Symphonia is rejected.
pub(crate) fn check_encoded_sound_decode_budget(
    path: &str,
    bytes: &[u8],
    out_rate: Option<NonZeroU32>,
) -> Result<(), &'static str> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        probe_encoded_sound_budget(path, bytes, out_rate)
    }))
    .unwrap_or(Err("audio probe panicked on malformed data"))
}

/// Probe behind [`check_encoded_sound_decode_budget`]: the header frame count is checked first,
/// then every packet duration of the audio track is summed (cheap demux only), because a hostile
/// file can under-report its header length while still decoding far more frames.
fn probe_encoded_sound_budget(
    path: &str,
    bytes: &[u8],
    out_rate: Option<NonZeroU32>,
) -> Result<(), &'static str> {
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;

    const OVER_BUDGET: &str = "decoded audio would exceed the per-sound memory budget";
    let out_rate = out_rate.map_or(DECODE_BUDGET_FALLBACK_RATE, |rate| u64::from(rate.get()));
    let mut hint = Hint::new();
    if let Some((_, ext)) = path.rsplit_once('.') {
        hint.with_extension(ext);
    }
    let mss = MediaSourceStream::new(Box::new(std::io::Cursor::new(bytes)), Default::default());
    let mut reader = symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|_| "unrecognised compressed audio stream")?;
    let track = reader
        .default_track(TrackType::Audio)
        .ok_or("no audio track")?;
    let track_id = track.id;
    let header_frames = track.num_frames;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|params| params.audio())
        .ok_or("no audio codec parameters")?;
    let channels = params.channels.as_ref().map_or(0, |ch| ch.count()) as u64;
    let src_rate = params.sample_rate;
    if channels == 0 {
        return Err("unknown audio channel count");
    }
    let over_budget = |frames: u64| {
        decoded_f32_bytes(frames, channels, src_rate, out_rate) > MAX_DECODED_SOUND_BYTES
    };
    if let Some(frames) = header_frames
        && over_budget(frames)
    {
        return Err(OVER_BUDGET);
    }
    let mut packet_frames = 0u64;
    while let Ok(Some(packet)) = reader.next_packet() {
        if packet.track_id != track_id {
            continue;
        }
        packet_frames = packet_frames.saturating_add(packet.dur.get());
        if over_budget(packet_frames) {
            return Err(OVER_BUDGET);
        }
    }
    if header_frames.is_none() && packet_frames == 0 {
        return Err("unknown audio frame count");
    }
    Ok(())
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
/// full `data` chunk payload.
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

/// Header-only PCM WAV duration probe from any [`Read`] stream: reads RIFF/chunk headers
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

/// One sound payload read off the main thread during map load.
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
/// thread.
#[derive(Debug, Default)]
pub struct PrefetchedSounds {
    /// Pointer identity of the [`Vfs`] this batch was read from.
    pub vfs_ptr: usize,
    /// Active-layer content signature of the [`Vfs`] this batch was read from.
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
/// speakers.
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
/// cannot OOM the client) so first play never blocks the main thread on `.pk3` inflate.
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
        let bytes = read_sound_bytes_capped(vfs?, &wav_path)?;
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
                let bytes = read_sound_bytes_capped(vfs?, &wav_path)?;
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
        mut assets: Option<&mut Assets<AudioSample>>,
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

        // Hit shared PCM WAV bytes already read by background precaching, streaming playback, or
        // a duration probe before touching the VFS.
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
            self.record_missing_with_level(
                key,
                "audio sample storage not initialized",
                warn_if_missing,
            );
            return None;
        }

        // Hit background-prefetched non-PCM bytes before touching the VFS.
        if let Some((candidate, bytes)) = self.prefetched_encoded.remove(key) {
            if let (Some(embedded), Some(asset_server)) = (embedded, asset_server) {
                return match self.stage_embedded(
                    &candidate,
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
            self.prefetched_encoded
                .insert(key.to_owned(), (candidate, bytes));
            self.record_missing_with_level(
                key,
                "audio asset server not initialized for non-PCM format",
                warn_if_missing,
            );
            return None;
        }

        let Some(vfs) = vfs else {
            if warn_if_missing {
                self.record_missing(key, "audio VFS not initialized");
            }
            return None;
        };

        for candidate in candidate_vfs_paths(key) {
            match read_sound_bytes(vfs, &candidate) {
                Ok(bytes) if bytes.len() > MAX_SOUND_FILE_BYTES => {
                    self.record_missing_with_level(
                        key,
                        "audio file exceeds size cap",
                        warn_if_missing,
                    );
                    return None;
                }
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
                        self.record_missing_with_level(
                            key,
                            "audio sample storage not initialized",
                            warn_if_missing,
                        );
                        return None;
                    }

                    let (Some(embedded), Some(asset_server)) = (embedded, asset_server) else {
                        self.record_missing_with_level(
                            key,
                            "audio asset server not initialized for non-PCM format",
                            warn_if_missing,
                        );
                        return None;
                    };
                    return match self.stage_embedded(
                        &candidate,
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
                Ok(_) => {
                    self.record_missing_with_level(
                        key,
                        "audio file in VFS is empty",
                        warn_if_missing,
                    );
                    return None;
                }
                Err(_) => continue,
            }
        }

        self.record_missing_with_level(key, "not found in VFS", warn_if_missing);
        None
    }

    /// Stages non-PCM audio bytes into [`EmbeddedAssetRegistry`] and schedules them for automatic
    /// removal once decoding finishes. Streams whose decoded size exceeds
    /// [`MAX_DECODED_SOUND_BYTES`] (or that cannot be probed) are rejected with the reason.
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
