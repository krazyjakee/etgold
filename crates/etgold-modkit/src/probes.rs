//! Offline interior lighting probe grid baker (`EPV1`) and TrenchBroom portal/prefab authoring
//! parser for `.egw` worlds (#154).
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

use etgold_bsp::{
    BspEntity, EGW_HARD_COORD_BOUND, EgwBspPrefab, EgwCollisionBrush, EgwManifest, EgwPortalArea,
    EgwProbeVolume, MAX_EGW_PORTAL_AREAS, MAX_EGW_PREFABS, MAX_EGW_PROBE_CELLS, parse_vec3,
};
use etgold_physics::{CONTENTS_PLAYERCLIP, CONTENTS_SOLID};
use glam::Vec3;

/// Magic header bytes for binary ETGold Probe Volume (`EPV1`) payloads.
///
/// Binary layout (all little-endian):
/// - `[0..4]`: magic `"EPV1"`
/// - `[4..8]`: `u32` version (`1`)
/// - `[8..20]`: `[f32; 3]` `mins` (Z-up Quake units)
/// - `[20..32]`: `[f32; 3]` `cell_size` (positive Quake units)
/// - `[32..44]`: `[u32; 3]` `dims` (`[nx, ny, nz]`, `1 <= nx * ny * nz <= MAX_EGW_PROBE_CELLS`)
/// - `[44..48]`: `u32` reserved flags (`0`)
/// - `[48..]`: `nx * ny * nz` cells, each 16 bytes (`f32 sky_visibility`, `[f32; 3] irradiance`)
pub const EPV_MAGIC: [u8; 4] = *b"EPV1";
/// Supported `EPV1` binary format version.
pub const EPV_VERSION: u32 = 1;
const EPV_HEADER_BYTES: usize = 48;
const EPV_CELL_BYTES: usize = 16;

/// Default horizontal/vertical probe cell spacing in Quake units.
pub const DEFAULT_PROBE_CELL_SIZE: [f32; 3] = [128.0, 128.0, 96.0];
/// Default number of golden-spiral upper-hemisphere sky rays cast per probe cell.
pub const DEFAULT_SKY_RAY_COUNT: usize = 24;
/// Default maximum sky-ray trace length in Quake units.
pub const DEFAULT_SKY_RAY_LENGTH: f32 = 8_192.0;
/// Default TrenchBroom/Q3 `light` radius in Quake units when `"light"` key is omitted.
pub const DEFAULT_LIGHT_RADIUS: f32 = 300.0;

/// Errors returned while baking, encoding, or decoding an `EPV1` probe grid.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProbeError {
    /// Invalid or inverted probe grid bounds or cell spacing.
    #[error("invalid probe volume bounds: {0}")]
    InvalidBounds(String),
    /// Probe grid exceeds [`MAX_EGW_PROBE_CELLS`].
    #[error("probe grid exceeds MAX_EGW_PROBE_CELLS ({MAX_EGW_PROBE_CELLS}): {0}")]
    LimitExceeded(String),
    /// Malformed, truncated, or corrupt `EPV1` binary data.
    #[error("invalid EPV1 probe payload: {0}")]
    InvalidPayload(String),
}

/// Single baked irradiance & sky-visibility probe cell.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProbeCell {
    /// Fraction of upper-hemisphere sky rays reaching open sky (`0.0` = deep enclosed bunker,
    /// `1.0` = unobstructed outdoor sky).
    pub sky_visibility: f32,
    /// Accumulated linear RGB indirect/local light irradiance from interior `light` fixtures.
    pub irradiance: [f32; 3],
}

impl Default for ProbeCell {
    fn default() -> Self {
        Self {
            sky_visibility: 1.0,
            irradiance: [0.0, 0.0, 0.0],
        }
    }
}

/// Baked 3D interior lighting probe grid in native id Tech 3 Z-up space.
#[derive(Debug, Clone, PartialEq)]
pub struct ProbeGrid {
    pub mins: [f32; 3],
    pub maxs: [f32; 3],
    pub cell_size: [f32; 3],
    pub dims: [u32; 3],
    /// Flat `[z][y][x]` row-major cell array of length `dims[0] * dims[1] * dims[2]`.
    pub cells: Vec<ProbeCell>,
}

impl ProbeGrid {
    /// Total number of cells stored in this grid.
    #[inline]
    #[must_use]
    pub fn cell_count(&self) -> usize {
        self.cells.len()
    }

    /// World-space Z-up center of cell `(ix, iy, iz)`.
    #[inline]
    #[must_use]
    pub fn cell_center(&self, ix: u32, iy: u32, iz: u32) -> Vec3 {
        Vec3::new(
            self.mins[0] + (ix as f32 + 0.5) * self.cell_size[0],
            self.mins[1] + (iy as f32 + 0.5) * self.cell_size[1],
            self.mins[2] + (iz as f32 + 0.5) * self.cell_size[2],
        )
    }

    /// Look up cell `(ix, iy, iz)` safely (`None` if out of bounds).
    #[inline]
    #[must_use]
    pub fn get(&self, ix: u32, iy: u32, iz: u32) -> Option<ProbeCell> {
        if ix >= self.dims[0] || iy >= self.dims[1] || iz >= self.dims[2] {
            return None;
        }
        let idx = ((iz as usize) * (self.dims[1] as usize) + (iy as usize))
            * (self.dims[0] as usize)
            + (ix as usize);
        self.cells.get(idx).copied()
    }

    /// Convert this grid's metadata into an [`EgwProbeVolume`] ready to store on [`EgwManifest`].
    #[must_use]
    pub fn to_egw_probe_volume(&self, probe_data_path: Option<String>) -> EgwProbeVolume {
        EgwProbeVolume {
            mins: self.mins,
            maxs: self.maxs,
            cell_size: self.cell_size,
            probe_data_path,
        }
    }

    /// Serialize this probe grid into the compact binary `EPV1` format.
    pub fn encode_epv1(&self) -> Result<Vec<u8>, ProbeError> {
        let expected = checked_cell_count(self.dims)?;
        if self.cells.len() != expected {
            return Err(ProbeError::InvalidPayload(format!(
                "cell buffer len {} does not match dims {:?} ({expected})",
                self.cells.len(),
                self.dims
            )));
        }
        validate_grid_geometry(self.mins, self.cell_size)?;

        let mut out = Vec::with_capacity(EPV_HEADER_BYTES + expected * EPV_CELL_BYTES);
        out.extend_from_slice(&EPV_MAGIC);
        out.extend_from_slice(&EPV_VERSION.to_le_bytes());
        for v in self.mins {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in self.cell_size {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for d in self.dims {
            out.extend_from_slice(&d.to_le_bytes());
        }
        out.extend_from_slice(&0u32.to_le_bytes());

        for cell in &self.cells {
            let sky = if cell.sky_visibility.is_finite() {
                cell.sky_visibility.clamp(0.0, 1.0)
            } else {
                0.0
            };
            out.extend_from_slice(&sky.to_le_bytes());
            for c in cell.irradiance {
                let clean = if c.is_finite() { c.max(0.0) } else { 0.0 };
                out.extend_from_slice(&clean.to_le_bytes());
            }
        }
        Ok(out)
    }

    /// Decode and validate a binary `EPV1` probe grid payload without panicking on untrusted data.
    pub fn decode_epv1(bytes: &[u8]) -> Result<Self, ProbeError> {
        if bytes.len() < EPV_HEADER_BYTES {
            return Err(ProbeError::InvalidPayload(format!(
                "truncated EPV1 header ({} bytes, need at least {EPV_HEADER_BYTES})",
                bytes.len()
            )));
        }
        if bytes[0..4] != EPV_MAGIC {
            return Err(ProbeError::InvalidPayload(
                "bad EPV1 magic header".to_owned(),
            ));
        }
        let version = read_u32_le(bytes, 4);
        if version != EPV_VERSION {
            return Err(ProbeError::InvalidPayload(format!(
                "unsupported EPV1 version {version} (expected {EPV_VERSION})"
            )));
        }
        let mins = [
            read_f32_le(bytes, 8),
            read_f32_le(bytes, 12),
            read_f32_le(bytes, 16),
        ];
        let cell_size = [
            read_f32_le(bytes, 20),
            read_f32_le(bytes, 24),
            read_f32_le(bytes, 28),
        ];
        let dims = [
            read_u32_le(bytes, 32),
            read_u32_le(bytes, 36),
            read_u32_le(bytes, 40),
        ];
        let flags = read_u32_le(bytes, 44);
        if flags != 0 {
            return Err(ProbeError::InvalidPayload(format!(
                "unsupported non-zero EPV1 flags 0x{flags:08x}"
            )));
        }

        validate_grid_geometry(mins, cell_size)?;
        let cell_count = checked_cell_count(dims)?;
        let maxs = [
            mins[0] + (dims[0] as f32) * cell_size[0],
            mins[1] + (dims[1] as f32) * cell_size[1],
            mins[2] + (dims[2] as f32) * cell_size[2],
        ];
        for (axis, &max_val) in maxs.iter().enumerate() {
            if !max_val.is_finite() || max_val.abs() > EGW_HARD_COORD_BOUND {
                return Err(ProbeError::InvalidBounds(format!(
                    "decoded maxs[{axis}] {} exceeds coordinate bound",
                    max_val
                )));
            }
        }

        let expected_bytes = EPV_HEADER_BYTES
            .checked_add(
                cell_count
                    .checked_mul(EPV_CELL_BYTES)
                    .ok_or_else(|| ProbeError::LimitExceeded("EPV1 byte size overflow".into()))?,
            )
            .ok_or_else(|| ProbeError::LimitExceeded("EPV1 byte size overflow".into()))?;
        if bytes.len() != expected_bytes {
            return Err(ProbeError::InvalidPayload(format!(
                "EPV1 payload size mismatch: got {} bytes, expected {expected_bytes}",
                bytes.len()
            )));
        }

        let mut cells = Vec::with_capacity(cell_count);
        let mut offset = EPV_HEADER_BYTES;
        for _ in 0..cell_count {
            let sky_visibility = read_f32_le(bytes, offset);
            let r = read_f32_le(bytes, offset + 4);
            let g = read_f32_le(bytes, offset + 8);
            let b = read_f32_le(bytes, offset + 12);
            offset += EPV_CELL_BYTES;
            if !sky_visibility.is_finite() || !r.is_finite() || !g.is_finite() || !b.is_finite() {
                return Err(ProbeError::InvalidPayload(
                    "non-finite float in EPV1 probe cell".to_owned(),
                ));
            }
            cells.push(ProbeCell {
                sky_visibility: sky_visibility.clamp(0.0, 1.0),
                irradiance: [r.max(0.0), g.max(0.0), b.max(0.0)],
            });
        }

        Ok(Self {
            mins,
            maxs,
            cell_size,
            dims,
            cells,
        })
    }
}

/// Trilinearly sample `grid` at id Tech 3 Z-up `world_pos_et`, clamping smoothly to boundary
/// cells outside the probe volume.
#[must_use]
pub fn sample_probe_grid(grid: &ProbeGrid, world_pos_et: Vec3) -> ProbeCell {
    if grid.cells.is_empty() || !world_pos_et.is_finite() {
        return ProbeCell::default();
    }
    let nx = grid.dims[0].max(1);
    let ny = grid.dims[1].max(1);
    let nz = grid.dims[2].max(1);

    let fx =
        ((world_pos_et.x - grid.mins[0]) / grid.cell_size[0] - 0.5).clamp(0.0, (nx - 1) as f32);
    let fy =
        ((world_pos_et.y - grid.mins[1]) / grid.cell_size[1] - 0.5).clamp(0.0, (ny - 1) as f32);
    let fz =
        ((world_pos_et.z - grid.mins[2]) / grid.cell_size[2] - 0.5).clamp(0.0, (nz - 1) as f32);

    let x0 = fx.floor() as u32;
    let y0 = fy.floor() as u32;
    let z0 = fz.floor() as u32;
    let x1 = (x0 + 1).min(nx - 1);
    let y1 = (y0 + 1).min(ny - 1);
    let z1 = (z0 + 1).min(nz - 1);

    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    let tz = fz - z0 as f32;

    let mut sky = 0.0_f32;
    let mut irr = [0.0_f32; 3];
    for (dz, wz) in [(z0, 1.0 - tz), (z1, tz)] {
        for (dy, wy) in [(y0, 1.0 - ty), (y1, ty)] {
            for (dx, wx) in [(x0, 1.0 - tx), (x1, tx)] {
                let w = wx * wy * wz;
                let cell = grid.get(dx, dy, dz).unwrap_or_default();
                sky += cell.sky_visibility * w;
                irr[0] += cell.irradiance[0] * w;
                irr[1] += cell.irradiance[1] * w;
                irr[2] += cell.irradiance[2] * w;
            }
        }
    }

    ProbeCell {
        sky_visibility: sky.clamp(0.0, 1.0),
        irradiance: [irr[0].max(0.0), irr[1].max(0.0), irr[2].max(0.0)],
    }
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
/// [`EgwProbeVolume`] from `manifest` solid collision brushes and TrenchBroom `entities` (#154).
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
    let volume = grid.to_egw_probe_volume(config.probe_data_path.clone());
    Ok((grid, volume))
}

/// Extract TrenchBroom `portal_areas` (`func_portal_area` / `info_portal_area`) and embedded
/// `bsp_prefabs` (`misc_bsp_prefab` / `info_bsp_prefab`) directly into [`EgwManifest`] entries
/// (#154).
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

fn entity_aabb(ent: &BspEntity) -> Option<(Vec3, Vec3)> {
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

fn validate_grid_geometry(mins: [f32; 3], cell_size: [f32; 3]) -> Result<(), ProbeError> {
    for axis in 0..3 {
        if !mins[axis].is_finite() || mins[axis].abs() > EGW_HARD_COORD_BOUND {
            return Err(ProbeError::InvalidBounds(format!(
                "mins[{axis}] {} out of bounds",
                mins[axis]
            )));
        }
        if !cell_size[axis].is_finite() || cell_size[axis] <= 0.0 {
            return Err(ProbeError::InvalidBounds(format!(
                "cell_size[{axis}] {} must be positive and finite",
                cell_size[axis]
            )));
        }
    }
    Ok(())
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

    // 1. Fast AABB slab rejection.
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

    // 2. Exact convex half-space slab clipping against outward brush planes.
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

fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn read_f32_le(bytes: &[u8], offset: usize) -> f32 {
    f32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use etgold_bsp::{EGW_FORMAT_VERSION, EgwBrushPlane, EgwSunLight};

    use super::*;

    fn box_brush(mins: [f32; 3], maxs: [f32; 3]) -> EgwCollisionBrush {
        EgwCollisionBrush {
            mins,
            maxs,
            contents: CONTENTS_SOLID,
            planes: vec![
                EgwBrushPlane {
                    normal: [-1.0, 0.0, 0.0],
                    dist: -mins[0],
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [1.0, 0.0, 0.0],
                    dist: maxs[0],
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [0.0, -1.0, 0.0],
                    dist: -mins[1],
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [0.0, 1.0, 0.0],
                    dist: maxs[1],
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [0.0, 0.0, -1.0],
                    dist: -mins[2],
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [0.0, 0.0, 1.0],
                    dist: maxs[2],
                    surface_flags: 0,
                },
            ],
        }
    }

    fn test_manifest(brushes: Vec<EgwCollisionBrush>) -> EgwManifest {
        EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "probe_test".to_owned(),
            world_mins: [-512.0, -512.0, 0.0],
            world_maxs: [512.0, 512.0, 256.0],
            navmesh_path: None,
            grass_mask_path: None,
            entity_string: String::new(),
            territory_links: Vec::new(),
            interior_lightmaps: Vec::new(),
            sun: EgwSunLight::default(),
            probe_volume: None,
            command_map: None,
            tiles: Vec::new(),
            instances: Vec::new(),
            collision_brushes: brushes,
            inline_models: Vec::new(),
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: Vec::new(),
            materials: Vec::new(),
            grass_layers: Vec::new(),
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
    fn roofed_bunker_interior_has_dramatically_lower_sky_visibility_than_outdoor_cells() {
        // Enclosed bunker spanning [-128..128, -128..128, 0..128] with roof + 4 thick walls.
        let brushes = vec![
            box_brush([-160.0, -160.0, 128.0], [160.0, 160.0, 160.0]), // roof
            box_brush([-160.0, -160.0, 0.0], [-128.0, 160.0, 128.0]),  // west wall
            box_brush([128.0, -160.0, 0.0], [160.0, 160.0, 128.0]),    // east wall
            box_brush([-128.0, -160.0, 0.0], [128.0, -128.0, 128.0]),  // south wall
            box_brush([-128.0, 128.0, 0.0], [128.0, 160.0, 128.0]),    // north wall
        ];
        let manifest = test_manifest(brushes);
        let config = ProbeBakeConfig {
            cell_size: [64.0, 64.0, 64.0],
            sky_ray_count: 24,
            ..ProbeBakeConfig::default()
        };
        let (grid, volume) = bake_probe_grid(&manifest, &[], &config).expect("bake probe grid");
        assert!(grid.cell_count() <= MAX_EGW_PROBE_CELLS);
        assert_eq!(volume.mins, grid.mins);

        let indoor = sample_probe_grid(&grid, Vec3::new(0.0, 0.0, 64.0));
        let outdoor = sample_probe_grid(&grid, Vec3::new(384.0, 384.0, 64.0));
        assert!(
            indoor.sky_visibility < 0.1,
            "bunker interior sky_visibility should be near 0, got {}",
            indoor.sky_visibility
        );
        assert!(
            outdoor.sky_visibility > 0.9,
            "outdoor sky_visibility should be near 1, got {}",
            outdoor.sky_visibility
        );
    }

    #[test]
    fn interior_light_illuminates_bunker_with_falloff_and_wall_occlusion() {
        // Dividing wall at x = [0..32] separating west room (-128..0) from east room (32..256).
        let brushes = vec![
            box_brush([-160.0, -160.0, 128.0], [288.0, 160.0, 160.0]), // roof
            box_brush([0.0, -160.0, 0.0], [32.0, 160.0, 128.0]),       // dividing wall
        ];
        let manifest = test_manifest(brushes);
        let entities = vec![ent(&[
            ("classname", "light"),
            ("origin", "-64 0 64"),
            ("light", "260"),
            ("_color", "1.0 0.7 0.3"),
            ("intensity", "1.2"),
        ])];
        let config = ProbeBakeConfig {
            cell_size: [64.0, 64.0, 64.0],
            ..ProbeBakeConfig::default()
        };
        let (grid, _) = bake_probe_grid(&manifest, &entities, &config).expect("bake with lights");

        let near_light = sample_probe_grid(&grid, Vec3::new(-64.0, 0.0, 64.0));
        let behind_wall = sample_probe_grid(&grid, Vec3::new(96.0, 0.0, 64.0));
        assert!(near_light.irradiance[0] > 0.5);
        assert!(near_light.irradiance[0] > near_light.irradiance[2]);
        assert!(
            behind_wall.irradiance[0] < near_light.irradiance[0] * 0.1,
            "dividing wall must occlude interior point light"
        );
    }

    #[test]
    fn probe_baker_auto_coarsens_to_respect_max_egw_probe_cells() {
        let mut manifest = test_manifest(Vec::new());
        manifest.world_mins = [-16_384.0, -16_384.0, -512.0];
        manifest.world_maxs = [16_384.0, 16_384.0, 2_048.0];
        let config = ProbeBakeConfig {
            cell_size: [64.0, 64.0, 64.0], // would be >10M cells without coarsening
            max_cells: 4_096,
            sky_ray_count: 8,
            ..ProbeBakeConfig::default()
        };
        let (grid, volume) = bake_probe_grid(&manifest, &[], &config).expect("coarsened bake");
        assert!(grid.cell_count() <= 4_096);
        assert!(grid.cell_count() <= MAX_EGW_PROBE_CELLS);
        assert!(volume.cell_size[0] > 64.0);
    }

    #[test]
    fn epv1_binary_codec_roundtrips_and_rejects_malformed_or_truncated_bytes() {
        let manifest = test_manifest(Vec::new());
        let config = ProbeBakeConfig {
            cell_size: [256.0, 256.0, 128.0],
            ..ProbeBakeConfig::default()
        };
        let (grid, _) = bake_probe_grid(&manifest, &[], &config).expect("bake");
        let encoded = grid.encode_epv1().expect("encode EPV1");
        let decoded = ProbeGrid::decode_epv1(&encoded).expect("decode EPV1");
        assert_eq!(decoded, grid);

        // Truncated header & body fail cleanly.
        assert!(ProbeGrid::decode_epv1(&encoded[..10]).is_err());
        assert!(ProbeGrid::decode_epv1(&encoded[..encoded.len() - 4]).is_err());

        // Bad magic fails cleanly.
        let mut bad_magic = encoded.clone();
        bad_magic[0] = b'X';
        assert!(ProbeGrid::decode_epv1(&bad_magic).is_err());

        // Oversized dims exceeding MAX_EGW_PROBE_CELLS fail cleanly without OOM.
        let mut huge_dims = encoded;
        huge_dims[32..36].copy_from_slice(&1024u32.to_le_bytes());
        huge_dims[36..40].copy_from_slice(&1024u32.to_le_bytes());
        huge_dims[40..44].copy_from_slice(&1024u32.to_le_bytes());
        assert!(ProbeGrid::decode_epv1(&huge_dims).is_err());
    }

    #[test]
    fn extract_portal_areas_and_prefabs_parses_trenchbroom_entities() {
        let entities = vec![
            ent(&[
                ("classname", "func_portal_area"),
                ("area_id", "0"),
                ("mins", "-256 -256 0"),
                ("maxs", "256 256 192"),
                ("connected_areas", "1, 2"),
            ]),
            ent(&[
                ("classname", "info_portal_area"),
                ("origin", "512 0 64"),
                ("size", "256 256 128"),
                ("connected_areas", "0"),
            ]),
            ent(&[
                ("classname", "misc_bsp_prefab"),
                ("bsp_path", "\\maps\\prefabs\\bunker_west.bsp"),
                ("origin", "128 -64 16"),
                ("angles", "0 90 0"),
                ("portal_area", "0"),
            ]),
        ];
        let (areas, prefabs) = extract_portal_areas_and_prefabs(&entities);
        assert_eq!(areas.len(), 2);
        assert_eq!(areas[0].area_id, 0);
        assert_eq!(areas[0].connected_areas, vec![1, 2]);
        assert_eq!(areas[1].area_id, 1);
        assert_eq!(prefabs.len(), 1);
        assert_eq!(prefabs[0].bsp_path, "maps/prefabs/bunker_west.bsp");
        assert_eq!(prefabs[0].angles_deg, [0.0, 90.0, 0.0]);
        assert_eq!(prefabs[0].portal_area, 0);
    }
}
