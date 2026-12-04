//! 16-bit heightmap (`.png` / `.r16`) and RGBA splat mask importer with seamless `N × N` tile
//! auto-slicing for ETGold Worlds (issue #141).
//!
//! All heightfields remain strictly Bevy-free and in native id Tech 3 `+Z`-up coordinates.
//! Image rows map directly to heightfield `Y` (`row 0` = `origin_xy[1]`, `row H - 1` =
//! `origin_xy[1] + size`), matching `EgwHeightfieldTileData` and ETGold terrain UVs.

use std::fs;
use std::io::Cursor;
use std::path::Path;

use etgold_bsp::{
    EGW_HARD_COORD_BOUND, EgwHeightfieldTileData, MAX_EGW_TILE_RESOLUTION, MAX_EGW_TILES,
};
use image::{ImageFormat, ImageReader, RgbaImage};

use crate::manifest::{WorldHeightmapSpec, WorldSpec, WorldTileSpec};
use crate::texture::encode_tga;
use crate::world::HeightfieldTileInput;
use crate::{ModkitError, io_err};

/// Maximum width or height accepted when decoding a source heightmap or global splat image.
pub const MAX_HEIGHTMAP_IMAGE_DIM: u32 = 8193;
/// Maximum width or height of an auto-sliced per-tile splat texture.
pub const MAX_SPLAT_TILE_DIM: u32 = 4096;
/// Decoder memory allocation cap for source heightmaps and splat masks (256 MiB).
const MAX_HEIGHTMAP_ALLOC: u64 = 256 << 20;
/// Maximum raw `.r16` file size (`8193 * 8193 * 2` bytes ≈ 134 MiB).
const MAX_R16_FILE_BYTES: u64 =
    (MAX_HEIGHTMAP_IMAGE_DIM as u64) * (MAX_HEIGHTMAP_IMAGE_DIM as u64) * 2;
/// Maximum `.ehf` heightfield file size (64 MiB).
const MAX_EHF_FILE_BYTES: u64 = 64 << 20;

/// Decoded 16-bit heightmap grid in row-major (`y * width + x`) order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedHeightmap {
    /// Grid width in samples (`>= 2`).
    pub width: u32,
    /// Grid height in samples (`>= 2`).
    pub height: u32,
    /// Little-endian 16-bit normalized height samples (`width * height`).
    pub samples: Vec<u16>,
}

/// All terrain heightfields and any auto-sliced splat textures loaded for a `[world]` pack.
#[derive(Debug, Clone)]
pub(crate) struct LoadedWorldTerrain {
    /// Heightfield tile inputs ordered by tile index (`ty * N + tx` for auto-sliced grids).
    pub(crate) heightfields: Vec<HeightfieldTileInput>,
    /// Encoded per-tile splat TGA files `(vfs_path, bytes)` generated from `[world.heightmap]`.
    pub(crate) generated_splat_files: Vec<(String, Vec<u8>)>,
    /// Decoded per-tile splat RGBA images matching `heightfields` (`None` when not generated).
    pub(crate) decoded_splats: Vec<Option<RgbaImage>>,
}

/// Decodes a 16-bit (or 8-bit promoted to 16-bit) grayscale PNG heightmap with bounded limits.
///
/// # Errors
/// Returns an error if the PNG is malformed, exceeds [`MAX_HEIGHTMAP_IMAGE_DIM`], or is smaller
/// than `2 × 2`.
pub fn decode_heightmap_png(bytes: &[u8]) -> Result<DecodedHeightmap, String> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_HEIGHTMAP_IMAGE_DIM);
    limits.max_image_height = Some(MAX_HEIGHTMAP_IMAGE_DIM);
    limits.max_alloc = Some(MAX_HEIGHTMAP_ALLOC);
    reader.limits(limits);
    let img = reader
        .decode()
        .map_err(|e| format!("invalid PNG heightmap: {e}"))?;
    let luma16 = img.into_luma16();
    let (width, height) = luma16.dimensions();
    if width < 2 || height < 2 {
        return Err(format!(
            "heightmap dimensions must be at least 2x2 (got {width}x{height})"
        ));
    }
    Ok(DecodedHeightmap {
        width,
        height,
        samples: luma16.into_raw(),
    })
}

/// Decodes a raw little-endian 16-bit square `.r16` heightmap buffer with bounded size checks.
///
/// # Errors
/// Returns an error if the buffer is empty, oversized, has an odd byte length, is not a perfect
/// square (`side * side`), or has side outside `2..=MAX_HEIGHTMAP_IMAGE_DIM`.
pub fn decode_heightmap_r16(bytes: &[u8]) -> Result<DecodedHeightmap, String> {
    if bytes.is_empty() {
        return Err("raw .r16 heightmap is empty".to_owned());
    }
    if (bytes.len() as u64) > MAX_R16_FILE_BYTES {
        return Err(format!(
            "raw .r16 heightmap is {} bytes, over the {MAX_R16_FILE_BYTES}-byte limit",
            bytes.len()
        ));
    }
    if !bytes.len().is_multiple_of(2) {
        return Err(format!(
            "raw .r16 heightmap byte length {} must be even",
            bytes.len()
        ));
    }
    let count = bytes.len() / 2;
    let side = count.isqrt();
    if side * side != count {
        return Err(format!(
            "raw .r16 heightmap contains {count} samples, which is not a square grid"
        ));
    }
    if side < 2 {
        return Err(format!(
            "raw .r16 heightmap side {side} must be at least 2"
        ));
    }
    if side > MAX_HEIGHTMAP_IMAGE_DIM as usize {
        return Err(format!(
            "raw .r16 heightmap side {side} exceeds MAX_HEIGHTMAP_IMAGE_DIM \
             ({MAX_HEIGHTMAP_IMAGE_DIM})"
        ));
    }
    let samples: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&chunk| u16::from_le_bytes(chunk))
        .collect();
    let side_u32 = side as u32;
    Ok(DecodedHeightmap {
        width: side_u32,
        height: side_u32,
        samples,
    })
}

/// Decodes a 16-bit heightmap from bytes according to `path`'s extension (`.png` or `.r16`).
///
/// # Errors
/// Returns an error on unsupported format, corrupt image data, or exceeded dimension caps.
pub fn decode_heightmap_bytes(bytes: &[u8], path: &Path) -> Result<DecodedHeightmap, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("r16") => decode_heightmap_r16(bytes),
        Some("png") => decode_heightmap_png(bytes),
        _ => {
            let mut reader = match ImageFormat::from_path(path) {
                Ok(fmt) => ImageReader::with_format(Cursor::new(bytes), fmt),
                Err(_) => ImageReader::new(Cursor::new(bytes))
                    .with_guessed_format()
                    .map_err(|e| format!("read heightmap '{}': {e}", path.display()))?,
            };
            let mut limits = image::Limits::default();
            limits.max_image_width = Some(MAX_HEIGHTMAP_IMAGE_DIM);
            limits.max_image_height = Some(MAX_HEIGHTMAP_IMAGE_DIM);
            limits.max_alloc = Some(MAX_HEIGHTMAP_ALLOC);
            reader.limits(limits);
            let img = reader
                .decode()
                .map_err(|e| format!("invalid heightmap '{}': {e}", path.display()))?;
            let luma16 = img.into_luma16();
            let (width, height) = luma16.dimensions();
            if width < 2 || height < 2 {
                return Err(format!(
                    "heightmap '{}' dimensions must be at least 2x2 (got {width}x{height})",
                    path.display()
                ));
            }
            Ok(DecodedHeightmap {
                width,
                height,
                samples: luma16.into_raw(),
            })
        }
    }
}

/// Bilinearly resamples `src` onto a grid of `out_w × out_h` 16-bit height samples, preserving
/// exact corner samples at `(0, 0)` and `(out_w - 1, out_h - 1)`.
///
/// # Errors
/// Returns an error if source or target dimensions are below `2` or sample lengths are invalid.
pub fn resample_u16_grid(
    src: &DecodedHeightmap,
    out_w: u32,
    out_h: u32,
) -> Result<Vec<u16>, String> {
    if src.width < 2 || src.height < 2 {
        return Err(format!(
            "source heightmap must be at least 2x2 (got {}x{})",
            src.width, src.height
        ));
    }
    if out_w < 2 || out_h < 2 {
        return Err(format!(
            "target heightmap must be at least 2x2 (got {out_w}x{out_h})"
        ));
    }
    let expected = (src.width as usize)
        .checked_mul(src.height as usize)
        .ok_or_else(|| "source heightmap dimensions overflow".to_owned())?;
    if src.samples.len() != expected {
        return Err(format!(
            "source heightmap sample count {} does not match {}x{}",
            src.samples.len(),
            src.width,
            src.height
        ));
    }
    if src.width == out_w && src.height == out_h {
        return Ok(src.samples.clone());
    }
    let out_len = (out_w as usize)
        .checked_mul(out_h as usize)
        .ok_or_else(|| "target heightmap dimensions overflow".to_owned())?;
    let mut out = Vec::with_capacity(out_len);
    for gy in 0..out_h {
        for gx in 0..out_w {
            out.push(sample_u16_bilinear(src, gx, gy, out_w, out_h));
        }
    }
    Ok(out)
}

fn sample_u16_bilinear(
    src: &DecodedHeightmap,
    gx: u32,
    gy: u32,
    grid_w: u32,
    grid_h: u32,
) -> u16 {
    let sw = src.width as usize;
    let sh = src.height as usize;
    let u = f64::from(gx) / f64::from(grid_w - 1);
    let v = f64::from(gy) / f64::from(grid_h - 1);
    let fx = u * (sw - 1) as f64;
    let fy = v * (sh - 1) as f64;
    let x0 = (fx.floor() as usize).min(sw - 1);
    let y0 = (fy.floor() as usize).min(sh - 1);
    let x1 = (x0 + 1).min(sw - 1);
    let y1 = (y0 + 1).min(sh - 1);
    let tx = (fx - x0 as f64).clamp(0.0, 1.0);
    let ty = (fy - y0 as f64).clamp(0.0, 1.0);
    let s00 = f64::from(src.samples[y0 * sw + x0]);
    let s10 = f64::from(src.samples[y0 * sw + x1]);
    let s01 = f64::from(src.samples[y1 * sw + x0]);
    let s11 = f64::from(src.samples[y1 * sw + x1]);
    let hx0 = s00 + (s10 - s00) * tx;
    let hx1 = s01 + (s11 - s01) * tx;
    let val = hx0 + (hx1 - hx0) * ty;
    val.clamp(0.0, f64::from(u16::MAX)).round() as u16
}

/// Auto-slices a single decoded heightmap into an `N × N` seamless grid of
/// [`HeightfieldTileInput`] tiles, duplicating shared border samples across adjacent tiles.
///
/// # Errors
/// Returns an error if grid parameters, resolution bounds (`2..=MAX_EGW_TILE_RESOLUTION`),
/// elevation bounds (`min_z < max_z`), or world coordinate bounds (`±65,536`) are invalid.
pub fn slice_heightmap_tiles(
    src: &DecodedHeightmap,
    hm: &WorldHeightmapSpec,
    map_name: &str,
    has_splat: bool,
) -> Result<Vec<HeightfieldTileInput>, String> {
    let n = hm.tiles_per_side;
    if n == 0 {
        return Err("tiles_per_side must be at least 1".to_owned());
    }
    let total_tiles = (n as usize)
        .checked_mul(n as usize)
        .ok_or_else(|| "tiles_per_side overflow".to_owned())?;
    if total_tiles > MAX_EGW_TILES {
        return Err(format!(
            "tiles_per_side {n} yields {total_tiles} tiles, exceeding MAX_EGW_TILES \
             ({MAX_EGW_TILES})"
        ));
    }
    let (tile_size, world_size) = hm.resolved_sizes();
    if !tile_size.is_finite() || tile_size <= 0.0 || !world_size.is_finite() {
        return Err(format!(
            "heightmap tile_size ({tile_size}) must be finite and positive"
        ));
    }
    for coord in [
        hm.origin_xy[0],
        hm.origin_xy[1],
        hm.origin_xy[0] + world_size,
        hm.origin_xy[1] + world_size,
        hm.min_z,
        hm.max_z,
    ] {
        if !coord.is_finite() || !(-EGW_HARD_COORD_BOUND..=EGW_HARD_COORD_BOUND).contains(&coord) {
            return Err(format!(
                "heightmap coordinate {coord} exceeds ±{EGW_HARD_COORD_BOUND}"
            ));
        }
    }
    if hm.min_z >= hm.max_z {
        return Err(format!(
            "heightmap min_z ({}) must be strictly less than max_z ({})",
            hm.min_z, hm.max_z
        ));
    }
    let expected_src = (src.width as usize)
        .checked_mul(src.height as usize)
        .ok_or_else(|| "source heightmap dimensions overflow".to_owned())?;
    if src.width < 2 || src.height < 2 || src.samples.len() != expected_src {
        return Err(format!(
            "invalid source heightmap {}x{} ({} samples)",
            src.width,
            src.height,
            src.samples.len()
        ));
    }

    let tile_res = match hm.tile_resolution {
        Some(res) => res,
        None => {
            if src.width != src.height {
                return Err(format!(
                    "heightmap must be square when tile_resolution is omitted (got {}x{})",
                    src.width, src.height
                ));
            }
            if (src.width - 1).is_multiple_of(n) {
                (src.width - 1) / n + 1
            } else {
                (src.width / n).saturating_add(1)
            }
        }
    };
    if !(2..=MAX_EGW_TILE_RESOLUTION).contains(&tile_res) {
        return Err(format!(
            "tile resolution {tile_res} must be in 2..={MAX_EGW_TILE_RESOLUTION}"
        ));
    }

    let per = tile_res - 1;
    let global_res = per
        .checked_mul(n)
        .and_then(|v| v.checked_add(1))
        .ok_or_else(|| "global heightmap resolution overflow".to_owned())?;
    let exact = src.width == global_res && src.height == global_res;
    let src_w = src.width as usize;

    let mut tiles = Vec::with_capacity(total_tiles);
    let tile_sample_count = (tile_res as usize)
        .checked_mul(tile_res as usize)
        .ok_or_else(|| "tile sample count overflow".to_owned())?;

    for ty in 0..n {
        for tx in 0..n {
            let idx = (ty as usize) * (n as usize) + (tx as usize);
            let mut samples = Vec::with_capacity(tile_sample_count);
            for j in 0..tile_res {
                let gy = ty * per + j;
                for i in 0..tile_res {
                    let gx = tx * per + i;
                    let sample = if exact {
                        src.samples[(gy as usize) * src_w + (gx as usize)]
                    } else {
                        sample_u16_bilinear(src, gx, gy, global_res, global_res)
                    };
                    samples.push(sample);
                }
            }
            let splat_path = if has_splat {
                Some(format!("maps/{map_name}/splat_{idx}.tga"))
            } else {
                None
            };
            tiles.push(HeightfieldTileInput {
                origin_xy: [
                    hm.origin_xy[0] + tx as f32 * tile_size,
                    hm.origin_xy[1] + ty as f32 * tile_size,
                ],
                tile_size,
                min_z: hm.min_z,
                max_z: hm.max_z,
                resolution: tile_res,
                samples,
                surface_flags: hm.surface_flags,
                splat_path,
                material_layers: hm.material_layers.clone(),
            });
        }
    }
    Ok(tiles)
}

/// Auto-slices a global RGBA splat image into an `N × N` grid of per-tile RGBA images in
/// `(ty * N + tx)` order.
///
/// # Errors
/// Returns an error if `tiles_per_side == 0`, source dimensions are zero, or a tile slice exceeds
/// [`MAX_SPLAT_TILE_DIM`].
pub fn slice_splat_image(src: &RgbaImage, tiles_per_side: u32) -> Result<Vec<RgbaImage>, String> {
    let n = tiles_per_side;
    if n == 0 {
        return Err("tiles_per_side must be at least 1".to_owned());
    }
    let (src_w, src_h) = src.dimensions();
    if src_w == 0 || src_h == 0 {
        return Err("splat image must be non-empty".to_owned());
    }
    let total = (n as usize)
        .checked_mul(n as usize)
        .ok_or_else(|| "tiles_per_side overflow".to_owned())?;
    let exact = src_w.is_multiple_of(n) && src_h.is_multiple_of(n);
    let tw = if exact {
        src_w / n
    } else {
        src_w.div_ceil(n).clamp(1, MAX_SPLAT_TILE_DIM)
    };
    let th = if exact {
        src_h / n
    } else {
        src_h.div_ceil(n).clamp(1, MAX_SPLAT_TILE_DIM)
    };
    if tw > MAX_SPLAT_TILE_DIM || th > MAX_SPLAT_TILE_DIM {
        return Err(format!(
            "auto-sliced splat tile {tw}x{th} exceeds MAX_SPLAT_TILE_DIM ({MAX_SPLAT_TILE_DIM})"
        ));
    }

    let mut out = Vec::with_capacity(total);
    for ty in 0..n {
        for tx in 0..n {
            let tile_img = if exact {
                let ox = tx * tw;
                let oy = ty * th;
                RgbaImage::from_fn(tw, th, |px, py| *src.get_pixel(ox + px, oy + py))
            } else {
                RgbaImage::from_fn(tw, th, |px, py| {
                    let u = (tx as f32 + (px as f32 + 0.5) / tw as f32) / n as f32;
                    let v = (ty as f32 + (py as f32 + 0.5) / th as f32) / n as f32;
                    let sx = ((u.clamp(0.0, 1.0) * (src_w - 1) as f32).round() as u32)
                        .min(src_w - 1);
                    let sy = ((v.clamp(0.0, 1.0) * (src_h - 1) as f32).round() as u32)
                        .min(src_h - 1);
                    *src.get_pixel(sx, sy)
                })
            };
            out.push(tile_img);
        }
    }
    Ok(out)
}

pub(crate) fn read_bounded_file(path: &Path, max_bytes: u64) -> Result<Vec<u8>, ModkitError> {
    let meta = fs::metadata(path).map_err(io_err(path))?;
    if !meta.is_file() {
        return Err(ModkitError::Content(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    if meta.len() > max_bytes {
        return Err(ModkitError::Content(format!(
            "{} is {} bytes, over the {max_bytes}-byte limit",
            path.display(),
            meta.len()
        )));
    }
    fs::read(path).map_err(io_err(path))
}

fn decode_bounded_splat_rgba(bytes: &[u8], path: &Path) -> Result<RgbaImage, ModkitError> {
    let mut reader = match ImageFormat::from_path(path) {
        Ok(fmt) => ImageReader::with_format(Cursor::new(bytes), fmt),
        Err(_) => ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| ModkitError::Content(format!("read splat '{}': {e}", path.display())))?,
    };
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_HEIGHTMAP_IMAGE_DIM);
    limits.max_image_height = Some(MAX_HEIGHTMAP_IMAGE_DIM);
    limits.max_alloc = Some(MAX_HEIGHTMAP_ALLOC);
    reader.limits(limits);
    let img = reader
        .decode()
        .map_err(|e| ModkitError::Content(format!("invalid splat '{}': {e}", path.display())))?;
    Ok(img.to_rgba8())
}

fn load_tile_input(
    pack_dir: &Path,
    idx: usize,
    tile: &WorldTileSpec,
) -> Result<HeightfieldTileInput, ModkitError> {
    let at = |msg: String| ModkitError::Content(format!("[[world.tiles]] #{}: {msg}", idx + 1));

    if let Some(rel) = &tile.height_file {
        let full = pack_dir.join(rel);
        let bytes = read_bounded_file(&full, MAX_EHF_FILE_BYTES)?;
        let decoded = EgwHeightfieldTileData::decode_ehf(&bytes)
            .map_err(|e| at(format!("invalid EHF1 file '{}': {e}", rel.display())))?;
        if decoded.width != decoded.height {
            return Err(at(format!(
                "EHF1 file '{}' must be square (got {}x{})",
                rel.display(),
                decoded.width,
                decoded.height
            )));
        }
        if let Some(res) = tile.resolution
            && res != decoded.width
        {
            return Err(at(format!(
                "resolution {res} conflicts with EHF1 header width {} in '{}'",
                decoded.width,
                rel.display()
            )));
        }
        if let Some(min_z) = tile.min_z
            && (min_z - decoded.min_z).abs() > 1e-4
        {
            return Err(at(format!(
                "min_z {min_z} conflicts with EHF1 header min_z {} in '{}'",
                decoded.min_z,
                rel.display()
            )));
        }
        if let Some(max_z) = tile.max_z
            && (max_z - decoded.max_z).abs() > 1e-4
        {
            return Err(at(format!(
                "max_z {max_z} conflicts with EHF1 header max_z {} in '{}'",
                decoded.max_z,
                rel.display()
            )));
        }
        return Ok(HeightfieldTileInput {
            origin_xy: tile.origin_xy,
            tile_size: tile.tile_size,
            min_z: decoded.min_z,
            max_z: decoded.max_z,
            resolution: decoded.width,
            samples: decoded.samples,
            surface_flags: tile.surface_flags,
            splat_path: tile.splat_path.clone(),
            material_layers: tile.material_layers.clone(),
        });
    }

    if let Some(rel) = &tile.heightmap {
        let full = pack_dir.join(rel);
        let bytes = read_bounded_file(&full, MAX_R16_FILE_BYTES)?;
        let decoded = decode_heightmap_bytes(&bytes, &full)
            .map_err(|e| at(format!("heightmap '{}': {e}", rel.display())))?;
        let min_z = tile
            .min_z
            .ok_or_else(|| at("heightmap requires min_z".to_owned()))?;
        let max_z = tile
            .max_z
            .ok_or_else(|| at("heightmap requires max_z".to_owned()))?;
        if min_z >= max_z {
            return Err(at(format!(
                "heightmap min_z ({min_z}) must be strictly less than max_z ({max_z})"
            )));
        }
        let (resolution, samples) = match tile.resolution {
            Some(res) => {
                if !(2..=MAX_EGW_TILE_RESOLUTION).contains(&res) {
                    return Err(at(format!(
                        "resolution {res} must be in 2..={MAX_EGW_TILE_RESOLUTION}"
                    )));
                }
                let resampled = resample_u16_grid(&decoded, res, res).map_err(&at)?;
                (res, resampled)
            }
            None => {
                if decoded.width != decoded.height {
                    return Err(at(format!(
                        "heightmap '{}' must be square when resolution is omitted (got {}x{})",
                        rel.display(),
                        decoded.width,
                        decoded.height
                    )));
                }
                if !(2..=MAX_EGW_TILE_RESOLUTION).contains(&decoded.width) {
                    return Err(at(format!(
                        "heightmap '{}' resolution {} must be in 2..={MAX_EGW_TILE_RESOLUTION}",
                        rel.display(),
                        decoded.width
                    )));
                }
                (decoded.width, decoded.samples)
            }
        };
        return Ok(HeightfieldTileInput {
            origin_xy: tile.origin_xy,
            tile_size: tile.tile_size,
            min_z,
            max_z,
            resolution,
            samples,
            surface_flags: tile.surface_flags,
            splat_path: tile.splat_path.clone(),
            material_layers: tile.material_layers.clone(),
        });
    }

    if let Some(flat_z) = tile.flat_height {
        let resolution = tile.resolution.unwrap_or(2);
        let min_z = tile.min_z.unwrap_or(flat_z);
        let max_z = tile.max_z.unwrap_or(flat_z);
        let sample = if max_z > min_z {
            let norm = ((flat_z - min_z) / (max_z - min_z)).clamp(0.0, 1.0);
            (norm * f32::from(u16::MAX)).round() as u16
        } else {
            0
        };
        let count = (resolution as usize)
            .checked_mul(resolution as usize)
            .ok_or_else(|| at("resolution sample count overflow".to_owned()))?;
        return Ok(HeightfieldTileInput {
            origin_xy: tile.origin_xy,
            tile_size: tile.tile_size,
            min_z,
            max_z,
            resolution,
            samples: vec![sample; count],
            surface_flags: tile.surface_flags,
            splat_path: tile.splat_path.clone(),
            material_layers: tile.material_layers.clone(),
        });
    }

    if let Some(samples) = &tile.samples {
        let resolution = tile
            .resolution
            .ok_or_else(|| at("samples requires resolution".to_owned()))?;
        let min_z = tile
            .min_z
            .ok_or_else(|| at("samples requires min_z".to_owned()))?;
        let max_z = tile
            .max_z
            .ok_or_else(|| at("samples requires max_z".to_owned()))?;
        return Ok(HeightfieldTileInput {
            origin_xy: tile.origin_xy,
            tile_size: tile.tile_size,
            min_z,
            max_z,
            resolution,
            samples: samples.clone(),
            surface_flags: tile.surface_flags,
            splat_path: tile.splat_path.clone(),
            material_layers: tile.material_layers.clone(),
        });
    }

    Err(at("missing height data source".to_owned()))
}

/// Loads all terrain heightfields (and optional auto-sliced splats) defined by `world`.
pub(crate) fn load_world_terrain(
    pack_dir: &Path,
    world: &WorldSpec,
    include_splats: bool,
) -> Result<LoadedWorldTerrain, ModkitError> {
    if let Some(hm) = &world.heightmap {
        let img_path = pack_dir.join(&hm.image);
        let bytes = read_bounded_file(&img_path, MAX_R16_FILE_BYTES)?;
        let decoded = decode_heightmap_bytes(&bytes, &img_path).map_err(|e| {
            ModkitError::Content(format!(
                "[world.heightmap] image '{}': {e}",
                hm.image.display()
            ))
        })?;
        let has_splat = hm.splat_image.is_some();
        let heightfields = slice_heightmap_tiles(&decoded, hm, &world.map, has_splat)
            .map_err(|e| ModkitError::Content(format!("[world.heightmap] {e}")))?;

        let mut generated_splat_files = Vec::new();
        let mut decoded_splats = vec![None; heightfields.len()];
        if include_splats && let Some(splat_rel) = &hm.splat_image {
            let splat_path = pack_dir.join(splat_rel);
            let splat_bytes = read_bounded_file(&splat_path, MAX_R16_FILE_BYTES)?;
            let splat_rgba = decode_bounded_splat_rgba(&splat_bytes, &splat_path)?;
            let slices = slice_splat_image(&splat_rgba, hm.tiles_per_side).map_err(|e| {
                ModkitError::Content(format!(
                    "[world.heightmap] splat_image '{}': {e}",
                    splat_rel.display()
                ))
            })?;
            for (idx, slice) in slices.into_iter().enumerate() {
                let vfs_path = format!("maps/{}/splat_{idx}.tga", world.map);
                generated_splat_files.push((vfs_path, encode_tga(&slice)));
                decoded_splats[idx] = Some(slice);
            }
        }
        return Ok(LoadedWorldTerrain {
            heightfields,
            generated_splat_files,
            decoded_splats,
        });
    }

    let mut heightfields = Vec::with_capacity(world.tiles.len());
    for (idx, tile) in world.tiles.iter().enumerate() {
        heightfields.push(load_tile_input(pack_dir, idx, tile)?);
    }
    let decoded_splats = vec![None; heightfields.len()];
    Ok(LoadedWorldTerrain {
        heightfields,
        generated_splat_files: Vec::new(),
        decoded_splats,
    })
}

#[cfg(test)]
mod tests {
    use image::{DynamicImage, ImageBuffer, Luma, Rgba};

    use super::*;

    fn encode_luma16_png(width: u32, height: u32, samples: Vec<u16>) -> Vec<u8> {
        let img = ImageBuffer::<Luma<u16>, Vec<u16>>::from_raw(width, height, samples)
            .expect("valid luma16 buffer");
        let mut png = Vec::new();
        DynamicImage::ImageLuma16(img)
            .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .expect("encode 16-bit png");
        png
    }

    #[test]
    fn decodes_16bit_png_and_r16_and_rejects_malformed_inputs() {
        let samples: Vec<u16> = vec![
            0, 1000, 2000, 3000, 10000, 20000, 30000, 40000, 45000, 50000, 55000, 60000, 62000,
            63000, 64000, 65535,
        ];
        let png = encode_luma16_png(4, 4, samples.clone());
        let decoded_png = decode_heightmap_png(&png).expect("decode 16-bit png");
        assert_eq!(decoded_png.width, 4);
        assert_eq!(decoded_png.height, 4);
        assert_eq!(decoded_png.samples, samples);

        let r16: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let decoded_r16 = decode_heightmap_r16(&r16).expect("decode r16");
        assert_eq!(decoded_r16, decoded_png);

        assert!(decode_heightmap_r16(&[]).is_err());
        assert!(decode_heightmap_r16(&[0u8; 3]).is_err());
        assert!(decode_heightmap_r16(&[0u8; 6]).is_err());
        assert!(decode_heightmap_r16(&[0u8; 2]).is_err());
        assert!(decode_heightmap_png(b"not a png").is_err());
    }

    #[test]
    fn auto_slices_2x2_heightmap_with_exact_shared_borders_and_splats() {
        // 9x9 global heightmap -> 2x2 grid of 5x5 tiles (exact match, no resampling).
        let side = 9u32;
        let mut samples = Vec::with_capacity((side * side) as usize);
        for y in 0..side {
            for x in 0..side {
                samples.push(((y * 7000 + x * 1000) as u16).min(u16::MAX));
            }
        }
        let png = encode_luma16_png(side, side, samples);
        let decoded = decode_heightmap_png(&png).expect("decode");

        let spec = WorldHeightmapSpec {
            image: Path::new("terrain/height.png").to_owned(),
            origin_xy: [-2048.0, -2048.0],
            world_size: Some(4096.0),
            tile_size: None,
            tiles_per_side: 2,
            min_z: -64.0,
            max_z: 512.0,
            tile_resolution: None,
            splat_image: Some(Path::new("terrain/splat.png").to_owned()),
            surface_flags: 0,
            material_layers: vec!["terrain/dirt".to_owned(), "terrain/grass".to_owned()],
        };
        let tiles = slice_heightmap_tiles(&decoded, &spec, "basin", true).expect("slice 2x2");
        assert_eq!(tiles.len(), 4);
        for tile in &tiles {
            assert_eq!(tile.resolution, 5);
            assert_eq!(tile.tile_size, 2048.0);
        }
        assert_eq!(tiles[0].origin_xy, [-2048.0, -2048.0]);
        assert_eq!(tiles[1].origin_xy, [0.0, -2048.0]);
        assert_eq!(tiles[2].origin_xy, [-2048.0, 0.0]);
        assert_eq!(tiles[3].origin_xy, [0.0, 0.0]);

        // Shared vertical borders: tile(0,0) right edge == tile(1,0) left edge, and row 1.
        let r = 5usize;
        for j in 0..r {
            assert_eq!(tiles[0].samples[j * r + (r - 1)], tiles[1].samples[j * r]);
            assert_eq!(tiles[2].samples[j * r + (r - 1)], tiles[3].samples[j * r]);
        }
        // Shared horizontal borders: tile(0,0) top edge == tile(0,1) bottom edge, and col 1.
        for i in 0..r {
            assert_eq!(tiles[0].samples[(r - 1) * r + i], tiles[2].samples[i]);
            assert_eq!(tiles[1].samples[(r - 1) * r + i], tiles[3].samples[i]);
        }
        // Center corner shared by all four tiles must match identically.
        let center = tiles[0].samples[(r - 1) * r + (r - 1)];
        assert_eq!(tiles[1].samples[(r - 1) * r], center);
        assert_eq!(tiles[2].samples[r - 1], center);
        assert_eq!(tiles[3].samples[0], center);

        // Resampled 2x2 slicing (8x8 power-of-two source -> 2x2 tiles of 9x9) also stays seamless.
        let pot = DecodedHeightmap {
            width: 8,
            height: 8,
            samples: (0..64).map(|i| (i * 1000) as u16).collect(),
        };
        let mut resampled_spec = spec.clone();
        resampled_spec.tile_resolution = Some(9);
        let rtiles =
            slice_heightmap_tiles(&pot, &resampled_spec, "basin", false).expect("resample 2x2");
        assert_eq!(rtiles.len(), 4);
        for j in 0..9usize {
            assert_eq!(rtiles[0].samples[j * 9 + 8], rtiles[1].samples[j * 9]);
        }
        for i in 0..9usize {
            assert_eq!(rtiles[0].samples[8 * 9 + i], rtiles[2].samples[i]);
        }

        // Auto-sliced 2x2 RGBA splat preserves each quadrant's channel weights.
        let splat = RgbaImage::from_fn(8, 8, |x, y| match (x < 4, y < 4) {
            (true, true) => Rgba([255, 0, 0, 0]),
            (false, true) => Rgba([0, 255, 0, 0]),
            (true, false) => Rgba([0, 0, 255, 0]),
            (false, false) => Rgba([0, 0, 0, 255]),
        });
        let slices = slice_splat_image(&splat, 2).expect("slice splat");
        assert_eq!(slices.len(), 4);
        assert_eq!(slices[0].dimensions(), (4, 4));
        assert_eq!(slices[0].get_pixel(2, 2).0, [255, 0, 0, 0]);
        assert_eq!(slices[1].get_pixel(2, 2).0, [0, 255, 0, 0]);
        assert_eq!(slices[2].get_pixel(2, 2).0, [0, 0, 255, 0]);
        assert_eq!(slices[3].get_pixel(2, 2).0, [0, 0, 0, 255]);
    }
}
