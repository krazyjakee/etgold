//! On-demand VFS `.wav` / `.ogg` sound cache backed by `etgold-vfs` and Bevy's
//! [`EmbeddedAssetRegistry`] + `bevy_seedling`'s Symphonia sample loader.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bevy::asset::io::embedded::EmbeddedAssetRegistry;
use bevy::prelude::*;
use bevy_seedling::prelude::AudioSample;
use etgold_vfs::Vfs;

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

/// Candidate VFS paths to probe for a requested sound path.
///
/// If `normalized` already ends with `.wav` or `.ogg`, tries it first and then the alternate
/// extension as a fallback (common with custom ET sound packs); if it has no extension, tries
/// `.wav` followed by `.ogg`.
#[must_use]
fn candidate_vfs_paths(normalized: &str) -> Vec<String> {
    if normalized.is_empty() {
        return Vec::new();
    }
    if let Some(stem) = normalized.strip_suffix(".wav") {
        vec![normalized.to_owned(), format!("{stem}.ogg")]
    } else if let Some(stem) = normalized.strip_suffix(".ogg") {
        vec![normalized.to_owned(), format!("{stem}.wav")]
    } else {
        vec![
            format!("{normalized}.wav"),
            format!("{normalized}.ogg"),
            normalized.to_owned(),
        ]
    }
}

/// Returns `true` if `path` has a supported audio extension (`.wav` or `.ogg`).
#[must_use]
fn has_supported_audio_extension(path: &str) -> bool {
    path.ends_with(".wav") || path.ends_with(".ogg")
}

/// Lazy on-demand cache of `bevy_seedling` [`AudioSample`] handles loaded from `etgold-vfs`.
///
/// Missing or unreadable audio paths are recorded once in [`Self::missing`] and logged with
/// a single deduplicated `tracing::warn!`, never panicking or spamming logs.
#[derive(Resource, Default, Debug)]
pub struct SoundCache {
    loaded: HashMap<String, Handle<AudioSample>>,
    missing: HashSet<String>,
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
    #[must_use]
    pub fn missing_count(&self) -> usize {
        self.missing.len()
    }

    /// Returns `true` if `raw_path` was previously observed missing.
    #[must_use]
    pub fn is_missing(&self, raw_path: &str) -> bool {
        let key = normalize_sound_path(raw_path);
        self.missing.contains(&key)
    }

    /// Inserts a pre-loaded handle directly into the cache (useful for tests or procedural audio).
    pub fn insert_preloaded(&mut self, raw_path: &str, handle: Handle<AudioSample>) {
        let key = normalize_sound_path(raw_path);
        self.missing.remove(&key);
        self.loaded.insert(key, handle);
    }

    /// Clears all cached handles and missing-path tombstones (e.g., on VFS remount).
    pub fn clear(&mut self) {
        self.loaded.clear();
        self.missing.clear();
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
        let key = normalize_sound_path(raw_path);
        if key.is_empty() {
            return None;
        }

        if let Some(handle) = self.loaded.get(&key) {
            return Some(handle.clone());
        }
        if self.missing.contains(&key) {
            return None;
        }

        let (Some(vfs), Some(embedded), Some(asset_server)) = (vfs, embedded, asset_server) else {
            self.record_missing(&key, "audio VFS or Bevy asset registry not initialized");
            return None;
        };

        for candidate in candidate_vfs_paths(&key) {
            if !has_supported_audio_extension(&candidate) {
                continue;
            }
            match vfs.read_bytes(&candidate) {
                Ok(bytes) if !bytes.is_empty() => {
                    let rel_embedded = format!("{EMBEDDED_VFS_PREFIX}/{candidate}");
                    embedded.insert_asset(
                        PathBuf::from(&candidate),
                        Path::new(&rel_embedded),
                        bytes,
                    );
                    let asset_uri = format!("embedded://{rel_embedded}");
                    let handle: Handle<AudioSample> = asset_server.load(asset_uri);
                    self.loaded.insert(key, handle.clone());
                    return Some(handle);
                }
                Ok(_) => {
                    self.record_missing(&key, "audio file in VFS is empty");
                    return None;
                }
                Err(_) => continue,
            }
        }

        self.record_missing(&key, "not found in VFS");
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
}
