//! Bounded, versioned, atomic on-disk cache of baked hemi-octahedral `.egw` prop impostor
//! atlases under `<fs_homepath>/cache/impostors/`.
//!
//! Mirrors `render/image_quality/disk_cache.rs`:
//! - Never falls back to `~/.etgold` when `fs_homepath` is empty (tests stay isolated).
//! - Validates a fixed 56-byte header, 128-bit SHA-256 key digest, grid/dimension/sphere bounds,
//!   exact payload byte count, and trailing 8-byte `crc32fast` integrity tag.
//! - Uses atomic writes (`<hex>.egi.tmp.<pid>.<seq>` -> `rename`) so concurrent map-load workers
//!   never observe torn files.
//! - Degrades gracefully to a cache miss (`None`) on any I/O error or corrupt/oversized file.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

use bevy::prelude::Vec3;
use etgold_models::GlbScene;
use etgold_shader::{AlphaFunc, ShaderLibrary, normalize_shader_name};
use etgold_vfs::Vfs;
use sha2::{Digest, Sha256};

use super::{BakedImpostorAtlas, bake_hemi_octahedral_atlas_from_vfs, q3_albedo_scale};
use crate::render::bsp_loader::fingerprint_vfs_texture;
use crate::render::egw_world::props::EgwPropModelInfo;
use crate::render::egw_world::stock;
use crate::render::image_quality::{read_bounded_file, write_file_atomic};

/// Subdirectory under `fs_homepath` storing baked impostor atlas caches.
const IMPOSTOR_CACHE_SUBDIR: &str = "cache/impostors";
/// Binary magic header of versioned `.egi` baked-impostor cache files.
const IMPOSTOR_CACHE_MAGIC: [u8; 8] = *b"ETGIMP01";
/// Binary format version (bump whenever impostor baking math or binary layout changes).
const IMPOSTOR_CACHE_FORMAT_VERSION: u32 = 1;
/// Hard byte cap (32 MiB) when reading or writing any `.egi` cache file on disk.
const MAX_IMPOSTOR_CACHE_FILE_BYTES: usize = 32 * 1024 * 1024;
/// Hard total on-disk cache budget (256 MiB) enforced via asynchronous LRU pruning.
const MAX_IMPOSTOR_CACHE_TOTAL_BYTES: u64 = 256 * 1024 * 1024;

const IMPOSTOR_CACHE_HEADER_BYTES: usize = 56;
const IMPOSTOR_CACHE_CHECKSUM_BYTES: usize = 8;

/// Returns `<homepath>/cache/impostors` when `homepath` is non-empty (`None` otherwise so tests
/// without an explicit `fs_homepath` never touch `~/.etgold`).
#[must_use]
pub fn impostor_cache_dir(homepath: &Path) -> Option<PathBuf> {
    (!homepath.as_os_str().is_empty()).then(|| homepath.join(IMPOSTOR_CACHE_SUBDIR))
}

fn format_digest_hex(digest: &[u8; 16]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(32);
    for &b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn impostor_cache_path(cache_dir: &Path, digest: &[u8; 16]) -> PathBuf {
    let hex = format_digest_hex(digest);
    cache_dir.join(&hex[..2]).join(format!("{hex}.egi"))
}

fn fast_integrity_tag(body: &[u8]) -> [u8; IMPOSTOR_CACHE_CHECKSUM_BYTES] {
    let crc = crc32fast::hash(body);
    let inv = !crc;
    let mut tag = [0u8; IMPOSTOR_CACHE_CHECKSUM_BYTES];
    tag[0..4].copy_from_slice(&crc.to_le_bytes());
    tag[4..8].copy_from_slice(&inv.to_le_bytes());
    tag
}

fn read_u32_le(body: &[u8], offset: usize) -> Option<u32> {
    let bytes: [u8; 4] = body.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn read_f32_le(body: &[u8], offset: usize) -> Option<f32> {
    Some(f32::from_bits(read_u32_le(body, offset)?))
}

/// Computes a deterministic 128-bit key covering the `.glb` asset provenance, grid/cell settings,
/// bounds override, Q3 albedo scale, and any referenced Q3 stock material shaders/textures.
fn compute_impostor_cache_key(
    vfs: &Vfs,
    shaders: Option<&ShaderLibrary>,
    model_path: &str,
    scene: &GlbScene,
    info: Option<&EgwPropModelInfo>,
    grid: u32,
    cell_px: u32,
) -> Option<[u8; 16]> {
    let model_fp = vfs.fingerprint_first_by_layer_precedence(&[model_path])?;
    let mut hasher = Sha256::new();
    hasher.update(IMPOSTOR_CACHE_MAGIC);
    hasher.update(IMPOSTOR_CACHE_FORMAT_VERSION.to_le_bytes());
    hasher.update(grid.clamp(2, 12).to_le_bytes());
    hasher.update(cell_px.clamp(8, 128).to_le_bytes());
    hasher.update(q3_albedo_scale().to_bits().to_le_bytes());
    hasher.update(model_fp.to_le_bytes());
    let norm_model = model_path.trim().replace('\\', "/").to_ascii_lowercase();
    hasher.update((norm_model.len() as u32).to_le_bytes());
    hasher.update(norm_model.as_bytes());
    if let Some(info) = info {
        hasher.update([1u8]);
        for v in info.bounds_min.to_array() {
            hasher.update(v.to_bits().to_le_bytes());
        }
        for v in info.bounds_max.to_array() {
            hasher.update(v.to_bits().to_le_bytes());
        }
    } else {
        hasher.update([0u8]);
    }

    for mat in &scene.materials {
        let Some(name) = mat.name.as_deref().map(str::trim) else {
            continue;
        };
        if !stock::is_q3_material_name(name) {
            continue;
        }
        let norm = normalize_shader_name(name);
        hasher.update((norm.len() as u32).to_le_bytes());
        hasher.update(norm.as_bytes());
        let def = shaders.and_then(|lib| lib.get(name));
        if let Some(def) = def {
            hasher.update([1u8]);
            hasher.update(def.surface_parms.bits().to_le_bytes());
            for stage in &def.stages {
                let tag = match stage.alpha_func {
                    Some(AlphaFunc::Ge128) => 1u8,
                    Some(AlphaFunc::Gt0) => 2u8,
                    Some(AlphaFunc::Lt128) => 3u8,
                    None => 0u8,
                };
                if tag != 0 {
                    hasher.update([tag]);
                    break;
                }
            }
        } else {
            hasher.update([0u8]);
        }
        let tex_path = def
            .and_then(|d| d.primary_diffuse_texture())
            .unwrap_or(name);
        if let Some(fp) = fingerprint_vfs_texture(vfs, tex_path) {
            hasher.update([1u8]);
            hasher.update(fp.to_le_bytes());
        } else {
            hasher.update([0u8]);
        }
    }

    let digest = hasher.finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    Some(out)
}

/// Serializes `atlas` into the versioned `.egi` binary format with a trailing 8-byte `crc32fast`
/// integrity tag. Returns `None` if dimensions or payload lengths are invalid or exceed the cap.
#[must_use]
fn encode_cached_impostor(key_digest: [u8; 16], atlas: &BakedImpostorAtlas) -> Option<Vec<u8>> {
    if !(2..=12).contains(&atlas.grid)
        || !(8..=128).contains(&atlas.cell_px)
        || atlas.atlas_dim != atlas.grid.checked_mul(atlas.cell_px)?
        || !atlas.sphere_center_bevy.is_finite()
        || !atlas.sphere_radius.is_finite()
        || atlas.sphere_radius <= 0.0
    {
        return None;
    }
    let plane_bytes = (atlas.atlas_dim as usize)
        .checked_mul(atlas.atlas_dim as usize)?
        .checked_mul(4)?;
    if atlas.albedo_rgba.len() != plane_bytes || atlas.normal_rgba.len() != plane_bytes {
        return None;
    }
    let total_len = IMPOSTOR_CACHE_HEADER_BYTES
        .checked_add(plane_bytes.checked_mul(2)?)?
        .checked_add(IMPOSTOR_CACHE_CHECKSUM_BYTES)?;
    if total_len > MAX_IMPOSTOR_CACHE_FILE_BYTES {
        return None;
    }

    let mut buf = Vec::with_capacity(total_len);
    buf.extend_from_slice(&IMPOSTOR_CACHE_MAGIC);
    buf.extend_from_slice(&IMPOSTOR_CACHE_FORMAT_VERSION.to_le_bytes());
    buf.extend_from_slice(&key_digest);
    for c in atlas.sphere_center_bevy.to_array() {
        buf.extend_from_slice(&c.to_bits().to_le_bytes());
    }
    buf.extend_from_slice(&atlas.sphere_radius.to_bits().to_le_bytes());
    buf.extend_from_slice(&atlas.atlas_dim.to_le_bytes());
    buf.extend_from_slice(&atlas.grid.to_le_bytes());
    buf.extend_from_slice(&atlas.cell_px.to_le_bytes());
    debug_assert_eq!(buf.len(), IMPOSTOR_CACHE_HEADER_BYTES);
    buf.extend_from_slice(&atlas.albedo_rgba);
    buf.extend_from_slice(&atlas.normal_rgba);
    let tag = fast_integrity_tag(&buf);
    buf.extend_from_slice(&tag);
    Some(buf)
}

/// Validates and decodes an `.egi` cache payload, returning `None` on any corruption, truncation,
/// key mismatch, or out-of-bounds dimension. Never panics or OOMs.
#[must_use]
fn decode_cached_impostor(
    bytes: &[u8],
    expected_key_digest: Option<[u8; 16]>,
) -> Option<BakedImpostorAtlas> {
    let min_len = IMPOSTOR_CACHE_HEADER_BYTES + IMPOSTOR_CACHE_CHECKSUM_BYTES;
    if bytes.len() < min_len || bytes.len() > MAX_IMPOSTOR_CACHE_FILE_BYTES {
        return None;
    }
    let (body, trailing_sum) = bytes.split_at(bytes.len() - IMPOSTOR_CACHE_CHECKSUM_BYTES);
    if trailing_sum != fast_integrity_tag(body) {
        return None;
    }
    if body.get(0..8)? != IMPOSTOR_CACHE_MAGIC {
        return None;
    }
    if read_u32_le(body, 8)? != IMPOSTOR_CACHE_FORMAT_VERSION {
        return None;
    }
    let key_digest: [u8; 16] = body.get(12..28)?.try_into().ok()?;
    if let Some(expected) = expected_key_digest
        && key_digest != expected
    {
        return None;
    }
    let sphere_center_bevy = Vec3::new(
        read_f32_le(body, 28)?,
        read_f32_le(body, 32)?,
        read_f32_le(body, 36)?,
    );
    let sphere_radius = read_f32_le(body, 40)?;
    let atlas_dim = read_u32_le(body, 44)?;
    let grid = read_u32_le(body, 48)?;
    let cell_px = read_u32_le(body, 52)?;

    if !(2..=12).contains(&grid)
        || !(8..=128).contains(&cell_px)
        || atlas_dim != grid.checked_mul(cell_px)?
        || !sphere_center_bevy.is_finite()
        || !sphere_radius.is_finite()
        || sphere_radius <= 0.0
    {
        return None;
    }
    let plane_bytes = (atlas_dim as usize)
        .checked_mul(atlas_dim as usize)?
        .checked_mul(4)?;
    let expected_body = IMPOSTOR_CACHE_HEADER_BYTES.checked_add(plane_bytes.checked_mul(2)?)?;
    if body.len() != expected_body {
        return None;
    }
    let albedo_start = IMPOSTOR_CACHE_HEADER_BYTES;
    let normal_start = albedo_start + plane_bytes;
    let albedo_rgba = body.get(albedo_start..normal_start)?.to_vec();
    let normal_rgba = body.get(normal_start..expected_body)?.to_vec();
    Some(BakedImpostorAtlas {
        sphere_center_bevy,
        sphere_radius,
        albedo_rgba,
        normal_rgba,
        atlas_dim,
        grid,
        cell_px,
    })
}

fn load_cached_impostor(cache_dir: &Path, key_digest: [u8; 16]) -> Option<BakedImpostorAtlas> {
    let path = impostor_cache_path(cache_dir, &key_digest);
    let min_bytes = IMPOSTOR_CACHE_HEADER_BYTES + IMPOSTOR_CACHE_CHECKSUM_BYTES;
    let bytes = read_bounded_file(&path, min_bytes, MAX_IMPOSTOR_CACHE_FILE_BYTES)?;
    let decoded = decode_cached_impostor(&bytes, Some(key_digest));
    if decoded.is_none() {
        tracing::warn!(
            path = %path.display(),
            "ignoring corrupt or stale baked impostor cache file"
        );
    }
    decoded
}

fn save_cached_impostor(
    cache_dir: &Path,
    key_digest: [u8; 16],
    atlas: &BakedImpostorAtlas,
) -> std::io::Result<PathBuf> {
    let path = impostor_cache_path(cache_dir, &key_digest);
    let Some(bytes) = encode_cached_impostor(key_digest, atlas) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "baked impostor cache entry invalid or exceeds size cap",
        ));
    };
    write_file_atomic(&path, "egi", &bytes)?;
    Ok(path)
}

/// Loads a cached hemi-octahedral impostor atlas from `<fs_homepath>/cache/impostors/` when
/// available, otherwise software-bakes it from `scene` and persists the result atomically.
#[must_use]
pub fn load_or_bake_cached_impostor(
    vfs: &Vfs,
    shaders: Option<&ShaderLibrary>,
    model_path: &str,
    scene: &GlbScene,
    info: Option<&EgwPropModelInfo>,
    grid: u32,
    cell_px: u32,
) -> Option<BakedImpostorAtlas> {
    let cache_dir = impostor_cache_dir(&vfs.config().home_path);
    let key_digest = cache_dir.as_ref().and_then(|_| {
        compute_impostor_cache_key(vfs, shaders, model_path, scene, info, grid, cell_px)
    });
    if let (Some(dir), Some(digest)) = (cache_dir.as_deref(), key_digest)
        && let Some(cached) = load_cached_impostor(dir, digest)
    {
        return Some(cached);
    }
    let atlas = bake_hemi_octahedral_atlas_from_vfs(
        scene,
        info,
        grid,
        cell_px,
        shaders.map(|lib| (vfs, lib)),
    )?;
    if let (Some(dir), Some(digest)) = (cache_dir.as_deref(), key_digest)
        && let Err(err) = save_cached_impostor(dir, digest, &atlas)
    {
        tracing::debug!(
            model = %model_path,
            %err,
            "failed to persist baked impostor disk cache"
        );
    }
    Some(atlas)
}

/// Prunes `<cache_dir>/*/*.egi` oldest-mtime-first until total disk usage is at or below
/// `max_bytes` (also removing stray `.egi.tmp.*` files).
fn prune_impostor_cache_to_budget(cache_dir: &Path, max_bytes: u64) -> (usize, u64) {
    let Ok(shards) = std::fs::read_dir(cache_dir) else {
        return (0, 0);
    };
    let mut entries: Vec<(PathBuf, u64, u64)> = Vec::new();
    let mut total_bytes: u64 = 0;

    for shard in shards.flatten() {
        let shard_path = shard.path();
        let Ok(files) = std::fs::read_dir(&shard_path) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            let Ok(meta) = file.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let name = file.file_name();
            let name_str = name.to_string_lossy();
            if name_str.contains(".egi.tmp.") {
                let _ = std::fs::remove_file(&path);
                continue;
            }
            let len = meta.len();
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            total_bytes = total_bytes.saturating_add(len);
            entries.push((path, len, mtime));
        }
    }

    if total_bytes <= max_bytes {
        return (0, 0);
    }
    let target_bytes = (max_bytes / 100).saturating_mul(85);
    entries.sort_by_key(|(_, _, mtime)| *mtime);

    let mut removed = 0usize;
    let mut freed = 0u64;
    for (path, len, _) in entries {
        if total_bytes <= target_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total_bytes = total_bytes.saturating_sub(len);
            freed = freed.saturating_add(len);
            removed += 1;
        }
    }
    (removed, freed)
}

/// Spawns a single debounced background thread to prune `cache_dir` down to
/// [`MAX_IMPOSTOR_CACHE_TOTAL_BYTES`] without blocking map loading.
pub fn schedule_impostor_cache_prune(cache_dir: PathBuf) {
    static PRUNE_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
    if PRUNE_IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("etgold-impcache-prune".to_owned())
        .spawn(move || {
            let (removed, freed) =
                prune_impostor_cache_to_budget(&cache_dir, MAX_IMPOSTOR_CACHE_TOTAL_BYTES);
            if removed > 0 {
                tracing::info!(
                    removed_files = removed,
                    freed_mib = format_args!("{:.1}", freed as f64 / (1024.0 * 1024.0)),
                    budget_mib = MAX_IMPOSTOR_CACHE_TOTAL_BYTES / (1024 * 1024),
                    "Pruned baked impostor disk cache to budget"
                );
            }
            PRUNE_IN_FLIGHT.store(false, Ordering::Release);
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_cache_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "etgold_impostor_disk_cache_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn impostor_cache_round_trips_and_rejects_corruption() {
        let dir = temp_cache_dir("roundtrip");
        let grid = 2;
        let cell_px = 8;
        let dim = grid * cell_px;
        let plane_len = (dim * dim * 4) as usize;
        let atlas = BakedImpostorAtlas {
            sphere_center_bevy: Vec3::new(1.5, 42.0, -3.25),
            sphere_radius: 64.5,
            albedo_rgba: vec![0xab; plane_len],
            normal_rgba: vec![0xcd; plane_len],
            atlas_dim: dim,
            grid,
            cell_px,
        };
        let digest = [0x42u8; 16];
        let path = save_cached_impostor(&dir, digest, &atlas).expect("save impostor");
        let loaded = load_cached_impostor(&dir, digest).expect("load impostor");
        assert_eq!(loaded.sphere_center_bevy, atlas.sphere_center_bevy);
        assert_eq!(loaded.sphere_radius, atlas.sphere_radius);
        assert_eq!(loaded.atlas_dim, atlas.atlas_dim);
        assert_eq!(loaded.grid, atlas.grid);
        assert_eq!(loaded.cell_px, atlas.cell_px);
        assert_eq!(loaded.albedo_rgba, atlas.albedo_rgba);
        assert_eq!(loaded.normal_rgba, atlas.normal_rgba);

        let valid_bytes = std::fs::read(&path).expect("read");
        assert!(decode_cached_impostor(&valid_bytes, Some([0x99; 16])).is_none());

        let mut flipped = valid_bytes.clone();
        flipped[IMPOSTOR_CACHE_HEADER_BYTES] ^= 0x01;
        assert!(decode_cached_impostor(&flipped, Some(digest)).is_none());

        std::fs::write(&path, &valid_bytes[..16]).expect("write truncated");
        assert!(load_cached_impostor(&dir, digest).is_none());

        assert!(impostor_cache_dir(Path::new("")).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
