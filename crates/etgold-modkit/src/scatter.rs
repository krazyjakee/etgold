//! Declarative foliage and prop scatter compiler (`[[world.scatter]]`, issue #144).
//!
//! Deterministically populates trees, bushes, rocks, and other static props across `.egw` terrain
//! tiles using grayscale density masks and/or biome splat channels, honoring terrain elevation,
//! slope bounds, minimum spacing, and automatic clearance margins around worldspawn brushwork,
//! manually placed props, player spawns (`info_player_*`, `team_CTF_*`), and vehicle pads
//! (`vehicle_spawn`).
//!
//! Pure Rust (Bevy-free) and strictly id Tech 3 `+Z`-up. Uses [`crate::noise::SplitMix64`] so
//! output is 100% deterministic for any given `seed`.

use std::io::Cursor;
use std::path::Path;

use etgold_bsp::{EGW_HARD_COORD_BOUND, EgwInstance, EgwLodEntry};
use glam::{Vec2, Vec3};
use image::{GrayImage, ImageFormat, ImageReader, RgbaImage};

use crate::ModkitError;
use crate::command_map::heightfield_bounds_xy;
use crate::manifest::{
    DEFAULT_WORLD_LOD1_DISTANCE, WorldScatterPropSpec, WorldScatterSpec, WorldSpec,
};
use crate::noise::SplitMix64;
use crate::terrain_import::read_bounded_file;
use crate::world::HeightfieldTileInput;

/// Maximum width or height accepted for scatter density or exclusion mask images.
const MAX_SCATTER_MASK_DIM: u32 = 8193;
/// Decoder memory allocation cap for scatter masks (128 MiB).
const MAX_SCATTER_MASK_ALLOC: u64 = 128 << 20;
/// Maximum file size accepted for a scatter mask image on disk (64 MiB).
const MAX_SCATTER_MASK_FILE_BYTES: u64 = 64 << 20;
/// Upper bound on jittered-grid candidate cells evaluated per scatter rule.
const MAX_SCATTER_CANDIDATES: u64 = 4_000_000;

/// World-space XY exclusion zones collected from `.map` brushwork, manually placed props,
/// player spawns, and vehicle pads.
#[derive(Debug, Default, Clone)]
pub struct ScatterExclusions {
    /// Solid worldspawn and inline brush XY footprints `(mins_xy, maxs_xy)`.
    pub brush_aabbs: Vec<([f32; 2], [f32; 2])>,
    /// Point exclusion centers (placed props, `info_player_*`, `team_CTF_*`, `vehicle_spawn`).
    pub points: Vec<[f32; 2]>,
}

impl ScatterExclusions {
    /// Returns `true` if `p` violates `clearance` around any brush AABB or exclusion point.
    #[must_use]
    pub fn is_blocked(&self, p: Vec2, clearance: f32) -> bool {
        let clearance_sq = clearance * clearance;
        for &(lo, hi) in &self.brush_aabbs {
            let dx = (lo[0] - p.x).max(0.0).max(p.x - hi[0]);
            let dy = (lo[1] - p.y).max(0.0).max(p.y - hi[1]);
            if clearance <= 0.0 {
                if dx == 0.0 && dy == 0.0 {
                    return true;
                }
            } else if dx * dx + dy * dy < clearance_sq {
                return true;
            }
        }
        if clearance > 0.0 {
            for &[cx, cy] in &self.points {
                let d = p - Vec2::new(cx, cy);
                if d.length_squared() < clearance_sq {
                    return true;
                }
            }
        }
        false
    }
}

/// Decoded optional grayscale density and exclusion masks for one [`WorldScatterSpec`] rule.
///
/// Mask row `0` corresponds to the scatter domain's `min_y` and row `height - 1` to `max_y`,
/// matching heightfield and splat map UV orientation (`u` along `+X`, `v` along `+Y`).
#[derive(Debug, Default, Clone)]
pub struct ScatterMasks {
    /// Grayscale density mask (`0` = no placement, `255` = full density).
    pub density: Option<GrayImage>,
    /// Grayscale exclusion mask (`>= 128` blocks placement).
    pub exclusion: Option<GrayImage>,
}

/// Decodes a grayscale mask image with bounded limits, using `ImageFormat::from_path` with a
/// content-sniffing fallback.
///
/// # Errors
/// Returns a human-readable error if the image cannot be decoded or exceeds size caps.
pub fn decode_gray_mask(bytes: &[u8], path: &Path) -> Result<GrayImage, String> {
    let mut reader = match ImageFormat::from_path(path) {
        Ok(fmt) => ImageReader::with_format(Cursor::new(bytes), fmt),
        Err(_) => ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| format!("read scatter mask '{}': {e}", path.display()))?,
    };
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SCATTER_MASK_DIM);
    limits.max_image_height = Some(MAX_SCATTER_MASK_DIM);
    limits.max_alloc = Some(MAX_SCATTER_MASK_ALLOC);
    reader.limits(limits);
    let img = reader
        .decode()
        .map_err(|e| format!("invalid scatter mask '{}': {e}", path.display()))?;
    let gray = img.into_luma8();
    let (w, h) = gray.dimensions();
    if w == 0 || h == 0 {
        return Err(format!("scatter mask '{}' is empty", path.display()));
    }
    Ok(gray)
}

/// Compiles one [`WorldScatterSpec`] rule deterministically into [`EgwInstance`] placements.
///
/// # Errors
/// Returns an error if terrain bounds are missing, `min_spacing` produces more candidate cells
/// than [`MAX_SCATTER_CANDIDATES`], or prop weights are invalid.
pub fn scatter_rule_instances(
    rule: &WorldScatterSpec,
    heightfields: &[HeightfieldTileInput],
    tile_splats: &[Option<RgbaImage>],
    masks: &ScatterMasks,
    exclusions: &ScatterExclusions,
    max_instances: usize,
) -> Result<Vec<EgwInstance>, String> {
    if max_instances == 0 || rule.max_count == Some(0) || rule.props.is_empty() {
        return Ok(Vec::new());
    }
    if !rule.min_spacing.is_finite() || rule.min_spacing < 1.0 {
        return Err(format!(
            "min_spacing must be finite and at least 1.0, got {}",
            rule.min_spacing
        ));
    }
    let (mins_xy, maxs_xy) = match (rule.bounds_mins, rule.bounds_maxs) {
        (Some(lo), Some(hi)) => (lo, hi),
        _ => heightfield_bounds_xy(heightfields)
            .ok_or_else(|| "scatter requires at least one heightfield tile".to_owned())?,
    };
    let span_x = maxs_xy[0] - mins_xy[0];
    let span_y = maxs_xy[1] - mins_xy[1];
    if !span_x.is_finite() || !span_y.is_finite() || span_x <= 0.0 || span_y <= 0.0 {
        return Ok(Vec::new());
    }

    let step = rule.min_spacing;
    let nx_u64 = ((span_x / step).ceil() as u64).max(1);
    let ny_u64 = ((span_y / step).ceil() as u64).max(1);
    let total_cells = nx_u64.saturating_mul(ny_u64);
    if total_cells > MAX_SCATTER_CANDIDATES {
        return Err(format!(
            "scatter grid {nx_u64}x{ny_u64} ({total_cells} cells) exceeds limit \
             ({MAX_SCATTER_CANDIDATES}); increase min_spacing or narrow scatter bounds"
        ));
    }
    let nx = nx_u64 as usize;
    let ny = ny_u64 as usize;

    let total_weight: f64 = rule.props.iter().map(|p| f64::from(p.weight)).sum();
    if !total_weight.is_finite() || total_weight <= 0.0 {
        return Err("scatter prop weights must sum to a positive finite value".to_owned());
    }

    let mut rng = SplitMix64::new(rule.seed);
    let mut prev_row: Vec<Option<Vec2>> = vec![None; nx];
    let mut curr_row: Vec<Option<Vec2>> = vec![None; nx];
    let min_spacing_sq = step * step;
    let cap = rule
        .max_count
        .map_or(max_instances, |c| (c as usize).min(max_instances));
    let use_reservoir = rule.max_count.is_some();

    let mut out = Vec::new();
    let mut accepted_seen: usize = 0;

    for iy in 0..ny {
        curr_row.fill(None);
        for ix in 0..nx {
            let jx = rng.next_f32();
            let jy = rng.next_f32();
            let wx = mins_xy[0] + (ix as f32 + jx) * step;
            let wy = mins_xy[1] + (iy as f32 + jy) * step;
            if wx > maxs_xy[0] || wy > maxs_xy[1] {
                continue;
            }
            let Some((tile_idx, tile, u_tile, v_tile)) = find_tile(heightfields, wx, wy) else {
                continue;
            };

            let z = sample_height(tile, u_tile, v_tile);
            if let Some(min_z) = rule.min_z
                && z < min_z
            {
                continue;
            }
            if let Some(max_z) = rule.max_z
                && z > max_z
            {
                continue;
            }
            let place_z = z + rule.z_offset;
            if !place_z.is_finite()
                || !(-EGW_HARD_COORD_BOUND..=EGW_HARD_COORD_BOUND).contains(&place_z)
            {
                continue;
            }

            let normal = sample_normal(tile, u_tile, v_tile);
            let slope_deg = normal.z.clamp(-1.0, 1.0).acos().to_degrees();
            if slope_deg < rule.min_slope_deg || slope_deg > rule.max_slope_deg {
                continue;
            }

            let u_world = ((wx - mins_xy[0]) / span_x).clamp(0.0, 1.0);
            let v_world = ((wy - mins_xy[1]) / span_y).clamp(0.0, 1.0);

            if let Some(excl) = &masks.exclusion
                && sample_gray(excl, u_world, v_world) >= 0.5
            {
                continue;
            }

            let mut prob = rule.density;
            if let Some(density_img) = &masks.density {
                prob *= sample_gray(density_img, u_world, v_world);
            }
            if let Some(channel) = rule.splat_channel {
                let splat_w = tile_splats
                    .get(tile_idx)
                    .and_then(Option::as_ref)
                    .map_or(0.0, |img| {
                        sample_splat_channel(img, channel, u_tile, v_tile)
                    });
                prob *= splat_w;
            }
            prob = prob.clamp(0.0, 1.0);
            if prob <= 0.0 || (prob < 1.0 && rng.next_f32() >= prob) {
                continue;
            }

            let pos2 = Vec2::new(wx, wy);
            if exclusions.is_blocked(pos2, rule.clearance) {
                continue;
            }
            if violates_min_spacing(pos2, ix, &prev_row, &curr_row, min_spacing_sq) {
                continue;
            }

            curr_row[ix] = Some(pos2);
            let prop = pick_weighted_prop(&rule.props, total_weight, &mut rng);
            let yaw = if rule.random_yaw {
                rng.next_f32() * 360.0
            } else {
                0.0
            };
            let [s_min, s_max] = rule.scale_range;
            let scale = if (s_max - s_min).abs() <= f32::EPSILON {
                s_min
            } else {
                rng.range(s_min, s_max)
            };
            let instance = build_scatter_instance(prop, [wx, wy, place_z], yaw, scale);

            if use_reservoir {
                if out.len() < cap {
                    out.push(instance);
                } else {
                    let slot = rng.index(accepted_seen + 1);
                    if slot < cap {
                        out[slot] = instance;
                    }
                }
                accepted_seen += 1;
            } else if out.len() < cap {
                out.push(instance);
            } else {
                tracing::warn!(
                    cap,
                    "scatter rule reached MAX_EGW_INSTANCES budget; remaining candidates skipped"
                );
                return Ok(out);
            }
        }
        std::mem::swap(&mut prev_row, &mut curr_row);
    }

    Ok(out)
}

/// Compiles all `[[world.scatter]]` rules for a `[world]` pack.
pub(crate) fn compile_world_scatter(
    pack_dir: &Path,
    world: &WorldSpec,
    heightfields: &[HeightfieldTileInput],
    tile_splats: &[Option<RgbaImage>],
    exclusions: &ScatterExclusions,
    max_instances: usize,
) -> Result<Vec<EgwInstance>, ModkitError> {
    if world.scatter.is_empty() {
        return Ok(Vec::new());
    }
    if heightfields.is_empty() {
        return Err(ModkitError::Content(
            "[world.scatter] requires at least one heightfield tile".to_owned(),
        ));
    }

    let mut all = Vec::new();
    for (idx, rule) in world.scatter.iter().enumerate() {
        let remaining = max_instances.saturating_sub(all.len());
        if remaining == 0 {
            tracing::warn!(
                rule = idx + 1,
                max_instances,
                "scatter instance budget exhausted; skipping remaining scatter rules"
            );
            break;
        }
        let density = match &rule.density_mask {
            Some(rel) => {
                let full = pack_dir.join(rel);
                let bytes = read_bounded_file(&full, MAX_SCATTER_MASK_FILE_BYTES)?;
                Some(decode_gray_mask(&bytes, &full).map_err(|e| {
                    ModkitError::Content(format!(
                        "[[world.scatter]] #{} density_mask: {e}",
                        idx + 1
                    ))
                })?)
            }
            None => None,
        };
        let exclusion = match &rule.exclusion_mask {
            Some(rel) => {
                let full = pack_dir.join(rel);
                let bytes = read_bounded_file(&full, MAX_SCATTER_MASK_FILE_BYTES)?;
                Some(decode_gray_mask(&bytes, &full).map_err(|e| {
                    ModkitError::Content(format!(
                        "[[world.scatter]] #{} exclusion_mask: {e}",
                        idx + 1
                    ))
                })?)
            }
            None => None,
        };
        let masks = ScatterMasks { density, exclusion };
        let generated = scatter_rule_instances(
            rule,
            heightfields,
            tile_splats,
            &masks,
            exclusions,
            remaining,
        )
        .map_err(|e| ModkitError::Content(format!("[[world.scatter]] #{}: {e}", idx + 1)))?;
        all.extend(generated);
    }

    Ok(all)
}

fn violates_min_spacing(
    p: Vec2,
    ix: usize,
    prev_row: &[Option<Vec2>],
    curr_row: &[Option<Vec2>],
    min_spacing_sq: f32,
) -> bool {
    let neighbors = [
        ix.checked_sub(1).and_then(|x| curr_row[x]),
        ix.checked_sub(1).and_then(|x| prev_row[x]),
        prev_row[ix],
        prev_row.get(ix + 1).copied().flatten(),
    ];
    neighbors
        .into_iter()
        .flatten()
        .any(|q| (p - q).length_squared() < min_spacing_sq)
}

fn pick_weighted_prop<'a>(
    props: &'a [WorldScatterPropSpec],
    total_weight: f64,
    rng: &mut SplitMix64,
) -> &'a WorldScatterPropSpec {
    let Some((last, head)) = props.split_last() else {
        unreachable!("scatter rule props must be non-empty");
    };
    let mut target = f64::from(rng.next_f32()) * total_weight;
    for prop in head {
        let w = f64::from(prop.weight);
        if target < w {
            return prop;
        }
        target -= w;
    }
    last
}

fn build_scatter_instance(
    prop: &WorldScatterPropSpec,
    origin: [f32; 3],
    yaw_deg: f32,
    scale: f32,
) -> EgwInstance {
    let lod_models = match &prop.lod1_model {
        Some(lod1) => vec![EgwLodEntry {
            max_distance: prop.lod1_dist.unwrap_or(DEFAULT_WORLD_LOD1_DISTANCE),
            model_path: lod1.clone(),
        }],
        None => Vec::new(),
    };
    EgwInstance {
        model_path: prop.model.clone(),
        origin,
        angles_deg: [0.0, yaw_deg, 0.0],
        scale,
        hlod_cluster: None,
        gameplay_occluder: prop.gameplay_occluder,
        portal_area: -1,
        lod_models,
    }
}

fn find_tile<'a>(
    tiles: &'a [HeightfieldTileInput],
    wx: f32,
    wy: f32,
) -> Option<(usize, &'a HeightfieldTileInput, f32, f32)> {
    for (idx, tile) in tiles.iter().enumerate() {
        let max_x = tile.origin_xy[0] + tile.tile_size;
        let max_y = tile.origin_xy[1] + tile.tile_size;
        if (tile.origin_xy[0]..=max_x).contains(&wx) && (tile.origin_xy[1]..=max_y).contains(&wy) {
            let u = ((wx - tile.origin_xy[0]) / tile.tile_size).clamp(0.0, 1.0);
            let v = ((wy - tile.origin_xy[1]) / tile.tile_size).clamp(0.0, 1.0);
            return Some((idx, tile, u, v));
        }
    }
    None
}

fn grid_height(tile: &HeightfieldTileInput, x: usize, y: usize) -> f32 {
    let res = tile.resolution as usize;
    if res == 0 || tile.samples.is_empty() {
        return tile.min_z;
    }
    let cx = x.min(res - 1);
    let cy = y.min(res - 1);
    let Some(&raw) = tile.samples.get(cy * res + cx) else {
        return tile.min_z;
    };
    tile.min_z + (f32::from(raw) / f32::from(u16::MAX)) * (tile.max_z - tile.min_z)
}

fn sample_height(tile: &HeightfieldTileInput, u: f32, v: f32) -> f32 {
    let res = tile.resolution as usize;
    if res < 2 || tile.samples.len() < res * res {
        return tile.min_z;
    }
    let max_idx = res - 1;
    let fx = u.clamp(0.0, 1.0) * max_idx as f32;
    let fy = v.clamp(0.0, 1.0) * max_idx as f32;
    let x0 = (fx.floor() as usize).min(max_idx);
    let y0 = (fy.floor() as usize).min(max_idx);
    let x1 = (x0 + 1).min(max_idx);
    let y1 = (y0 + 1).min(max_idx);
    let tx = (fx - x0 as f32).clamp(0.0, 1.0);
    let ty = (fy - y0 as f32).clamp(0.0, 1.0);
    let h00 = grid_height(tile, x0, y0);
    let h10 = grid_height(tile, x1, y0);
    let h01 = grid_height(tile, x0, y1);
    let h11 = grid_height(tile, x1, y1);
    let hx0 = h00 + (h10 - h00) * tx;
    let hx1 = h01 + (h11 - h01) * tx;
    hx0 + (hx1 - hx0) * ty
}

fn sample_normal(tile: &HeightfieldTileInput, u: f32, v: f32) -> Vec3 {
    if tile.resolution < 2 || !tile.tile_size.is_finite() || tile.tile_size <= 0.0 {
        return Vec3::Z;
    }
    let uc = u.clamp(0.0, 1.0);
    let vc = v.clamp(0.0, 1.0);
    let step = 1.0 / (tile.resolution - 1) as f32;
    let u0 = (uc - step).max(0.0);
    let u1 = (uc + step).min(1.0);
    let v0 = (vc - step).max(0.0);
    let v1 = (vc + step).min(1.0);
    let dx = (u1 - u0) * tile.tile_size;
    let dy = (v1 - v0) * tile.tile_size;
    let dh_dx = if dx > 0.0 {
        (sample_height(tile, u1, vc) - sample_height(tile, u0, vc)) / dx
    } else {
        0.0
    };
    let dh_dy = if dy > 0.0 {
        (sample_height(tile, uc, v1) - sample_height(tile, uc, v0)) / dy
    } else {
        0.0
    };
    let n = Vec3::new(-dh_dx, -dh_dy, 1.0).normalize_or_zero();
    if n == Vec3::ZERO { Vec3::Z } else { n }
}

fn sample_gray(mask: &GrayImage, u: f32, v: f32) -> f32 {
    let (w, h) = mask.dimensions();
    if w == 0 || h == 0 {
        return 0.0;
    }
    let sx = ((u.clamp(0.0, 1.0) * (w - 1) as f32).round() as u32).min(w - 1);
    let sy = ((v.clamp(0.0, 1.0) * (h - 1) as f32).round() as u32).min(h - 1);
    f32::from(mask.get_pixel(sx, sy).0[0]) / 255.0
}

fn sample_splat_channel(splat: &RgbaImage, channel: u8, u: f32, v: f32) -> f32 {
    let (w, h) = splat.dimensions();
    let idx = usize::from(channel);
    if w == 0 || h == 0 || idx >= 4 {
        return 0.0;
    }
    let sx = ((u.clamp(0.0, 1.0) * (w - 1) as f32).round() as u32).min(w - 1);
    let sy = ((v.clamp(0.0, 1.0) * (h - 1) as f32).round() as u32).min(h - 1);
    f32::from(splat.get_pixel(sx, sy).0[idx]) / 255.0
}

#[cfg(test)]
mod tests {
    use image::{Luma, Rgba};

    use super::*;

    fn flat_tile(origin_xy: [f32; 2], tile_size: f32, z: f32) -> HeightfieldTileInput {
        HeightfieldTileInput {
            origin_xy,
            tile_size,
            min_z: z,
            max_z: z + 256.0,
            resolution: 9,
            samples: vec![0; 81],
            surface_flags: 0,
            splat_path: None,
            material_layers: Vec::new(),
        }
    }

    fn base_rule(seed: u64) -> WorldScatterSpec {
        WorldScatterSpec {
            name: Some("test_trees".to_owned()),
            seed,
            density_mask: None,
            splat_channel: None,
            exclusion_mask: None,
            bounds_mins: None,
            bounds_maxs: None,
            min_spacing: 128.0,
            density: 1.0,
            max_count: None,
            min_slope_deg: 0.0,
            max_slope_deg: 35.0,
            min_z: None,
            max_z: None,
            scale_range: [0.85, 1.25],
            random_yaw: true,
            z_offset: -6.0,
            clearance: 96.0,
            props: vec![
                WorldScatterPropSpec {
                    model: "models/pine.glb".to_owned(),
                    weight: 3.0,
                    lod1_model: Some("models/pine_lod1.glb".to_owned()),
                    lod1_dist: Some(2500.0),
                    gameplay_occluder: true,
                },
                WorldScatterPropSpec {
                    model: "models/rock.glb".to_owned(),
                    weight: 1.0,
                    lod1_model: None,
                    lod1_dist: None,
                    gameplay_occluder: false,
                },
            ],
        }
    }

    #[test]
    fn scatter_is_deterministic_respects_spacing_and_density_mask() {
        let tile = flat_tile([-1024.0, -1024.0], 2048.0, 32.0);
        // Density mask: white on the east half (x >= 0), black on the west half (x < 0).
        let mask = GrayImage::from_fn(32, 32, |x, _y| Luma([if x >= 16 { 255 } else { 0 }]));
        let masks = ScatterMasks {
            density: Some(mask),
            exclusion: None,
        };
        let rule = base_rule(1337);
        let excl = ScatterExclusions::default();

        let first = scatter_rule_instances(
            &rule,
            std::slice::from_ref(&tile),
            &[],
            &masks,
            &excl,
            4096,
        )
        .expect("first scatter");
        let second = scatter_rule_instances(
            &rule,
            std::slice::from_ref(&tile),
            &[],
            &masks,
            &excl,
            4096,
        )
        .expect("second scatter");
        assert_eq!(first, second, "same seed must yield identical instances");
        assert!(!first.is_empty());

        let other = scatter_rule_instances(
            &base_rule(9001),
            std::slice::from_ref(&tile),
            &[],
            &masks,
            &excl,
            4096,
        )
        .expect("different seed");
        assert_ne!(first, other, "different seed should change placements");

        for (i, inst) in first.iter().enumerate() {
            assert!(
                inst.origin[0] >= -64.0,
                "density mask should restrict placements to east half, got {:?}",
                inst.origin
            );
            assert!((inst.origin[2] - 26.0).abs() < 1e-3, "z_offset applied");
            assert!((0.85..=1.25).contains(&inst.scale));
            assert!((0.0..360.0).contains(&inst.angles_deg[1]));
            if inst.model_path == "models/pine.glb" {
                assert!(inst.gameplay_occluder);
                assert_eq!(inst.lod_models.len(), 1);
                assert_eq!(inst.lod_models[0].max_distance, 2500.0);
            }
            for other_inst in &first[i + 1..] {
                let d = Vec2::new(inst.origin[0], inst.origin[1])
                    - Vec2::new(other_inst.origin[0], other_inst.origin[1]);
                assert!(
                    d.length() + 1e-3 >= rule.min_spacing,
                    "min_spacing violated: {} < {}",
                    d.length(),
                    rule.min_spacing
                );
            }
        }
    }

    #[test]
    fn scatter_filters_by_splat_channel_slope_height_and_exclusions() {
        // Sloped west-to-east ramp: flat for x <= 0 (z = 0), steep 45-deg rise for x > 0.
        let res = 17u32;
        let tile_size = 2048.0f32;
        let max_z = 1024.0f32;
        let mut samples = Vec::with_capacity((res * res) as usize);
        for _y in 0..res {
            for x in 0..res {
                let wx = -1024.0 + (x as f32 / (res - 1) as f32) * tile_size;
                let z = if wx <= 0.0 { 0.0 } else { wx };
                let s = ((z / max_z).clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16;
                samples.push(s);
            }
        }
        let tile = HeightfieldTileInput {
            origin_xy: [-1024.0, -1024.0],
            tile_size,
            min_z: 0.0,
            max_z,
            resolution: res,
            samples,
            surface_flags: 0,
            splat_path: Some("maps/test/splat_0.tga".to_owned()),
            material_layers: vec!["dirt".to_owned(), "grass".to_owned()],
        };
        // Splat map: green channel (1) active only in the northern half (y >= 0).
        let splat = RgbaImage::from_fn(32, 32, |_x, y| {
            if y >= 16 {
                Rgba([0, 255, 0, 0])
            } else {
                Rgba([255, 0, 0, 0])
            }
        });

        let mut rule = base_rule(77);
        rule.splat_channel = Some(1);
        rule.max_slope_deg = 15.0;
        rule.min_z = Some(-10.0);
        rule.max_z = Some(64.0);
        rule.min_spacing = 96.0;
        rule.clearance = 160.0;

        let excl = ScatterExclusions {
            brush_aabbs: vec![([-700.0, 200.0], [-500.0, 400.0])],
            points: vec![[-256.0, 512.0]],
        };
        let instances = scatter_rule_instances(
            &rule,
            std::slice::from_ref(&tile),
            &[Some(splat)],
            &ScatterMasks::default(),
            &excl,
            2048,
        )
        .expect("filtered scatter");
        assert!(!instances.is_empty());

        for inst in &instances {
            let p = Vec2::new(inst.origin[0], inst.origin[1]);
            // Splat channel 1 restricts to northern half (y >= 0, within half-texel rounding).
            assert!(p.y >= -64.0, "expected y in grass splat zone, got {p:?}");
            // 45-degree slope on east half rejected by max_slope_deg = 15.
            assert!(p.x <= 64.0, "expected flat west half, got {p:?}");
            // Brush & spawn clearance respected.
            assert!(
                !excl.is_blocked(p, rule.clearance),
                "instance {p:?} violated exclusion clearance"
            );
        }
    }
}
