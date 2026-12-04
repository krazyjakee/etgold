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
        let bytes = read_sound_bytes(vfs?, &wav_path).ok()?;
        let duration_ms = parse_wav_header(&bytes).map(|info| info.duration_ms());
        let res = StreamedWav::new(Arc::from(bytes), rate)?;
        let handle = assets.add(AudioSample::new(res, rate));
        if let Some(dur) = duration_ms {
            self.durations_ms.insert(wav_path.as_ref().to_owned(), dur);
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
                        self.durations_ms.insert(key.to_owned(), info.duration_ms());
                        if let (Some(assets), Some(rate)) = (assets.as_deref_mut(), out_rate)
                            && let Some(res) = StreamedWav::new(Arc::from(bytes), rate)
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
                    let rel_embedded = format!(
                        "{EMBEDDED_VFS_PREFIX}/g{}/{candidate}",
                        self.embedded_generation
                    );
                    let rel_path = PathBuf::from(&rel_embedded);
                    embedded.insert_asset(PathBuf::from(&candidate), &rel_path, bytes);
                    let asset_uri = format!("embedded://{rel_embedded}");
                    let handle: Handle<AudioSample> = asset_server.load(asset_uri);
                    self.pending_embedded.push((rel_path, handle.id()));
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
    use crate::audio::stream::test_pcm_wav;
    use etgold_vfs::VfsConfig;

    fn temp_cache_vfs(label: &str) -> (PathBuf, Vfs) {
        let dir = std::env::temp_dir().join(format!(
            "etgold-audio-cache-{label}-{}",
            std::process::id()
        ));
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
}
