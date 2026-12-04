//! Native Z-up collision world for ETGold World (`.egw`) large-scale maps.
//!
//! Combines a uniform 2D spatial grid broadphase over convex collision brushes, exact Z-up
//! heightfield terrain tiles, inline brush submodels (`*1`, `*2`, ...), reference-counted
//! area-portal connectivity, and dynamic linked entities. Implements both [`CollisionWorld`] and
//! [`PmoveWorld`] so `bg_pmove` runs identically on server and client prediction.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::Arc;

use etgold_bsp::egw::EgwHeightfieldCutoutMask;
use etgold_bsp::{
    EgwBspPrefab, EgwCollisionBrush, EgwHeightfieldTile, EgwHeightfieldTileData, EgwManifest,
};
use glam::Vec3;

use crate::clipmap::{
    ClipMap, ClipPlane, ModelWorldBounds, RADIUS_EPSILON, TraceResult, TraceSphere, angle_vectors,
};
use crate::collision_world::{
    CollisionWorld, IbspCollisionWorld, LinkedEntity, LinkedEntityIndex, MAX_AREA_PORTALS,
    MAX_MAP_AREA_BYTES, dda_traverse_2d,
};
use crate::contents::{CONTENTS_SOLID, ENTITYNUM_NONE, ENTITYNUM_WORLD, SURFACE_CLIP_EPSILON};
use crate::pmove::PmoveWorld;
use crate::vehicle::{is_oriented_hull_entity, point_in_oriented_box, trace_oriented_box};

/// Solid depth below a heightfield tile's `min_z` treated as solid ground for `point_contents`
/// and start-in-solid checks.
const TERRAIN_THICKNESS: f32 = 128.0;

/// Maximum cells per axis for the 2D XY spatial broadphase grid (`128 * 128 = 16_384` cells max).
const MAX_GRID_DIM: usize = 128;

/// Minimum spatial broadphase cell width in Quake units.
const MIN_GRID_CELL_SIZE: f32 = 256.0;

/// Reduction factor per axis for each level of the heightfield coarse `max_z` mip-pyramid (`4×4`).
const HF_MIP_FACTOR: usize = 4;

/// Maximum number of coarse `max_z` mip levels built per heightfield tile (`4^4 = 256` quads/block).
const HF_MAX_MIP_LEVELS: usize = 4;

/// Magic header bytes for compact binary ETGold Splat Layer (`ESL1`) per-cell dominant-layer
/// grids (`4` magic + `u32` width + `u32` height + `width * height` `u8` layer indices, #153).
pub const ESL_MAGIC: [u8; 4] = *b"ESL1";

/// Fixed byte length of the `ESL1` binary header (`4 + 4 + 4 = 12` bytes).
const ESL_HEADER_BYTES: usize = 12;

/// Maximum width or height (in cells) stored by [`EgwTileSplatLayers`].
pub const MAX_SPLAT_LAYER_DIM: u32 = 1024;

/// Maximum input RGBA splat dimension accepted before rejecting untrusted buffers.
const MAX_INPUT_SPLAT_RGBA_DIM: u32 = 16_384;

/// Compact row-major grid of dominant terrain splat layer indices (`0..=3`) for O(1)
/// per-cell `SURF_*` surface-flag lookups on an [`EgwHeightfieldTile`] (#153).
///
/// Row `0` corresponds to tile UV `v = 0.0` (`origin_xy[1]`), matching `EHF1` heightfield
/// tiles and `.egw` splat textures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgwTileSplatLayers {
    /// Grid width in cells (`1..=MAX_SPLAT_LAYER_DIM`).
    pub width: u32,
    /// Grid height in cells (`1..=MAX_SPLAT_LAYER_DIM`).
    pub height: u32,
    /// Row-major (`y * width + x`) dominant splat layer index (`0..=3`).
    pub dominant_layer: Vec<u8>,
}

impl EgwTileSplatLayers {
    /// Validate and construct from an existing row-major dominant-layer grid.
    #[must_use]
    pub fn from_dominant_layers(width: u32, height: u32, dominant_layer: Vec<u8>) -> Option<Self> {
        if !(1..=MAX_SPLAT_LAYER_DIM).contains(&width)
            || !(1..=MAX_SPLAT_LAYER_DIM).contains(&height)
        {
            return None;
        }
        let expected = (width as usize).checked_mul(height as usize)?;
        if dominant_layer.len() != expected {
            return None;
        }
        Some(Self {
            width,
            height,
            dominant_layer,
        })
    }

    /// Extract dominant splat layers from a linear `Rgba8` splat image buffer (`R, G, B, A` =
    /// layers `0..=3`), downsampling cleanly if either dimension exceeds [`MAX_SPLAT_LAYER_DIM`].
    #[must_use]
    pub fn from_rgba(width: u32, height: u32, rgba: &[u8], active_layers: usize) -> Option<Self> {
        Self::from_rgba_downsampled(width, height, rgba, active_layers, MAX_SPLAT_LAYER_DIM)
    }

    /// Extract dominant splat layers from a linear `Rgba8` splat image buffer, box-downsampling to
    /// at most `max_dim × max_dim` cells (`1..=MAX_SPLAT_LAYER_DIM`).
    #[must_use]
    pub fn from_rgba_downsampled(
        width: u32,
        height: u32,
        rgba: &[u8],
        active_layers: usize,
        max_dim: u32,
    ) -> Option<Self> {
        if width == 0
            || height == 0
            || width > MAX_INPUT_SPLAT_RGBA_DIM
            || height > MAX_INPUT_SPLAT_RGBA_DIM
        {
            return None;
        }
        let src_w = width as usize;
        let src_h = height as usize;
        let expected_bytes = src_w.checked_mul(src_h)?.checked_mul(4)?;
        if rgba.len() != expected_bytes {
            return None;
        }

        let cap = max_dim.clamp(1, MAX_SPLAT_LAYER_DIM);
        let out_w = width.min(cap);
        let out_h = height.min(cap);
        let channels = active_layers.clamp(1, 4);

        if out_w == width && out_h == height {
            let mut dominant_layer = Vec::with_capacity(src_w * src_h);
            for px in rgba.as_chunks::<4>().0 {
                let mut best_c = 0_u8;
                let mut best_val = px[0];
                for (c, &val) in px.iter().enumerate().take(channels).skip(1) {
                    if val > best_val {
                        best_val = val;
                        best_c = c as u8;
                    }
                }
                dominant_layer.push(best_c);
            }
            return Some(Self {
                width: out_w,
                height: out_h,
                dominant_layer,
            });
        }

        let out_w_usize = out_w as usize;
        let out_h_usize = out_h as usize;
        let mut dominant_layer = Vec::with_capacity(out_w_usize * out_h_usize);
        for oy in 0..out_h_usize {
            let y0 = (oy as u64 * u64::from(height) / u64::from(out_h)) as usize;
            let y1 = (((oy as u64 + 1) * u64::from(height) / u64::from(out_h)) as usize)
                .max(y0 + 1)
                .min(src_h);
            for ox in 0..out_w_usize {
                let x0 = (ox as u64 * u64::from(width) / u64::from(out_w)) as usize;
                let x1 = (((ox as u64 + 1) * u64::from(width) / u64::from(out_w)) as usize)
                    .max(x0 + 1)
                    .min(src_w);
                let mut sums = [0_u64; 4];
                for sy in y0..y1 {
                    let row_base = sy * src_w;
                    for sx in x0..x1 {
                        let base = (row_base + sx) * 4;
                        let px = &rgba[base..base + channels];
                        for (sum, &val) in sums.iter_mut().zip(px) {
                            *sum += u64::from(val);
                        }
                    }
                }
                let mut best_c = 0_u8;
                let mut best_val = sums[0];
                for (c, &val) in sums.iter().enumerate().take(channels).skip(1) {
                    if val > best_val {
                        best_val = val;
                        best_c = c as u8;
                    }
                }
                dominant_layer.push(best_c);
            }
        }

        Some(Self {
            width: out_w,
            height: out_h,
            dominant_layer,
        })
    }

    /// Encode this dominant-layer grid into the compact binary `ESL1` sidecar format.
    #[must_use]
    pub fn encode_esl(&self) -> Vec<u8> {
        let cap = ESL_HEADER_BYTES.saturating_add(self.dominant_layer.len());
        let mut out = Vec::with_capacity(cap);
        out.extend_from_slice(&ESL_MAGIC);
        out.extend_from_slice(&self.width.to_le_bytes());
        out.extend_from_slice(&self.height.to_le_bytes());
        out.extend_from_slice(&self.dominant_layer);
        out
    }

    /// Decode and validate a compact binary `ESL1` sidecar payload without panicking or OOM.
    #[must_use]
    pub fn decode_esl(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < ESL_HEADER_BYTES || bytes[0..4] != ESL_MAGIC {
            return None;
        }
        let width = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let height = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        if !(1..=MAX_SPLAT_LAYER_DIM).contains(&width)
            || !(1..=MAX_SPLAT_LAYER_DIM).contains(&height)
        {
            return None;
        }
        let payload_len = (width as usize).checked_mul(height as usize)?;
        let expected_len = ESL_HEADER_BYTES.checked_add(payload_len)?;
        if bytes.len() != expected_len {
            return None;
        }
        Some(Self {
            width,
            height,
            dominant_layer: bytes[ESL_HEADER_BYTES..expected_len].to_vec(),
        })
    }

    /// O(1) lookup of the dominant splat layer index at normalized tile UV `(u, v)` in `[0, 1]`.
    #[inline]
    #[must_use]
    pub fn layer_at_uv(&self, u: f32, v: f32) -> u8 {
        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 || self.dominant_layer.len() < w.saturating_mul(h) {
            return 0;
        }
        let u = if u.is_finite() {
            u.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let v = if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let x = ((u * w as f32).floor() as usize).min(w - 1);
        let y = ((v * h as f32).floor() as usize).min(h - 1);
        self.dominant_layer[y * w + x]
    }
}

/// Paired heightfield tile metadata and decoded `EHF1` height samples for [`EgwCollisionWorld`].
#[derive(Debug, Clone, PartialEq)]
pub struct EgwHeightfieldData {
    /// Tile placement, world size, elevation bounds, and surface flags from [`EgwManifest`].
    pub tile: EgwHeightfieldTile,
    /// Decoded 16-bit height sample grid (`EHF1`).
    pub data: EgwHeightfieldTileData,
    /// Optional compact per-cell dominant splat-layer grid for per-layer `SURF_*` queries (#153).
    pub splat_layers: Option<EgwTileSplatLayers>,
    /// Optional bit-packed per-cell cutout mask (`ECM1`) punching bunker/tunnel holes (#154).
    pub cutout_mask: Option<EgwHeightfieldCutoutMask>,
}

impl EgwHeightfieldData {
    /// Construct a paired heightfield collision entry from tile metadata and decoded samples.
    #[must_use]
    pub fn new(tile: EgwHeightfieldTile, data: EgwHeightfieldTileData) -> Self {
        Self {
            tile,
            data,
            splat_layers: None,
            cutout_mask: None,
        }
    }

    /// Attach a compact per-cell dominant splat-layer grid for per-layer `SURF_*` traces (#153).
    #[must_use]
    pub fn with_splat_layers(mut self, splat_layers: EgwTileSplatLayers) -> Self {
        self.splat_layers = Some(splat_layers);
        self
    }

    /// Extract and attach dominant splat layers from a linear `Rgba8` splat image buffer.
    ///
    /// Invalid or empty buffers are ignored cleanly so collision falls back to
    /// [`EgwHeightfieldTile::surface_flags`].
    #[must_use]
    pub fn with_rgba_splat(
        mut self,
        width: u32,
        height: u32,
        rgba: &[u8],
        active_layers: usize,
    ) -> Self {
        self.splat_layers = EgwTileSplatLayers::from_rgba(width, height, rgba, active_layers);
        self
    }

    /// Attach a bit-packed per-cell heightfield cutout mask (`ECM1`) so traces and
    /// `point_contents` cleanly skip punched bunker/tunnel entrance cells (#154).
    #[must_use]
    pub fn with_cutout_mask(mut self, cutout_mask: EgwHeightfieldCutoutMask) -> Self {
        self.cutout_mask = (!cutout_mask.is_empty()).then_some(cutout_mask);
        self
    }

    /// Decode and attach a binary `ECM1` cutout mask payload (#154).
    ///
    /// Invalid, truncated, or all-solid payloads degrade cleanly to `None` without panicking.
    #[must_use]
    pub fn with_ecm1_cutout(mut self, bytes: &[u8]) -> Self {
        self.cutout_mask = EgwHeightfieldCutoutMask::decode_ecm1(bytes)
            .ok()
            .filter(|m| !m.is_empty());
        self
    }
}

/// Single outward clipping plane and surface flags of an [`EgwBrush`].
#[derive(Debug, Clone, Copy)]
struct EgwBrushSide {
    plane: ClipPlane,
    surface_flags: u32,
}

/// Internal convex collision brush compiled from [`EgwCollisionBrush`].
#[derive(Debug, Clone)]
struct EgwBrush {
    mins: Vec3,
    maxs: Vec3,
    contents: u32,
    sides: Vec<EgwBrushSide>,
}

impl EgwBrush {
    fn from_manifest(src: &EgwCollisionBrush) -> Self {
        let a = Vec3::from_array(src.mins);
        let b = Vec3::from_array(src.maxs);
        let mins = a.min(b);
        let maxs = a.max(b);
        let mut sides = Vec::with_capacity(src.planes.len());
        for plane in &src.planes {
            let raw_normal = Vec3::from_array(plane.normal);
            let len = raw_normal.length();
            if !len.is_finite() || len <= 1e-6 {
                continue;
            }
            let normal = raw_normal / len;
            let dist = plane.dist / len;
            if !dist.is_finite() {
                continue;
            }
            sides.push(EgwBrushSide {
                plane: ClipPlane::new(normal, dist),
                surface_flags: plane.surface_flags,
            });
        }
        Self {
            mins,
            maxs,
            contents: src.contents,
            sides,
        }
    }

    fn contains_point(&self, point: Vec3) -> bool {
        if self.sides.is_empty() || self.contents == 0 {
            return false;
        }
        if point.x < self.mins.x
            || point.x > self.maxs.x
            || point.y < self.mins.y
            || point.y > self.maxs.y
            || point.z < self.mins.z
            || point.z > self.maxs.z
        {
            return false;
        }
        self.sides
            .iter()
            .all(|side| side.plane.signed_distance(point) <= 0.0)
    }
}

/// Worldspawn (`0`) or inline brush submodel (`1..`) metadata and local brushes.
#[derive(Debug, Clone)]
struct EgwClipModel {
    mins: Vec3,
    maxs: Vec3,
    radius: f32,
    bounds_valid: bool,
    brushes: Vec<EgwBrush>,
}

impl EgwClipModel {
    fn new(mins: Vec3, maxs: Vec3, brushes: Vec<EgwBrush>) -> Self {
        let bounds_valid = mins.is_finite() && maxs.is_finite() && mins.cmple(maxs).all();
        let radius = if bounds_valid {
            mins.abs().max(maxs.abs()).length()
        } else {
            0.0
        };
        Self {
            mins,
            maxs,
            radius,
            bounds_valid,
            brushes,
        }
    }

    #[inline]
    fn conservative_world_bounds(&self, origin: Vec3, angles_deg: Vec3) -> (Vec3, Vec3) {
        if angles_deg == Vec3::ZERO {
            (origin + self.mins, origin + self.maxs)
        } else {
            let ext = Vec3::splat(self.radius);
            (origin - ext, origin + ext)
        }
    }
}

/// Single level of a coarse `max_z` mip-pyramid over a heightfield's quad grid.
#[derive(Debug, Clone)]
struct MaxZMipLevel {
    /// Fine quads covered per block along each axis (`4`, `16`, `64`, ...).
    block_quads: usize,
    /// Number of coarse blocks along X.
    cols: usize,
    /// Number of coarse blocks along Y.
    rows: usize,
    /// Row-major maximum elevation (`max_z`) across every vertex in each coarse block.
    max_z: Vec<f32>,
}

/// Check whether quad `(cx, cy)` of a `(quad_w × quad_h)` tile is punched out in `mask`.
#[inline]
fn cell_is_cutout_in_mask(
    mask: &EgwHeightfieldCutoutMask,
    quad_w: usize,
    quad_h: usize,
    cx: usize,
    cy: usize,
) -> bool {
    let mx_dim = mask.cells_x() as usize;
    let my_dim = mask.cells_y() as usize;
    if mx_dim == quad_w && my_dim == quad_h {
        mask.is_cell_cutout(cx as u32, cy as u32)
    } else if quad_w == 0 || quad_h == 0 {
        false
    } else {
        let mx = ((cx as u64 * mx_dim as u64) / quad_w as u64) as u32;
        let my = ((cy as u64 * my_dim as u64) / quad_h as u64) as u32;
        mask.is_cell_cutout(mx, my)
    }
}

/// Build a hierarchical `4×4` `max_z` mip-pyramid over `(width - 1) × (height - 1)` quads.
fn build_max_z_pyramid(
    width: usize,
    height: usize,
    data: &EgwHeightfieldTileData,
    cutout_mask: Option<&EgwHeightfieldCutoutMask>,
) -> Vec<MaxZMipLevel> {
    let quad_w = width - 1;
    let quad_h = height - 1;
    if quad_w <= HF_MIP_FACTOR && quad_h <= HF_MIP_FACTOR {
        return Vec::new();
    }

    let mut levels = Vec::new();

    // Level 0: 4×4 quad blocks directly from decoded height samples (skipping cutout holes).
    let cols0 = quad_w.div_ceil(HF_MIP_FACTOR);
    let rows0 = quad_h.div_ceil(HF_MIP_FACTOR);
    let mut max_z0 = Vec::with_capacity(cols0 * rows0);
    for br in 0..rows0 {
        let gy0 = br * HF_MIP_FACTOR;
        let gy1 = (gy0 + HF_MIP_FACTOR).min(quad_h);
        for bc in 0..cols0 {
            let gx0 = bc * HF_MIP_FACTOR;
            let gx1 = (gx0 + HF_MIP_FACTOR).min(quad_w);
            let mut m = f32::NEG_INFINITY;
            if let Some(mask) = cutout_mask {
                for gy in gy0..gy1 {
                    for gx in gx0..gx1 {
                        if cell_is_cutout_in_mask(mask, quad_w, quad_h, gx, gy) {
                            continue;
                        }
                        m = m
                            .max(data.grid_height(gx, gy))
                            .max(data.grid_height(gx + 1, gy))
                            .max(data.grid_height(gx, gy + 1))
                            .max(data.grid_height(gx + 1, gy + 1));
                    }
                }
            } else {
                for gy in gy0..=gy1 {
                    for gx in gx0..=gx1 {
                        m = m.max(data.grid_height(gx, gy));
                    }
                }
            }
            max_z0.push(m);
        }
    }
    levels.push(MaxZMipLevel {
        block_quads: HF_MIP_FACTOR,
        cols: cols0,
        rows: rows0,
        max_z: max_z0,
    });

    // Higher mip levels reduce the previous level by 4×4 blocks.
    while levels.len() < HF_MAX_MIP_LEVELS {
        let Some(prev) = levels.last() else {
            break;
        };
        if prev.cols <= HF_MIP_FACTOR && prev.rows <= HF_MIP_FACTOR {
            break;
        }
        let cols = prev.cols.div_ceil(HF_MIP_FACTOR);
        let rows = prev.rows.div_ceil(HF_MIP_FACTOR);
        let block_quads = prev.block_quads.saturating_mul(HF_MIP_FACTOR);
        let mut max_z = Vec::with_capacity(cols * rows);
        for br in 0..rows {
            let pr0 = br * HF_MIP_FACTOR;
            let pr1 = (pr0 + HF_MIP_FACTOR).min(prev.rows);
            for bc in 0..cols {
                let pc0 = bc * HF_MIP_FACTOR;
                let pc1 = (pc0 + HF_MIP_FACTOR).min(prev.cols);
                let mut m = f32::NEG_INFINITY;
                for pr in pr0..pr1 {
                    let row_base = pr * prev.cols;
                    for pc in pc0..pc1 {
                        m = m.max(prev.max_z[row_base + pc]);
                    }
                }
                max_z.push(m);
            }
        }
        levels.push(MaxZMipLevel {
            block_quads,
            cols,
            rows,
            max_z,
        });
    }

    levels
}

/// Minimum Z reached by the swept box bottom while its XY footprint overlaps
/// `[min_x, max_x] × [min_y, max_y]` within `t in [0.0, max_frac]`, or `None` if disjoint.
#[inline]
fn ray_min_z_in_xy_box(
    tw: &EgwTraceWork,
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
    max_frac: f32,
) -> Option<f32> {
    let mut t0 = 0.0_f32;
    let mut t1 = max_frac.clamp(0.0, 1.0);

    let dx = tw.end.x - tw.start.x;
    let ex_min_x = min_x - tw.half_ext.x;
    let ex_max_x = max_x + tw.half_ext.x;
    if dx.abs() <= 1e-12 {
        if !(ex_min_x..=ex_max_x).contains(&tw.start.x) {
            return None;
        }
    } else {
        let inv = 1.0 / dx;
        let a = (ex_min_x - tw.start.x) * inv;
        let b = (ex_max_x - tw.start.x) * inv;
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        t0 = t0.max(lo);
        t1 = t1.min(hi);
        if t0 > t1 + 1e-6 {
            return None;
        }
    }

    let dy = tw.end.y - tw.start.y;
    let ex_min_y = min_y - tw.half_ext.y;
    let ex_max_y = max_y + tw.half_ext.y;
    if dy.abs() <= 1e-12 {
        if !(ex_min_y..=ex_max_y).contains(&tw.start.y) {
            return None;
        }
    } else {
        let inv = 1.0 / dy;
        let a = (ex_min_y - tw.start.y) * inv;
        let b = (ex_max_y - tw.start.y) * inv;
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        t0 = t0.max(lo);
        t1 = t1.min(hi);
        if t0 > t1 + 1e-6 {
            return None;
        }
    }

    let dz = tw.end.z - tw.start.z;
    let z_a = tw.start.z + t0.min(t1) * dz;
    let z_b = tw.start.z + t1.max(t0) * dz;
    Some(z_a.min(z_b) - tw.half_ext.z)
}

/// Precomputed Z-up heightfield tile collider.
#[derive(Debug, Clone)]
struct EgwHeightfieldCollider {
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
    max_z: f32,
    bottom_z: f32,
    cell_dx: f32,
    cell_dy: f32,
    inv_cell_dx: f32,
    inv_cell_dy: f32,
    inv_tile_size: f32,
    /// Unit outward XY diagonal normal for Triangle A `(v00, v10, v11)` (`(-cell_dy, cell_dx, 0)`).
    /// Triangle B `(v00, v11, v01)` uses `-diag_a_normal`.
    diag_a_normal: Vec3,
    /// Precomputed [`ClipPlane::signbits`] for `diag_a_normal`.
    diag_a_signbits: u8,
    /// Precomputed [`ClipPlane::signbits`] for `-diag_a_normal`.
    diag_b_signbits: u8,
    width: usize,
    height: usize,
    surface_flags: u32,
    layer_surface_flags: Vec<u32>,
    splat_layers: Option<EgwTileSplatLayers>,
    cutout_mask: Option<EgwHeightfieldCutoutMask>,
    mip_levels: Vec<MaxZMipLevel>,
    data: EgwHeightfieldTileData,
}

impl EgwHeightfieldCollider {
    #[cfg(test)]
    fn from_entry(entry: EgwHeightfieldData) -> Option<Self> {
        let layer_flags = entry.tile.layer_surface_flags.clone();
        Self::from_entry_with_layer_flags(entry, layer_flags)
    }

    fn from_entry_with_layer_flags(
        entry: EgwHeightfieldData,
        layer_surface_flags: Vec<u32>,
    ) -> Option<Self> {
        let width = entry.data.width as usize;
        let height = entry.data.height as usize;
        let sample_count = width.checked_mul(height)?;
        if width < 2
            || height < 2
            || entry.data.samples.len() < sample_count
            || !entry.tile.tile_size.is_finite()
            || entry.tile.tile_size <= 0.0
            || !entry.tile.origin_xy[0].is_finite()
            || !entry.tile.origin_xy[1].is_finite()
            || !entry.data.min_z.is_finite()
            || !entry.data.max_z.is_finite()
            || entry.data.min_z > entry.data.max_z
        {
            return None;
        }

        let min_x = entry.tile.origin_xy[0];
        let min_y = entry.tile.origin_xy[1];
        let max_x = min_x + entry.tile.tile_size;
        let max_y = min_y + entry.tile.tile_size;
        let min_z = entry.data.min_z.min(entry.tile.min_z);
        let max_z = entry.data.max_z.max(entry.tile.max_z);
        let cell_dx = entry.tile.tile_size / (width - 1) as f32;
        let cell_dy = entry.tile.tile_size / (height - 1) as f32;
        let diag_len = f64::from(cell_dx).hypot(f64::from(cell_dy));
        if !diag_len.is_finite() || diag_len <= 0.0 {
            return None;
        }
        let diag_a_normal = Vec3::new(
            (-f64::from(cell_dy) / diag_len) as f32,
            (f64::from(cell_dx) / diag_len) as f32,
            0.0,
        );
        if !diag_a_normal.is_finite() || diag_a_normal == Vec3::ZERO {
            return None;
        }
        let diag_a_signbits = ClipPlane::new(diag_a_normal, 0.0).signbits;
        let diag_b_signbits = ClipPlane::new(-diag_a_normal, 0.0).signbits;
        let cutout_mask = entry.cutout_mask.filter(|m| !m.is_empty());
        let mip_levels = build_max_z_pyramid(width, height, &entry.data, cutout_mask.as_ref());

        Some(Self {
            min_x,
            min_y,
            max_x,
            max_y,
            max_z,
            bottom_z: min_z - TERRAIN_THICKNESS,
            cell_dx,
            cell_dy,
            inv_cell_dx: 1.0 / cell_dx,
            inv_cell_dy: 1.0 / cell_dy,
            inv_tile_size: 1.0 / entry.tile.tile_size,
            diag_a_normal,
            diag_a_signbits,
            diag_b_signbits,
            width,
            height,
            surface_flags: entry.tile.surface_flags,
            layer_surface_flags,
            splat_layers: entry.splat_layers,
            cutout_mask,
            mip_levels,
            data: entry.data,
        })
    }

    #[inline]
    fn is_cell_cutout(&self, cx: usize, cy: usize) -> bool {
        self.cutout_mask.as_ref().is_some_and(|mask| {
            cell_is_cutout_in_mask(mask, self.width - 1, self.height - 1, cx, cy)
        })
    }

    #[inline]
    fn is_xy_cutout(&self, px: f32, py: f32) -> bool {
        if self.cutout_mask.is_none() {
            return false;
        }
        let max_cx = self.width - 2;
        let max_cy = self.height - 2;
        let gx_f = ((px - self.min_x) * self.inv_cell_dx).clamp(0.0, (self.width - 1) as f32);
        let gy_f = ((py - self.min_y) * self.inv_cell_dy).clamp(0.0, (self.height - 1) as f32);
        let cx = (gx_f.floor() as usize).min(max_cx);
        let cy = (gy_f.floor() as usize).min(max_cy);
        self.is_cell_cutout(cx, cy)
    }

    #[inline]
    fn has_per_layer_surface_flags(&self) -> bool {
        self.splat_layers.is_some() && !self.layer_surface_flags.is_empty()
    }

    /// O(1) lookup of the terrain `SURF_*` flags at world XY `(px, py)` (#153).
    #[inline]
    fn surface_flags_at_xy(&self, px: f32, py: f32) -> u32 {
        if let Some(splat) = &self.splat_layers
            && !self.layer_surface_flags.is_empty()
        {
            let u = (px - self.min_x) * self.inv_tile_size;
            let v = (py - self.min_y) * self.inv_tile_size;
            let layer = usize::from(splat.layer_at_uv(u, v));
            if let Some(&flags) = self.layer_surface_flags.get(layer) {
                return flags;
            }
        }
        self.surface_flags
    }

    /// Build the 5 unique XY domain/bevel planes for Triangle A `(v00, v10, v11)`:
    /// the 4 axial quad bounds (`-X`, `+X`, `-Y`, `+Y`) plus the precomputed diagonal plane.
    #[inline]
    fn quad_xy_planes_a(&self, v00: Vec3, v11: Vec3) -> [ClipPlane; 5] {
        let diag_dist = self.diag_a_normal.x * v00.x + self.diag_a_normal.y * v00.y;
        [
            ClipPlane {
                normal: Vec3::NEG_X,
                dist: -v00.x,
                plane_type: 3,
                signbits: 1,
            },
            ClipPlane {
                normal: Vec3::X,
                dist: v11.x,
                plane_type: 0,
                signbits: 0,
            },
            ClipPlane {
                normal: Vec3::NEG_Y,
                dist: -v00.y,
                plane_type: 3,
                signbits: 2,
            },
            ClipPlane {
                normal: Vec3::Y,
                dist: v11.y,
                plane_type: 1,
                signbits: 0,
            },
            ClipPlane {
                normal: self.diag_a_normal,
                dist: diag_dist,
                plane_type: 3,
                signbits: self.diag_a_signbits,
            },
        ]
    }

    /// Outward XY diagonal plane for Triangle B `(v00, v11, v01)` (negation of Triangle A's).
    #[inline]
    fn diag_b_plane(&self, diag_a_dist: f32) -> ClipPlane {
        ClipPlane {
            normal: -self.diag_a_normal,
            dist: -diag_a_dist,
            plane_type: 3,
            signbits: self.diag_b_signbits,
        }
    }

    #[inline]
    fn vertex(&self, gx: usize, gy: usize) -> Vec3 {
        Vec3::new(
            self.min_x + (gx as f32) * self.cell_dx,
            self.min_y + (gy as f32) * self.cell_dy,
            self.data.grid_height(gx, gy),
        )
    }

    /// Exact triangulated surface height at world `(px, py)` matching the `v00 -> v11` quad split.
    fn triangle_height_at(&self, px: f32, py: f32) -> Option<f32> {
        if !(self.min_x..=self.max_x).contains(&px) || !(self.min_y..=self.max_y).contains(&py) {
            return None;
        }
        let max_cx = self.width - 2;
        let max_cy = self.height - 2;
        let gx_f = ((px - self.min_x) * self.inv_cell_dx).clamp(0.0, (self.width - 1) as f32);
        let gy_f = ((py - self.min_y) * self.inv_cell_dy).clamp(0.0, (self.height - 1) as f32);

        let cx = (gx_f.floor() as usize).min(max_cx);
        let cy = (gy_f.floor() as usize).min(max_cy);
        if self.is_cell_cutout(cx, cy) {
            return None;
        }
        let fx = (gx_f - cx as f32).clamp(0.0, 1.0);
        let fy = (gy_f - cy as f32).clamp(0.0, 1.0);

        let z00 = self.data.grid_height(cx, cy);
        let z10 = self.data.grid_height(cx + 1, cy);
        let z01 = self.data.grid_height(cx, cy + 1);
        let z11 = self.data.grid_height(cx + 1, cy + 1);

        let z = if fx >= fy {
            // Triangle A: (v00, v10, v11)
            z00 + fx * (z10 - z00) + fy * (z11 - z10)
        } else {
            // Triangle B: (v00, v11, v01)
            z00 + fy * (z01 - z00) + fx * (z11 - z01)
        };
        Some(z)
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        if point.z > self.max_z || point.z < self.bottom_z {
            return 0;
        }
        if let Some(surface_z) = self.triangle_height_at(point.x, point.y)
            && point.z <= surface_z
        {
            return CONTENTS_SOLID;
        }
        0
    }

    fn overlapping_cell_range(
        &self,
        bounds_mins: Vec3,
        bounds_maxs: Vec3,
    ) -> Option<(usize, usize, usize, usize)> {
        if bounds_maxs.x < self.min_x
            || bounds_mins.x > self.max_x
            || bounds_maxs.y < self.min_y
            || bounds_mins.y > self.max_y
            || bounds_maxs.z < self.bottom_z
            || bounds_mins.z > self.max_z
        {
            return None;
        }
        let max_cx = (self.width - 2) as f32;
        let max_cy = (self.height - 2) as f32;
        let cx0 = ((bounds_mins.x - self.min_x) * self.inv_cell_dx)
            .floor()
            .clamp(0.0, max_cx) as usize;
        let cx1 = ((bounds_maxs.x - self.min_x) * self.inv_cell_dx)
            .floor()
            .clamp(0.0, max_cx) as usize;
        let cy0 = ((bounds_mins.y - self.min_y) * self.inv_cell_dy)
            .floor()
            .clamp(0.0, max_cy) as usize;
        let cy1 = ((bounds_maxs.y - self.min_y) * self.inv_cell_dy)
            .floor()
            .clamp(0.0, max_cy) as usize;
        Some((cx0, cx1, cy0, cy1))
    }

    fn trace(&self, tw: &EgwTraceWork, trace: &mut TraceResult) {
        if (CONTENTS_SOLID & tw.brush_mask) == 0 || !tw.start.is_finite() || !tw.end.is_finite() {
            return;
        }
        if tw.bounds_maxs.x < self.min_x
            || tw.bounds_mins.x > self.max_x
            || tw.bounds_maxs.y < self.min_y
            || tw.bounds_mins.y > self.max_y
            || tw.bounds_maxs.z < self.bottom_z
            || tw.bounds_mins.z > self.max_z
        {
            return;
        }

        let prev_frac = trace.fraction;
        if let Some(top_idx) = self.mip_levels.len().checked_sub(1) {
            let top = &self.mip_levels[top_idx];
            self.trace_mip_region(top_idx, 0, top.cols, 0, top.rows, tw, trace);
        } else {
            self.trace_fine_region(0, self.width - 1, 0, self.height - 1, tw, trace);
        }
        if trace.fraction < prev_frac && self.has_per_layer_surface_flags() {
            let hit_x = tw.start.x + (tw.end.x - tw.start.x) * trace.fraction;
            let hit_y = tw.start.y + (tw.end.y - tw.start.y) * trace.fraction;
            trace.surface_flags = self.surface_flags_at_xy(hit_x, hit_y);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn trace_mip_region(
        &self,
        level_idx: usize,
        c0: usize,
        c1: usize,
        r0: usize,
        r1: usize,
        tw: &EgwTraceWork,
        trace: &mut TraceResult,
    ) {
        let level = &self.mip_levels[level_idx];
        let sub_cols = c1.saturating_sub(c0);
        let sub_rows = r1.saturating_sub(r0);
        if sub_cols == 0 || sub_rows == 0 {
            return;
        }

        let block_quads = level.block_quads;
        let block_quads_f = block_quads as f32;
        let blk_dx = self.cell_dx * block_quads_f;
        let blk_dy = self.cell_dy * block_quads_f;
        let inv_blk_dx = self.inv_cell_dx / block_quads_f;
        let inv_blk_dy = self.inv_cell_dy / block_quads_f;
        let origin_x = self.min_x + (c0 * block_quads) as f32 * self.cell_dx;
        let origin_y = self.min_y + (r0 * block_quads) as f32 * self.cell_dy;

        dda_traverse_2d(
            origin_x,
            origin_y,
            inv_blk_dx,
            inv_blk_dy,
            sub_cols,
            sub_rows,
            tw.start.x,
            tw.start.y,
            tw.end.x,
            tw.end.y,
            tw.half_ext.x,
            tw.half_ext.y,
            trace.fraction,
            |lc, lr| {
                let bc = c0 + lc;
                let br = r0 + lr;
                let block_max_z = level.max_z[br * level.cols + bc];
                if tw.bounds_mins.z > block_max_z {
                    return trace.fraction;
                }
                let bmin_x = self.min_x + (bc * block_quads) as f32 * self.cell_dx;
                let bmax_x = (bmin_x + blk_dx).min(self.max_x);
                let bmin_y = self.min_y + (br * block_quads) as f32 * self.cell_dy;
                let bmax_y = (bmin_y + blk_dy).min(self.max_y);
                let Some(min_z) =
                    ray_min_z_in_xy_box(tw, bmin_x, bmin_y, bmax_x, bmax_y, trace.fraction)
                else {
                    return trace.fraction;
                };
                if min_z > block_max_z {
                    return trace.fraction;
                }

                if level_idx == 0 {
                    let qc0 = bc * block_quads;
                    let qc1 = (qc0 + block_quads).min(self.width - 1);
                    let qr0 = br * block_quads;
                    let qr1 = (qr0 + block_quads).min(self.height - 1);
                    self.trace_fine_region(qc0, qc1, qr0, qr1, tw, trace);
                } else {
                    let child = &self.mip_levels[level_idx - 1];
                    let cc0 = bc * HF_MIP_FACTOR;
                    let cc1 = (cc0 + HF_MIP_FACTOR).min(child.cols);
                    let cr0 = br * HF_MIP_FACTOR;
                    let cr1 = (cr0 + HF_MIP_FACTOR).min(child.rows);
                    self.trace_mip_region(level_idx - 1, cc0, cc1, cr0, cr1, tw, trace);
                }

                if trace.fraction == 0.0 {
                    -1.0
                } else {
                    trace.fraction
                }
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn trace_fine_region(
        &self,
        qc0: usize,
        qc1: usize,
        qr0: usize,
        qr1: usize,
        tw: &EgwTraceWork,
        trace: &mut TraceResult,
    ) {
        let sub_cols = qc1.saturating_sub(qc0);
        let sub_rows = qr1.saturating_sub(qr0);
        if sub_cols == 0 || sub_rows == 0 {
            return;
        }
        let origin_x = self.min_x + (qc0 as f32) * self.cell_dx;
        let origin_y = self.min_y + (qr0 as f32) * self.cell_dy;

        dda_traverse_2d(
            origin_x,
            origin_y,
            self.inv_cell_dx,
            self.inv_cell_dy,
            sub_cols,
            sub_rows,
            tw.start.x,
            tw.start.y,
            tw.end.x,
            tw.end.y,
            tw.half_ext.x,
            tw.half_ext.y,
            trace.fraction,
            |lc, lr| {
                let cx = qc0 + lc;
                let cy = qr0 + lr;
                if self.is_cell_cutout(cx, cy) {
                    return trace.fraction;
                }
                let v00 = self.vertex(cx, cy);
                let v10 = self.vertex(cx + 1, cy);
                let v01 = self.vertex(cx, cy + 1);
                let v11 = self.vertex(cx + 1, cy + 1);

                let quad_max_z = v00.z.max(v10.z).max(v01.z).max(v11.z);
                if tw.bounds_mins.z > quad_max_z {
                    return trace.fraction;
                }

                let mut xy_planes = self.quad_xy_planes_a(v00, v11);
                trace_through_heightfield_triangle(
                    v00,
                    v10,
                    v11,
                    self.bottom_z,
                    self.surface_flags,
                    &xy_planes,
                    tw,
                    trace,
                );
                if trace.fraction == 0.0 {
                    return -1.0;
                }
                xy_planes[4] = self.diag_b_plane(xy_planes[4].dist);
                trace_through_heightfield_triangle(
                    v00,
                    v11,
                    v01,
                    self.bottom_z,
                    self.surface_flags,
                    &xy_planes,
                    tw,
                    trace,
                );
                if trace.fraction == 0.0 {
                    -1.0
                } else {
                    trace.fraction
                }
            },
        );
    }

    #[cfg(test)]
    fn trace_brute_force(&self, tw: &EgwTraceWork, trace: &mut TraceResult) {
        if (CONTENTS_SOLID & tw.brush_mask) == 0 {
            return;
        }
        let Some((cx0, cx1, cy0, cy1)) =
            self.overlapping_cell_range(tw.bounds_mins, tw.bounds_maxs)
        else {
            return;
        };

        let prev_frac = trace.fraction;
        for cy in cy0..=cy1 {
            for cx in cx0..=cx1 {
                if self.is_cell_cutout(cx, cy) {
                    continue;
                }
                let v00 = self.vertex(cx, cy);
                let v10 = self.vertex(cx + 1, cy);
                let v01 = self.vertex(cx, cy + 1);
                let v11 = self.vertex(cx + 1, cy + 1);

                let quad_max_z = v00.z.max(v10.z).max(v01.z).max(v11.z);
                if tw.bounds_mins.z > quad_max_z {
                    continue;
                }

                let mut xy_planes = self.quad_xy_planes_a(v00, v11);
                trace_through_heightfield_triangle(
                    v00,
                    v10,
                    v11,
                    self.bottom_z,
                    self.surface_flags,
                    &xy_planes,
                    tw,
                    trace,
                );
                if trace.fraction == 0.0 {
                    break;
                }
                xy_planes[4] = self.diag_b_plane(xy_planes[4].dist);
                trace_through_heightfield_triangle(
                    v00,
                    v11,
                    v01,
                    self.bottom_z,
                    self.surface_flags,
                    &xy_planes,
                    tw,
                    trace,
                );
                if trace.fraction == 0.0 {
                    break;
                }
            }
            if trace.fraction == 0.0 {
                break;
            }
        }
        if trace.fraction < prev_frac && self.has_per_layer_surface_flags() {
            let hit_x = tw.start.x + (tw.end.x - tw.start.x) * trace.fraction;
            let hit_y = tw.start.y + (tw.end.y - tw.start.y) * trace.fraction;
            trace.surface_flags = self.surface_flags_at_xy(hit_x, hit_y);
        }
    }

    fn position_test(&self, tw: &EgwTraceWork, trace: &mut TraceResult) {
        if (CONTENTS_SOLID & tw.brush_mask) == 0 {
            return;
        }
        let Some((cx0, cx1, cy0, cy1)) =
            self.overlapping_cell_range(tw.bounds_mins, tw.bounds_maxs)
        else {
            return;
        };

        for cy in cy0..=cy1 {
            for cx in cx0..=cx1 {
                if self.is_cell_cutout(cx, cy) {
                    continue;
                }
                let v00 = self.vertex(cx, cy);
                let v10 = self.vertex(cx + 1, cy);
                let v01 = self.vertex(cx, cy + 1);
                let v11 = self.vertex(cx + 1, cy + 1);

                let quad_max_z = v00.z.max(v10.z).max(v01.z).max(v11.z);
                if tw.bounds_mins.z > quad_max_z {
                    continue;
                }

                let mut xy_planes = self.quad_xy_planes_a(v00, v11);
                position_test_heightfield_triangle(
                    v00,
                    v10,
                    v11,
                    self.bottom_z,
                    &xy_planes,
                    tw,
                    trace,
                );
                if trace.all_solid {
                    return;
                }
                xy_planes[4] = self.diag_b_plane(xy_planes[4].dist);
                position_test_heightfield_triangle(
                    v00,
                    v11,
                    v01,
                    self.bottom_z,
                    &xy_planes,
                    tw,
                    trace,
                );
                if trace.all_solid {
                    return;
                }
            }
        }
    }
}

/// Uniform 2D XY spatial grid broadphase over static world brushes, heightfield tiles, and
/// embedded IBSP interior prefabs.
#[derive(Debug, Clone, Default)]
struct SpatialGrid2D {
    origin_x: f32,
    origin_y: f32,
    max_x: f32,
    max_y: f32,
    inv_cell_size: f32,
    cols: usize,
    rows: usize,
    brush_cells: Vec<Vec<u32>>,
    tile_cells: Vec<Vec<u16>>,
    prefab_cells: Vec<Vec<u32>>,
    unbounded_prefabs: Vec<u32>,
    has_rotated_prefabs: bool,
}

impl SpatialGrid2D {
    fn build(
        world_mins: Vec3,
        world_maxs: Vec3,
        brushes: &[EgwBrush],
        tiles: &[EgwHeightfieldCollider],
        prefabs: &[EgwBspPrefabCollider],
    ) -> Self {
        if brushes.is_empty() && tiles.is_empty() && prefabs.is_empty() {
            return Self::default();
        }

        let mut min_x = if world_mins.x.is_finite() {
            world_mins.x
        } else {
            f32::INFINITY
        };
        let mut min_y = if world_mins.y.is_finite() {
            world_mins.y
        } else {
            f32::INFINITY
        };
        let mut max_x = if world_maxs.x.is_finite() {
            world_maxs.x
        } else {
            f32::NEG_INFINITY
        };
        let mut max_y = if world_maxs.y.is_finite() {
            world_maxs.y
        } else {
            f32::NEG_INFINITY
        };

        for brush in brushes {
            min_x = min_x.min(brush.mins.x);
            min_y = min_y.min(brush.mins.y);
            max_x = max_x.max(brush.maxs.x);
            max_y = max_y.max(brush.maxs.y);
        }
        for tile in tiles {
            min_x = min_x.min(tile.min_x);
            min_y = min_y.min(tile.min_y);
            max_x = max_x.max(tile.max_x);
            max_y = max_y.max(tile.max_y);
        }
        for prefab in prefabs {
            if prefab.has_bounds {
                min_x = min_x.min(prefab.world_mins.x);
                min_y = min_y.min(prefab.world_mins.y);
                max_x = max_x.max(prefab.world_maxs.x);
                max_y = max_y.max(prefab.world_maxs.y);
            }
        }

        if !(min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite()) {
            let mut grid = Self::default();
            for (idx, prefab) in prefabs.iter().enumerate() {
                let Ok(idx_u32) = u32::try_from(idx) else {
                    break;
                };
                if prefab.is_rotated {
                    grid.has_rotated_prefabs = true;
                }
                grid.unbounded_prefabs.push(idx_u32);
            }
            return grid;
        }

        let span_x = (max_x - min_x).max(MIN_GRID_CELL_SIZE);
        let span_y = (max_y - min_y).max(MIN_GRID_CELL_SIZE);
        let cell_size = (span_x.max(span_y) / MAX_GRID_DIM as f32).max(MIN_GRID_CELL_SIZE);
        let inv_cell_size = 1.0 / cell_size;
        let cols = ((span_x * inv_cell_size).ceil() as usize).clamp(1, MAX_GRID_DIM);
        let rows = ((span_y * inv_cell_size).ceil() as usize).clamp(1, MAX_GRID_DIM);
        let cell_count = cols * rows;

        let mut grid = Self {
            origin_x: min_x,
            origin_y: min_y,
            max_x: min_x + cols as f32 * cell_size,
            max_y: min_y + rows as f32 * cell_size,
            inv_cell_size,
            cols,
            rows,
            brush_cells: vec![Vec::new(); cell_count],
            tile_cells: vec![Vec::new(); cell_count],
            prefab_cells: vec![Vec::new(); cell_count],
            unbounded_prefabs: Vec::new(),
            has_rotated_prefabs: false,
        };

        for (idx, brush) in brushes.iter().enumerate() {
            let Ok(idx_u32) = u32::try_from(idx) else {
                break;
            };
            if let Some((c0, c1, r0, r1)) =
                grid.cell_range(brush.mins.x, brush.mins.y, brush.maxs.x, brush.maxs.y)
            {
                for r in r0..=r1 {
                    let row_base = r * grid.cols;
                    for c in c0..=c1 {
                        grid.brush_cells[row_base + c].push(idx_u32);
                    }
                }
            }
        }

        for (idx, tile) in tiles.iter().enumerate() {
            let Ok(idx_u16) = u16::try_from(idx) else {
                break;
            };
            if let Some((c0, c1, r0, r1)) =
                grid.cell_range(tile.min_x, tile.min_y, tile.max_x, tile.max_y)
            {
                for r in r0..=r1 {
                    let row_base = r * grid.cols;
                    for c in c0..=c1 {
                        grid.tile_cells[row_base + c].push(idx_u16);
                    }
                }
            }
        }

        for (idx, prefab) in prefabs.iter().enumerate() {
            let Ok(idx_u32) = u32::try_from(idx) else {
                break;
            };
            grid.insert_prefab(idx_u32, prefab);
        }

        grid
    }

    fn insert_prefab(&mut self, idx: u32, prefab: &EgwBspPrefabCollider) {
        if prefab.is_rotated {
            self.has_rotated_prefabs = true;
        }
        if !prefab.has_bounds {
            self.unbounded_prefabs.push(idx);
            return;
        }
        if let Some((c0, c1, r0, r1)) = self.cell_range(
            prefab.world_mins.x,
            prefab.world_mins.y,
            prefab.world_maxs.x,
            prefab.world_maxs.y,
        ) {
            for r in r0..=r1 {
                let row_base = r * self.cols;
                for c in c0..=c1 {
                    self.prefab_cells[row_base + c].push(idx);
                }
            }
        } else {
            self.unbounded_prefabs.push(idx);
        }
    }

    #[inline]
    fn contains_prefab_bounds(&self, prefab: &EgwBspPrefabCollider) -> bool {
        !prefab.has_bounds
            || (self.cols > 0
                && self.rows > 0
                && prefab.world_mins.x >= self.origin_x
                && prefab.world_mins.y >= self.origin_y
                && prefab.world_maxs.x <= self.max_x
                && prefab.world_maxs.y <= self.max_y)
    }

    fn cell_range(
        &self,
        min_x: f32,
        min_y: f32,
        max_x: f32,
        max_y: f32,
    ) -> Option<(usize, usize, usize, usize)> {
        if self.cols == 0
            || self.rows == 0
            || !min_x.is_finite()
            || !min_y.is_finite()
            || !max_x.is_finite()
            || !max_y.is_finite()
            || max_x < self.origin_x
            || min_x > self.max_x
            || max_y < self.origin_y
            || min_y > self.max_y
        {
            return None;
        }
        let max_c = (self.cols - 1) as f32;
        let max_r = (self.rows - 1) as f32;
        let c0 = ((min_x - self.origin_x) * self.inv_cell_size)
            .floor()
            .clamp(0.0, max_c) as usize;
        let c1 = ((max_x - self.origin_x) * self.inv_cell_size)
            .floor()
            .clamp(0.0, max_c) as usize;
        let r0 = ((min_y - self.origin_y) * self.inv_cell_size)
            .floor()
            .clamp(0.0, max_r) as usize;
        let r1 = ((max_y - self.origin_y) * self.inv_cell_size)
            .floor()
            .clamp(0.0, max_r) as usize;
        Some((c0, c1, r0, r1))
    }

    fn point_cell(&self, px: f32, py: f32) -> Option<usize> {
        let (c0, _, r0, _) = self.cell_range(px, py, px, py)?;
        Some(r0 * self.cols + c0)
    }

    /// 2D Amanatides-Woo DDA traversal with swept-box expansion and early exit once
    /// `next_t > best_frac`.
    fn dda_traverse(
        &self,
        tw: &EgwTraceWork,
        half_ext: Vec3,
        best_frac: f32,
        mut visit_cell: impl FnMut(usize) -> f32,
    ) {
        if self.cols == 0 || self.rows == 0 || !tw.start.is_finite() || !tw.end.is_finite() {
            return;
        }
        let cols = self.cols;
        dda_traverse_2d(
            self.origin_x,
            self.origin_y,
            self.inv_cell_size,
            self.inv_cell_size,
            self.cols,
            self.rows,
            tw.start.x,
            tw.start.y,
            tw.end.x,
            tw.end.y,
            half_ext.x,
            half_ext.y,
            best_frac,
            |c, r| visit_cell(r * cols + c),
        );
    }
}

/// Portal area bounding box entry for point/box area lookups.
#[derive(Debug, Clone, Copy)]
struct EgwPortalVolume {
    area_id: i32,
    mins: Vec3,
    maxs: Vec3,
}

/// Sweep volume mode for [`EgwCollisionWorld`].
#[derive(Debug, Clone, Copy)]
enum SphereMode {
    Box,
    Capsule,
    Explicit(TraceSphere),
}

/// Per-trace working state mirroring [`crate::clipmap::TraceWork`].
struct EgwTraceWork {
    start: Vec3,
    end: Vec3,
    half_ext: Vec3,
    bounds_mins: Vec3,
    bounds_maxs: Vec3,
    offsets: [Vec3; 8],
    brush_mask: u32,
    sphere: Option<TraceSphere>,
}

impl EgwTraceWork {
    fn with_sphere(
        start: Vec3,
        end: Vec3,
        size_mins: Vec3,
        size_maxs: Vec3,
        brush_mask: u32,
        sphere: Option<TraceSphere>,
    ) -> Self {
        let mut offsets = [Vec3::ZERO; 8];
        for (bits, slot) in offsets.iter_mut().enumerate() {
            *slot = Vec3::new(
                if (bits & 1) != 0 {
                    size_maxs.x
                } else {
                    size_mins.x
                },
                if (bits & 2) != 0 {
                    size_maxs.y
                } else {
                    size_mins.y
                },
                if (bits & 4) != 0 {
                    size_maxs.z
                } else {
                    size_mins.z
                },
            );
        }

        let half_ext = if let Some(s) = sphere {
            s.offset.abs() + Vec3::splat(s.radius) + Vec3::ONE
        } else {
            size_mins.abs().max(size_maxs.abs()) + Vec3::ONE
        };
        let bounds_mins = start.min(end) - half_ext;
        let bounds_maxs = start.max(end) + half_ext;

        Self {
            start,
            end,
            half_ext,
            bounds_mins,
            bounds_maxs,
            offsets,
            brush_mask,
            sphere,
        }
    }

    #[inline]
    fn clip_plane(&self, plane: &ClipPlane) -> (f32, Vec3, Vec3) {
        if let Some(s) = self.sphere {
            let dist = plane.dist + s.radius;
            let t = plane.normal.dot(s.offset);
            if t > 0.0 {
                (dist, self.start - s.offset, self.end - s.offset)
            } else {
                (dist, self.start + s.offset, self.end + s.offset)
            }
        } else {
            let dist = plane.dist - self.offsets[(plane.signbits & 7) as usize].dot(plane.normal);
            (dist, self.start, self.end)
        }
    }
}

/// Thread-local monotonic checkcount table avoiding per-trace visited-set allocations.
struct EgwCheckCounts {
    brush_marks: Vec<u32>,
    tile_marks: Vec<u32>,
    prefab_marks: Vec<u32>,
    checkcount: u32,
}

impl EgwCheckCounts {
    const fn new() -> Self {
        Self {
            brush_marks: Vec::new(),
            tile_marks: Vec::new(),
            prefab_marks: Vec::new(),
            checkcount: 0,
        }
    }

    #[inline]
    fn begin_trace(&mut self, num_brushes: usize, num_tiles: usize, num_prefabs: usize) -> u32 {
        self.checkcount = self.checkcount.wrapping_add(1);
        if self.checkcount == 0 {
            self.brush_marks.fill(0);
            self.tile_marks.fill(0);
            self.prefab_marks.fill(0);
            self.checkcount = 1;
        }
        if self.brush_marks.len() < num_brushes {
            self.brush_marks.resize(num_brushes, 0);
        }
        if self.tile_marks.len() < num_tiles {
            self.tile_marks.resize(num_tiles, 0);
        }
        if self.prefab_marks.len() < num_prefabs {
            self.prefab_marks.resize(num_prefabs, 0);
        }
        self.checkcount
    }

    #[inline]
    fn mark_brush(&mut self, idx: usize, checkcount: u32) -> bool {
        let slot = &mut self.brush_marks[idx];
        if *slot == checkcount {
            return false;
        }
        *slot = checkcount;
        true
    }

    #[inline]
    fn mark_tile(&mut self, idx: usize, checkcount: u32) -> bool {
        let slot = &mut self.tile_marks[idx];
        if *slot == checkcount {
            return false;
        }
        *slot = checkcount;
        true
    }

    #[inline]
    fn mark_prefab(&mut self, idx: usize, checkcount: u32) -> bool {
        let slot = &mut self.prefab_marks[idx];
        if *slot == checkcount {
            return false;
        }
        *slot = checkcount;
        true
    }
}

thread_local! {
    static EGW_CHECK_COUNTS: RefCell<EgwCheckCounts> =
        const { RefCell::new(EgwCheckCounts::new()) };
}

/// Loop-invariant sweep parameters hoisted outside prefab broadphase and trace loops.
struct PrefabSweepQuery {
    start: Vec3,
    end: Vec3,
    delta: Vec3,
    mins: Vec3,
    maxs: Vec3,
    start_c: Vec3,
    axial_ext: Vec3,
    rotated_ext: Vec3,
    content_mask: u32,
    capsule: bool,
    cur_frac: f32,
    cur_end: Vec3,
    axial_mins: Vec3,
    axial_maxs: Vec3,
    rotated_mins: Vec3,
    rotated_maxs: Vec3,
}

impl PrefabSweepQuery {
    fn new(
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
        capsule: bool,
    ) -> Self {
        let offset = (mins + maxs) * 0.5;
        let sym_mins = mins - offset;
        let sym_maxs = maxs - offset;
        let abs_ext = sym_mins.abs().max(sym_maxs.abs());
        let mut axial_ext = abs_ext;
        let mut rotated_ext = Vec3::splat(abs_ext.length());
        if capsule {
            let s = TraceSphere::from_symmetric_size(sym_maxs);
            let cap_ext = Vec3::new(s.radius, s.radius, s.half_height);
            axial_ext = axial_ext.max(cap_ext);
            rotated_ext = rotated_ext.max(cap_ext);
        }
        let pad = Vec3::splat(1.0 + RADIUS_EPSILON);
        axial_ext += pad;
        rotated_ext += pad;

        let start_c = start + offset;
        let end_c = end + offset;
        let seg_min = start_c.min(end_c);
        let seg_max = start_c.max(end_c);
        Self {
            start,
            end,
            delta: end - start,
            mins,
            maxs,
            start_c,
            axial_ext,
            rotated_ext,
            content_mask,
            capsule,
            cur_frac: 1.0,
            cur_end: end,
            axial_mins: seg_min - axial_ext,
            axial_maxs: seg_max + axial_ext,
            rotated_mins: seg_min - rotated_ext,
            rotated_maxs: seg_max + rotated_ext,
        }
    }

    #[inline]
    fn tighten(&mut self, frac: f32) {
        if frac >= self.cur_frac {
            return;
        }
        self.cur_frac = frac;
        self.cur_end = self.start + self.delta * frac;
        let end_c = self.start_c + self.delta * frac;
        let seg_min = self.start_c.min(end_c);
        let seg_max = self.start_c.max(end_c);
        self.axial_mins = seg_min - self.axial_ext;
        self.axial_maxs = seg_max + self.axial_ext;
        self.rotated_mins = seg_min - self.rotated_ext;
        self.rotated_maxs = seg_max + self.rotated_ext;
    }

    #[inline]
    fn dda_half_ext(&self, has_rotated: bool) -> Vec3 {
        if has_rotated {
            self.rotated_ext
        } else {
            self.axial_ext
        }
    }
}

/// Embedded IBSP v47 interior prefab placed inside an [`EgwCollisionWorld`] (#52).
///
/// Transforms world-space traces and `point_contents` queries into the prefab's local frame
/// (inverse origin + inverse `angles_deg` rotation), evaluates [`IbspCollisionWorld`], and
/// transforms hit `end_pos` and `plane_normal` back to world space.
#[derive(Debug, Clone)]
pub struct EgwBspPrefabCollider {
    /// World-space Z-up placement origin.
    pub origin: Vec3,
    /// Euler orientation `[pitch, yaw, roll]` in degrees.
    pub angles_deg: Vec3,
    /// Portal area ID assigned to this interior (`-1` if unassigned).
    pub portal_area: i32,
    /// Compiled IBSP collision world for the prefab's local geometry.
    pub world: Arc<IbspCollisionWorld>,
    world_mins: Vec3,
    world_maxs: Vec3,
    has_bounds: bool,
    is_rotated: bool,
}

impl EgwBspPrefabCollider {
    /// Construct a placed IBSP prefab collider at `origin` and `angles_deg`.
    #[must_use]
    pub fn new(
        origin: Vec3,
        angles_deg: Vec3,
        portal_area: i32,
        world: impl Into<Arc<IbspCollisionWorld>>,
    ) -> Self {
        let world = world.into();
        let (world_mins, world_maxs, has_bounds) =
            compute_prefab_world_bounds(&world, origin, angles_deg);
        Self {
            origin,
            angles_deg,
            portal_area,
            world,
            world_mins,
            world_maxs,
            has_bounds,
            is_rotated: angles_deg != Vec3::ZERO,
        }
    }

    /// Construct a placed IBSP prefab collider from an [`EgwBspPrefab`] manifest entry.
    #[must_use]
    pub fn from_prefab(prefab: &EgwBspPrefab, world: impl Into<Arc<IbspCollisionWorld>>) -> Self {
        Self::new(
            Vec3::from_array(prefab.origin),
            Vec3::from_array(prefab.angles_deg),
            prefab.portal_area,
            world,
        )
    }

    /// Conservative world-space AABB of this prefab, if its IBSP `*0` bounds are valid.
    #[must_use]
    pub fn world_bounds(&self) -> Option<(Vec3, Vec3)> {
        self.has_bounds
            .then_some((self.world_mins, self.world_maxs))
    }

    /// Trace an axial box or capsule in world space against this transformed IBSP prefab.
    #[must_use]
    pub fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult {
        if content_mask == 0 {
            return TraceResult::clear(end);
        }
        let query = PrefabSweepQuery::new(start, end, mins, maxs, content_mask, capsule);
        self.trace_with_query(&query)
            .unwrap_or_else(|| TraceResult::clear(end))
    }

    fn trace_with_query(&self, query: &PrefabSweepQuery) -> Option<TraceResult> {
        if self.has_bounds {
            let (trace_mins, trace_maxs) = if self.is_rotated {
                (query.rotated_mins, query.rotated_maxs)
            } else {
                (query.axial_mins, query.axial_maxs)
            };
            if trace_maxs.x < self.world_mins.x
                || trace_mins.x > self.world_maxs.x
                || trace_maxs.y < self.world_mins.y
                || trace_mins.y > self.world_maxs.y
                || trace_maxs.z < self.world_mins.z
                || trace_mins.z > self.world_maxs.z
            {
                return None;
            }
        }
        let mut candidate = self.trace_world_segment(
            query.start,
            query.cur_end,
            query.mins,
            query.maxs,
            query.content_mask,
            query.capsule,
        );
        if query.cur_frac < 1.0 {
            if candidate.all_solid {
                // Verify against the full segment in case the mover started inside this prefab
                // and would have exited between `cur_frac` and `1.0`.
                candidate = self.trace_world_segment(
                    query.start,
                    query.end,
                    query.mins,
                    query.maxs,
                    query.content_mask,
                    query.capsule,
                );
            } else if candidate.fraction < 1.0 {
                candidate.fraction *= query.cur_frac;
            }
        }
        Some(candidate)
    }

    #[inline]
    fn trace_world_segment(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult {
        if capsule {
            self.world.transformed_capsule_trace(
                start,
                end,
                mins,
                maxs,
                0,
                content_mask,
                self.origin,
                self.angles_deg,
            )
        } else {
            self.world.transformed_box_trace(
                start,
                end,
                mins,
                maxs,
                0,
                content_mask,
                self.origin,
                self.angles_deg,
            )
        }
    }

    /// Combined `CONTENTS_*` flags at world-space `point` inside this transformed IBSP prefab.
    #[must_use]
    pub fn point_contents(&self, point: Vec3) -> u32 {
        if self.has_bounds
            && (point.x < self.world_mins.x
                || point.x > self.world_maxs.x
                || point.y < self.world_mins.y
                || point.y > self.world_maxs.y
                || point.z < self.world_mins.z
                || point.z > self.world_maxs.z)
        {
            return 0;
        }
        self.world
            .transformed_point_contents(point, 0, self.origin, self.angles_deg)
    }
}

fn compute_prefab_world_bounds(
    world: &IbspCollisionWorld,
    origin: Vec3,
    angles_deg: Vec3,
) -> (Vec3, Vec3, bool) {
    let Some((raw_mins, raw_maxs)) = world.inline_model_bounds(0) else {
        return (Vec3::ZERO, Vec3::ZERO, false);
    };
    if !origin.is_finite()
        || !angles_deg.is_finite()
        || !raw_mins.is_finite()
        || !raw_maxs.is_finite()
    {
        return (Vec3::ZERO, Vec3::ZERO, false);
    }
    let lo = raw_mins.min(raw_maxs);
    let hi = raw_mins.max(raw_maxs);
    if angles_deg == Vec3::ZERO {
        return (origin + lo, origin + hi, true);
    }
    let (fwd, right, up) = angle_vectors(angles_deg);
    let left = -right;
    let mut wmin = Vec3::splat(f32::INFINITY);
    let mut wmax = Vec3::splat(f32::NEG_INFINITY);
    for sx in [lo.x, hi.x] {
        for sy in [lo.y, hi.y] {
            for sz in [lo.z, hi.z] {
                let corner = origin + fwd * sx + left * sy + up * sz;
                wmin = wmin.min(corner);
                wmax = wmax.max(corner);
            }
        }
    }
    (wmin, wmax, true)
}

/// Merge a prefab candidate trace into `trace` and tighten `query`.
/// Returns `true` when tracing can abort immediately (`all_solid` or `fraction == 0.0`).
#[inline]
fn merge_prefab_candidate(
    mut candidate: TraceResult,
    trace: &mut TraceResult,
    query: &mut PrefabSweepQuery,
) -> bool {
    if candidate.all_solid {
        candidate.start_solid = true;
        candidate.entity_num = ENTITYNUM_WORLD;
        *trace = candidate;
        return true;
    }
    if candidate.start_solid {
        trace.start_solid = true;
    }
    if candidate.fraction < trace.fraction {
        let old_start_solid = trace.start_solid;
        candidate.entity_num = ENTITYNUM_WORLD;
        *trace = candidate;
        trace.start_solid |= old_start_solid;
        if trace.fraction == 0.0 {
            return true;
        }
        query.tighten(trace.fraction);
    }
    false
}

/// Concrete ETGold World (`.egw`) [`CollisionWorld`] and [`PmoveWorld`] implementation.
///
/// Combines convex world collision brushes, Z-up heightfield terrain tiles, a uniform 2D XY
/// spatial grid broadphase, inline brush submodels (`*1..`), reference-counted area-portal
/// flood fill, and linked dynamic entities.
#[derive(Debug, Clone)]
pub struct EgwCollisionWorld {
    world_mins: Vec3,
    world_maxs: Vec3,
    brushes: Vec<EgwBrush>,
    heightfields: Vec<EgwHeightfieldCollider>,
    bsp_prefabs: Vec<EgwBspPrefabCollider>,
    grid: SpatialGrid2D,
    models: Vec<EgwClipModel>,
    portal_areas: Vec<EgwPortalVolume>,
    num_areas: usize,
    area_portals: Vec<i32>,
    area_flood_num: Vec<i32>,
    entity_string: String,
    entities: LinkedEntityIndex,
}

impl EgwCollisionWorld {
    /// Construct an empty [`EgwCollisionWorld`] with no geometry, tiles, portal areas, or entities.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            world_mins: Vec3::splat(f32::INFINITY),
            world_maxs: Vec3::splat(f32::NEG_INFINITY),
            brushes: Vec::new(),
            heightfields: Vec::new(),
            bsp_prefabs: Vec::new(),
            grid: SpatialGrid2D::default(),
            models: Vec::new(),
            portal_areas: Vec::new(),
            num_areas: 0,
            area_portals: Vec::new(),
            area_flood_num: Vec::new(),
            entity_string: String::new(),
            entities: LinkedEntityIndex::new(),
        }
    }

    /// Build an [`EgwCollisionWorld`] from a parsed [`EgwManifest`] and its decoded heightfield
    /// tiles.
    #[must_use]
    pub fn from_manifest(manifest: &EgwManifest, tile_data: Vec<EgwHeightfieldData>) -> Self {
        let world_mins = Vec3::from_array(manifest.world_mins);
        let world_maxs = Vec3::from_array(manifest.world_maxs);

        let brushes: Vec<EgwBrush> = manifest
            .collision_brushes
            .iter()
            .map(EgwBrush::from_manifest)
            .collect();

        let heightfields: Vec<EgwHeightfieldCollider> = tile_data
            .into_iter()
            .filter_map(|entry| {
                let layer_flags = manifest.resolve_tile_layer_surface_flags(&entry.tile);
                EgwHeightfieldCollider::from_entry_with_layer_flags(entry, layer_flags)
            })
            .collect();

        let grid = SpatialGrid2D::build(world_mins, world_maxs, &brushes, &heightfields, &[]);

        let mut models = Vec::with_capacity(1 + manifest.inline_models.len());
        models.push(EgwClipModel::new(world_mins, world_maxs, Vec::new()));
        for inline in &manifest.inline_models {
            let lo = Vec3::from_array(inline.mins);
            let hi = Vec3::from_array(inline.maxs);
            let sub_brushes = inline.brushes.iter().map(EgwBrush::from_manifest).collect();
            models.push(EgwClipModel::new(lo.min(hi), lo.max(hi), sub_brushes));
        }

        let mut portal_areas = Vec::with_capacity(manifest.portal_areas.len());
        let mut num_areas = 0_usize;
        for area in &manifest.portal_areas {
            if let Ok(a_idx) = usize::try_from(area.area_id)
                && a_idx < MAX_AREA_PORTALS
            {
                num_areas = num_areas.max(a_idx + 1);
                let lo = Vec3::from_array(area.mins);
                let hi = Vec3::from_array(area.maxs);
                portal_areas.push(EgwPortalVolume {
                    area_id: area.area_id,
                    mins: lo.min(hi),
                    maxs: lo.max(hi),
                });
            }
        }
        num_areas = num_areas.min(MAX_AREA_PORTALS);

        let mut area_portals = vec![0_i32; num_areas * num_areas];
        let mut initial_pairs: BTreeSet<(usize, usize)> = BTreeSet::new();
        for area in &manifest.portal_areas {
            let Ok(a1) = usize::try_from(area.area_id) else {
                continue;
            };
            if a1 >= num_areas {
                continue;
            }
            for &connected in &area.connected_areas {
                let Ok(a2) = usize::try_from(connected) else {
                    continue;
                };
                if a2 >= num_areas || a1 == a2 {
                    continue;
                }
                let pair = (a1.min(a2), a1.max(a2));
                if initial_pairs.insert(pair) {
                    area_portals[a1 * num_areas + a2] = 1;
                    area_portals[a2 * num_areas + a1] = 1;
                }
            }
        }

        let mut world = Self {
            world_mins,
            world_maxs,
            brushes,
            heightfields,
            bsp_prefabs: Vec::new(),
            grid,
            models,
            portal_areas,
            num_areas,
            area_portals,
            area_flood_num: vec![0_i32; num_areas],
            entity_string: manifest.entity_string.clone(),
            entities: LinkedEntityIndex::new(),
        };
        world.flood_area_connections();
        world
    }

    /// Attach or replace the per-cell dominant splat-layer grid on heightfield tile `tile_index`
    /// (#153). Returns `false` if `tile_index` is out of range.
    pub fn set_tile_splat_layers(
        &mut self,
        tile_index: usize,
        splat_layers: EgwTileSplatLayers,
    ) -> bool {
        let Some(tile) = self.heightfields.get_mut(tile_index) else {
            return false;
        };
        tile.splat_layers = Some(splat_layers);
        true
    }

    /// Attach or replace the per-cell heightfield cutout mask (`ECM1`) on heightfield tile
    /// `tile_index`, rebuilding its coarse `max_z` mip-pyramid (#154). Returns `false` if
    /// `tile_index` is out of range.
    pub fn set_tile_cutout_mask(
        &mut self,
        tile_index: usize,
        cutout_mask: Option<EgwHeightfieldCutoutMask>,
    ) -> bool {
        let Some(tile) = self.heightfields.get_mut(tile_index) else {
            return false;
        };
        tile.cutout_mask = cutout_mask.filter(|m| !m.is_empty());
        tile.mip_levels = build_max_z_pyramid(
            tile.width,
            tile.height,
            &tile.data,
            tile.cutout_mask.as_ref(),
        );
        true
    }

    /// O(1) lookup of terrain `SURF_*` flags at Z-up world coordinates `(px, py)` (#153).
    ///
    /// Returns `None` if `(px, py)` does not lie within any solid (non-cutout) heightfield tile.
    #[must_use]
    pub fn terrain_surface_flags_at(&self, px: f32, py: f32) -> Option<u32> {
        let cell_idx = self.grid.point_cell(px, py)?;
        for &raw_t in &self.grid.tile_cells[cell_idx] {
            if let Some(tile) = self.heightfields.get(raw_t as usize)
                && (tile.min_x..=tile.max_x).contains(&px)
                && (tile.min_y..=tile.max_y).contains(&py)
                && !tile.is_xy_cutout(px, py)
            {
                return Some(tile.surface_flags_at_xy(px, py));
            }
        }
        None
    }

    /// Attach a placed IBSP interior prefab collider to this world (#52).
    pub fn add_bsp_prefab(&mut self, prefab: EgwBspPrefabCollider) {
        let idx = self.bsp_prefabs.len();
        let fits_existing = self.grid.contains_prefab_bounds(&prefab);
        self.bsp_prefabs.push(prefab);
        if fits_existing {
            if let Ok(idx_u32) = u32::try_from(idx) {
                self.grid.insert_prefab(idx_u32, &self.bsp_prefabs[idx]);
            }
        } else {
            self.grid = SpatialGrid2D::build(
                self.world_mins,
                self.world_maxs,
                &self.brushes,
                &self.heightfields,
                &self.bsp_prefabs,
            );
        }
    }

    /// Attach placed IBSP interior prefab colliders to this world (#52).
    #[must_use]
    pub fn with_bsp_prefabs(
        mut self,
        prefabs: impl IntoIterator<Item = EgwBspPrefabCollider>,
    ) -> Self {
        let start_idx = self.bsp_prefabs.len();
        self.bsp_prefabs.extend(prefabs);
        if start_idx == self.bsp_prefabs.len() {
            return self;
        }
        let all_fit = self.bsp_prefabs[start_idx..]
            .iter()
            .all(|prefab| self.grid.contains_prefab_bounds(prefab));
        if all_fit {
            for (offset, prefab) in self.bsp_prefabs[start_idx..].iter().enumerate() {
                if let Ok(idx_u32) = u32::try_from(start_idx + offset) {
                    self.grid.insert_prefab(idx_u32, prefab);
                }
            }
        } else {
            self.grid = SpatialGrid2D::build(
                self.world_mins,
                self.world_maxs,
                &self.brushes,
                &self.heightfields,
                &self.bsp_prefabs,
            );
        }
        self
    }

    /// Conservative world-space broadphase AABB status for `model_idx` placed at `origin` with
    /// Euler angles `angles_deg`, using precomputed model bounds/radius with no per-query `sqrt`.
    #[inline]
    #[must_use]
    pub(crate) fn model_conservative_world_bounds(
        &self,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> ModelWorldBounds {
        match self.models.get(model_idx) {
            Some(model) if model_idx > 0 && model.brushes.is_empty() => ModelWorldBounds::Missing,
            Some(model) if model.bounds_valid => {
                let (wmin, wmax) = model.conservative_world_bounds(origin, angles_deg);
                ModelWorldBounds::Bounds(wmin, wmax)
            }
            Some(_) => ModelWorldBounds::Unbounded,
            None if model_idx > 0 => ModelWorldBounds::Missing,
            None => ModelWorldBounds::Unbounded,
        }
    }

    /// Transformed box/capsule trace with caller-controlled broadphase check (used by
    /// [`ClipMap::transformed_trace_unchecked_bounds`]).
    #[allow(clippy::too_many_arguments)]
    #[inline]
    #[must_use]
    pub(crate) fn transformed_trace_with_broadphase(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
        capsule: bool,
        check_broadphase: bool,
    ) -> TraceResult {
        self.transformed_trace_internal(
            start,
            end,
            mins,
            maxs,
            model_idx,
            content_mask,
            origin,
            angles_deg,
            capsule,
            check_broadphase,
        )
    }

    /// Transformed `point_contents` when the caller has already verified the model's broadphase
    /// AABB via [`Self::model_conservative_world_bounds`].
    #[inline]
    #[must_use]
    pub(crate) fn transformed_point_contents_unchecked_bounds(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> u32 {
        let rel = point - origin;
        let local = if angles_deg != Vec3::ZERO {
            let (fwd, right, up) = angle_vectors(angles_deg);
            let left = -right;
            Vec3::new(rel.dot(fwd), rel.dot(left), rel.dot(up))
        } else {
            rel
        };
        self.point_contents_internal(local, model_idx)
    }

    /// Number of embedded IBSP interior prefab colliders attached to this world.
    #[must_use]
    pub fn bsp_prefab_count(&self) -> usize {
        self.bsp_prefabs.len()
    }

    /// Number of static world convex collision brushes.
    #[must_use]
    pub fn brush_count(&self) -> usize {
        self.brushes.len()
    }

    /// Number of active terrain heightfield tile colliders.
    #[must_use]
    pub fn heightfield_count(&self) -> usize {
        self.heightfields.len()
    }

    /// Look up a currently linked dynamic entity by entity number.
    #[must_use]
    pub fn linked_entity(&self, entity_num: i32) -> Option<&LinkedEntity> {
        self.entities.get(entity_num)
    }

    /// Recompute connected area components via iterative flood fill (`CM_FloodAreaConnections`).
    fn flood_area_connections(&mut self) {
        self.area_flood_num.fill(0);
        let mut flood_num = 0_i32;
        let mut stack: Vec<usize> = Vec::with_capacity(self.num_areas.min(64));

        for start in 0..self.num_areas {
            if self.area_flood_num[start] != 0 {
                continue;
            }
            flood_num += 1;
            self.area_flood_num[start] = flood_num;
            stack.clear();
            stack.push(start);

            while let Some(area) = stack.pop() {
                let row_start = area * self.num_areas;
                let row = &self.area_portals[row_start..row_start + self.num_areas];
                for (neighbor, &portal_count) in row.iter().enumerate() {
                    if portal_count > 0 && self.area_flood_num[neighbor] == 0 {
                        self.area_flood_num[neighbor] = flood_num;
                        stack.push(neighbor);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn trace_internal(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        sphere_mode: SphereMode,
    ) -> TraceResult {
        let mut trace = TraceResult::clear(end);
        if content_mask == 0 {
            return trace;
        }

        let offset = (mins + maxs) * 0.5;
        let size_mins = mins - offset;
        let size_maxs = maxs - offset;
        let tw_start = start + offset;
        let tw_end = end + offset;
        let sphere = match sphere_mode {
            SphereMode::Box => None,
            SphereMode::Capsule => Some(TraceSphere::from_symmetric_size(size_maxs)),
            SphereMode::Explicit(s) => Some(s),
        };
        let tw =
            EgwTraceWork::with_sphere(tw_start, tw_end, size_mins, size_maxs, content_mask, sphere);
        let is_position_test = start == end;

        if model_idx > 0 {
            let Some(model) = self.models.get(model_idx) else {
                return trace;
            };
            for brush in &model.brushes {
                if (brush.contents & tw.brush_mask) == 0 {
                    continue;
                }
                if is_position_test {
                    test_box_in_brush(brush, &tw, &mut trace);
                    if trace.all_solid {
                        break;
                    }
                } else {
                    trace_through_brush(brush, &tw, &mut trace);
                    if trace.fraction == 0.0 {
                        break;
                    }
                }
            }
        } else {
            let mut prefab_query = (!self.bsp_prefabs.is_empty()).then(|| {
                let capsule = !matches!(sphere_mode, SphereMode::Box);
                PrefabSweepQuery::new(start, end, mins, maxs, content_mask, capsule)
            });

            if is_position_test {
                let (qmin, qmax) = if let Some(pq) = &prefab_query {
                    if self.grid.has_rotated_prefabs {
                        (
                            tw.bounds_mins.min(pq.rotated_mins),
                            tw.bounds_maxs.max(pq.rotated_maxs),
                        )
                    } else {
                        (
                            tw.bounds_mins.min(pq.axial_mins),
                            tw.bounds_maxs.max(pq.axial_maxs),
                        )
                    }
                } else {
                    (tw.bounds_mins, tw.bounds_maxs)
                };
                if let Some((c0, c1, r0, r1)) = self.grid.cell_range(qmin.x, qmin.y, qmax.x, qmax.y)
                {
                    EGW_CHECK_COUNTS.with_borrow_mut(|checks| {
                        let cc = checks.begin_trace(
                            self.brushes.len(),
                            self.heightfields.len(),
                            self.bsp_prefabs.len(),
                        );
                        'cells: for r in r0..=r1 {
                            let row_base = r * self.grid.cols;
                            for c in c0..=c1 {
                                let cell_idx = row_base + c;
                                for &raw_b in &self.grid.brush_cells[cell_idx] {
                                    let b_idx = raw_b as usize;
                                    let Some(brush) = self.brushes.get(b_idx) else {
                                        continue;
                                    };
                                    if (brush.contents & tw.brush_mask) == 0
                                        || !checks.mark_brush(b_idx, cc)
                                    {
                                        continue;
                                    }
                                    test_box_in_brush(brush, &tw, &mut trace);
                                    if trace.all_solid {
                                        break 'cells;
                                    }
                                }

                                if (CONTENTS_SOLID & tw.brush_mask) != 0 {
                                    for &raw_t in &self.grid.tile_cells[cell_idx] {
                                        let t_idx = raw_t as usize;
                                        let Some(tile) = self.heightfields.get(t_idx) else {
                                            continue;
                                        };
                                        if !checks.mark_tile(t_idx, cc) {
                                            continue;
                                        }
                                        tile.position_test(&tw, &mut trace);
                                        if trace.all_solid {
                                            break 'cells;
                                        }
                                    }
                                }

                                if let Some(pq) = &mut prefab_query {
                                    for &raw_p in &self.grid.prefab_cells[cell_idx] {
                                        let p_idx = raw_p as usize;
                                        let Some(prefab) = self.bsp_prefabs.get(p_idx) else {
                                            continue;
                                        };
                                        if !checks.mark_prefab(p_idx, cc) {
                                            continue;
                                        }
                                        if let Some(candidate) = prefab.trace_with_query(pq)
                                            && merge_prefab_candidate(candidate, &mut trace, pq)
                                        {
                                            break 'cells;
                                        }
                                    }
                                }
                            }
                        }
                    });
                }
            } else if self.grid.cols > 0 && self.grid.rows > 0 {
                let dda_half_ext = prefab_query.as_ref().map_or(tw.half_ext, |pq| {
                    tw.half_ext
                        .max(pq.dda_half_ext(self.grid.has_rotated_prefabs))
                });
                EGW_CHECK_COUNTS.with_borrow_mut(|checks| {
                    let cc = checks.begin_trace(
                        self.brushes.len(),
                        self.heightfields.len(),
                        self.bsp_prefabs.len(),
                    );
                    self.grid
                        .dda_traverse(&tw, dda_half_ext, trace.fraction, |cell_idx| {
                            for &raw_b in &self.grid.brush_cells[cell_idx] {
                                let b_idx = raw_b as usize;
                                let Some(brush) = self.brushes.get(b_idx) else {
                                    continue;
                                };
                                if (brush.contents & tw.brush_mask) == 0
                                    || !checks.mark_brush(b_idx, cc)
                                {
                                    continue;
                                }
                                let old_frac = trace.fraction;
                                trace_through_brush(brush, &tw, &mut trace);
                                if trace.fraction == 0.0 {
                                    return -1.0;
                                }
                                if trace.fraction < old_frac
                                    && let Some(pq) = &mut prefab_query
                                {
                                    pq.tighten(trace.fraction);
                                }
                            }

                            if (CONTENTS_SOLID & tw.brush_mask) != 0 {
                                for &raw_t in &self.grid.tile_cells[cell_idx] {
                                    let t_idx = raw_t as usize;
                                    let Some(tile) = self.heightfields.get(t_idx) else {
                                        continue;
                                    };
                                    if !checks.mark_tile(t_idx, cc) {
                                        continue;
                                    }
                                    let old_frac = trace.fraction;
                                    tile.trace(&tw, &mut trace);
                                    if trace.fraction == 0.0 {
                                        return -1.0;
                                    }
                                    if trace.fraction < old_frac
                                        && let Some(pq) = &mut prefab_query
                                    {
                                        pq.tighten(trace.fraction);
                                    }
                                }
                            }

                            if let Some(pq) = &mut prefab_query {
                                for &raw_p in &self.grid.prefab_cells[cell_idx] {
                                    let p_idx = raw_p as usize;
                                    let Some(prefab) = self.bsp_prefabs.get(p_idx) else {
                                        continue;
                                    };
                                    if !checks.mark_prefab(p_idx, cc) {
                                        continue;
                                    }
                                    if let Some(candidate) = prefab.trace_with_query(pq)
                                        && merge_prefab_candidate(candidate, &mut trace, pq)
                                    {
                                        return -1.0;
                                    }
                                }
                            }

                            trace.fraction
                        });
                });
            }

            if !self.grid.unbounded_prefabs.is_empty()
                && !trace.all_solid
                && trace.fraction > 0.0
                && let Some(pq) = &mut prefab_query
            {
                pq.tighten(trace.fraction);
                for &raw_p in &self.grid.unbounded_prefabs {
                    let Some(prefab) = self.bsp_prefabs.get(raw_p as usize) else {
                        continue;
                    };
                    if let Some(candidate) = prefab.trace_with_query(pq)
                        && merge_prefab_candidate(candidate, &mut trace, pq)
                    {
                        break;
                    }
                }
            }
        }

        if trace.fraction == 1.0 {
            trace.end_pos = end;
        } else {
            trace.end_pos = start + (end - start) * trace.fraction;
            trace.entity_num = ENTITYNUM_WORLD;
        }

        trace
    }

    #[allow(clippy::too_many_arguments)]
    fn transformed_trace_internal(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
        capsule: bool,
        check_broadphase: bool,
    ) -> TraceResult {
        if content_mask == 0 {
            return TraceResult::clear(end);
        }

        let offset = (mins + maxs) * 0.5;
        let sym_mins = mins - offset;
        let sym_maxs = maxs - offset;
        let rotated = angles_deg != Vec3::ZERO;

        if check_broadphase && model_idx > 0 {
            let Some(model) = self.models.get(model_idx) else {
                return TraceResult::clear(end);
            };
            if model.brushes.is_empty() {
                return TraceResult::clear(end);
            }
            if model.bounds_valid {
                let (model_wmins, model_wmaxs) =
                    model.conservative_world_bounds(origin, angles_deg);
                let start_c = start + offset;
                let end_c = end + offset;
                let pad = Vec3::splat(1.0 + RADIUS_EPSILON);
                let trace_ext = if rotated {
                    Vec3::splat(sym_mins.abs().max(sym_maxs.abs()).length()) + pad
                } else {
                    let mut ext = sym_mins.abs().max(sym_maxs.abs());
                    if capsule {
                        let s = TraceSphere::from_symmetric_size(sym_maxs);
                        ext = ext.max(Vec3::new(s.radius, s.radius, s.half_height));
                    }
                    ext + pad
                };
                let trace_mins = start_c.min(end_c) - trace_ext;
                let trace_maxs = start_c.max(end_c) + trace_ext;
                if trace_maxs.x < model_wmins.x
                    || trace_mins.x > model_wmaxs.x
                    || trace_maxs.y < model_wmins.y
                    || trace_mins.y > model_wmaxs.y
                    || trace_maxs.z < model_wmins.z
                    || trace_mins.z > model_wmaxs.z
                {
                    return TraceResult::clear(end);
                }
            }
        }

        let rel_start = start + offset - origin;
        let rel_end = end + offset - origin;

        let (forward, left, up) = if rotated {
            let (fwd, right, up) = angle_vectors(angles_deg);
            (fwd, -right, up)
        } else {
            (Vec3::X, Vec3::Y, Vec3::Z)
        };

        let (start_l, end_l) = if rotated {
            (
                Vec3::new(
                    rel_start.dot(forward),
                    rel_start.dot(left),
                    rel_start.dot(up),
                ),
                Vec3::new(rel_end.dot(forward), rel_end.dot(left), rel_end.dot(up)),
            )
        } else {
            (rel_start, rel_end)
        };

        let sphere_mode = if capsule {
            let mut sphere = TraceSphere::from_symmetric_size(sym_maxs);
            let t = sphere.half_height - sphere.radius;
            sphere.offset = if rotated {
                Vec3::new(forward.z * t, -left.z * t, up.z * t)
            } else {
                Vec3::new(0.0, 0.0, t)
            };
            SphereMode::Explicit(sphere)
        } else {
            SphereMode::Box
        };

        let mut trace = self.trace_internal(
            start_l,
            end_l,
            sym_mins,
            sym_maxs,
            model_idx,
            content_mask,
            sphere_mode,
        );

        if trace.fraction == 1.0 {
            trace.end_pos = end;
        } else {
            trace.end_pos = start + (end - start) * trace.fraction;
            if trace.plane_normal.length_squared() > 0.0 {
                if rotated {
                    let n = trace.plane_normal;
                    trace.plane_normal =
                        (forward * n.x + left * n.y + up * n.z).normalize_or_zero();
                }
                trace.plane_dist += trace.plane_normal.dot(origin);
            }
        }

        trace
    }

    fn point_contents_internal(&self, point: Vec3, model_idx: usize) -> u32 {
        if model_idx > 0 {
            let Some(model) = self.models.get(model_idx) else {
                return 0;
            };
            let mut contents = 0_u32;
            for brush in &model.brushes {
                if brush.contains_point(point) {
                    contents |= brush.contents;
                }
            }
            return contents;
        }

        let mut contents = 0_u32;
        if let Some(cell_idx) = self.grid.point_cell(point.x, point.y) {
            for &raw_b in &self.grid.brush_cells[cell_idx] {
                if let Some(brush) = self.brushes.get(raw_b as usize)
                    && brush.contains_point(point)
                {
                    contents |= brush.contents;
                }
            }
            for &raw_t in &self.grid.tile_cells[cell_idx] {
                if let Some(tile) = self.heightfields.get(raw_t as usize) {
                    contents |= tile.point_contents(point);
                }
            }
            for &raw_p in &self.grid.prefab_cells[cell_idx] {
                if let Some(prefab) = self.bsp_prefabs.get(raw_p as usize) {
                    contents |= prefab.point_contents(point);
                }
            }
        }
        for &raw_p in &self.grid.unbounded_prefabs {
            if let Some(prefab) = self.bsp_prefabs.get(raw_p as usize) {
                contents |= prefab.point_contents(point);
            }
        }
        contents
    }
}

/// Exact id Tech 3 `CM_TestBoxInBrush` for axial box or capsule against a convex [`EgwBrush`].
fn test_box_in_brush(brush: &EgwBrush, tw: &EgwTraceWork, trace: &mut TraceResult) {
    if brush.sides.is_empty() {
        return;
    }
    if tw.bounds_maxs.x < brush.mins.x
        || tw.bounds_mins.x > brush.maxs.x
        || tw.bounds_maxs.y < brush.mins.y
        || tw.bounds_mins.y > brush.maxs.y
        || tw.bounds_maxs.z < brush.mins.z
        || tw.bounds_mins.z > brush.maxs.z
    {
        return;
    }

    for side in &brush.sides {
        let (dist, startp, _) = tw.clip_plane(&side.plane);
        if startp.dot(side.plane.normal) - dist > 0.0 {
            return;
        }
    }

    trace.start_solid = true;
    trace.all_solid = true;
    trace.fraction = 0.0;
    trace.contents = brush.contents;
}

/// Exact id Tech 3 `CM_TraceThroughBrush` for axial box or capsule against a convex [`EgwBrush`].
fn trace_through_brush(brush: &EgwBrush, tw: &EgwTraceWork, trace: &mut TraceResult) {
    if brush.sides.is_empty() {
        return;
    }
    if tw.bounds_maxs.x < brush.mins.x
        || tw.bounds_mins.x > brush.maxs.x
        || tw.bounds_maxs.y < brush.mins.y
        || tw.bounds_mins.y > brush.maxs.y
        || tw.bounds_maxs.z < brush.mins.z
        || tw.bounds_mins.z > brush.maxs.z
    {
        return;
    }

    let mut enter_frac = -1.0_f32;
    let mut leave_frac = 1.0_f32;
    let mut clip_plane: Option<ClipPlane> = None;
    let mut hit_surface_flags = 0_u32;
    let mut getout = false;
    let mut startout = false;

    for side in &brush.sides {
        let (dist, startp, endp) = tw.clip_plane(&side.plane);
        let d1 = startp.dot(side.plane.normal) - dist;
        let d2 = endp.dot(side.plane.normal) - dist;

        if d2 > 0.0 {
            getout = true;
        }
        if d1 > 0.0 {
            startout = true;
        }

        if d1 > 0.0 && (d2 >= SURFACE_CLIP_EPSILON || d2 >= d1) {
            return;
        }
        if d1 <= 0.0 && d2 <= 0.0 {
            continue;
        }

        if d1 > d2 {
            let f = ((d1 - SURFACE_CLIP_EPSILON) / (d1 - d2)).max(0.0);
            if f > enter_frac {
                enter_frac = f;
                clip_plane = Some(side.plane);
                hit_surface_flags = side.surface_flags;
            }
        } else {
            let f = ((d1 + SURFACE_CLIP_EPSILON) / (d1 - d2)).min(1.0);
            if f < leave_frac {
                leave_frac = f;
            }
        }
    }

    if !startout {
        trace.start_solid = true;
        if !getout {
            trace.all_solid = true;
            trace.fraction = 0.0;
        }
        return;
    }

    if enter_frac < leave_frac && enter_frac > -1.0 && enter_frac < trace.fraction {
        trace.fraction = enter_frac.max(0.0);
        if let Some(plane) = clip_plane {
            trace.plane_normal = plane.normal;
            trace.plane_dist = plane.dist;
        }
        trace.surface_flags = hit_surface_flags;
        trace.contents = brush.contents;
    }
}

/// Active surface hit classification while clipping against a heightfield triangle prism.
#[derive(Clone, Copy)]
enum TriHitKind {
    None,
    Surface(ClipPlane),
    Edge,
}

/// Position test (`start == end`) for an axial box or capsule inside a heightfield triangle prism.
fn position_test_heightfield_triangle(
    a: Vec3,
    b: Vec3,
    c: Vec3,
    bottom_z: f32,
    xy_planes: &[ClipPlane; 5],
    tw: &EgwTraceWork,
    trace: &mut TraceResult,
) {
    let raw_normal = (b - a).cross(c - a);
    let n_top = raw_normal.normalize_or_zero();
    if n_top.z <= 1e-6 {
        return;
    }
    let top_plane = ClipPlane::new(n_top, n_top.dot(a));
    let (dist, startp, _) = tw.clip_plane(&top_plane);
    if startp.dot(n_top) - dist > 0.0 {
        return;
    }

    if n_top.z < 0.9999 {
        let tri_max_z = a.z.max(b.z).max(c.z);
        let bevel_plane = ClipPlane {
            normal: Vec3::Z,
            dist: tri_max_z,
            plane_type: 2,
            signbits: 0,
        };
        let (b_dist, b_start, _) = tw.clip_plane(&bevel_plane);
        if b_start.z - b_dist > 0.0 {
            return;
        }
    }

    let bottom_plane = ClipPlane {
        normal: Vec3::NEG_Z,
        dist: -bottom_z,
        plane_type: 3,
        signbits: 4,
    };
    let (bot_dist, bot_start, _) = tw.clip_plane(&bottom_plane);
    if -bot_start.z - bot_dist > 0.0 {
        return;
    }

    for edge_plane in xy_planes {
        let (e_dist, e_start, _) = tw.clip_plane(edge_plane);
        if e_start.dot(edge_plane.normal) - e_dist > 0.0 {
            return;
        }
    }

    trace.start_solid = true;
    trace.all_solid = true;
    trace.fraction = 0.0;
    trace.contents = CONTENTS_SOLID;
}

/// Swept box/capsule/ray trace against one upward-facing Z-up heightfield triangle `(a, b, c)`.
///
/// Uses the triangle's upward surface plane, an axial `+Z` ridge-crest bevel (`tri_max_z`), a
/// solid bottom bound (`bottom_z`), and the 5 unique vertical XY domain/bevel planes (`-X`, `+X`,
/// `-Y`, `+Y`, and the precomputed quad diagonal). Vertical seam edges clip the triangle's XY
/// footprint without emitting phantom wall normals during smooth horizontal or uphill movement
/// across adjacent triangles and tiles.
#[allow(clippy::too_many_arguments)]
fn trace_through_heightfield_triangle(
    a: Vec3,
    b: Vec3,
    c: Vec3,
    bottom_z: f32,
    surface_flags: u32,
    xy_planes: &[ClipPlane; 5],
    tw: &EgwTraceWork,
    trace: &mut TraceResult,
) {
    let raw_normal = (b - a).cross(c - a);
    let n_top = raw_normal.normalize_or_zero();
    if n_top.z <= 1e-6 {
        return;
    }

    let top_plane = ClipPlane::new(n_top, n_top.dot(a));
    let (top_dist, top_start, top_end) = tw.clip_plane(&top_plane);
    let d1_top = top_start.dot(n_top) - top_dist;
    let d2_top = top_end.dot(n_top) - top_dist;

    if d1_top > 0.0 && (d2_top >= SURFACE_CLIP_EPSILON || d2_top >= d1_top) {
        return;
    }
    if d1_top >= SURFACE_CLIP_EPSILON - 1e-4 && d2_top >= SURFACE_CLIP_EPSILON - 1e-4 {
        return;
    }

    let mut startout = d1_top > 0.0;
    let mut getout = d2_top > 0.0;
    let mut enter_exact = -1.0_f32;
    let mut enter_clip = -1.0_f32;
    let mut leave_frac = 1.0_f32;
    let mut hit_kind = TriHitKind::None;
    let mut top_entered = false;

    if d1_top > 0.0 && d2_top < d1_top {
        top_entered = true;
        enter_exact = (d1_top / (d1_top - d2_top)).max(0.0);
        enter_clip = ((d1_top - SURFACE_CLIP_EPSILON) / (d1_top - d2_top)).max(0.0);
        hit_kind = TriHitKind::Surface(top_plane);
    } else if d1_top <= 0.0 && d2_top > 0.0 {
        let f = ((d1_top + SURFACE_CLIP_EPSILON) / (d1_top - d2_top)).min(1.0);
        leave_frac = leave_frac.min(f);
    }

    // Axial `+Z` top bevel eliminates phantom spikes over convex hilltops/ridges.
    if n_top.z < 0.9999 {
        let tri_max_z = a.z.max(b.z).max(c.z);
        let bevel_plane = ClipPlane {
            normal: Vec3::Z,
            dist: tri_max_z,
            plane_type: 2,
            signbits: 0,
        };
        let (b_dist, b_start, b_end) = tw.clip_plane(&bevel_plane);
        let d1 = b_start.z - b_dist;
        let d2 = b_end.z - b_dist;

        if d2 > 0.0 {
            getout = true;
        }
        if d1 > 0.0 {
            startout = true;
        }
        if d1 > 0.0 && (d2 >= SURFACE_CLIP_EPSILON || d2 >= d1) {
            return;
        }
        if d1 >= SURFACE_CLIP_EPSILON - 1e-4 && d2 >= SURFACE_CLIP_EPSILON - 1e-4 {
            return;
        }
        if d1 > 0.0 && d2 < d1 {
            top_entered = true;
            let f_exact = (d1 / (d1 - d2)).max(0.0);
            let f_clip = ((d1 - SURFACE_CLIP_EPSILON) / (d1 - d2)).max(0.0);
            if f_exact > enter_exact {
                enter_exact = f_exact;
                enter_clip = f_clip;
                // Keep the triangle's true steep normal when `n_top.z < 0.7` so unwalkable
                // heightfield cliffs cannot be stair-climbed via per-cell `+Z` ridge bevels.
                let report_plane = if n_top.z >= 0.7 {
                    bevel_plane
                } else {
                    top_plane
                };
                hit_kind = TriHitKind::Surface(report_plane);
            }
        } else if d1 <= 0.0 && d2 > 0.0 {
            let f = ((d1 + SURFACE_CLIP_EPSILON) / (d1 - d2)).min(1.0);
            leave_frac = leave_frac.min(f);
        }
    }

    // Bottom plane bounds solid ground depth below the tile.
    let bottom_plane = ClipPlane {
        normal: Vec3::NEG_Z,
        dist: -bottom_z,
        plane_type: 3,
        signbits: 4,
    };
    let (bot_dist, bot_start, bot_end) = tw.clip_plane(&bottom_plane);
    let d1_bot = -bot_start.z - bot_dist;
    let d2_bot = -bot_end.z - bot_dist;
    if d2_bot > 0.0 {
        getout = true;
    }
    if d1_bot > 0.0 {
        startout = true;
    }
    if d1_bot > 0.0 && d2_bot >= 0.0 {
        return;
    }
    if d1_bot > 0.0 && d2_bot < d1_bot {
        let f_exact = (d1_bot / (d1_bot - d2_bot)).max(0.0);
        if f_exact > enter_exact {
            enter_exact = f_exact;
            enter_clip = f_exact;
            hit_kind = TriHitKind::Edge;
        }
    } else if d1_bot <= 0.0 && d2_bot > 0.0 {
        let f = (d1_bot / (d1_bot - d2_bot)).min(1.0);
        leave_frac = leave_frac.min(f);
    }

    // Five unique vertical XY domain/bevel planes (`-X`, `+X`, `-Y`, `+Y`, and quad diagonal).
    for edge_plane in xy_planes {
        let (e_dist, e_start, e_end) = tw.clip_plane(edge_plane);
        let d1 = e_start.dot(edge_plane.normal) - e_dist;
        let d2 = e_end.dot(edge_plane.normal) - e_dist;

        if d2 > 0.0 {
            getout = true;
        }
        if d1 > 0.0 {
            startout = true;
        }
        if d1 > 0.0 && (d2 > 0.0 || d2 >= d1) {
            return;
        }
        if d1 <= 0.0 && d2 <= 0.0 {
            continue;
        }

        if d1 > d2 {
            let f_exact = (d1 / (d1 - d2)).max(0.0);
            let f_clip_edge = ((d1 - SURFACE_CLIP_EPSILON) / (d1 - d2)).max(0.0);
            if f_exact > enter_exact + 1e-5 {
                enter_exact = f_exact;
                if top_entered {
                    enter_clip = enter_clip.max(f_clip_edge);
                } else {
                    enter_clip = f_exact;
                    hit_kind = TriHitKind::Edge;
                }
            } else if top_entered {
                enter_clip = enter_clip.max(f_clip_edge);
            }
        } else {
            let f = (d1 / (d1 - d2)).min(1.0);
            leave_frac = leave_frac.min(f);
        }
    }

    if !startout {
        trace.start_solid = true;
        if !getout {
            trace.all_solid = true;
            trace.fraction = 0.0;
        }
        return;
    }

    if enter_clip < leave_frac
        && enter_clip > -1.0
        && let TriHitKind::Surface(plane) = hit_kind
    {
        let frac = enter_clip.max(0.0);
        if frac < trace.fraction {
            trace.fraction = frac;
            trace.plane_normal = plane.normal;
            trace.plane_dist = plane.dist;
            trace.surface_flags = surface_flags;
            trace.contents = CONTENTS_SOLID;
        }
    }
}

impl CollisionWorld for EgwCollisionWorld {
    fn box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
    ) -> TraceResult {
        self.trace_internal(
            start,
            end,
            mins,
            maxs,
            model_idx,
            content_mask,
            SphereMode::Box,
        )
    }

    fn capsule_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
    ) -> TraceResult {
        self.trace_internal(
            start,
            end,
            mins,
            maxs,
            model_idx,
            content_mask,
            SphereMode::Capsule,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn transformed_box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> TraceResult {
        self.transformed_trace_internal(
            start,
            end,
            mins,
            maxs,
            model_idx,
            content_mask,
            origin,
            angles_deg,
            false,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn transformed_capsule_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> TraceResult {
        self.transformed_trace_internal(
            start,
            end,
            mins,
            maxs,
            model_idx,
            content_mask,
            origin,
            angles_deg,
            true,
            true,
        )
    }

    fn point_contents(&self, point: Vec3, model_idx: usize) -> u32 {
        self.point_contents_internal(point, model_idx)
    }

    fn transformed_point_contents(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> u32 {
        if model_idx > 0 {
            let Some(model) = self.models.get(model_idx) else {
                return 0;
            };
            if model.brushes.is_empty() {
                return 0;
            }
            if model.bounds_valid {
                let (wmin, wmax) = model.conservative_world_bounds(origin, angles_deg);
                if !(wmin.x - 1.0..=wmax.x + 1.0).contains(&point.x)
                    || !(wmin.y - 1.0..=wmax.y + 1.0).contains(&point.y)
                    || !(wmin.z - 1.0..=wmax.z + 1.0).contains(&point.z)
                {
                    return 0;
                }
            }
        }
        self.transformed_point_contents_unchecked_bounds(point, model_idx, origin, angles_deg)
    }

    fn num_inline_models(&self) -> usize {
        self.models.len()
    }

    fn inline_model_bounds(&self, model_idx: usize) -> Option<(Vec3, Vec3)> {
        self.models.get(model_idx).map(|m| (m.mins, m.maxs))
    }

    fn entity_string(&self) -> &str {
        &self.entity_string
    }

    fn point_leafnum(&self, point: Vec3) -> usize {
        for (idx, area) in self.portal_areas.iter().enumerate() {
            if (area.mins.x..=area.maxs.x).contains(&point.x)
                && (area.mins.y..=area.maxs.y).contains(&point.y)
                && (area.mins.z..=area.maxs.z).contains(&point.z)
            {
                return idx;
            }
        }
        self.portal_areas.len()
    }

    fn box_leafnums(&self, mins: Vec3, maxs: Vec3, max_leaves: usize) -> Vec<usize> {
        if max_leaves == 0 || self.portal_areas.is_empty() {
            return Vec::new();
        }
        let lo = mins.min(maxs);
        let hi = mins.max(maxs);
        let mut out = Vec::with_capacity(max_leaves.min(self.portal_areas.len()));
        for (idx, area) in self.portal_areas.iter().enumerate() {
            if area.maxs.x < lo.x
                || area.mins.x > hi.x
                || area.maxs.y < lo.y
                || area.mins.y > hi.y
                || area.maxs.z < lo.z
                || area.mins.z > hi.z
            {
                continue;
            }
            out.push(idx);
            if out.len() >= max_leaves {
                break;
            }
        }
        out
    }

    fn leaf_cluster(&self, _leaf_num: usize) -> i32 {
        -1
    }

    fn leaf_area(&self, leaf_num: usize) -> i32 {
        self.portal_areas
            .get(leaf_num)
            .map_or(-1, |area| area.area_id)
    }

    fn num_clusters(&self) -> usize {
        0
    }

    fn in_pvs(&self, p1: Vec3, p2: Vec3) -> bool {
        if self.num_areas == 0 {
            return true;
        }
        let area1 = self.leaf_area(self.point_leafnum(p1));
        let area2 = self.leaf_area(self.point_leafnum(p2));
        if area1 < 0 || area2 < 0 {
            return true;
        }
        self.areas_connected(area1, area2)
    }

    fn in_pvs_ignore_portals(&self, _p1: Vec3, _p2: Vec3) -> bool {
        true
    }

    fn cluster_pvs(&self, _cluster: i32) -> Option<&[u8]> {
        None
    }

    fn adjust_area_portal_state(&mut self, area1: i32, area2: i32, open: bool) {
        let (Ok(a1), Ok(a2)) = (usize::try_from(area1), usize::try_from(area2)) else {
            return;
        };
        if a1 >= self.num_areas || a2 >= self.num_areas || a1 == a2 {
            return;
        }

        let idx12 = a1 * self.num_areas + a2;
        let idx21 = a2 * self.num_areas + a1;
        if open {
            self.area_portals[idx12] = self.area_portals[idx12].saturating_add(1);
            self.area_portals[idx21] = self.area_portals[idx21].saturating_add(1);
        } else {
            self.area_portals[idx12] = self.area_portals[idx12].saturating_sub(1).max(0);
            self.area_portals[idx21] = self.area_portals[idx21].saturating_sub(1).max(0);
        }
        self.flood_area_connections();
    }

    fn areas_connected(&self, area1: i32, area2: i32) -> bool {
        let (Ok(a1), Ok(a2)) = (usize::try_from(area1), usize::try_from(area2)) else {
            return false;
        };
        if a1 >= self.num_areas || a2 >= self.num_areas {
            return false;
        }
        self.area_flood_num[a1] == self.area_flood_num[a2]
    }

    fn write_area_bits(&self, area: i32, out: &mut [u8]) -> usize {
        let bytes = self
            .num_areas
            .div_ceil(8)
            .min(MAX_MAP_AREA_BYTES)
            .min(out.len());
        if bytes == 0 {
            return 0;
        }

        let Ok(area_idx) = usize::try_from(area) else {
            out[..bytes].fill(0x00);
            return bytes;
        };
        if area_idx >= self.num_areas {
            out[..bytes].fill(0x00);
            return bytes;
        }

        out[..bytes].fill(0xFF);
        let flood_num = self.area_flood_num[area_idx];
        let max_area = (bytes * 8).min(self.num_areas);
        for (i, &other_flood) in self.area_flood_num[..max_area].iter().enumerate() {
            if other_flood == flood_num {
                out[i >> 3] &= !(1_u8 << (i & 7));
            }
        }
        bytes
    }

    fn link_entity(&mut self, entity: LinkedEntity) {
        self.entities.link(entity);
    }

    fn unlink_entity(&mut self, entity_num: i32) {
        self.entities.unlink(entity_num);
    }

    fn entities_in_box(&self, mins: Vec3, maxs: Vec3, max_count: usize) -> Vec<i32> {
        let mut out = Vec::new();
        self.entities_in_box_into(mins, maxs, &mut out, max_count);
        out
    }

    fn entities_in_box_into(&self, mins: Vec3, maxs: Vec3, out: &mut Vec<i32>, max_count: usize) {
        self.entities.query_box_into(mins, maxs, out, max_count);
    }

    #[allow(clippy::too_many_arguments)]
    fn trace_world_and_entities(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        pass_entity_num: i32,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult {
        let mut best = if capsule {
            self.capsule_trace(start, end, mins, maxs, 0, content_mask)
        } else {
            self.box_trace(start, end, mins, maxs, 0, content_mask)
        };
        if best.all_solid || best.fraction == 0.0 || self.entities.is_empty() || content_mask == 0 {
            return best;
        }

        let pass_owner_num = if pass_entity_num != ENTITYNUM_NONE {
            self.entities
                .get(pass_entity_num)
                .map_or(ENTITYNUM_NONE, |e| e.owner_num)
        } else {
            ENTITYNUM_NONE
        };

        let offset = (mins + maxs) * 0.5;
        let sym_mins = mins - offset;
        let sym_maxs = maxs - offset;
        let radius = sym_maxs.x.min(sym_maxs.z);
        let half_ext = sym_mins
            .abs()
            .max(sym_maxs.abs())
            .max(Vec3::new(radius, radius, sym_maxs.z))
            + Vec3::splat(2.0);
        let start_c = start + offset;
        let end_c = end + offset;
        let trace_mins = start_c.min(end_c) - half_ext;
        let trace_maxs = start_c.max(end_c) + half_ext;

        self.entities
            .for_each_in_sweep(start_c, end_c, half_ext, best.fraction, |ent| {
                if (ent.contents & content_mask) == 0 {
                    return best.fraction;
                }
                if pass_entity_num != ENTITYNUM_NONE {
                    if ent.entity_num == pass_entity_num || ent.owner_num == pass_entity_num {
                        return best.fraction;
                    }
                    if pass_owner_num != ENTITYNUM_NONE
                        && (ent.entity_num == pass_owner_num || ent.owner_num == pass_owner_num)
                    {
                        return best.fraction;
                    }
                }

                if trace_maxs.x < ent.abs_mins.x
                    || trace_mins.x > ent.abs_maxs.x
                    || trace_maxs.y < ent.abs_mins.y
                    || trace_mins.y > ent.abs_maxs.y
                    || trace_maxs.z < ent.abs_mins.z
                    || trace_mins.z > ent.abs_maxs.z
                {
                    return best.fraction;
                }

                let mut candidate = if let Some(model_idx) = ent.inline_model {
                    if capsule {
                        self.transformed_capsule_trace(
                            start,
                            end,
                            mins,
                            maxs,
                            model_idx,
                            content_mask,
                            ent.origin,
                            ent.angles_deg,
                        )
                    } else {
                        self.transformed_box_trace(
                            start,
                            end,
                            mins,
                            maxs,
                            model_idx,
                            content_mask,
                            ent.origin,
                            ent.angles_deg,
                        )
                    }
                } else if is_oriented_hull_entity(ent) {
                    // Vehicle hulls rotate with their angles (#86, #87) instead of the axial
                    // `CM_TempBoxModel` box.
                    trace_oriented_box(
                        start,
                        end,
                        mins,
                        maxs,
                        ent.origin,
                        ent.angles_deg,
                        ent.mins,
                        ent.maxs,
                        ent.contents,
                        capsule,
                    )
                } else if capsule {
                    ClipMap::trace_temp_box_capsule(
                        start,
                        end,
                        mins,
                        maxs,
                        ent.origin,
                        ent.mins,
                        ent.maxs,
                        ent.contents,
                    )
                } else {
                    ClipMap::trace_temp_box(
                        start,
                        end,
                        mins,
                        maxs,
                        ent.origin,
                        ent.mins,
                        ent.maxs,
                        ent.contents,
                    )
                };

                if candidate.all_solid {
                    candidate.start_solid = true;
                    candidate.entity_num = ent.entity_num;
                    best = candidate;
                    return -1.0;
                }
                if candidate.start_solid {
                    best.start_solid = true;
                }
                if candidate.fraction < best.fraction {
                    let old_start_solid = best.start_solid;
                    candidate.entity_num = ent.entity_num;
                    best = candidate;
                    best.start_solid |= old_start_solid;
                }
                best.fraction
            });

        best
    }

    fn point_contents_world_and_entities(&self, point: Vec3, pass_entity_num: i32) -> u32 {
        let mut contents = self.point_contents_internal(point, 0);
        if self.entities.is_empty() {
            return contents;
        }

        self.entities.for_each_at_point(point, |ent| {
            if pass_entity_num != ENTITYNUM_NONE && ent.entity_num == pass_entity_num {
                return;
            }
            if let Some(model_idx) = ent.inline_model {
                contents |=
                    self.transformed_point_contents(point, model_idx, ent.origin, ent.angles_deg);
            } else if is_oriented_hull_entity(ent) {
                if ent.contents != 0
                    && point_in_oriented_box(point, ent.origin, ent.angles_deg, ent.mins, ent.maxs)
                {
                    contents |= ent.contents;
                }
            } else if ent.contents != 0 {
                let wmin = ent.origin + ent.mins;
                let wmax = ent.origin + ent.maxs;
                if (wmin.x..=wmax.x).contains(&point.x)
                    && (wmin.y..=wmax.y).contains(&point.y)
                    && (wmin.z..=wmax.z).contains(&point.z)
                {
                    contents |= ent.contents;
                }
            }
        });

        contents
    }
}

impl PmoveWorld for EgwCollisionWorld {
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        self.capsule_trace(start, end, mins, maxs, 0, content_mask)
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        self.point_contents_internal(point, 0)
    }
}

#[cfg(test)]
mod tests {
    use etgold_bsp::egw::EgwHeightfieldCutoutMask;
    use etgold_bsp::{
        EGW_FORMAT_VERSION, EgwBrushPlane, EgwCollisionBrush, EgwHeightfieldTile,
        EgwHeightfieldTileData, EgwInlineModel, EgwManifest, EgwMaterialRef, EgwPortalArea,
        EgwSunLight,
    };
    use glam::Vec3;

    use super::{EgwBspPrefabCollider, EgwCollisionWorld, EgwHeightfieldData, EgwTileSplatLayers};
    use crate::clipmap::TraceResult;
    use crate::collision_world::{CollisionWorld, IbspCollisionWorld, LinkedEntity};
    use crate::contents::{
        CONTENTS_SOLID, ENTITYNUM_NONE, ENTITYNUM_WORLD, MASK_PLAYERSOLID, MASK_SOLID, SURF_GRASS,
        SURF_GRAVEL, SURF_METAL, SURF_RUBBLE, SURF_SNOW, SURFACE_CLIP_EPSILON,
    };
    use crate::pm_events::{
        FOOTSTEP_GRASS, FOOTSTEP_GRAVEL, FOOTSTEP_NORMAL, FOOTSTEP_SNOW, footstep_for_surface,
    };
    use crate::pmove::{PmoveConfig, PmoveInput, PmovePlayerState, pmove};
    use crate::wet_move::{STAND_MAXS, STAND_MINS};

    fn make_box_brush(
        mins: Vec3,
        maxs: Vec3,
        contents: u32,
        surface_flags: u32,
    ) -> EgwCollisionBrush {
        EgwCollisionBrush {
            mins: mins.to_array(),
            maxs: maxs.to_array(),
            contents,
            planes: vec![
                EgwBrushPlane {
                    normal: [1.0, 0.0, 0.0],
                    dist: maxs.x,
                    surface_flags,
                },
                EgwBrushPlane {
                    normal: [-1.0, 0.0, 0.0],
                    dist: -mins.x,
                    surface_flags,
                },
                EgwBrushPlane {
                    normal: [0.0, 1.0, 0.0],
                    dist: maxs.y,
                    surface_flags,
                },
                EgwBrushPlane {
                    normal: [0.0, -1.0, 0.0],
                    dist: -mins.y,
                    surface_flags,
                },
                EgwBrushPlane {
                    normal: [0.0, 0.0, 1.0],
                    dist: maxs.z,
                    surface_flags,
                },
                EgwBrushPlane {
                    normal: [0.0, 0.0, -1.0],
                    dist: -mins.z,
                    surface_flags,
                },
            ],
        }
    }

    fn base_manifest() -> EgwManifest {
        EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "test_world".to_owned(),
            world_mins: [-2048.0, -2048.0, -512.0],
            world_maxs: [2048.0, 2048.0, 2048.0],
            navmesh_path: None,
            grass_mask_path: None,
            entity_string: "{\n\"classname\" \"worldspawn\"\n}\n".to_owned(),
            territory_links: Vec::new(),
            interior_lightmaps: Vec::new(),
            sun: EgwSunLight::default(),
            probe_volume: None,
            command_map: None,
            tiles: Vec::new(),
            instances: Vec::new(),
            collision_brushes: Vec::new(),
            inline_models: Vec::new(),
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: Vec::new(),
            materials: Vec::new(),
            grass_layers: Vec::new(),
        }
    }

    /// Build a 17x17 heightfield over `[-512, 512]^2`: flat at `z = 0` for `x <= 0`, then a
    /// walkable 0.25-grade ramp rising linearly from `z = 0` at `x = 0` to `z = 128` at `x = 512`.
    fn make_flat_and_ramp_world() -> EgwCollisionWorld {
        let res = 17_u32;
        let min_z = 0.0_f32;
        let max_z = 256.0_f32;
        let mut samples = Vec::with_capacity((res * res) as usize);
        for _gy in 0..res {
            for gx in 0..res {
                let x = -512.0 + (gx as f32) * (1024.0 / (res - 1) as f32);
                let z = if x <= 0.0 { 0.0 } else { 0.25 * x };
                let norm = ((z - min_z) / (max_z - min_z)).clamp(0.0, 1.0);
                samples.push((norm * f32::from(u16::MAX)).round() as u16);
            }
        }
        let tile = EgwHeightfieldTile {
            origin_xy: [-512.0, -512.0],
            tile_size: 1024.0,
            resolution: res,
            min_z,
            max_z,
            height_path: "maps/test/tile_0_0.ehf".to_owned(),
            splat_path: None,
            surface_flags: SURF_GRASS,
            material_layers: vec!["grass".to_owned()],
            layer_surface_flags: Vec::new(),
        };
        let data = EgwHeightfieldTileData {
            width: res,
            height: res,
            min_z,
            max_z,
            samples,
        };
        let mut manifest = base_manifest();
        manifest.tiles.push(tile.clone());
        EgwCollisionWorld::from_manifest(&manifest, vec![EgwHeightfieldData::new(tile, data)])
    }

    #[test]
    fn egw_backed_clipmap_answers_like_the_egw_world_and_pmove_matches() {
        let reference = make_flat_and_ramp_world();
        let clip = crate::ClipMap::from_egw(std::sync::Arc::new(make_flat_and_ramp_world()));
        assert!(clip.egw_world().is_some());
        assert_eq!(clip.num_models(), reference.num_inline_models());
        assert_eq!(clip.model_bounds(0), reference.inline_model_bounds(0));

        for (start, end) in [
            (
                Vec3::new(-200.0, 0.0, 200.0),
                Vec3::new(-200.0, 0.0, -100.0),
            ),
            (Vec3::new(-300.0, 50.0, 40.0), Vec3::new(400.0, 50.0, 40.0)),
        ] {
            let a = clip.box_trace(start, end, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID);
            let b = reference.box_trace(start, end, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID);
            assert!(a.fraction < 1.0, "trace should hit the terrain");
            assert_eq!((a.fraction, a.end_pos), (b.fraction, b.end_pos));
            let a = clip.capsule_trace(start, end, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID);
            let b =
                reference.capsule_trace(start, end, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID);
            assert_eq!((a.fraction, a.end_pos), (b.fraction, b.end_pos));
        }
        let below = Vec3::new(-200.0, 0.0, -8.0);
        assert_eq!(
            clip.point_contents(below, 0),
            CollisionWorld::point_contents(&reference, below, 0)
        );

        // Client prediction on the EGW-backed clip map runs `bg_pmove` bit-identically to the
        // server's EGW collision world.
        let config = PmoveConfig::default();
        let mut on_clip = PmovePlayerState {
            origin: Vec3::new(-300.0, 0.0, 40.0),
            ..Default::default()
        };
        let mut on_world = on_clip.clone();
        for i in 1..=200 {
            let input = PmoveInput {
                server_time: i * 8,
                forward_move: 127,
                ..Default::default()
            };
            pmove(&mut on_clip, &input, &clip, &config);
            pmove(&mut on_world, &input, &reference, &config);
            assert_eq!(on_clip.origin, on_world.origin, "diverged at command {i}");
        }
        assert!(on_clip.origin.x > 0.0, "walked onto the ramp");
    }

    #[test]
    fn pmove_heightfield_standing_ramp_climbing_and_determinism() {
        let server_world = make_flat_and_ramp_world();
        let client_world = make_flat_and_ramp_world();

        let config = PmoveConfig {
            pmove_fixed: true,
            pmove_msec: 8,
            ..PmoveConfig::default()
        };

        // 1. Standing on flat heightfield section (x = -128, z = 0 -> origin.z ~ 24.03125).
        let mut ps_server = PmovePlayerState {
            origin: Vec3::new(-128.0, 0.0, 26.0),
            ..PmovePlayerState::default()
        };
        let mut ps_client = ps_server.clone();

        for tick in 1..=30 {
            let input = PmoveInput {
                server_time: tick * 8,
                ..PmoveInput::default()
            };
            pmove(&mut ps_server, &input, &server_world, &config);
            pmove(&mut ps_client, &input, &client_world, &config);
        }

        assert_eq!(ps_server.ground_entity_num, ENTITYNUM_WORLD);
        assert!(
            (ps_server.origin.z - 24.03125).abs() < 0.25,
            "player must settle on z=0 heightfield, got origin={:?}",
            ps_server.origin
        );
        assert_eq!(ps_server.origin, ps_client.origin);
        assert_eq!(ps_server.velocity, ps_client.velocity);

        // 2. Walk forward (+X) from flat floor across x=0 and climb the 0.25-grade ramp.
        for tick in 31..=190 {
            let input = PmoveInput {
                server_time: tick * 8,
                forward_move: 127,
                angles: Vec3::ZERO,
                ..PmoveInput::default()
            };
            pmove(&mut ps_server, &input, &server_world, &config);
            pmove(&mut ps_client, &input, &client_world, &config);
        }

        assert_eq!(ps_server.ground_entity_num, ENTITYNUM_WORLD);
        assert!(
            ps_server.origin.x > 120.0,
            "player should walk smoothly across flat-to-ramp seam, got x={}",
            ps_server.origin.x
        );
        let expected_ground_z = 0.25 * ps_server.origin.x;
        let player_feet_z = ps_server.origin.z + STAND_MINS.z;
        assert!(
            (player_feet_z - expected_ground_z).abs() < 4.0,
            "player feet ({player_feet_z}) must track ramp surface ({expected_ground_z}) at x={}",
            ps_server.origin.x
        );

        // Bit-exact determinism between independent server and client EgwCollisionWorld instances.
        assert_eq!(ps_server.origin, ps_client.origin);
        assert_eq!(ps_server.velocity, ps_client.velocity);
        assert_eq!(ps_server.ground_entity_num, ps_client.ground_entity_num);

        // Verify terrain point_contents & surface flags on downward trace.
        assert_eq!(
            server_world.point_contents(Vec3::new(100.0, 0.0, 10.0), 0),
            CONTENTS_SOLID
        );
        assert_eq!(
            server_world.point_contents(Vec3::new(100.0, 0.0, 40.0), 0),
            0
        );
        let down = server_world.capsule_trace(
            Vec3::new(100.0, 0.0, 100.0),
            Vec3::new(100.0, 0.0, 0.0),
            STAND_MINS,
            STAND_MAXS,
            0,
            MASK_PLAYERSOLID,
        );
        assert!(down.fraction < 1.0);
        assert_eq!(down.surface_flags, SURF_GRASS);
        assert!(down.plane_normal.z > 0.9 && down.plane_normal.x < -0.2);
    }

    #[test]
    fn convex_brush_box_capsule_traces_and_point_contents() {
        let mut manifest = base_manifest();
        manifest.collision_brushes.push(make_box_brush(
            Vec3::new(100.0, -64.0, 0.0),
            Vec3::new(164.0, 64.0, 128.0),
            CONTENTS_SOLID,
            SURF_METAL,
        ));
        let world = EgwCollisionWorld::from_manifest(&manifest, Vec::new());
        assert_eq!(world.brush_count(), 1);

        // Box trace along +X
        let box_hit = world.box_trace(
            Vec3::new(0.0, 0.0, 64.0),
            Vec3::new(200.0, 0.0, 64.0),
            Vec3::splat(-16.0),
            Vec3::splat(16.0),
            0,
            MASK_SOLID,
        );
        assert!(!box_hit.start_solid && !box_hit.all_solid);
        assert!((box_hit.end_pos.x - (84.0 - SURFACE_CLIP_EPSILON)).abs() < 1e-3);
        assert_eq!(box_hit.plane_normal, -Vec3::X);
        assert_eq!(box_hit.surface_flags, SURF_METAL);
        assert_eq!(box_hit.contents, CONTENTS_SOLID);
        assert_eq!(box_hit.entity_num, ENTITYNUM_WORLD);

        // Capsule trace along +X (STAND_MINS/MAXS has radius 18)
        let cap_hit = world.capsule_trace(
            Vec3::new(0.0, 0.0, 64.0),
            Vec3::new(200.0, 0.0, 64.0),
            STAND_MINS,
            STAND_MAXS,
            0,
            MASK_PLAYERSOLID,
        );
        assert!(!cap_hit.start_solid && !cap_hit.all_solid);
        assert!((cap_hit.end_pos.x - (82.0 - SURFACE_CLIP_EPSILON)).abs() < 1e-3);
        assert_eq!(cap_hit.plane_normal, -Vec3::X);
        assert_eq!(cap_hit.contents, CONTENTS_SOLID);

        // Position test inside brush
        let inside = world.box_trace(
            Vec3::new(132.0, 0.0, 64.0),
            Vec3::new(132.0, 0.0, 64.0),
            Vec3::splat(-4.0),
            Vec3::splat(4.0),
            0,
            MASK_SOLID,
        );
        assert!(inside.start_solid && inside.all_solid);
        assert_eq!(inside.fraction, 0.0);

        // Point contents inside vs outside
        assert_eq!(
            world.point_contents(Vec3::new(132.0, 0.0, 64.0), 0),
            CONTENTS_SOLID
        );
        assert_eq!(world.point_contents(Vec3::new(0.0, 0.0, 64.0), 0), 0);
    }

    #[test]
    fn inline_model_transformed_trace_linked_entities_and_area_portals() {
        let mut manifest = base_manifest();
        manifest.inline_models.push(EgwInlineModel {
            mins: [-32.0, -8.0, -32.0],
            maxs: [32.0, 8.0, 32.0],
            brushes: vec![make_box_brush(
                Vec3::new(-32.0, -8.0, -32.0),
                Vec3::new(32.0, 8.0, 32.0),
                CONTENTS_SOLID,
                SURF_METAL,
            )],
        });
        manifest.portal_areas = vec![
            EgwPortalArea {
                area_id: 0,
                mins: [-512.0, -512.0, -64.0],
                maxs: [0.0, 512.0, 256.0],
                connected_areas: Vec::new(),
            },
            EgwPortalArea {
                area_id: 1,
                mins: [0.0, -512.0, -64.0],
                maxs: [512.0, 512.0, 256.0],
                connected_areas: Vec::new(),
            },
        ];

        let mut world = EgwCollisionWorld::from_manifest(&manifest, Vec::new());
        assert_eq!(world.num_inline_models(), 2);
        assert_eq!(
            world.inline_model_bounds(1),
            Some((Vec3::new(-32.0, -8.0, -32.0), Vec3::new(32.0, 8.0, 32.0)))
        );

        // Inline model *1 placed at (200, 0, 64) rotated +90 deg around Z:
        // local X [-32, 32] maps to world Y [-32, 32]; local Y [-8, 8] maps to world X [-8, 8].
        let origin = Vec3::new(200.0, 0.0, 64.0);
        let angles = Vec3::new(0.0, 90.0, 0.0);

        let tr = world.transformed_box_trace(
            Vec3::new(100.0, 0.0, 64.0),
            Vec3::new(300.0, 0.0, 64.0),
            Vec3::ZERO,
            Vec3::ZERO,
            1,
            MASK_SOLID,
            origin,
            angles,
        );
        assert!(tr.fraction < 1.0);
        assert!((tr.end_pos.x - (192.0 - SURFACE_CLIP_EPSILON)).abs() < 1e-3);
        assert!((tr.plane_normal - (-Vec3::X)).length() < 1e-3);

        assert_eq!(
            world.transformed_point_contents(Vec3::new(200.0, 24.0, 64.0), 1, origin, angles),
            CONTENTS_SOLID
        );
        assert_eq!(
            world.transformed_point_contents(Vec3::new(224.0, 0.0, 64.0), 1, origin, angles),
            0
        );

        // Link inline model entity #42 and trace world + entities.
        let door = LinkedEntity::with_world_bounds(
            42,
            origin,
            angles,
            Vec3::new(-32.0, -8.0, -32.0),
            Vec3::new(32.0, 8.0, 32.0),
            CONTENTS_SOLID,
            Some(1),
            ENTITYNUM_NONE,
        );
        world.link_entity(door);
        assert_eq!(
            world.entities_in_box(
                Vec3::new(150.0, -50.0, 0.0),
                Vec3::new(250.0, 50.0, 128.0),
                8
            ),
            vec![42]
        );

        let ent_hit = world.trace_world_and_entities(
            Vec3::new(100.0, 0.0, 64.0),
            Vec3::new(300.0, 0.0, 64.0),
            Vec3::ZERO,
            Vec3::ZERO,
            ENTITYNUM_NONE,
            MASK_SOLID,
            false,
        );
        assert_eq!(ent_hit.entity_num, 42);
        assert!((ent_hit.end_pos.x - (192.0 - SURFACE_CLIP_EPSILON)).abs() < 1e-3);

        let ignored = world.trace_world_and_entities(
            Vec3::new(100.0, 0.0, 64.0),
            Vec3::new(300.0, 0.0, 64.0),
            Vec3::ZERO,
            Vec3::ZERO,
            42,
            MASK_SOLID,
            false,
        );
        assert_eq!(ignored.fraction, 1.0);
        assert_eq!(ignored.entity_num, ENTITYNUM_NONE);

        world.unlink_entity(42);
        assert!(world.linked_entity(42).is_none());

        // Reference-counted area portal flood fill & inverted areamask bits.
        let p0 = Vec3::new(-100.0, 0.0, 32.0);
        let p1 = Vec3::new(100.0, 0.0, 32.0);
        assert!(!world.areas_connected(0, 1));
        assert!(!world.in_pvs(p0, p1));

        let mut bits = [0_u8; 4];
        assert_eq!(world.write_area_bits(0, &mut bits), 1);
        assert_eq!(bits[0] & 0b01, 0); // area 0 visible
        assert_ne!(bits[0] & 0b10, 0); // area 1 occluded

        // Open twice -> requires two closes to disconnect.
        world.adjust_area_portal_state(0, 1, true);
        world.adjust_area_portal_state(0, 1, true);
        assert!(world.areas_connected(0, 1));
        assert!(world.in_pvs(p0, p1));
        world.write_area_bits(0, &mut bits);
        assert_eq!(bits[0] & 0b11, 0);

        world.adjust_area_portal_state(0, 1, false);
        assert!(world.areas_connected(0, 1));
        world.adjust_area_portal_state(0, 1, false);
        assert!(!world.areas_connected(0, 1));
        assert!(!world.in_pvs(p0, p1));
    }

    #[test]
    fn heightfield_dda_and_mip_pyramid_match_brute_force() {
        let res = 65_u32; // 64x64 quads -> 2 coarse max_z mip levels (16x16 and 4x4)
        let min_z = 0.0_f32;
        let max_z = 320.0_f32;
        let mut samples = Vec::with_capacity((res * res) as usize);
        for gy in 0..res {
            let y = -1024.0 + (gy as f32) * (2048.0 / (res - 1) as f32);
            for gx in 0..res {
                let x = -1024.0 + (gx as f32) * (2048.0 / (res - 1) as f32);
                // Keep y < -512 low (valley <= 40) and build rolling hills elsewhere up to ~280.
                let z = if y < -512.0 {
                    20.0 + 15.0 * (x * 0.005).sin()
                } else {
                    120.0
                        + 90.0 * (x * 0.0045).sin() * (y * 0.0045).cos()
                        + 50.0 * ((x + y) * 0.003).cos()
                };
                let norm = ((z - min_z) / (max_z - min_z)).clamp(0.0, 1.0);
                samples.push((norm * f32::from(u16::MAX)).round() as u16);
            }
        }
        let tile = EgwHeightfieldTile {
            origin_xy: [-1024.0, -1024.0],
            tile_size: 2048.0,
            resolution: res,
            min_z,
            max_z,
            height_path: "maps/test/hills.ehf".to_owned(),
            splat_path: None,
            surface_flags: SURF_GRASS,
            material_layers: vec!["grass".to_owned()],
            layer_surface_flags: Vec::new(),
        };
        let data = EgwHeightfieldTileData {
            width: res,
            height: res,
            min_z,
            max_z,
            samples,
        };
        let collider =
            super::EgwHeightfieldCollider::from_entry(EgwHeightfieldData::new(tile, data))
                .expect("valid heightfield collider");
        assert_eq!(collider.mip_levels.len(), 2);

        let rays: [(&str, Vec3, Vec3, Vec3, Vec3, bool); 13] = [
            // Diagonal rays in all 4 quadrants
            (
                "diag +X+Y",
                Vec3::new(-900.0, -900.0, 260.0),
                Vec3::new(900.0, 900.0, 20.0),
                Vec3::ZERO,
                Vec3::ZERO,
                false,
            ),
            (
                "diag -X-Y",
                Vec3::new(900.0, 900.0, 260.0),
                Vec3::new(-900.0, -900.0, 10.0),
                Vec3::ZERO,
                Vec3::ZERO,
                false,
            ),
            (
                "diag -X+Y",
                Vec3::new(900.0, -900.0, 240.0),
                Vec3::new(-900.0, 900.0, 20.0),
                Vec3::ZERO,
                Vec3::ZERO,
                false,
            ),
            (
                "diag +X-Y",
                Vec3::new(-900.0, 900.0, 240.0),
                Vec3::new(900.0, -900.0, 10.0),
                Vec3::ZERO,
                Vec3::ZERO,
                false,
            ),
            // Vertical interior & boundary rays
            (
                "vertical interior",
                Vec3::new(128.0, 256.0, 350.0),
                Vec3::new(128.0, 256.0, -20.0),
                Vec3::ZERO,
                Vec3::ZERO,
                false,
            ),
            (
                "vertical max border",
                Vec3::new(1024.0, 1024.0, 350.0),
                Vec3::new(1024.0, 1024.0, -20.0),
                Vec3::ZERO,
                Vec3::ZERO,
                false,
            ),
            // Axis-aligned rays
            (
                "axis +X",
                Vec3::new(-1200.0, 100.0, 150.0),
                Vec3::new(1200.0, 100.0, 150.0),
                Vec3::ZERO,
                Vec3::ZERO,
                false,
            ),
            (
                "axis -Y",
                Vec3::new(200.0, 1200.0, 160.0),
                Vec3::new(200.0, -1200.0, 80.0),
                Vec3::ZERO,
                Vec3::ZERO,
                false,
            ),
            // Swept player capsule
            (
                "swept capsule",
                Vec3::new(-700.0, -200.0, 280.0),
                Vec3::new(700.0, 600.0, 40.0),
                STAND_MINS,
                STAND_MAXS,
                true,
            ),
            // Oversized vehicle hull box spanning multiple quads/coarse blocks
            (
                "swept tank hull",
                Vec3::new(-800.0, -300.0, 260.0),
                Vec3::new(800.0, 500.0, 60.0),
                Vec3::new(-96.0, -56.0, 0.0),
                Vec3::new(96.0, 56.0, 68.0),
                false,
            ),
            // Elevated ray over low valley (skipped by coarse max_z pyramid)
            (
                "elevated valley miss",
                Vec3::new(-950.0, -800.0, 120.0),
                Vec3::new(950.0, -700.0, 120.0),
                Vec3::splat(-8.0),
                Vec3::splat(8.0),
                false,
            ),
            // High elevated ray above whole tile
            (
                "elevated sky miss",
                Vec3::new(-1200.0, -1200.0, 400.0),
                Vec3::new(1200.0, 1200.0, 380.0),
                Vec3::ZERO,
                Vec3::ZERO,
                false,
            ),
            // Outside-to-outside diagonal ray crossing the tile
            (
                "outside to outside",
                Vec3::new(-1600.0, -1400.0, 260.0),
                Vec3::new(1600.0, 1400.0, 30.0),
                Vec3::splat(-12.0),
                Vec3::splat(12.0),
                false,
            ),
        ];

        for (label, start, end, mins, maxs, capsule) in rays {
            let offset = (mins + maxs) * 0.5;
            let size_mins = mins - offset;
            let size_maxs = maxs - offset;
            let sphere =
                capsule.then(|| crate::clipmap::TraceSphere::from_symmetric_size(size_maxs));
            let tw = super::EgwTraceWork::with_sphere(
                start + offset,
                end + offset,
                size_mins,
                size_maxs,
                MASK_SOLID,
                sphere,
            );

            let mut dda = crate::clipmap::TraceResult::clear(end);
            let mut brute = crate::clipmap::TraceResult::clear(end);
            collider.trace(&tw, &mut dda);
            collider.trace_brute_force(&tw, &mut brute);

            assert!(
                (dda.fraction - brute.fraction).abs() <= 1e-6,
                "{label}: fraction mismatch dda={} vs brute={}",
                dda.fraction,
                brute.fraction
            );
            assert_eq!(dda.start_solid, brute.start_solid, "{label}: start_solid");
            assert_eq!(dda.all_solid, brute.all_solid, "{label}: all_solid");
            assert_eq!(dda.contents, brute.contents, "{label}: contents");
            assert_eq!(
                dda.surface_flags, brute.surface_flags,
                "{label}: surface_flags"
            );
            if brute.fraction < 1.0 {
                assert!(
                    (dda.plane_normal - brute.plane_normal).length() <= 1e-4,
                    "{label}: normal mismatch dda={:?} vs brute={:?}",
                    dda.plane_normal,
                    brute.plane_normal
                );
            }
        }

        // Degenerate NaN / Inf inputs must safely no-op without panic or hang.
        for bad_end in [
            Vec3::new(f32::NAN, 0.0, 0.0),
            Vec3::new(f32::INFINITY, 0.0, 0.0),
            Vec3::new(0.0, f32::NEG_INFINITY, 0.0),
        ] {
            let tw = super::EgwTraceWork::with_sphere(
                Vec3::new(0.0, 0.0, 200.0),
                bad_end,
                Vec3::ZERO,
                Vec3::ZERO,
                MASK_SOLID,
                None,
            );
            let mut tr = crate::clipmap::TraceResult::clear(bad_end);
            collider.trace(&tw, &mut tr);
            assert_eq!(tr.fraction, 1.0);
        }
    }

    #[test]
    fn spatial_grid_2d_dda_and_entity_index_queries() {
        let mut manifest = base_manifest();
        // Two walls along the +X/+Y diagonal: near wall at (200, 200), far wall at (900, 900).
        manifest.collision_brushes.push(make_box_brush(
            Vec3::new(160.0, 160.0, 0.0),
            Vec3::new(240.0, 240.0, 128.0),
            CONTENTS_SOLID,
            SURF_METAL,
        ));
        manifest.collision_brushes.push(make_box_brush(
            Vec3::new(860.0, 860.0, 0.0),
            Vec3::new(940.0, 940.0, 128.0),
            CONTENTS_SOLID,
            SURF_GRASS,
        ));

        let mut world = EgwCollisionWorld::from_manifest(&manifest, Vec::new());

        // Forward diagonal ray hits near wall (SURF_METAL); reverse hits far wall (SURF_GRASS).
        let fwd = world.box_trace(
            Vec3::new(-400.0, -400.0, 64.0),
            Vec3::new(1200.0, 1200.0, 64.0),
            Vec3::splat(-8.0),
            Vec3::splat(8.0),
            0,
            MASK_SOLID,
        );
        assert!(fwd.fraction < 0.5);
        assert_eq!(fwd.surface_flags, SURF_METAL);

        let rev = world.box_trace(
            Vec3::new(1200.0, 1200.0, 64.0),
            Vec3::new(-400.0, -400.0, 64.0),
            Vec3::splat(-8.0),
            Vec3::splat(8.0),
            0,
            MASK_SOLID,
        );
        assert!(rev.fraction < 0.5);
        assert_eq!(rev.surface_flags, SURF_GRASS);

        // Linked entity spatial index + zero-alloc `entities_in_box_into` scratch reuse.
        let e1 = LinkedEntity::with_world_bounds(
            12,
            Vec3::new(-200.0, -200.0, 64.0),
            Vec3::ZERO,
            Vec3::splat(-24.0),
            Vec3::splat(24.0),
            crate::contents::CONTENTS_BODY,
            None,
            ENTITYNUM_NONE,
        );
        let e2 = LinkedEntity::with_world_bounds(
            4,
            Vec3::new(-180.0, -180.0, 64.0),
            Vec3::ZERO,
            Vec3::splat(-24.0),
            Vec3::splat(24.0),
            crate::contents::CONTENTS_BODY,
            None,
            ENTITYNUM_NONE,
        );
        world.link_entity(e1);
        world.link_entity(e2);

        let mut scratch = vec![777];
        world.entities_in_box_into(
            Vec3::new(-250.0, -250.0, 0.0),
            Vec3::new(-100.0, -100.0, 128.0),
            &mut scratch,
            8,
        );
        assert_eq!(scratch, vec![4, 12]);
        world.entities_in_box_into(
            Vec3::new(-250.0, -250.0, 0.0),
            Vec3::new(-100.0, -100.0, 128.0),
            &mut scratch,
            1,
        );
        assert_eq!(scratch, vec![4]);

        let ent_tr = world.trace_world_and_entities(
            Vec3::new(-400.0, -400.0, 64.0),
            Vec3::new(1200.0, 1200.0, 64.0),
            Vec3::ZERO,
            Vec3::ZERO,
            ENTITYNUM_NONE,
            crate::contents::MASK_SHOT,
            false,
        );
        assert_eq!(ent_tr.entity_num, 12);
        assert!(ent_tr.fraction < fwd.fraction);
    }

    fn single_box_ibsp_world(mins: Vec3, maxs: Vec3, contents: u32) -> IbspCollisionWorld {
        use etgold_bsp::{
            BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspLeaf, BspMap, BspModel, BspPlane,
            BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
        };

        let planes = vec![
            BspPlane {
                normal: Vec3::NEG_X,
                dist: -mins.x,
            },
            BspPlane {
                normal: Vec3::X,
                dist: maxs.x,
            },
            BspPlane {
                normal: Vec3::NEG_Y,
                dist: -mins.y,
            },
            BspPlane {
                normal: Vec3::Y,
                dist: maxs.y,
            },
            BspPlane {
                normal: Vec3::NEG_Z,
                dist: -mins.z,
            },
            BspPlane {
                normal: Vec3::Z,
                dist: maxs.z,
            },
        ];
        let brush_sides: Vec<BspBrushSide> = (0..6)
            .map(|plane_num| BspBrushSide {
                plane_num,
                shader_num: 0,
            })
            .collect();
        let bsp = BspMap {
            header: etgold_bsp::BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: vec![BspShader {
                name: "textures/prefab/wall".to_owned(),
                surface_flags: 0,
                content_flags: contents as i32,
            }],
            planes,
            nodes: Vec::new(),
            leaves: vec![BspLeaf {
                cluster: 0,
                area: 0,
                mins: [mins.x as i32, mins.y as i32, mins.z as i32],
                maxs: [maxs.x as i32, maxs.y as i32, maxs.z as i32],
                first_leaf_face: 0,
                num_leaf_faces: 0,
                first_leaf_brush: 0,
                num_leaf_brushes: 1,
            }],
            leaf_faces: Vec::new(),
            leaf_brushes: vec![0],
            models: vec![BspModel {
                mins,
                maxs,
                first_face: 0,
                num_faces: 0,
                first_brush: 0,
                num_brushes: 1,
            }],
            brushes: vec![BspBrush {
                first_side: 0,
                num_sides: 6,
                shader_num: 0,
            }],
            brush_sides,
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid::empty(),
            vis_data: BspVisData::default(),
        };
        IbspCollisionWorld::from_bsp(&bsp, "")
    }

    #[test]
    fn bsp_prefab_collider_transforms_traces_normals_and_point_contents() {
        let local_mins = Vec3::new(-32.0, -64.0, 0.0);
        let local_maxs = Vec3::new(32.0, 64.0, 128.0);
        let ibsp = single_box_ibsp_world(local_mins, local_maxs, CONTENTS_SOLID);

        // Place prefab at (1000, 500, 100) rotated +90 deg yaw so local +X faces world +Y.
        let origin = Vec3::new(1000.0, 500.0, 100.0);
        let angles_deg = Vec3::new(0.0, 90.0, 0.0);
        let prefab = EgwBspPrefabCollider::new(origin, angles_deg, -1, ibsp);
        let world = EgwCollisionWorld::empty().with_bsp_prefabs([prefab]);
        assert_eq!(world.bsp_prefab_count(), 1);

        // Local X [-32, 32] rotates onto world Y [500-32, 500+32] = [468, 532].
        // Local Y [-64, 64] rotates onto world X [1000-64, 1000+64] = [936, 1064].
        // Sweep along -Y from (1000, 700, 164) to (1000, 400, 164): hits +Y face at y = 532.
        let hit = world.box_trace(
            Vec3::new(1000.0, 700.0, 164.0),
            Vec3::new(1000.0, 400.0, 164.0),
            Vec3::ZERO,
            Vec3::ZERO,
            0,
            CONTENTS_SOLID,
        );
        assert!(hit.fraction < 1.0, "expected trace to hit rotated prefab");
        assert!(
            (hit.end_pos.y - 532.0).abs() < 0.5,
            "end_pos.y={} expected ~532",
            hit.end_pos.y
        );
        assert!(
            hit.plane_normal.y > 0.99 && hit.plane_normal.x.abs() < 1e-3,
            "expected world +Y normal, got {:?}",
            hit.plane_normal
        );
        assert_eq!(hit.entity_num, ENTITYNUM_WORLD);

        // Capsule trace against the rotated prefab also hits cleanly.
        let cap = world.capsule_trace(
            Vec3::new(1000.0, 700.0, 164.0),
            Vec3::new(1000.0, 400.0, 164.0),
            Vec3::new(-16.0, -16.0, -24.0),
            Vec3::new(16.0, 16.0, 24.0),
            0,
            CONTENTS_SOLID,
        );
        assert!(cap.fraction < 1.0);
        assert!((cap.end_pos.y - 548.0).abs() < 0.5);

        // Miss outside rotated footprint (x = 1050 is inside rotated [-64, 64] = [936, 1064],
        // whereas y = 550 is outside [468, 532]).
        assert_eq!(
            world.point_contents(Vec3::new(1050.0, 500.0, 164.0), 0),
            CONTENTS_SOLID
        );
        assert_eq!(world.point_contents(Vec3::new(1000.0, 550.0, 164.0), 0), 0);
        assert_eq!(world.point_contents(Vec3::new(900.0, 500.0, 164.0), 0), 0);

        let miss = world.box_trace(
            Vec3::new(1000.0, 700.0, 164.0),
            Vec3::new(1000.0, 560.0, 164.0),
            Vec3::ZERO,
            Vec3::ZERO,
            0,
            CONTENTS_SOLID,
        );
        assert_eq!(miss.fraction, 1.0);
    }

    #[test]
    fn per_splat_layer_terrain_traces_return_distinct_surface_flags_and_footsteps() {
        // 17x17 flat tile over [-512, 512]^2 with a 4x4 RGBA splat map split into 4 biomes:
        //   SW (u<0.5, v<0.5): layer 0 = grass  (SURF_GRASS)
        //   SE (u>=0.5, v<0.5): layer 1 = road   (SURF_GRAVEL)
        //   NW (u<0.5, v>=0.5): layer 2 = rock   (SURF_RUBBLE -> FOOTSTEP_NORMAL)
        //   NE (u>=0.5, v>=0.5): layer 3 = snow  (SURF_SNOW)
        let res = 17_u32;
        let tile = EgwHeightfieldTile {
            origin_xy: [-512.0, -512.0],
            tile_size: 1024.0,
            resolution: res,
            min_z: 0.0,
            max_z: 256.0,
            height_path: "maps/test/biomes.ehf".to_owned(),
            splat_path: Some("maps/test/biomes_splat.png".to_owned()),
            surface_flags: SURF_METAL,
            material_layers: vec![
                "grass".to_owned(),
                "road".to_owned(),
                "rock".to_owned(),
                "snow".to_owned(),
            ],
            layer_surface_flags: vec![SURF_GRASS, SURF_GRAVEL, SURF_RUBBLE, SURF_SNOW],
        };
        let data = EgwHeightfieldTileData {
            width: res,
            height: res,
            min_z: 0.0,
            max_z: 256.0,
            samples: vec![0; (res * res) as usize],
        };

        let mut rgba = Vec::with_capacity(4 * 4 * 4);
        for y in 0..4 {
            for x in 0..4 {
                let px = match (x >= 2, y >= 2) {
                    (false, false) => [240_u8, 10, 5, 0],
                    (true, false) => [15, 230, 10, 0],
                    (false, true) => [10, 20, 225, 0],
                    (true, true) => [0, 10, 20, 225],
                };
                rgba.extend_from_slice(&px);
            }
        }

        let mut manifest = base_manifest();
        manifest.tiles.push(tile.clone());
        let hf = EgwHeightfieldData::new(tile, data).with_rgba_splat(4, 4, &rgba, 4);
        let world = EgwCollisionWorld::from_manifest(&manifest, vec![hf]);

        let cases = [
            (-256.0_f32, -256.0_f32, SURF_GRASS, FOOTSTEP_GRASS),
            (256.0, -256.0, SURF_GRAVEL, FOOTSTEP_GRAVEL),
            (-256.0, 256.0, SURF_RUBBLE, FOOTSTEP_NORMAL),
            (256.0, 256.0, SURF_SNOW, FOOTSTEP_SNOW),
        ];

        for (x, y, expected_flags, expected_step) in cases {
            assert_eq!(world.terrain_surface_flags_at(x, y), Some(expected_flags));

            let start = Vec3::new(x, y, 64.0);
            let end = Vec3::new(x, y, -32.0);
            let ray = world.box_trace(start, end, Vec3::ZERO, Vec3::ZERO, 0, MASK_SOLID);
            assert!(ray.fraction < 1.0);
            assert_eq!(ray.surface_flags, expected_flags);
            assert_eq!(footstep_for_surface(ray.surface_flags), expected_step);

            let cap = world.capsule_trace(start, end, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID);
            assert!(cap.fraction < 1.0);
            assert_eq!(cap.surface_flags, expected_flags);
            assert_eq!(footstep_for_surface(cap.surface_flags), expected_step);
        }
    }

    #[test]
    fn per_splat_layer_inherits_material_surface_flags_and_falls_back_when_absent() {
        let res = 9_u32;
        let data = EgwHeightfieldTileData {
            width: res,
            height: res,
            min_z: 0.0,
            max_z: 128.0,
            samples: vec![0; (res * res) as usize],
        };
        let tile = EgwHeightfieldTile {
            origin_xy: [0.0, 0.0],
            tile_size: 512.0,
            resolution: res,
            min_z: 0.0,
            max_z: 128.0,
            height_path: "maps/test/fallback.ehf".to_owned(),
            splat_path: None,
            surface_flags: SURF_GRAVEL,
            material_layers: vec!["grass".to_owned(), "snow".to_owned()],
            layer_surface_flags: Vec::new(),
        };

        let mut manifest = base_manifest();
        manifest.tiles.push(tile.clone());
        manifest.materials = vec![
            EgwMaterialRef {
                name: "grass".to_owned(),
                ktx2_path: None,
                fallback_path: "textures/terrain/grass.tga".to_owned(),
                normal_ktx2_path: None,
                normal_fallback_path: None,
                orm_ktx2_path: None,
                orm_fallback_path: None,
                surface_flags: SURF_GRASS,
                uv_world_size: None,
            },
            EgwMaterialRef {
                name: "snow".to_owned(),
                ktx2_path: None,
                fallback_path: "textures/terrain/snow.tga".to_owned(),
                normal_ktx2_path: None,
                normal_fallback_path: None,
                orm_ktx2_path: None,
                orm_fallback_path: None,
                surface_flags: SURF_SNOW,
                uv_world_size: None,
            },
        ];

        // 1. Without splat data attached, trace falls back cleanly to `tile.surface_flags`.
        let mut world =
            EgwCollisionWorld::from_manifest(&manifest, vec![EgwHeightfieldData::new(tile, data)]);
        let hit = world.box_trace(
            Vec3::new(128.0, 128.0, 64.0),
            Vec3::new(128.0, 128.0, -32.0),
            Vec3::ZERO,
            Vec3::ZERO,
            0,
            MASK_SOLID,
        );
        assert_eq!(hit.surface_flags, SURF_GRAVEL);

        // 2. Attaching splat layers activates material-inherited SURF_* flags, and an out-of-range
        //    layer index (3) still falls back safely to `tile.surface_flags`.
        let splat = EgwTileSplatLayers::from_dominant_layers(2, 2, vec![0, 1, 3, 1])
            .expect("valid 2x2 splat");
        assert!(world.set_tile_splat_layers(0, splat));
        assert_eq!(
            world.terrain_surface_flags_at(128.0, 128.0),
            Some(SURF_GRASS)
        );
        assert_eq!(
            world.terrain_surface_flags_at(384.0, 128.0),
            Some(SURF_SNOW)
        );
        assert_eq!(
            world.terrain_surface_flags_at(128.0, 384.0),
            Some(SURF_GRAVEL)
        );
    }

    #[test]
    fn tile_splat_layers_rgba_downsampling_and_esl_codec_round_trip() {
        // 4x4 RGBA splat downsampled to 2x2: each 2x2 quadrant has a distinct dominant channel.
        let mut rgba = Vec::with_capacity(4 * 4 * 4);
        for y in 0..4 {
            for x in 0..4 {
                let px = match (x >= 2, y >= 2) {
                    (false, false) => [200_u8, 20, 0, 0],
                    (true, false) => [10, 210, 0, 0],
                    (false, true) => [0, 10, 220, 0],
                    (true, true) => [0, 0, 10, 230],
                };
                rgba.extend_from_slice(&px);
            }
        }
        let down =
            EgwTileSplatLayers::from_rgba_downsampled(4, 4, &rgba, 4, 2).expect("valid downsample");
        assert_eq!((down.width, down.height), (2, 2));
        assert_eq!(down.dominant_layer, vec![0, 1, 2, 3]);

        // Round-trip compact ESL1 binary encoding.
        let encoded = down.encode_esl();
        let decoded = EgwTileSplatLayers::decode_esl(&encoded).expect("valid esl");
        assert_eq!(decoded, down);

        // Corrupt / truncated / oversized inputs return None without panicking.
        assert!(EgwTileSplatLayers::decode_esl(&encoded[..8]).is_none());
        let mut bad_magic = encoded;
        bad_magic[0] = b'X';
        assert!(EgwTileSplatLayers::decode_esl(&bad_magic).is_none());
        let bad_rgba = EgwTileSplatLayers::from_rgba(4, 4, &rgba[..12], 4);
        assert!(bad_rgba.is_none());
        let bad_dims = EgwTileSplatLayers::from_dominant_layers(0, 4, Vec::new());
        assert!(bad_dims.is_none());
    }

    #[test]
    fn heightfield_cutout_mask_lets_traces_pass_through_hole_while_neighbors_stay_solid() {
        // 17x17 flat tile (16x16 quads, exercises mip-pyramid traversal) over [0..1024]^2 at z=64.
        // Each quad is 64x64 Quake units.
        let res = 17_u32;
        let tile = EgwHeightfieldTile {
            origin_xy: [0.0, 0.0],
            tile_size: 1024.0,
            resolution: res,
            min_z: 0.0,
            max_z: 128.0,
            height_path: "maps/bunker/tile_0.ehf".to_owned(),
            splat_path: None,
            surface_flags: SURF_GRASS,
            material_layers: Vec::new(),
            layer_surface_flags: Vec::new(),
        };
        let data = EgwHeightfieldTileData {
            width: res,
            height: res,
            min_z: 0.0,
            max_z: 128.0,
            // Midpoint ~32768 -> flat ground at z ~= 64.0.
            samples: vec![32768; (res * res) as usize],
        };

        // Punch a 4x4 bunker entrance hole at quads cx=6..10, cy=6..10 (world x,y in [384..640]).
        let mut mask = EgwHeightfieldCutoutMask::new(res - 1, res - 1).expect("mask");
        for cy in 6..10 {
            for cx in 6..10 {
                mask.set_cell_cutout(cx, cy, true);
            }
        }
        let ecm1 = mask.encode_ecm1();

        let mut manifest = base_manifest();
        manifest.world_mins = [0.0, 0.0, -128.0];
        manifest.world_maxs = [1024.0, 1024.0, 256.0];
        manifest.tiles = vec![tile.clone()];

        let hf = EgwHeightfieldData::new(tile.clone(), data.clone()).with_ecm1_cutout(&ecm1);
        let world = EgwCollisionWorld::from_manifest(&manifest, vec![hf]);

        // 1. Ray, infantry standing box, capsule, and zero-length position test pass straight
        //    through the center of the cutout hole (512, 512) without colliding.
        let hole_ray = world.box_trace(
            Vec3::new(512.0, 512.0, 160.0),
            Vec3::new(512.0, 512.0, -32.0),
            Vec3::ZERO,
            Vec3::ZERO,
            0,
            MASK_SOLID,
        );
        assert_eq!(hole_ray.fraction, 1.0);
        assert!(!hole_ray.start_solid && !hole_ray.all_solid);

        let hole_box = world.box_trace(
            Vec3::new(512.0, 512.0, 160.0),
            Vec3::new(512.0, 512.0, -32.0),
            Vec3::new(-18.0, -18.0, -24.0),
            Vec3::new(18.0, 18.0, 48.0),
            0,
            MASK_SOLID,
        );
        assert_eq!(hole_box.fraction, 1.0);
        assert!(!hole_box.start_solid && !hole_box.all_solid);

        let hole_capsule = world.capsule_trace(
            Vec3::new(512.0, 512.0, 160.0),
            Vec3::new(512.0, 512.0, -32.0),
            Vec3::new(-18.0, -18.0, -24.0),
            Vec3::new(18.0, 18.0, 48.0),
            0,
            MASK_SOLID,
        );
        assert_eq!(hole_capsule.fraction, 1.0);

        let hole_pos_test = world.box_trace(
            Vec3::new(512.0, 512.0, 32.0),
            Vec3::new(512.0, 512.0, 32.0),
            Vec3::new(-18.0, -18.0, -24.0),
            Vec3::new(18.0, 18.0, 48.0),
            0,
            MASK_SOLID,
        );
        assert!(!hole_pos_test.start_solid && !hole_pos_test.all_solid);

        // point_contents and terrain_surface_flags_at treat the cutout hole as empty air.
        assert_eq!(
            world.point_contents(Vec3::new(512.0, 512.0, 32.0), 0) & CONTENTS_SOLID,
            0
        );
        assert_eq!(world.terrain_surface_flags_at(512.0, 512.0), None);

        // 2. Solid neighboring cells outside the hole still collide accurately and report solid.
        let solid_hit = world.box_trace(
            Vec3::new(160.0, 160.0, 160.0),
            Vec3::new(160.0, 160.0, -32.0),
            Vec3::ZERO,
            Vec3::ZERO,
            0,
            MASK_SOLID,
        );
        assert!(solid_hit.fraction < 1.0);
        assert!((solid_hit.end_pos.z - 64.0).abs() < 0.25);
        assert_eq!(solid_hit.surface_flags, SURF_GRASS);
        assert_ne!(
            world.point_contents(Vec3::new(160.0, 160.0, 32.0), 0) & CONTENTS_SOLID,
            0
        );
        assert_eq!(
            world.terrain_surface_flags_at(160.0, 160.0),
            Some(SURF_GRASS)
        );

        // 3. Mip-pyramid trace and brute-force trace match identically across the hole boundary.
        let collider = super::EgwHeightfieldCollider::from_entry(
            EgwHeightfieldData::new(tile.clone(), data.clone()).with_cutout_mask(mask),
        )
        .expect("collider");
        let tw = super::EgwTraceWork::with_sphere(
            Vec3::new(320.0, 512.0, 128.0),
            Vec3::new(704.0, 512.0, 0.0),
            Vec3::ZERO,
            Vec3::ZERO,
            MASK_SOLID,
            None,
        );
        let mut fast = TraceResult::clear(tw.end);
        let mut brute = TraceResult::clear(tw.end);
        collider.trace(&tw, &mut fast);
        collider.trace_brute_force(&tw, &mut brute);
        assert!((fast.fraction - brute.fraction).abs() < 1e-5);

        // 4. Malformed ECM1 bytes degrade gracefully to solid terrain without panicking.
        let bad_hf = EgwHeightfieldData::new(tile, data).with_ecm1_cutout(b"BAD!");
        assert!(bad_hf.cutout_mask.is_none());
        let solid_world = EgwCollisionWorld::from_manifest(&manifest, vec![bad_hf]);
        assert_ne!(
            solid_world.point_contents(Vec3::new(512.0, 512.0, 32.0), 0) & CONTENTS_SOLID,
            0
        );
    }
}
