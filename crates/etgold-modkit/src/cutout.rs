//! Heightfield cutout / hole mask codec (`ECM1`), PNG & TrenchBroom cutout authoring, and
//! terrain triangulation skipping for underground bunkers and tunnel entrances (#154).
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed Z-up (`glam::Vec3`):
//! - [`HeightfieldCutoutMask`]: compact, validated, bit-packed per-tile cell mask (`1` = punched
//!   hole, `0` = solid terrain cell), bounded strictly by [`MAX_EGW_TILE_RESOLUTION`].
//! - [`HeightfieldCutoutMask::from_png_bytes`]: builds a tile cutout mask from a 1-bit or
//!   grayscale PNG image (`luma < 128` = punched hole) with bounded decode limits.
//! - [`extract_cutout_volumes`] / [`HeightfieldCutoutMask::from_trenchbroom_entities`]: projects
//!   TrenchBroom `func_terrain_cutout` / `trigger_terrain_cutout` AABB volumes onto overlapping
//!   heightfield tile cells.
//! - [`HeightfieldCutoutMask::encode_ecm1`] / [`HeightfieldCutoutMask::decode_ecm1`]: validated
//!   `ECM1` binary codec safe against untrusted/malformed/truncated inputs.
//! - [`triangulate_tile_with_cutout`]: emits tile quad triangles while skipping punched cells so
//!   both rendering and heightfield collision leave clean passages into bunkers and tunnels.

use std::io::Cursor;

use etgold_bsp::{BspEntity, EgwHeightfieldTile, MAX_EGW_TILE_RESOLUTION, parse_vec3};
use glam::Vec3;
use image::ImageReader;

/// Magic header bytes for binary ETGold Cutout Mask (`ECM1`) tile payloads.
///
/// Binary layout (all little-endian):
/// - `[0..4]`: magic `"ECM1"`
/// - `[4..8]`: `u32` version (`1`)
/// - `[8..12]`: `u32` `cells_x` (`1..=MAX_CUTOUT_CELLS_DIM`)
/// - `[12..16]`: `u32` `cells_y` (`1..=MAX_CUTOUT_CELLS_DIM`)
/// - `[16..]`: `(cells_x * cells_y).div_ceil(8)` bit-packed LSB-first mask bytes (`1` = cutout)
pub const ECM_MAGIC: [u8; 4] = *b"ECM1";
/// Supported `ECM1` binary format version.
pub const ECM_VERSION: u32 = 1;
const ECM_HEADER_BYTES: usize = 16;

/// Maximum cutout cell dimension along X or Y (`MAX_EGW_TILE_RESOLUTION - 1`).
pub const MAX_CUTOUT_CELLS_DIM: u32 = MAX_EGW_TILE_RESOLUTION - 1;
/// Grayscale pixel threshold below which a PNG cutout mask punches a terrain hole.
pub const CUTOUT_LUMA_THRESHOLD: u8 = 128;

const MAX_CUTOUT_PNG_DIM: u32 = 4_096;
const MAX_CUTOUT_PNG_ALLOC: u64 = 64 * 1024 * 1024;

/// Errors returned while creating, decoding, or combining heightfield cutout masks.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CutoutError {
    /// Tile resolution or cutout cell dimensions are invalid or exceed [`MAX_CUTOUT_CELLS_DIM`].
    #[error("invalid cutout dimensions: {0}")]
    InvalidDimensions(String),
    /// Malformed, truncated, or corrupt `ECM1` binary payload.
    #[error("invalid ECM1 cutout payload: {0}")]
    InvalidPayload(String),
    /// PNG cutout mask decode error or limit violation.
    #[error("invalid PNG cutout mask: {0}")]
    InvalidImage(String),
}

/// World-space Z-up AABB volume marking terrain cells to punch out for bunker/tunnel entrances.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CutoutVolume {
    pub mins: Vec3,
    pub maxs: Vec3,
}

/// Compact, bit-packed per-tile heightfield cutout mask (`1` = punched hole, `0` = solid cell).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeightfieldCutoutMask {
    cells_x: u32,
    cells_y: u32,
    bits: Vec<u8>,
}

impl HeightfieldCutoutMask {
    /// Allocate an all-solid (zero punched cells) cutout mask for `(cells_x, cells_y)` cells.
    pub fn new(cells_x: u32, cells_y: u32) -> Result<Self, CutoutError> {
        let byte_len = validated_bit_bytes(cells_x, cells_y)?;
        Ok(Self {
            cells_x,
            cells_y,
            bits: vec![0u8; byte_len],
        })
    }

    /// Allocate an all-solid cutout mask sized to match `tile.resolution - 1`.
    pub fn for_tile(tile: &EgwHeightfieldTile) -> Result<Self, CutoutError> {
        if tile.resolution < 2 || tile.resolution > MAX_EGW_TILE_RESOLUTION {
            return Err(CutoutError::InvalidDimensions(format!(
                "tile resolution {} outside 2..={MAX_EGW_TILE_RESOLUTION}",
                tile.resolution
            )));
        }
        let cells = tile.resolution - 1;
        Self::new(cells, cells)
    }

    /// Decode a 1-bit or grayscale PNG image with bounded memory limits and sample it into a
    /// `(cells_x, cells_y)` cutout mask (pixels with luma `< 128` become punched holes).
    pub fn from_png_bytes(bytes: &[u8], cells_x: u32, cells_y: u32) -> Result<Self, CutoutError> {
        let mut mask = Self::new(cells_x, cells_y)?;
        let mut reader = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| CutoutError::InvalidImage(e.to_string()))?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(MAX_CUTOUT_PNG_DIM);
        limits.max_image_height = Some(MAX_CUTOUT_PNG_DIM);
        limits.max_alloc = Some(MAX_CUTOUT_PNG_ALLOC);
        reader.limits(limits);

        let gray = reader
            .decode()
            .map_err(|e| CutoutError::InvalidImage(e.to_string()))?
            .into_luma8();
        let (img_w, img_h) = gray.dimensions();
        if img_w == 0 || img_h == 0 {
            return Err(CutoutError::InvalidImage(
                "cutout image is empty".to_owned(),
            ));
        }

        for cy in 0..cells_y {
            let v = (cy as f32 + 0.5) / (cells_y as f32);
            let py = ((v * img_h as f32).floor() as u32).min(img_h - 1);
            for cx in 0..cells_x {
                let u = (cx as f32 + 0.5) / (cells_x as f32);
                let px = ((u * img_w as f32).floor() as u32).min(img_w - 1);
                if gray.get_pixel(px, py).0[0] < CUTOUT_LUMA_THRESHOLD {
                    mask.set_cell_cutout(cx, cy, true);
                }
            }
        }
        Ok(mask)
    }

    /// Sample the sub-rectangle of a world-aligned grayscale cutout image covering `tile` within
    /// combined terrain bounds `(world_mins_xy, world_maxs_xy)`, punching cells where
    /// `luma < CUTOUT_LUMA_THRESHOLD` (#154).
    pub fn from_world_luma8_region(
        gray: &image::GrayImage,
        tile: &EgwHeightfieldTile,
        world_mins_xy: [f32; 2],
        world_maxs_xy: [f32; 2],
    ) -> Result<Self, CutoutError> {
        let mut mask = Self::for_tile(tile)?;
        let (img_w, img_h) = gray.dimensions();
        let span_x = world_maxs_xy[0] - world_mins_xy[0];
        let span_y = world_maxs_xy[1] - world_mins_xy[1];
        if img_w == 0
            || img_h == 0
            || !span_x.is_finite()
            || !span_y.is_finite()
            || span_x <= 0.0
            || span_y <= 0.0
        {
            return Ok(mask);
        }

        let cell_w = tile.tile_size / (mask.cells_x as f32);
        let cell_h = tile.tile_size / (mask.cells_y as f32);
        for cy in 0..mask.cells_y {
            let wy = tile.origin_xy[1] + (cy as f32 + 0.5) * cell_h;
            let v = ((wy - world_mins_xy[1]) / span_y).clamp(0.0, 1.0);
            let py = ((v * img_h as f32).floor() as u32).min(img_h - 1);
            for cx in 0..mask.cells_x {
                let wx = tile.origin_xy[0] + (cx as f32 + 0.5) * cell_w;
                let u = ((wx - world_mins_xy[0]) / span_x).clamp(0.0, 1.0);
                let px = ((u * img_w as f32).floor() as u32).min(img_w - 1);
                if gray.get_pixel(px, py).0[0] < CUTOUT_LUMA_THRESHOLD {
                    mask.set_cell_cutout(cx, cy, true);
                }
            }
        }
        Ok(mask)
    }

    /// Build a tile cutout mask by projecting all TrenchBroom `func_terrain_cutout` /
    /// `trigger_terrain_cutout` volumes from `entities` onto `tile`.
    pub fn from_trenchbroom_entities(
        tile: &EgwHeightfieldTile,
        entities: &[BspEntity],
    ) -> Result<Self, CutoutError> {
        let mut mask = Self::for_tile(tile)?;
        for volume in extract_cutout_volumes(entities) {
            mask.stamp_world_aabb(tile, volume.mins, volume.maxs);
        }
        Ok(mask)
    }

    /// Number of terrain cells along X.
    #[inline]
    #[must_use]
    pub const fn cells_x(&self) -> u32 {
        self.cells_x
    }

    /// Number of terrain cells along Y.
    #[inline]
    #[must_use]
    pub const fn cells_y(&self) -> u32 {
        self.cells_y
    }

    /// Returns `true` if cell `(cx, cy)` is punched out (`false` for out-of-bounds coordinates).
    #[inline]
    #[must_use]
    pub fn is_cell_cutout(&self, cx: u32, cy: u32) -> bool {
        if cx >= self.cells_x || cy >= self.cells_y {
            return false;
        }
        let bit_idx = (cy as usize) * (self.cells_x as usize) + (cx as usize);
        (self.bits[bit_idx >> 3] & (1u8 << (bit_idx & 7))) != 0
    }

    /// Mark cell `(cx, cy)` as punched (`true`) or solid (`false`). Out-of-bounds cells are
    /// ignored safely.
    #[inline]
    pub fn set_cell_cutout(&mut self, cx: u32, cy: u32, cutout: bool) {
        if cx >= self.cells_x || cy >= self.cells_y {
            return;
        }
        let bit_idx = (cy as usize) * (self.cells_x as usize) + (cx as usize);
        let byte = &mut self.bits[bit_idx >> 3];
        let bit = 1u8 << (bit_idx & 7);
        if cutout {
            *byte |= bit;
        } else {
            *byte &= !bit;
        }
    }

    /// Number of cells marked as punched cutouts.
    #[must_use]
    pub fn cutout_cell_count(&self) -> usize {
        self.bits.iter().map(|&b| b.count_ones() as usize).sum()
    }

    /// Returns `true` when zero cells are punched out.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bits.iter().all(|&b| b == 0)
    }

    /// Project a world-space Z-up AABB (`mins..maxs`) onto `tile` cells, marking every
    /// overlapping cell as punched out and returning the count of cells stamped.
    pub fn stamp_world_aabb(&mut self, tile: &EgwHeightfieldTile, mins: Vec3, maxs: Vec3) -> usize {
        if !mins.is_finite()
            || !maxs.is_finite()
            || mins.x >= maxs.x
            || mins.y >= maxs.y
            || mins.z >= maxs.z
            || !tile.tile_size.is_finite()
            || tile.tile_size <= 0.0
        {
            return 0;
        }
        // Require vertical overlap with the tile's elevation band so deep underground vaults do
        // not accidentally punch surface terrain far above them.
        if maxs.z < tile.min_z || mins.z > tile.max_z {
            return 0;
        }

        let tile_min_x = tile.origin_xy[0];
        let tile_min_y = tile.origin_xy[1];
        let tile_max_x = tile_min_x + tile.tile_size;
        let tile_max_y = tile_min_y + tile.tile_size;
        if maxs.x <= tile_min_x
            || mins.x >= tile_max_x
            || maxs.y <= tile_min_y
            || mins.y >= tile_max_y
        {
            return 0;
        }

        let cell_w = tile.tile_size / (self.cells_x as f32);
        let cell_h = tile.tile_size / (self.cells_y as f32);
        let cx_start = ((mins.x - tile_min_x) / cell_w).floor().max(0.0) as u32;
        let cy_start = ((mins.y - tile_min_y) / cell_h).floor().max(0.0) as u32;
        let cx_end = ((maxs.x - tile_min_x) / cell_w)
            .ceil()
            .clamp(0.0, self.cells_x as f32) as u32;
        let cy_end = ((maxs.y - tile_min_y) / cell_h)
            .ceil()
            .clamp(0.0, self.cells_y as f32) as u32;

        let mut stamped = 0usize;
        for cy in cy_start..cy_end.min(self.cells_y) {
            for cx in cx_start..cx_end.min(self.cells_x) {
                self.set_cell_cutout(cx, cy, true);
                stamped += 1;
            }
        }
        stamped
    }

    /// Combine another cutout mask of identical dimensions via bitwise OR (e.g. PNG mask +
    /// TrenchBroom cutout volumes).
    pub fn union_with(&mut self, other: &Self) -> Result<(), CutoutError> {
        if self.cells_x != other.cells_x || self.cells_y != other.cells_y {
            return Err(CutoutError::InvalidDimensions(format!(
                "cannot union {}x{} cutout mask with {}x{}",
                self.cells_x, self.cells_y, other.cells_x, other.cells_y
            )));
        }
        for (dst, &src) in self.bits.iter_mut().zip(&other.bits) {
            *dst |= src;
        }
        Ok(())
    }

    /// Encode this mask into the compact binary `ECM1` format.
    #[must_use]
    pub fn encode_ecm1(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(ECM_HEADER_BYTES + self.bits.len());
        out.extend_from_slice(&ECM_MAGIC);
        out.extend_from_slice(&ECM_VERSION.to_le_bytes());
        out.extend_from_slice(&self.cells_x.to_le_bytes());
        out.extend_from_slice(&self.cells_y.to_le_bytes());
        out.extend_from_slice(&self.bits);
        out
    }

    /// Decode and strictly validate a binary `ECM1` cutout mask without panicking on untrusted
    /// bytes.
    pub fn decode_ecm1(bytes: &[u8]) -> Result<Self, CutoutError> {
        if bytes.len() < ECM_HEADER_BYTES {
            return Err(CutoutError::InvalidPayload(format!(
                "truncated ECM1 header ({} bytes, need at least {ECM_HEADER_BYTES})",
                bytes.len()
            )));
        }
        if bytes[0..4] != ECM_MAGIC {
            return Err(CutoutError::InvalidPayload(
                "bad ECM1 magic header".to_owned(),
            ));
        }
        let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        if version != ECM_VERSION {
            return Err(CutoutError::InvalidPayload(format!(
                "unsupported ECM1 version {version} (expected {ECM_VERSION})"
            )));
        }
        let cells_x = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let cells_y = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        let expected_bit_bytes = validated_bit_bytes(cells_x, cells_y)?;
        let expected_len = ECM_HEADER_BYTES + expected_bit_bytes;
        if bytes.len() != expected_len {
            return Err(CutoutError::InvalidPayload(format!(
                "ECM1 payload size mismatch: got {} bytes, expected {expected_len}",
                bytes.len()
            )));
        }

        let mut bits = bytes[ECM_HEADER_BYTES..].to_vec();
        // Mask off any stray padding bits past `cells_x * cells_y` for canonical round-trips.
        let total_bits = (cells_x as usize) * (cells_y as usize);
        let rem_bits = total_bits & 7;
        if rem_bits != 0
            && let Some(last) = bits.last_mut()
        {
            *last &= (1u8 << rem_bits) - 1;
        }

        Ok(Self {
            cells_x,
            cells_y,
            bits,
        })
    }
}

/// Extract TrenchBroom `func_terrain_cutout` and `trigger_terrain_cutout` AABB volumes from a
/// BSP/map entity list.
#[must_use]
pub fn extract_cutout_volumes(entities: &[BspEntity]) -> Vec<CutoutVolume> {
    let mut out = Vec::new();
    for ent in entities {
        let Some(class) = ent.classname() else {
            continue;
        };
        if !matches!(class, "func_terrain_cutout" | "trigger_terrain_cutout") {
            continue;
        }
        if let Some((mins, maxs)) = parse_cutout_aabb(ent) {
            out.push(CutoutVolume { mins, maxs });
        }
    }
    out
}

/// Emit CCW triangle vertex indices (`[i0, i1, i2]` in `0..resolution*resolution`) for a square
/// terrain tile while skipping every cell marked punched in `cutout` (#154).
///
/// Both the terrain quadtree renderer and heightfield collision tracer use the same `(cx, cy)`
/// cell indexing so bunker/tunnel entrances never leave invisible terrain walls or visual cracks.
#[must_use]
pub fn triangulate_tile_with_cutout(
    resolution: u32,
    cutout: Option<&HeightfieldCutoutMask>,
) -> Vec<[u32; 3]> {
    if !(2..=MAX_EGW_TILE_RESOLUTION).contains(&resolution) {
        return Vec::new();
    }
    let cells = resolution - 1;
    let total_cells = (cells as usize) * (cells as usize);
    let skipped = cutout.map_or(0, HeightfieldCutoutMask::cutout_cell_count);
    let mut tris = Vec::with_capacity(total_cells.saturating_sub(skipped) * 2);

    for cy in 0..cells {
        for cx in 0..cells {
            if cutout.is_some_and(|m| m.is_cell_cutout(cx, cy)) {
                continue;
            }
            let v00 = cy * resolution + cx;
            let v10 = v00 + 1;
            let v01 = v00 + resolution;
            let v11 = v01 + 1;
            // CCW winding when viewed from +Z.
            tris.push([v00, v10, v11]);
            tris.push([v00, v11, v01]);
        }
    }
    tris
}

fn validated_bit_bytes(cells_x: u32, cells_y: u32) -> Result<usize, CutoutError> {
    if cells_x == 0
        || cells_y == 0
        || cells_x > MAX_CUTOUT_CELLS_DIM
        || cells_y > MAX_CUTOUT_CELLS_DIM
    {
        return Err(CutoutError::InvalidDimensions(format!(
            "cutout dims {cells_x}x{cells_y} outside 1..={MAX_CUTOUT_CELLS_DIM}"
        )));
    }
    let total_bits = (cells_x as usize)
        .checked_mul(cells_y as usize)
        .ok_or_else(|| CutoutError::InvalidDimensions("cutout bit count overflow".to_owned()))?;
    Ok(total_bits.div_ceil(8))
}

fn parse_cutout_aabb(ent: &BspEntity) -> Option<(Vec3, Vec3)> {
    if let (Some(mins), Some(maxs)) = (
        ent.get("mins").and_then(parse_vec3),
        ent.get("maxs").and_then(parse_vec3),
    ) && mins.is_finite()
        && maxs.is_finite()
        && mins.x < maxs.x
        && mins.y < maxs.y
        && mins.z < maxs.z
    {
        return Some((mins, maxs));
    }
    let origin = ent.origin().filter(|p| p.is_finite())?;
    if let Some(size) = ent
        .get("size")
        .and_then(parse_vec3)
        .filter(|s| s.is_finite() && s.x > 0.0 && s.y > 0.0 && s.z > 0.0)
    {
        let half = size * 0.5;
        return Some((origin - half, origin + half));
    }
    let radius = ent
        .get_f32("radius")
        .filter(|r| r.is_finite() && *r > 0.0)?;
    let half = Vec3::splat(radius);
    Some((origin - half, origin + half))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use image::{GrayImage, ImageFormat, Luma};

    use super::*;

    fn sample_tile() -> EgwHeightfieldTile {
        EgwHeightfieldTile {
            origin_xy: [0.0, 0.0],
            tile_size: 1_024.0,
            resolution: 9, // 8x8 cells, 128 Quake units per cell
            min_z: -128.0,
            max_z: 256.0,
            height_path: "maps/test/tile_0_0.ehf".to_owned(),
            splat_path: None,
            surface_flags: 0,
            material_layers: Vec::new(),
            layer_surface_flags: Vec::new(),
        }
    }

    fn ent(pairs: &[(&str, &str)]) -> BspEntity {
        let mut properties = HashMap::new();
        for &(k, v) in pairs {
            properties.insert(k.to_owned(), v.to_owned());
        }
        BspEntity { properties }
    }

    #[test]
    fn png_to_cutout_mask_punches_dark_pixels_and_preserves_bright_terrain() {
        // 8x8 white PNG with a 2x2 black bunker entrance hole at cells (3..=4, 2..=3).
        let mut img = GrayImage::from_pixel(8, 8, Luma([255u8]));
        for y in 2..=3 {
            for x in 3..=4 {
                img.put_pixel(x, y, Luma([0u8]));
            }
        }
        let mut png_bytes = Vec::new();
        img.write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
            .expect("encode test PNG");

        let mask = HeightfieldCutoutMask::from_png_bytes(&png_bytes, 8, 8).expect("decode PNG");
        assert_eq!(mask.cutout_cell_count(), 4);
        assert!(mask.is_cell_cutout(3, 2));
        assert!(mask.is_cell_cutout(4, 3));
        assert!(!mask.is_cell_cutout(0, 0));
        assert!(!mask.is_cell_cutout(7, 7));
        assert!(!mask.is_cell_cutout(99, 99)); // safe OOB
    }

    #[test]
    fn trenchbroom_cutout_volumes_project_onto_overlapping_tile_cells() {
        let tile = sample_tile();
        let entities = vec![
            // Bunker entrance spanning x=[256..512], y=[128..384] -> cx=2..4, cy=1..3 (4 cells).
            ent(&[
                ("classname", "func_terrain_cutout"),
                ("mins", "256 128 -32"),
                ("maxs", "512 384 64"),
            ]),
            // Deep vault well below tile.min_z (-128) must NOT punch surface terrain.
            ent(&[
                ("classname", "trigger_terrain_cutout"),
                ("mins", "0 0 -512"),
                ("maxs", "256 256 -256"),
            ]),
        ];

        let mask =
            HeightfieldCutoutMask::from_trenchbroom_entities(&tile, &entities).expect("cutout");
        assert_eq!(mask.cutout_cell_count(), 4);
        for cy in 1..3 {
            for cx in 2..4 {
                assert!(mask.is_cell_cutout(cx, cy));
            }
        }
        assert!(!mask.is_cell_cutout(0, 0));
        assert!(!mask.is_cell_cutout(5, 5));
    }

    #[test]
    fn ecm1_codec_roundtrips_and_rejects_malformed_or_truncated_inputs() {
        let mut mask = HeightfieldCutoutMask::new(7, 5).expect("mask");
        mask.set_cell_cutout(0, 0, true);
        mask.set_cell_cutout(6, 4, true);
        mask.set_cell_cutout(3, 2, true);

        let encoded = mask.encode_ecm1();
        let decoded = HeightfieldCutoutMask::decode_ecm1(&encoded).expect("decode ECM1");
        assert_eq!(decoded, mask);
        assert_eq!(decoded.cutout_cell_count(), 3);

        // Truncated header & payload rejected cleanly.
        assert!(HeightfieldCutoutMask::decode_ecm1(&encoded[..8]).is_err());
        assert!(HeightfieldCutoutMask::decode_ecm1(&encoded[..encoded.len() - 1]).is_err());

        // Bad magic rejected.
        let mut bad_magic = encoded.clone();
        bad_magic[0] = b'Z';
        assert!(HeightfieldCutoutMask::decode_ecm1(&bad_magic).is_err());

        // Oversized dimensions exceeding MAX_CUTOUT_CELLS_DIM rejected without OOM.
        let mut huge = encoded;
        huge[8..12].copy_from_slice(&(MAX_CUTOUT_CELLS_DIM + 1).to_le_bytes());
        assert!(HeightfieldCutoutMask::decode_ecm1(&huge).is_err());
    }

    #[test]
    fn triangulate_tile_with_cutout_skips_punched_bunker_entrance_cells() {
        let tile = sample_tile();
        let mut mask = HeightfieldCutoutMask::for_tile(&tile).expect("mask");
        mask.set_cell_cutout(3, 3, true);
        mask.set_cell_cutout(4, 3, true);
        mask.set_cell_cutout(3, 4, true);

        let full_tris = triangulate_tile_with_cutout(tile.resolution, None);
        let cutout_tris = triangulate_tile_with_cutout(tile.resolution, Some(&mask));

        // 8x8 cells = 128 triangles full; 3 punched cells remove exactly 6 triangles.
        assert_eq!(full_tris.len(), 128);
        assert_eq!(cutout_tris.len(), 122);

        // No emitted triangle may reference all 3 corners of punched cell (3, 3).
        let v00 = 3 * tile.resolution + 3;
        let v10 = v00 + 1;
        let v01 = v00 + tile.resolution;
        let v11 = v01 + 1;
        assert!(!cutout_tris.contains(&[v00, v10, v11]));
        assert!(!cutout_tris.contains(&[v00, v11, v01]));
    }
}
