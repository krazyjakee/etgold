//! Offline interior lighting probe grid baker (`EPV1`) and TrenchBroom portal/prefab authoring
//! parser for `.egw` worlds.
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed Z-up (`glam::Vec3`):
//! - [`bake_probe_grid`]: casts a deterministic golden-spiral upper-hemisphere of sky rays and
//!   attenuated point-light shadow rays against solid [`EgwCollisionBrush`] geometry to compute
//!   per-cell `sky_visibility` (`0.0..=1.0`) and RGB indirect irradiance (`[f32; 3]`), auto-scaling
//!   cell spacing to strictly stay within [`MAX_EGW_PROBE_CELLS`].
//! - [`ProbeGrid::encode_epv1`] / [`ProbeGrid::decode_epv1`]: compact, validated binary `EPV1`
//!   probe payload codec suitable for packing inside `.pk3` worlds and sampling at runtime.
//! - [`sample_probe_grid`]: smooth trilinear probe interpolation in Z-up world space.
//! - [`extract_portal_areas_and_prefabs`]: parses TrenchBroom `func_portal_area` /
//!   `info_portal_area` and `misc_bsp_prefab` / `info_bsp_prefab` entities into [`EgwPortalArea`]
//!   and [`EgwBspPrefab`] manifest entries.

use std::f32::consts::TAU;

pub use etgold_bsp::egw::{EPV_MAGIC, EPV_VERSION};
use etgold_bsp::{
    BspEntity, EGW_HARD_COORD_BOUND, EgwBspPrefab, EgwCollisionBrush, EgwManifest, EgwPortalArea,
    EgwProbeVolume, MAX_EGW_PORTAL_AREAS, MAX_EGW_PREFABS, MAX_EGW_PROBE_CELLS, parse_vec3,
};
use etgold_physics::{CONTENTS_PLAYERCLIP, CONTENTS_SOLID};
use glam::Vec3;

/// Single baked irradiance & sky-visibility probe cell (`EPV1`).
pub type ProbeCell = etgold_bsp::egw::EgwProbeCell;

/// Baked 3D interior lighting probe grid (`EPV1`) in native id Tech 3 Z-up space.
pub type ProbeGrid = etgold_bsp::egw::EgwProbeGrid;

/// Default horizontal/vertical probe cell spacing in Quake units.
pub const DEFAULT_PROBE_CELL_SIZE: [f32; 3] = [128.0, 128.0, 96.0];
/// Default number of golden-spiral upper-hemisphere sky rays cast per probe cell.
pub const DEFAULT_SKY_RAY_COUNT: usize = 24;
/// Default maximum sky-ray trace length in Quake units.
pub const DEFAULT_SKY_RAY_LENGTH: f32 = 8_192.0;
/// Default TrenchBroom/Q3 `light` radius in Quake units when `"light"` key is omitted.
pub const DEFAULT_LIGHT_RADIUS: f32 = 300.0;

/// Errors returned while baking an `EPV1` probe grid.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProbeError {
    /// Invalid or inverted probe grid bounds or cell spacing.
    #[error("invalid probe volume bounds: {0}")]
    InvalidBounds(String),
    /// Probe grid exceeds [`MAX_EGW_PROBE_CELLS`].
    #[error("probe grid exceeds MAX_EGW_PROBE_CELLS ({MAX_EGW_PROBE_CELLS}): {0}")]
    LimitExceeded(String),
    /// Malformed or invalid `EPV1` probe grid parameters.
    #[error("invalid EPV1 probe payload: {0}")]
    InvalidPayload(String),
}

/// Trilinearly sample `grid` at id Tech 3 Z-up `world_pos_et`, clamping smoothly to boundary
/// cells outside the probe volume.
#[must_use]
pub fn sample_probe_grid(grid: &ProbeGrid, world_pos_et: Vec3) -> ProbeCell {
    grid.sample(world_pos_et)
}

/// Point-light fixture extracted from TrenchBroom/Q3 `"light"` entities for probe baking.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointLightFixture {
    pub origin: Vec3,
    pub color: [f32; 3],
    pub radius: f32,
    pub intensity: f32,
}

/// Parse `"light"` entities from a TrenchBroom/BSP entity list into [`PointLightFixture`]s.
#[must_use]
pub fn extract_point_lights(entities: &[BspEntity]) -> Vec<PointLightFixture> {
    let mut lights = Vec::new();
    for ent in entities {
        if ent.classname() != Some("light") {
            continue;
        }
        let Some(origin) = ent.origin().filter(|p| p.is_finite()) else {
            continue;
        };
        let radius = ent
            .get_f32("light")
            .or_else(|| ent.get_f32("_light"))
            .filter(|v| v.is_finite() && *v > 1.0)
            .unwrap_or(DEFAULT_LIGHT_RADIUS);
        let color = ent
            .get("_color")
            .or_else(|| ent.get("color"))
            .and_then(parse_vec3)
            .filter(|c| c.is_finite())
            .map_or([1.0, 1.0, 1.0], |c| {
                let max_c = c.x.max(c.y).max(c.z);
                if max_c > 1.0 {
                    [
                        (c.x / max_c).max(0.0),
                        (c.y / max_c).max(0.0),
                        (c.z / max_c).max(0.0),
                    ]
                } else {
                    [c.x.max(0.0), c.y.max(0.0), c.z.max(0.0)]
                }
            });
        let intensity = ent
            .get_f32("intensity")
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(1.0);
        lights.push(PointLightFixture {
            origin,
            color,
            radius,
            intensity,
        });
    }
    lights
}

/// Extract the union bounding box of optional TrenchBroom `func_interior_probe` /
/// `info_interior_volume` marker entities, if any exist.
#[must_use]
pub fn extract_interior_probe_bounds(entities: &[BspEntity]) -> Option<([f32; 3], [f32; 3])> {
    let mut union_min = Vec3::splat(f32::INFINITY);
    let mut union_max = Vec3::splat(f32::NEG_INFINITY);
    let mut found = false;

    for ent in entities {
        let Some(class) = ent.classname() else {
            continue;
        };
        if !matches!(class, "func_interior_probe" | "info_interior_volume") {
            continue;
        }
        if let Some((bmin, bmax)) = entity_aabb(ent) {
            union_min = union_min.min(bmin);
            union_max = union_max.max(bmax);
            found = true;
        }
    }

    if found && union_min.is_finite() && union_max.is_finite() {
        Some((union_min.to_array(), union_max.to_array()))
    } else {
        None
    }
}

/// Configuration controlling offline [`bake_probe_grid`] resolution and ray sampling.
#[derive(Debug, Clone, PartialEq)]
pub struct ProbeBakeConfig {
    /// Desired `[x, y, z]` cell spacing in Quake units (auto-coarsened if the resulting cell count
    /// would exceed `max_cells`).
    pub cell_size: [f32; 3],
    /// Number of deterministic golden-spiral upper-hemisphere sky rays cast per probe cell.
    pub sky_ray_count: usize,
    /// Maximum ray distance in Quake units for sky-visibility occlusion checks.
    pub sky_ray_length: f32,
    /// Global multiplier on accumulated interior `light` fixture irradiance.
    pub light_intensity_scale: f32,
    /// Maximum allowed cell count (clamped to [`MAX_EGW_PROBE_CELLS`]).
    pub max_cells: usize,
    /// Optional explicit `[mins, maxs]` bounds override (defaults to `func_interior_probe` markers
    /// if present, otherwise `manifest.world_mins..manifest.world_maxs`).
    pub bounds_override: Option<([f32; 3], [f32; 3])>,
    /// VFS path stored on the emitted [`EgwProbeVolume::probe_data_path`].
    pub probe_data_path: Option<String>,
}

impl Default for ProbeBakeConfig {
    fn default() -> Self {
        Self {
            cell_size: DEFAULT_PROBE_CELL_SIZE,
            sky_ray_count: DEFAULT_SKY_RAY_COUNT,
            sky_ray_length: DEFAULT_SKY_RAY_LENGTH,
            light_intensity_scale: 1.0,
            max_cells: MAX_EGW_PROBE_CELLS,
            bounds_override: None,
            probe_data_path: None,
        }
    }
}

/// Bake a deterministic, bounded (`<= MAX_EGW_PROBE_CELLS`) [`ProbeGrid`] and matching
/// [`EgwProbeVolume`] from `manifest` solid collision brushes and TrenchBroom `entities`.
pub fn bake_probe_grid(
    manifest: &EgwManifest,
    entities: &[BspEntity],
    config: &ProbeBakeConfig,
) -> Result<(ProbeGrid, EgwProbeVolume), ProbeError> {
    let (raw_mins, raw_maxs) = config
        .bounds_override
        .or_else(|| extract_interior_probe_bounds(entities))
        .unwrap_or((manifest.world_mins, manifest.world_maxs));

    for axis in 0..3 {
        if !raw_mins[axis].is_finite()
            || !raw_maxs[axis].is_finite()
            || raw_mins[axis] >= raw_maxs[axis]
            || raw_mins[axis].abs() > EGW_HARD_COORD_BOUND
            || raw_maxs[axis].abs() > EGW_HARD_COORD_BOUND
        {
            return Err(ProbeError::InvalidBounds(format!(
                "axis {axis} has invalid bounds [{}..{}]",
                raw_mins[axis], raw_maxs[axis]
            )));
        }
        if !config.cell_size[axis].is_finite() || config.cell_size[axis] <= 0.0 {
            return Err(ProbeError::InvalidBounds(format!(
                "cell_size[{axis}] must be finite and positive, got {}",
                config.cell_size[axis]
            )));
        }
    }

    let max_cells = config.max_cells.clamp(1, MAX_EGW_PROBE_CELLS);
    let (cell_size, dims) =
        fit_probe_grid_within_budget(raw_mins, raw_maxs, config.cell_size, max_cells)?;
    let maxs = [
        (raw_mins[0] + (dims[0] as f32) * cell_size[0]).min(EGW_HARD_COORD_BOUND),
        (raw_mins[1] + (dims[1] as f32) * cell_size[1]).min(EGW_HARD_COORD_BOUND),
        (raw_mins[2] + (dims[2] as f32) * cell_size[2]).min(EGW_HARD_COORD_BOUND),
    ];

    // Collect solid collision brushes from world + inline submodels for occlusion raycasts.
    let mut occluders: Vec<&EgwCollisionBrush> = manifest
        .collision_brushes
        .iter()
        .filter(|b| is_light_occluding_brush(b))
        .collect();
    for inline in &manifest.inline_models {
        occluders.extend(
            inline
                .brushes
                .iter()
                .filter(|b| is_light_occluding_brush(b)),
        );
    }

    let lights = extract_point_lights(entities);
    let sky_rays = golden_spiral_hemisphere(config.sky_ray_count.clamp(4, 64));
    let ray_len = if config.sky_ray_length.is_finite() && config.sky_ray_length > 16.0 {
        config.sky_ray_length
    } else {
        DEFAULT_SKY_RAY_LENGTH
    };
    let light_scale = if config.light_intensity_scale.is_finite() {
        config.light_intensity_scale.max(0.0)
    } else {
        1.0
    };

    let total_cells = checked_cell_count(dims)?;
    let mut cells = Vec::with_capacity(total_cells);

    for iz in 0..dims[2] {
        let z = raw_mins[2] + (iz as f32 + 0.5) * cell_size[2];
        for iy in 0..dims[1] {
            let y = raw_mins[1] + (iy as f32 + 0.5) * cell_size[1];
            for ix in 0..dims[0] {
                let x = raw_mins[0] + (ix as f32 + 0.5) * cell_size[0];
                let sample_pos = Vec3::new(x, y, z);

                // Probes embedded inside solid geometry are fully occluded.
                if occluders.iter().any(|b| point_inside_brush(sample_pos, b)) {
                    cells.push(ProbeCell {
                        sky_visibility: 0.0,
                        irradiance: [0.0, 0.0, 0.0],
                    });
                    continue;
                }

                // Cast golden-spiral upper-hemisphere sky rays.
                let mut open_rays = 0usize;
                for &dir in &sky_rays {
                    let blocked = occluders
                        .iter()
                        .any(|b| ray_hits_brush(sample_pos, dir, ray_len, b));
                    if !blocked {
                        open_rays += 1;
                    }
                }
                let sky_visibility = open_rays as f32 / sky_rays.len() as f32;

                // Accumulate direct/bounced RGB irradiance from unoccluded point lights.
                let mut irr = [0.0_f32; 3];
                for light in &lights {
                    let delta = light.origin - sample_pos;
                    let dist_sq = delta.length_squared();
                    let max_r = light.radius * 1.5;
                    if dist_sq > max_r * max_r {
                        continue;
                    }
                    let dist = dist_sq.sqrt();
                    let occluded = if dist > 1.0 {
                        let dir = delta / dist;
                        occluders
                            .iter()
                            .any(|b| ray_hits_brush(sample_pos, dir, dist - 0.5, b))
                    } else {
                        false
                    };
                    if occluded {
                        continue;
                    }
                    // Smooth windowed inverse-square attenuation matching interior light fixtures.
                    let norm_d = (dist / max_r).clamp(0.0, 1.0);
                    let window = (1.0 - norm_d * norm_d).max(0.0);
                    let falloff = window * window * light.intensity * light_scale;
                    irr[0] += light.color[0] * falloff;
                    irr[1] += light.color[1] * falloff;
                    irr[2] += light.color[2] * falloff;
                }

                cells.push(ProbeCell {
                    sky_visibility,
                    irradiance: irr,
                });
            }
        }
    }

    let grid = ProbeGrid {
        mins: raw_mins,
        maxs,
        cell_size,
        dims,
        cells,
    };
    let volume = EgwProbeVolume {
        mins: grid.mins,
        maxs: grid.maxs,
        cell_size: grid.cell_size,
        probe_data_path: config.probe_data_path.clone(),
    };
    Ok((grid, volume))
}

/// Extract TrenchBroom `portal_areas` (`func_portal_area` / `info_portal_area`) and embedded
/// `bsp_prefabs` (`misc_bsp_prefab` / `info_bsp_prefab`) directly into [`EgwManifest`] entries.
#[must_use]
pub fn extract_portal_areas_and_prefabs(
    entities: &[BspEntity],
) -> (Vec<EgwPortalArea>, Vec<EgwBspPrefab>) {
    let mut areas = Vec::new();
    let mut prefabs = Vec::new();
    let mut next_auto_area_id = 0_i32;

    for ent in entities {
        let Some(class) = ent.classname() else {
            continue;
        };
        match class {
            "func_portal_area" | "info_portal_area" => {
                if areas.len() >= MAX_EGW_PORTAL_AREAS {
                    continue;
                }
                let Some((bmin, bmax)) = entity_aabb(ent) else {
                    continue;
                };
                if !aabb_within_hard_bounds(bmin, bmax) {
                    continue;
                }
                let area_id = ent
                    .get("area_id")
                    .or_else(|| ent.get("portal_area"))
                    .and_then(|s| s.trim().parse::<i32>().ok())
                    .filter(|&id| (0..MAX_EGW_PORTAL_AREAS as i32).contains(&id))
                    .unwrap_or_else(|| {
                        let id = next_auto_area_id;
                        next_auto_area_id =
                            (next_auto_area_id + 1).min(MAX_EGW_PORTAL_AREAS as i32 - 1);
                        id
                    });
                next_auto_area_id = next_auto_area_id.max(area_id + 1);

                let connected_areas: Vec<i32> = ent
                    .get("connected_areas")
                    .or_else(|| ent.get("connected"))
                    .map(|raw| {
                        raw.split([',', ' ', ';'])
                            .filter_map(|tok| tok.trim().parse::<i32>().ok())
                            .filter(|&id| (0..MAX_EGW_PORTAL_AREAS as i32).contains(&id))
                            .take(MAX_EGW_PORTAL_AREAS)
                            .collect()
                    })
                    .unwrap_or_default();

                areas.push(EgwPortalArea {
                    area_id,
                    mins: bmin.to_array(),
                    maxs: bmax.to_array(),
                    connected_areas,
                });
            }
            "misc_bsp_prefab" | "info_bsp_prefab" => {
                if prefabs.len() >= MAX_EGW_PREFABS {
                    continue;
                }
                let Some(raw_path) = ent
                    .get("bsp_path")
                    .or_else(|| ent.get("bsp"))
                    .or_else(|| ent.get("model"))
                else {
                    continue;
                };
                let bsp_path = normalize_prefab_vfs_path(raw_path);
                if bsp_path.is_empty() {
                    continue;
                }
                let Some(origin) = ent.origin().filter(|p| {
                    p.is_finite()
                        && p.x.abs() <= EGW_HARD_COORD_BOUND
                        && p.y.abs() <= EGW_HARD_COORD_BOUND
                        && p.z.abs() <= EGW_HARD_COORD_BOUND
                }) else {
                    continue;
                };
                let angles_deg = ent
                    .angles()
                    .filter(|a| a.is_finite())
                    .map_or([0.0, 0.0, 0.0], |a| a.to_array());
                let portal_area = ent
                    .get("portal_area")
                    .and_then(|s| s.trim().parse::<i32>().ok())
                    .filter(|&id| (-1..MAX_EGW_PORTAL_AREAS as i32).contains(&id))
                    .unwrap_or(-1);

                prefabs.push(EgwBspPrefab {
                    bsp_path,
                    origin: origin.to_array(),
                    angles_deg,
                    portal_area,
                });
            }
            _ => {}
        }
    }

    (areas, prefabs)
}

fn normalize_prefab_vfs_path(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_owned()
}

pub(crate) fn entity_aabb(ent: &BspEntity) -> Option<(Vec3, Vec3)> {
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

fn aabb_within_hard_bounds(mins: Vec3, maxs: Vec3) -> bool {
    mins.is_finite()
        && maxs.is_finite()
        && mins.x < maxs.x
        && mins.y < maxs.y
        && mins.z < maxs.z
        && mins.abs().max_element() <= EGW_HARD_COORD_BOUND
        && maxs.abs().max_element() <= EGW_HARD_COORD_BOUND
}

fn fit_probe_grid_within_budget(
    mins: [f32; 3],
    maxs: [f32; 3],
    base_cell_size: [f32; 3],
    max_cells: usize,
) -> Result<([f32; 3], [u32; 3]), ProbeError> {
    let spans = [
        (maxs[0] - mins[0]).max(1.0),
        (maxs[1] - mins[1]).max(1.0),
        (maxs[2] - mins[2]).max(1.0),
    ];
    let mut cell_size = base_cell_size;
    for _ in 0..64 {
        let mut dims = [1u32; 3];
        let mut total: usize = 1;
        let mut overflow = false;
        for axis in 0..3 {
            let count = (spans[axis] / cell_size[axis]).ceil().max(1.0);
            if !count.is_finite() || count > max_cells as f32 {
                overflow = true;
                break;
            }
            let dim = count as u32;
            dims[axis] = dim;
            match total.checked_mul(dim as usize) {
                Some(prod) => total = prod,
                None => {
                    overflow = true;
                    break;
                }
            }
        }
        if !overflow && total <= max_cells {
            return Ok((cell_size, dims));
        }
        // Uniformly coarsen cell_size using the cube root of the overshoot ratio.
        let est_total = (spans[0] / cell_size[0]).max(1.0)
            * (spans[1] / cell_size[1]).max(1.0)
            * (spans[2] / cell_size[2]).max(1.0);
        let scale = (est_total / (max_cells as f32 * 0.92)).cbrt().max(1.05);
        for step in &mut cell_size {
            *step *= scale;
        }
    }
    Err(ProbeError::LimitExceeded(
        "failed to fit probe volume within cell budget".to_owned(),
    ))
}

fn checked_cell_count(dims: [u32; 3]) -> Result<usize, ProbeError> {
    if dims[0] == 0 || dims[1] == 0 || dims[2] == 0 {
        return Err(ProbeError::InvalidPayload(format!(
            "probe grid dims {dims:?} must all be >= 1"
        )));
    }
    let total = (dims[0] as usize)
        .checked_mul(dims[1] as usize)
        .and_then(|v| v.checked_mul(dims[2] as usize))
        .ok_or_else(|| ProbeError::LimitExceeded("probe cell count overflow".to_owned()))?;
    if total > MAX_EGW_PROBE_CELLS {
        return Err(ProbeError::LimitExceeded(format!(
            "probe cell count {total} exceeds {MAX_EGW_PROBE_CELLS}"
        )));
    }
    Ok(total)
}

fn golden_spiral_hemisphere(count: usize) -> Vec<Vec3> {
    let golden_angle = TAU / (1.0 + 5.0_f32.sqrt()) * 2.0;
    let mut dirs = Vec::with_capacity(count);
    for i in 0..count {
        // Keep `z` in `0.08..=0.98` so rays sample the upper sky hemisphere cleanly.
        let t = (i as f32 + 0.5) / (count as f32);
        let z = 0.08 + 0.90 * t;
        let r = (1.0 - z * z).max(0.0).sqrt();
        let theta = golden_angle * (i as f32);
        dirs.push(Vec3::new(r * theta.cos(), r * theta.sin(), z).normalize());
    }
    dirs
}

fn is_light_occluding_brush(brush: &EgwCollisionBrush) -> bool {
    (brush.contents & CONTENTS_PLAYERCLIP) == 0
        && (brush.contents == 0 || (brush.contents & CONTENTS_SOLID) != 0)
}

fn point_inside_brush(p: Vec3, brush: &EgwCollisionBrush) -> bool {
    if p.x < brush.mins[0]
        || p.x > brush.maxs[0]
        || p.y < brush.mins[1]
        || p.y > brush.maxs[1]
        || p.z < brush.mins[2]
        || p.z > brush.maxs[2]
    {
        return false;
    }
    if brush.planes.is_empty() {
        return true;
    }
    brush
        .planes
        .iter()
        .all(|plane| Vec3::from_array(plane.normal).dot(p) <= plane.dist + 1e-3)
}

fn ray_hits_brush(origin: Vec3, dir: Vec3, max_t: f32, brush: &EgwCollisionBrush) -> bool {
    let mut t_enter = 0.0_f32;
    let mut t_exit = max_t;

    // Fast AABB slab rejection.
    for axis in 0..3 {
        let o = origin[axis];
        let d = dir[axis];
        let bmin = brush.mins[axis];
        let bmax = brush.maxs[axis];
        if d.abs() < 1e-8 {
            if o < bmin || o > bmax {
                return false;
            }
        } else {
            let inv_d = 1.0 / d;
            let mut t0 = (bmin - o) * inv_d;
            let mut t1 = (bmax - o) * inv_d;
            if t0 > t1 {
                std::mem::swap(&mut t0, &mut t1);
            }
            t_enter = t_enter.max(t0);
            t_exit = t_exit.min(t1);
            if t_enter > t_exit {
                return false;
            }
        }
    }

    if brush.planes.is_empty() {
        return t_exit >= 0.0 && t_enter <= max_t;
    }

    // Exact convex half-space slab clipping against outward brush planes.
    for plane in &brush.planes {
        let n = Vec3::from_array(plane.normal);
        let denom = n.dot(dir);
        let signed_dist = n.dot(origin) - plane.dist;
        if denom.abs() < 1e-8 {
            if signed_dist > 0.0 {
                return false;
            }
        } else {
            let t = -signed_dist / denom;
            if denom < 0.0 {
                t_enter = t_enter.max(t);
            } else {
                t_exit = t_exit.min(t);
            }
            if t_enter > t_exit {
                return false;
            }
        }
    }

    t_exit >= 0.0 && t_enter <= max_t
}

#[cfg(test)]
mod tests;
