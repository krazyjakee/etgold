//! Versioned `.dlm` deluxemap file format, BSP content hashing and the bounded disk cache /
//! curated sidecar loaders.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use etgold_bsp::BspMap;
use etgold_shader::SunLightDef;
use image::{ImageFormat, Limits};
use sha2::{Digest, Sha256};

use crate::render::lighting::MapLightmaps;

use super::*;

/// Sanitizes a map name (`"maps/oasis.bsp"` -> `"oasis"`) into a safe filename stem with no path
/// separators or traversal characters.
#[must_use]
pub fn sanitize_map_stem(map_name: &str) -> String {
    let normalized = map_name.trim().replace('\\', "/");
    let stripped = normalized.strip_prefix("maps/").unwrap_or(&normalized);
    let stem = stripped
        .strip_suffix(".bsp")
        .or_else(|| stripped.strip_suffix(".BSP"))
        .unwrap_or(stripped);
    let base = stem.rsplit('/').next().unwrap_or(stem);
    let cleaned: String = base
        .chars()
        .take(64)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned.chars().all(|c| c == '_') {
        "map".to_owned()
    } else {
        cleaned
    }
}

/// Computes a deterministic 64-bit hash identifying the BSP geometry, light sources, sun shader,
/// and lightmap atlas layout for cache keying.
#[must_use]
pub fn compute_bsp_deluxe_hash(
    bsp: &BspMap,
    sun: Option<&SunLightDef>,
    lightmaps: &MapLightmaps,
) -> u64 {
    let mut hasher = Sha256::new();
    hasher.update(DELUXE_FILE_MAGIC);
    hasher.update(DELUXE_FORMAT_VERSION.to_le_bytes());
    hasher.update(bsp.header.magic);
    hasher.update(bsp.header.version.to_le_bytes());
    for entry in bsp.header.lumps {
        hasher.update(entry.offset.to_le_bytes());
        hasher.update(entry.length.to_le_bytes());
    }
    hasher.update((bsp.faces.len() as u64).to_le_bytes());
    hasher.update((bsp.draw_verts.len() as u64).to_le_bytes());
    hasher.update((bsp.entities.len() as u64).to_le_bytes());
    hasher.update((bsp.light_grid.cells.len() as u64).to_le_bytes());
    hasher.update((lightmaps.pages.len() as u64).to_le_bytes());
    hasher.update((lightmaps.tiles.len() as u64).to_le_bytes());
    for tile in &lightmaps.tiles {
        hasher.update((tile.page as u32).to_le_bytes());
        hasher.update(tile.uv_rect.min.x.to_bits().to_le_bytes());
        hasher.update(tile.uv_rect.min.y.to_bits().to_le_bytes());
        hasher.update(tile.uv_rect.max.x.to_bits().to_le_bytes());
        hasher.update(tile.uv_rect.max.y.to_bits().to_le_bytes());
    }
    if let Some(s) = sun {
        hasher.update([1u8]);
        hasher.update(s.yaw_deg.to_bits().to_le_bytes());
        hasher.update(s.pitch_deg.to_bits().to_le_bytes());
        hasher.update(s.intensity.to_bits().to_le_bytes());
        hasher.update(s.color.x.to_bits().to_le_bytes());
        hasher.update(s.color.y.to_bits().to_le_bytes());
        hasher.update(s.color.z.to_bits().to_le_bytes());
    } else {
        hasher.update([0u8]);
    }
    let digest = hasher.finalize();
    u64::from_le_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ])
}

/// Serializes `pages` into the versioned `.dlm` binary format with a trailing SHA-256 integrity
/// checksum.
#[must_use]
pub fn encode_dlm_bytes(bsp_hash: u64, pages: &[DeluxemapPageData]) -> Vec<u8> {
    let body_cap: usize = pages.iter().map(|p| 12 + p.pixels.len()).sum();
    let mut buf = Vec::with_capacity(28 + body_cap + 8);
    buf.extend_from_slice(&DELUXE_FILE_MAGIC);
    buf.extend_from_slice(&DELUXE_FORMAT_VERSION.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes()); // flags (0 = raw linear RGBA8)
    buf.extend_from_slice(&bsp_hash.to_le_bytes());
    buf.extend_from_slice(&(pages.len() as u32).to_le_bytes());
    for page in pages {
        buf.extend_from_slice(&page.width.to_le_bytes());
        buf.extend_from_slice(&page.height.to_le_bytes());
        buf.extend_from_slice(&(page.pixels.len() as u32).to_le_bytes());
        buf.extend_from_slice(&page.pixels);
    }
    let digest = Sha256::digest(&buf);
    buf.extend_from_slice(&digest[..8]);
    buf
}

/// Validates and decodes a `.dlm` binary payload, returning `None` on any corruption, truncation,
/// hash/page-count mismatch, or out-of-bounds dimension. Never panics or OOMs on untrusted input.
#[must_use]
pub fn decode_dlm_bytes(
    bytes: &[u8],
    expected_hash: Option<u64>,
    expected_pages: usize,
) -> Option<Vec<DeluxemapPageData>> {
    // 28-byte header + 8-byte trailing checksum minimum.
    if bytes.len() < 36 || bytes.len() > MAX_DELUXE_FILE_BYTES {
        return None;
    }
    let (body, trailing_sum) = bytes.split_at(bytes.len() - 8);
    let digest = Sha256::digest(body);
    if trailing_sum != &digest[..8] {
        return None;
    }
    if body.get(0..8)? != DELUXE_FILE_MAGIC {
        return None;
    }
    let version = u32::from_le_bytes(body.get(8..12)?.try_into().ok()?);
    if version != DELUXE_FORMAT_VERSION {
        return None;
    }
    let flags = u32::from_le_bytes(body.get(12..16)?.try_into().ok()?);
    if flags != 0 {
        return None;
    }
    let file_hash = u64::from_le_bytes(body.get(16..24)?.try_into().ok()?);
    if let Some(expected) = expected_hash
        && file_hash != expected
    {
        return None;
    }
    let page_count =
        usize::try_from(u32::from_le_bytes(body.get(24..28)?.try_into().ok()?)).ok()?;
    if page_count == 0
        || page_count > MAX_DELUXE_PAGES
        || (expected_pages > 0 && page_count != expected_pages)
    {
        return None;
    }

    let mut cursor = 28usize;
    let mut pages = Vec::with_capacity(page_count);
    for _ in 0..page_count {
        let header_end = cursor.checked_add(12)?;
        let header = body.get(cursor..header_end)?;
        let width = u32::from_le_bytes(header[0..4].try_into().ok()?);
        let height = u32::from_le_bytes(header[4..8].try_into().ok()?);
        let payload_len =
            usize::try_from(u32::from_le_bytes(header[8..12].try_into().ok()?)).ok()?;
        cursor = header_end;
        if width == 0
            || height == 0
            || width > MAX_DELUXE_SIDECAR_DIM
            || height > MAX_DELUXE_SIDECAR_DIM
        {
            return None;
        }
        let expected_len = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        if payload_len != expected_len {
            return None;
        }
        let end = cursor.checked_add(payload_len)?;
        let slice = body.get(cursor..end)?;
        pages.push(DeluxemapPageData {
            width,
            height,
            pixels: slice.to_vec(),
        });
        cursor = end;
    }
    if cursor != body.len() {
        return None;
    }
    Some(pages)
}

/// Reads a bounded file from disk (rejecting missing or oversized files before allocating).
fn read_bounded_file(path: &Path, max_bytes: usize) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > max_bytes as u64 {
        return None;
    }
    std::fs::read(path).ok().filter(|b| b.len() <= max_bytes)
}

/// Decodes a pre-baked PNG deluxemap sidecar with strict dimension and allocation limits.
fn decode_sidecar_png(path: &Path) -> Option<DeluxemapPageData> {
    let bytes = read_bounded_file(path, MAX_DELUXE_FILE_BYTES)?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DELUXE_SIDECAR_DIM);
    limits.max_image_height = Some(MAX_DELUXE_SIDECAR_DIM);
    limits.max_alloc = Some(MAX_DELUXE_FILE_BYTES as u64);
    let mut reader = image::ImageReader::with_format(Cursor::new(&bytes), ImageFormat::Png);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    if width == 0
        || height == 0
        || width > MAX_DELUXE_SIDECAR_DIM
        || height > MAX_DELUXE_SIDECAR_DIM
    {
        return None;
    }
    Some(DeluxemapPageData {
        width,
        height,
        pixels: rgba.into_raw(),
    })
}

/// Cache file path: `<homepath>/etgold_cache/deluxemaps/<stem>_<hash16>.dlm`.
#[must_use]
pub fn deluxemap_cache_path(homepath: &Path, map_name: &str, bsp_hash: u64) -> PathBuf {
    let stem = sanitize_map_stem(map_name);
    homepath
        .join(DELUXE_CACHE_SUBDIR)
        .join(format!("{stem}_{bsp_hash:016x}.dlm"))
}

/// Attempts to load an optional curated pre-baked deluxemap sidecar from
/// `<homepath>/etgold_pbr/deluxemaps/` (`.dlm` multi-page or `.png` per-page).
#[must_use]
pub fn load_deluxemap_sidecar(
    homepath: &Path,
    map_name: &str,
    expected_pages: usize,
) -> Option<Vec<DeluxemapPageData>> {
    if expected_pages == 0 || expected_pages > MAX_DELUXE_PAGES {
        return None;
    }
    let dir = homepath.join(DELUXE_SIDECAR_SUBDIR);
    let stem = sanitize_map_stem(map_name);

    // 1. Prefer versioned `.dlm` sidecar (supports multi-page atlases natively).
    let dlm_path = dir.join(format!("{stem}_deluxe.dlm"));
    if let Some(bytes) = read_bounded_file(&dlm_path, MAX_DELUXE_FILE_BYTES) {
        if let Some(pages) = decode_dlm_bytes(&bytes, None, expected_pages) {
            return Some(pages);
        }
        tracing::warn!(path = %dlm_path.display(), "ignoring invalid deluxemap .dlm sidecar");
    }

    // 2. Single-page PNG sidecar `<stem>_deluxe.png` (or `<stem>_deluxe_p{idx}.png` for
    //    multi-page maps).
    if expected_pages == 1 {
        let png_path = dir.join(format!("{stem}_deluxe.png"));
        if png_path.is_file() {
            if let Some(page) = decode_sidecar_png(&png_path) {
                return Some(vec![page]);
            }
            tracing::warn!(path = %png_path.display(), "ignoring invalid deluxemap PNG sidecar");
        }
    } else {
        let mut pages = Vec::with_capacity(expected_pages);
        for idx in 0..expected_pages {
            let png_path = dir.join(format!("{stem}_deluxe_p{idx}.png"));
            let page = decode_sidecar_png(&png_path)?;
            pages.push(page);
        }
        return Some(pages);
    }

    None
}

/// Attempts to load a cached synthesized deluxemap from `<homepath>/etgold_cache/deluxemaps/`.
#[must_use]
pub fn load_deluxemap_cache(
    homepath: &Path,
    map_name: &str,
    bsp_hash: u64,
    expected_pages: usize,
) -> Option<Vec<DeluxemapPageData>> {
    let path = deluxemap_cache_path(homepath, map_name, bsp_hash);
    let bytes = read_bounded_file(&path, MAX_DELUXE_FILE_BYTES)?;
    let decoded = decode_dlm_bytes(&bytes, Some(bsp_hash), expected_pages);
    if decoded.is_none() {
        tracing::warn!(path = %path.display(), "ignoring corrupt or stale deluxemap cache file");
    }
    decoded
}

/// Writes synthesized deluxemap pages atomically to `<homepath>/etgold_cache/deluxemaps/`.
pub fn save_deluxemap_cache(
    homepath: &Path,
    map_name: &str,
    bsp_hash: u64,
    pages: &[DeluxemapPageData],
) -> std::io::Result<PathBuf> {
    let path = deluxemap_cache_path(homepath, map_name, bsp_hash);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = encode_dlm_bytes(bsp_hash, pages);
    if bytes.len() > MAX_DELUXE_FILE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "deluxemap cache payload exceeds size cap",
        ));
    }
    let tmp_path = path.with_extension(format!("dlm.tmp.{}", std::process::id()));
    std::fs::write(&tmp_path, &bytes)?;
    if let Err(err) = std::fs::rename(&tmp_path, &path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(path)
}
