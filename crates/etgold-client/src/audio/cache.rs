//! On-demand VFS `.wav` / `.ogg` sound cache backed by `etgold-vfs` and Bevy's
//! [`EmbeddedAssetRegistry`] + `bevy_seedling`'s Symphonia sample loader.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bevy::asset::io::embedded::EmbeddedAssetRegistry;
use bevy::prelude::*;
use bevy_seedling::prelude::AudioSample;
use etgold_vfs::{Vfs, VfsError};

use crate::audio::scripts::has_sound_extension;

/// Virtual prefix inside Bevy's `embedded://` asset source for VFS-loaded audio buffers.
const EMBEDDED_VFS_PREFIX: &str = "etgold_vfs";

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

/// Lazy on-demand cache of `bevy_seedling` [`AudioSample`] handles loaded from `etgold-vfs`.
///
/// Missing or unreadable audio paths are recorded once in [`Self::missing`] and logged with
/// a single deduplicated `tracing::warn!`, never panicking or spamming logs.
#[derive(Resource, Default, Debug)]
pub struct SoundCache {
    loaded: HashMap<String, Handle<AudioSample>>,
    missing: HashSet<String>,
    durations_ms: HashMap<String, f64>,
}

impl SoundCache {
    /// Creates an empty [`SoundCache`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of cached [`AudioSample`] handles.
    #[must_use]
    pub fn loaded_count(&self) -> usize {
        self.loaded.len()
    }

    /// Number of unique missing audio paths recorded.
    #[cfg(test)]
    #[must_use]
    pub fn missing_count(&self) -> usize {
        self.missing.len()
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
        self.durations_ms
            .get(normalize_sound_path_cow(raw_path).as_ref())
            .copied()
    }

    /// Records a PCM WAV duration in milliseconds for `raw_path`.
    pub fn insert_duration_ms(&mut self, raw_path: &str, duration_ms: f64) {
        let key = normalize_sound_path_cow(raw_path);
        if !key.is_empty() {
            self.durations_ms.insert(key.into_owned(), duration_ms);
        }
    }

    /// Inserts a pre-loaded handle directly into the cache (useful for tests or procedural audio).
    pub fn insert_preloaded(&mut self, raw_path: &str, handle: Handle<AudioSample>) {
        let key = normalize_sound_path(raw_path);
        self.missing.remove(&key);
        self.loaded.insert(key, handle);
    }

    /// Clears all cached handles, durations, and missing-path tombstones (e.g., on VFS remount).
    pub fn clear(&mut self) {
        self.loaded.clear();
        self.missing.clear();
        self.durations_ms.clear();
    }

    /// Resolves `raw_path` to a cached [`Handle<AudioSample>`], reading `.wav`/`.ogg` bytes
    /// lazily from `vfs` into Bevy's [`EmbeddedAssetRegistry`] and loading through
    /// `asset_server` on cache miss.
    ///
    /// Gracefully returns `None` and emits at most one deduplicated warning per missing path.
    pub fn load_or_get(
        &mut self,
        raw_path: &str,
        vfs: Option<&Vfs>,
        embedded: Option<&EmbeddedAssetRegistry>,
        asset_server: Option<&AssetServer>,
    ) -> Option<Handle<AudioSample>> {
        let key = normalize_sound_path_cow(raw_path);
        let key = key.as_ref();
        if key.is_empty() || self.missing.contains(key) {
            return None;
        }
        if let Some(handle) = self.loaded.get(key) {
            return Some(handle.clone());
        }

        let (Some(vfs), Some(embedded), Some(asset_server)) = (vfs, embedded, asset_server) else {
            self.record_missing(key, "audio VFS or Bevy asset registry not initialized");
            return None;
        };

        for candidate in candidate_vfs_paths(key) {
            match read_sound_bytes(vfs, &candidate) {
                Ok(bytes) if !bytes.is_empty() => {
                    if candidate.ends_with(".wav")
                        && let Some(info) = crate::audio::stream::parse_wav_header(&bytes)
                    {
                        self.durations_ms.insert(key.to_owned(), info.duration_ms());
                    }
                    let rel_embedded = format!("{EMBEDDED_VFS_PREFIX}/{candidate}");
                    embedded.insert_asset(
                        PathBuf::from(&candidate),
                        Path::new(&rel_embedded),
                        bytes,
                    );
                    let asset_uri = format!("embedded://{rel_embedded}");
                    let handle: Handle<AudioSample> = asset_server.load(asset_uri);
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

    #[test]
    fn sound_cache_normalizes_paths_and_deduplicates_missing_entries() {
        assert_eq!(
            normalize_sound_path("/Sound\\Weapons\\MP40\\MP40_Fire.WAV "),
            "sound/weapons/mp40/mp40_fire.wav"
        );

        let mut cache = SoundCache::new();
        assert!(
            cache
                .load_or_get("sound/missing/clip.wav", None, None, None)
                .is_none()
        );
        assert!(cache.is_missing("SOUND\\MISSING\\CLIP.WAV"));
        assert_eq!(cache.missing_count(), 1);

        // Subsequent lookups with different casing/slashes remain deduplicated.
        assert!(
            cache
                .load_or_get("/SOUND/missing/clip.wav", None, None, None)
                .is_none()
        );
        assert_eq!(cache.missing_count(), 1);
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
}
