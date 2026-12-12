//! Off-thread map sound precaching (`CS_SOUNDS`, `.sounds` scripts, and `.sps` speakers).

use std::sync::Arc;

use etgold_vfs::Vfs;

use super::{candidate_vfs_paths, normalize_sound_path, read_sound_bytes};
use crate::audio::scripts::{SoundScripts, has_sound_extension};
use crate::audio::speakers::parse_speaker_script;
use crate::audio::stream::parse_wav_header;
use crate::bridge::net_loop::raw_map_name;

/// Maximum size of a single sound file accepted by background map precaching (16 MiB).
const MAX_PRECACHE_SOUND_FILE_BYTES: usize = 16 * 1024 * 1024;

/// Maximum total raw bytes read across one background map sound precache batch (64 MiB).
const MAX_PRECACHE_SOUND_TOTAL_BYTES: usize = 64 * 1024 * 1024;

/// One sound payload read off the main thread during map load.
#[derive(Debug, Clone)]
pub enum PrefetchedSoundPayload {
    /// Valid 8/16-bit PCM `.wav` bytes ready to wrap in [`crate::audio::stream::StreamedWav`]
    /// without copying, plus its parsed duration in milliseconds.
    PcmWav {
        wav_path: String,
        bytes: Arc<[u8]>,
        duration_ms: f64,
    },
    /// Non-PCM format (`.ogg`, compressed `.wav`) awaiting temporary `EmbeddedAssetRegistry`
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
