//! Atmospheric/distance map fog derived from BSP `fogParms` and ceiling-clipped
//! rain/snow weather simulation.

use bevy::pbr::{DistanceFog, FogFalloff};
use bevy::prelude::*;
use bevy_hanabi::{
    AccelModifier, AlphaMode as HanabiAlphaMode, Attribute, ColorBlendMask, ColorBlendMode,
    ColorOverLifetimeModifier, EffectAsset, EffectProperties, EffectSpawner, ExprWriter, Gradient,
    KillAabbModifier, LinearDragModifier, OrientMode, OrientModifier, ParticleEffect,
    RoundModifier, SetAttributeModifier, SetPositionCircleModifier, ShapeDimension,
    SimulationSpace, SizeOverLifetimeModifier, SpawnerSettings,
};
use etgold_bsp::{BspMap, FaceType};
use etgold_shader::ShaderLibrary;
use serde::{Deserialize, Serialize};

use crate::render::SkyPortalCamera;
use crate::render::occlusion::WorldViewOcclusion;
use crate::vfx::et_pos_to_bevy;
use crate::vfx::particles::VfxQuality;

/// Default horizontal cell size (world units) for [`SkyCeilingMap`].
pub const DEFAULT_SKY_CELL_SIZE: f32 = 32.0;

/// Quake 3 / W:ET surface flag for sky brushes (`SURF_SKY`).
const SURF_SKY: i32 = 0x4;
/// Quake 3 / W:ET surface flag for non-rendered helper brushes (`SURF_NODRAW`).
const SURF_NODRAW: i32 = 0x80;
/// Quake 3 / W:ET surface flag for non-solid surfaces (`SURF_NONSOLID`).
const SURF_NONSOLID: i32 = 0x4000;
/// Quake 3 / W:ET content flag for solid structural geometry (`CONTENTS_SOLID`).
const CONTENTS_SOLID: i32 = 0x1;

/// Active map weather precipitation kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum WeatherKind {
    #[default]
    None,
    Rain,
    Snow,
}

/// Runtime weather configuration resource.
#[derive(Resource, Debug, Clone)]
pub struct WeatherConfig {
    pub kind: WeatherKind,
    pub intensity: f32,
    pub wind: Vec3,
    pub spawn_radius: f32,
    pub spawn_height: f32,
}

impl Default for WeatherConfig {
    fn default() -> Self {
        Self {
            kind: WeatherKind::None,
            intensity: 1.0,
            wind: Vec3::new(18.0, 0.0, 8.0),
            spawn_radius: 420.0,
            spawn_height: 360.0,
        }
    }
}

/// 2D horizontal ceiling-height map in Bevy **Y-up** `(X, Z)` coordinates computed from
/// BSP solid surface heights so falling rain/snow clips cleanly under roofs, bunkers, and bridges.
#[derive(Resource, Debug, Clone)]
pub struct SkyCeilingMap {
    origin_x: f32,
    origin_z: f32,
    cell_size: f32,
    width: usize,
    depth: usize,
    /// Highest non-sky solid surface Y (Bevy Y-up) per `(gx, gz)` column, or `f32::NEG_INFINITY`.
    heights: Vec<f32>,
}

impl Default for SkyCeilingMap {
    fn default() -> Self {
        Self::empty()
    }
}

impl SkyCeilingMap {
    /// Creates an empty sky-ceiling map (no sheltering geometry).
    #[must_use]
    pub fn empty() -> Self {
        Self {
            origin_x: 0.0,
            origin_z: 0.0,
            cell_size: DEFAULT_SKY_CELL_SIZE,
            width: 0,
            depth: 0,
            heights: Vec::new(),
        }
    }

    /// Creates a sky-ceiling map directly from bounds and precomputed height cells
    /// (useful for deterministic unit tests and procedural worlds).
    #[must_use]
    pub fn from_grid(
        origin_x: f32,
        origin_z: f32,
        cell_size: f32,
        width: usize,
        depth: usize,
        heights: Vec<f32>,
    ) -> Self {
        let cell_size = cell_size.max(1.0);
        let expected = width.saturating_mul(depth);
        let mut normalized = heights;
        normalized.resize(expected, f32::NEG_INFINITY);
        Self {
            origin_x,
            origin_z,
            cell_size,
            width,
            depth,
            heights: normalized,
        }
    }

    /// Computes a [`SkyCeilingMap`] from an IBSP v47 [`BspMap`] by rasterizing all solid
    /// non-sky world surfaces into Bevy `(X, Z)` columns and recording the highest roof/ground
    /// elevation `Y` per cell.
    #[must_use]
    pub fn from_bsp(map: &BspMap, cell_size: f32) -> Self {
        let Some(world) = map.models.first() else {
            return Self::empty();
        };

        let cell_size = cell_size.max(4.0);
        let min_bevy = et_pos_to_bevy(world.mins);
        let max_bevy = et_pos_to_bevy(world.maxs);

        let origin_x = min_bevy.x.min(max_bevy.x);
        let max_x = min_bevy.x.max(max_bevy.x);
        let origin_z = min_bevy.z.min(max_bevy.z);
        let max_z = min_bevy.z.max(max_bevy.z);

        let width = (((max_x - origin_x) / cell_size).ceil().max(1.0) as usize).min(2048);
        let depth = (((max_z - origin_z) / cell_size).ceil().max(1.0) as usize).min(2048);
        let mut ceiling = Self {
            origin_x,
            origin_z,
            cell_size,
            width,
            depth,
            heights: vec![f32::NEG_INFINITY; width * depth],
        };

        let skip_shader: Vec<bool> = map
            .shaders
            .iter()
            .map(|sh| {
                let is_sky = (sh.surface_flags & SURF_SKY) != 0
                    || sh
                        .name
                        .as_bytes()
                        .windows(3)
                        .any(|w| w.eq_ignore_ascii_case(b"sky"));
                let is_nodraw = (sh.surface_flags & SURF_NODRAW) != 0;
                let is_nonsolid = (sh.surface_flags & SURF_NONSOLID) != 0
                    || (sh.content_flags != 0 && (sh.content_flags & CONTENTS_SOLID) == 0);
                is_sky || is_nodraw || is_nonsolid
            })
            .collect();

        // Rasterize non-sky solid faces from draw_verts/draw_indexes onto the ceiling grid.
        for face in &map.faces {
            if !matches!(
                face.face_type,
                FaceType::Planar | FaceType::Mesh | FaceType::Patch
            ) {
                continue;
            }
            if usize::try_from(face.shader_num)
                .ok()
                .and_then(|idx| skip_shader.get(idx).copied())
                .unwrap_or(false)
            {
                continue;
            }

            let Ok(first_vert) = usize::try_from(face.first_vert) else {
                continue;
            };
            let Ok(num_verts) = usize::try_from(face.num_verts) else {
                continue;
            };
            let Some(verts) = map
                .draw_verts
                .get(first_vert..first_vert.saturating_add(num_verts))
            else {
                continue;
            };

            if face.num_indexes >= 3
                && let (Ok(first_idx), Ok(num_idx)) = (
                    usize::try_from(face.first_index),
                    usize::try_from(face.num_indexes),
                )
                && let Some(indices) = map
                    .draw_indexes
                    .get(first_idx..first_idx.saturating_add(num_idx))
            {
                for tri in indices.as_chunks::<3>().0 {
                    let (Ok(i0), Ok(i1), Ok(i2)) = (
                        usize::try_from(tri[0]),
                        usize::try_from(tri[1]),
                        usize::try_from(tri[2]),
                    ) else {
                        continue;
                    };
                    let (Some(v0), Some(v1), Some(v2)) =
                        (verts.get(i0), verts.get(i1), verts.get(i2))
                    else {
                        continue;
                    };
                    let p0 = et_pos_to_bevy(v0.position);
                    let p1 = et_pos_to_bevy(v1.position);
                    let p2 = et_pos_to_bevy(v2.position);
                    // Skip near-vertical walls so wall faces do not elevate outdoor columns.
                    let tri_normal = (p1 - p0).cross(p2 - p0).normalize_or_zero();
                    if tri_normal.y.abs() < 0.25 {
                        continue;
                    }
                    ceiling.rasterize_triangle(p0, p1, p2);
                }
            } else {
                // Fallback for patches without index triangles: stamp control-point vertices.
                for v in verts {
                    if v.normal.z.abs() < 0.25 {
                        continue;
                    }
                    let p = et_pos_to_bevy(v.position);
                    ceiling.raise_point(p.x, p.y, p.z);
                }
            }
        }

        ceiling
    }

    /// Returns the grid dimensions `(width, depth)`.
    #[must_use]
    pub const fn dimensions(&self) -> (usize, usize) {
        (self.width, self.depth)
    }

    /// Exposes the raw ceiling grid `(width, depth, origin_x, origin_z, cell_size, heights)` for
    /// GPU upload in Visual Lab surface wetness (`#194`).
    #[must_use]
    pub fn raw_grid(&self) -> Option<(usize, usize, f32, f32, f32, &[f32])> {
        if self.width == 0 || self.depth == 0 || self.heights.len() != self.width * self.depth {
            return None;
        }
        Some((
            self.width,
            self.depth,
            self.origin_x,
            self.origin_z,
            self.cell_size,
            &self.heights,
        ))
    }

    /// Grid cell edge length in world units.
    #[must_use]
    pub const fn cell_size(&self) -> f32 {
        self.cell_size
    }

    /// Snaps Bevy `(x, z)` to the center of its ceiling-grid cell (grid aligned to the map
    /// origin), so per-cell consumers only change when the viewer crosses a cell boundary.
    #[must_use]
    pub fn snap_to_cell_center(&self, x: f32, z: f32) -> (f32, f32) {
        let cs = self.cell_size;
        let snap = |v: f32, origin: f32| origin + (((v - origin) / cs).floor() + 0.5) * cs;
        (snap(x, self.origin_x), snap(z, self.origin_z))
    }

    /// Returns the highest solid non-sky surface elevation `Y` at Bevy `(x, z)`, if known.
    #[must_use]
    pub fn ceiling_height_at(&self, x: f32, z: f32) -> Option<f32> {
        let idx = self.cell_index(x, z)?;
        let h = self.heights[idx];
        h.is_finite().then_some(h)
    }

    /// Returns `true` when `pos` (Bevy Y-up) is sheltered beneath a solid roof, bunker, or bridge.
    #[must_use]
    pub fn is_sheltered(&self, pos: Vec3) -> bool {
        self.ceiling_height_at(pos.x, pos.z)
            .is_some_and(|ceiling_y| pos.y < ceiling_y - 1.0)
    }

    /// Returns `true` if a falling weather particle at `(x, y, z)` has hit or passed below
    /// a solid roof/ground surface and must be clipped/recycled.
    #[must_use]
    pub fn should_clip_particle(&self, pos: Vec3) -> bool {
        self.ceiling_height_at(pos.x, pos.z)
            .is_some_and(|ceiling_y| pos.y <= ceiling_y)
    }

    /// Records a solid surface height at `(x, z)`, keeping the maximum elevation.
    pub fn raise_point(&mut self, x: f32, y: f32, z: f32) {
        if let Some(idx) = self.cell_index(x, z)
            && y > self.heights[idx]
        {
            self.heights[idx] = y;
        }
    }

    fn cell_index(&self, x: f32, z: f32) -> Option<usize> {
        if self.width == 0 || self.depth == 0 {
            return None;
        }
        let gx = ((x - self.origin_x) / self.cell_size).floor() as isize;
        let gz = ((z - self.origin_z) / self.cell_size).floor() as isize;
        if gx < 0 || gz < 0 || (gx as usize) >= self.width || (gz as usize) >= self.depth {
            return None;
        }
        Some((gz as usize) * self.width + (gx as usize))
    }

    fn rasterize_triangle(&mut self, p0: Vec3, p1: Vec3, p2: Vec3) {
        if self.width == 0 || self.depth == 0 {
            return;
        }
        let min_x = p0.x.min(p1.x).min(p2.x);
        let max_x = p0.x.max(p1.x).max(p2.x);
        let min_z = p0.z.min(p1.z).min(p2.z);
        let max_z = p0.z.max(p1.z).max(p2.z);

        let gx0 = (((min_x - self.origin_x) / self.cell_size).floor() as isize).max(0) as usize;
        let gx1 = (((max_x - self.origin_x) / self.cell_size).floor() as isize)
            .clamp(0, (self.width - 1) as isize) as usize;
        let gz0 = (((min_z - self.origin_z) / self.cell_size).floor() as isize).max(0) as usize;
        let gz1 = (((max_z - self.origin_z) / self.cell_size).floor() as isize)
            .clamp(0, (self.depth - 1) as isize) as usize;

        let tri_max_y = p0.y.max(p1.y).max(p2.y);

        // Stamp triangle vertices so small roofs smaller than one cell still register.
        self.raise_point(p0.x, p0.y, p0.z);
        self.raise_point(p1.x, p1.y, p1.z);
        self.raise_point(p2.x, p2.y, p2.z);

        let denom = (p1.z - p2.z) * (p0.x - p2.x) + (p2.x - p1.x) * (p0.z - p2.z);
        if denom.abs() < 1e-6 {
            return;
        }
        let inv_denom = 1.0 / denom;

        for gz in gz0..=gz1 {
            let cz = self.origin_z + (gz as f32 + 0.5) * self.cell_size;
            for gx in gx0..=gx1 {
                let cx = self.origin_x + (gx as f32 + 0.5) * self.cell_size;
                let w0 = ((p1.z - p2.z) * (cx - p2.x) + (p2.x - p1.x) * (cz - p2.z)) * inv_denom;
                let w1 = ((p2.z - p0.z) * (cx - p2.x) + (p0.x - p2.x) * (cz - p2.z)) * inv_denom;
                let w2 = 1.0 - w0 - w1;
                if w0 >= -0.01 && w1 >= -0.01 && w2 >= -0.01 {
                    let y = (w0 * p0.y + w1 * p1.y + w2 * p2.y).min(tri_max_y);
                    let idx = gz * self.width + gx;
                    if y > self.heights[idx] {
                        self.heights[idx] = y;
                    }
                }
            }
        }
    }
}

/// Detects [`WeatherKind`] from W:ET `worldspawn` `"atmosphere"` entity metadata
/// (e.g. `"T=RAIN,..."` or `"T=SNOW,..."`).
#[must_use]
pub fn detect_map_weather(map: &BspMap) -> WeatherKind {
    let Some(ws) = map.worldspawn() else {
        return WeatherKind::None;
    };
    let Some(atmo) = ws.get("atmosphere") else {
        return WeatherKind::None;
    };
    let upper = atmo.to_ascii_uppercase();
    if upper.contains("T=RAIN") {
        WeatherKind::Rain
    } else if upper.contains("T=SNOW") {
        WeatherKind::Snow
    } else {
        WeatherKind::None
    }
}

/// Active map fog resource applied automatically to 3D cameras.
#[derive(Resource, Debug, Default, Clone)]
pub struct MapFogSettings {
    pub fog: Option<DistanceFog>,
}

/// Translates BSP `fogParms` / `worldspawn` fog metadata into Bevy [`DistanceFog`] settings.
///
/// Inspects:
/// 1. `worldspawn` `"fogparms"` (`"( r g b ) depth"` or `"r g b depth"`) and `"fogclip"` /
///    `"farplanedist"` keys.
/// 2. BSP Lump 12 [`etgold_bsp::BspFog`] volumes (deriving atmospheric defaults when no
///    explicit [`ShaderLibrary`] is supplied).
#[must_use]
pub fn build_map_fog_settings(map: &BspMap) -> Option<DistanceFog> {
    build_map_fog_settings_with_shaders(map, None)
}

/// Translates BSP `fogParms` into Bevy [`DistanceFog`] settings, optionally resolving
/// Lump 12 fog shader names through `shaders` for exact `fogParms (r g b) depth` values.
#[must_use]
pub fn build_map_fog_settings_with_shaders(
    map: &BspMap,
    shaders: Option<&ShaderLibrary>,
) -> Option<DistanceFog> {
    // 1. Check ShaderLibrary for any Lump 12 BSP fog shader with explicit `fogParms`.
    if let Some(lib) = shaders {
        for bsp_fog in &map.fogs {
            if let Some(def) = lib.get(&bsp_fog.shader)
                && let Some(parms) = def.fog_parms
            {
                return Some(fog_from_parms(parms.color, parms.depth_for_opaque));
            }
        }
    }

    // 2. Check worldspawn entity keys (`fogparms`, `fogcolor`, `fogclip`, `farplanedist`).
    if let Some(ws) = map.worldspawn() {
        if let Some(raw_parms) = ws.get("fogparms").or_else(|| ws.get("fogParms"))
            && let Some((color, depth)) = parse_inline_fog_parms(raw_parms)
        {
            return Some(fog_from_parms(color, depth));
        }

        let far_dist = ws
            .get_f32("fogclip")
            .or_else(|| ws.get_f32("farplanedist"))
            .filter(|d| *d > 0.0);
        if let Some(depth) = far_dist {
            let color = ws
                .get_vec3("fogcolor")
                .or_else(|| ws.get_vec3("_fogcolor"))
                .unwrap_or(glam::Vec3::new(0.68, 0.72, 0.76));
            return Some(fog_from_parms(color, depth));
        }
    }

    // 3. Fallback: map contains a Lump 12 fog entry without resolved shader script.
    if let Some(bsp_fog) = map.fogs.first() {
        let lower = bsp_fog.shader.to_ascii_lowercase();
        let (color, depth) =
            if lower.contains("siwa") || lower.contains("oasis") || lower.contains("sand") {
                (glam::Vec3::new(0.76, 0.70, 0.56), 3600.0)
            } else if lower.contains("snow") || lower.contains("railgun") || lower.contains("fuel")
            {
                (glam::Vec3::new(0.78, 0.82, 0.88), 3000.0)
            } else if lower.contains("night") || lower.contains("dark") {
                (glam::Vec3::new(0.14, 0.17, 0.24), 2400.0)
            } else {
                (glam::Vec3::new(0.64, 0.68, 0.72), 3200.0)
            };
        return Some(fog_from_parms(color, depth));
    }

    None
}

fn fog_from_parms(rgb: glam::Vec3, depth_for_opaque: f32) -> DistanceFog {
    let r = rgb.x.clamp(0.0, 1.0);
    let g = rgb.y.clamp(0.0, 1.0);
    let b = rgb.z.clamp(0.0, 1.0);
    let visibility = depth_for_opaque.max(64.0);
    let color = Color::srgba(r, g, b, 1.0);

    DistanceFog {
        color,
        directional_light_color: Color::srgba(
            (r + 0.15).min(1.0),
            (g + 0.12).min(1.0),
            (b + 0.08).min(1.0),
            0.35,
        ),
        directional_light_exponent: 24.0,
        falloff: FogFalloff::from_visibility_color(visibility, color),
    }
}

/// Parses inline Q3/W:ET `fogparms` syntax: `"( r g b ) depth"` or `"r g b depth"`.
fn parse_inline_fog_parms(raw: &str) -> Option<(glam::Vec3, f32)> {
    let cleaned = raw.replace(['(', ')'], " ");
    let mut parts = cleaned.split_whitespace();
    let r = parts.next()?.parse::<f32>().ok()?;
    let g = parts.next()?.parse::<f32>().ok()?;
    let b = parts.next()?.parse::<f32>().ok()?;
    let depth = parts.next()?.parse::<f32>().ok()?;
    Some((glam::Vec3::new(r, g, b), depth))
}

/// Pre-built `bevy_hanabi` GPU [`EffectAsset`] handles for precipitation.
#[derive(Resource, Clone)]
pub struct WeatherAssets {
    pub rain_effect: Handle<EffectAsset>,
    pub snow_effect: Handle<EffectAsset>,
}

/// Legacy marker component kept for backwards compatibility; precipitation now runs on GPU via
/// [`WeatherEmitter`] and `bevy_hanabi`.
#[derive(Component, Debug, Clone, Copy)]
pub struct WeatherParticle {
    pub kind: WeatherKind,
    pub velocity: Vec3,
    pub phase: f32,
}

/// Marker component attached to the active GPU `bevy_hanabi` weather emitter entity.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct WeatherEmitter {
    pub kind: WeatherKind,
}

/// GPU emitter placement and ceiling-clipped kill volume derived from [`SkyCeilingMap`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeatherClipVolume {
    /// World-space emitter origin (Bevy Y-up) where new precipitation particles spawn.
    pub emitter_pos: Vec3,
    /// Center of the GPU [`KillAabbModifier`] volume keeping particles above roofs/ground.
    pub kill_center: Vec3,
    /// Half-extents of the GPU [`KillAabbModifier`] volume.
    pub kill_half_size: Vec3,
    /// Whether precipitation emission should be active (`false` when deep indoors).
    pub active: bool,
}

/// Computes the ceiling-clipped GPU weather emitter transform and [`KillAabbModifier`] volume
/// around `viewer` (Bevy Y-up) using [`SkyCeilingMap`].
///
/// The emitter/kill-volume placement is snapped to the [`SkyCeilingMap`] grid (cell centers in
/// XZ, cell multiples rounded up in Y) so walking inside a cell does not rewrite the emitter
/// [`Transform`] / `EffectProperties` (a GPU upload) every frame (#215). Shelter detection still
/// uses the exact viewer position.
#[must_use]
pub fn compute_weather_clip_volume(
    viewer: Vec3,
    config: &WeatherConfig,
    ceiling: &SkyCeilingMap,
) -> WeatherClipVolume {
    let radius = config.spawn_radius.max(32.0);
    let height = config.spawn_height.max(64.0);
    let sheltered = ceiling.is_sheltered(viewer);
    let (cell_x, cell_z) = ceiling.snap_to_cell_center(viewer.x, viewer.z);
    let cs = ceiling.cell_size();
    let snapped_y = (viewer.y / cs).ceil() * cs;

    let (min_y, active) = if sheltered {
        let roof_y = ceiling
            .ceiling_height_at(viewer.x, viewer.z)
            .unwrap_or(viewer.y);
        // Probe a ring around the viewer so players standing deep inside a bunker pause GPU
        // weather emission completely, while doorway/edge views still clip cleanly at roof height.
        let probe_r = radius * 0.6;
        let has_nearby_sky = (0..8).any(|i| {
            let angle = (i as f32) * std::f32::consts::FRAC_PI_4;
            let probe = Vec3::new(
                viewer.x + angle.cos() * probe_r,
                viewer.y,
                viewer.z + angle.sin() * probe_r,
            );
            !ceiling.is_sheltered(probe)
        });
        (roof_y, has_nearby_sky)
    } else {
        let ground_y = ceiling
            .ceiling_height_at(viewer.x, viewer.z)
            .unwrap_or(snapped_y - 320.0);
        (ground_y, true)
    };

    let max_y = (min_y + height + 64.0).max(snapped_y + height + 32.0);
    let emitter_pos = Vec3::new(cell_x, max_y - 32.0, cell_z);
    let kill_center = Vec3::new(cell_x, 0.5 * (min_y + max_y), cell_z);
    let kill_half_size = Vec3::new(
        radius * 1.25,
        (0.5 * (max_y - min_y)).max(16.0),
        radius * 1.25,
    );

    WeatherClipVolume {
        emitter_pos,
        kill_center,
        kill_half_size,
        active: active && config.intensity > 0.0,
    }
}

/// Computes the GPU precipitation spawn rate (particles / second) for `(kind, quality, intensity)`.
#[must_use]
pub fn weather_spawn_rate(kind: WeatherKind, quality: VfxQuality, intensity: f32) -> f32 {
    let budget = (quality.weather_particle_budget() as f32) * intensity.clamp(0.0, 2.0);
    if budget <= 0.0 {
        return 0.0;
    }
    match kind {
        WeatherKind::None => 0.0,
        WeatherKind::Rain => (budget / 0.85).clamp(1.0, 1200.0),
        WeatherKind::Snow => (budget / 5.5).clamp(1.0, 400.0),
    }
}

/// Builds the `bevy_hanabi` GPU [`EffectAsset`] for ceiling-clipped rain streaks.
#[must_use]
pub fn build_rain_effect() -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(0.75, 0.84, 0.95, 0.0));
    color_gradient.add_key(0.12, Vec4::new(0.75, 0.84, 0.95, 0.45));
    color_gradient.add_key(0.88, Vec4::new(0.75, 0.84, 0.95, 0.42));
    color_gradient.add_key(1.0, Vec4::new(0.75, 0.84, 0.95, 0.0));

    let mut size_gradient = Gradient::new();
    size_gradient.add_key(0.0, Vec3::new(16.0, 0.55, 1.0));
    size_gradient.add_key(1.0, Vec3::new(16.0, 0.45, 1.0));

    let writer = ExprWriter::new();
    let spawn_radius = writer.add_property("spawn_radius", 420.0_f32.into());
    let wind = writer.add_property("wind", Vec3::new(18.0, 0.0, 8.0).into());
    let kill_center = writer.add_property("kill_center", Vec3::ZERO.into());
    let kill_half_size = writer.add_property("kill_half_size", Vec3::splat(512.0).into());

    let init_pos = SetPositionCircleModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        axis: writer.lit(Vec3::Y).expr(),
        radius: writer.prop(spawn_radius).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        (writer.lit(Vec3::new(0.0, -540.0, 0.0)) + writer.prop(wind)).expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.65).uniform(writer.lit(1.05)).expr(),
    );
    let kill_aabb = KillAabbModifier::new(
        writer.prop(kill_center).expr(),
        writer.prop(kill_half_size).expr(),
    );

    EffectAsset::new(1024, SpawnerSettings::rate(520.0.into()), writer.finish())
        .with_name("et_weather_rain")
        .with_simulation_space(SimulationSpace::Global)
        .with_alpha_mode(HanabiAlphaMode::Blend)
        .init(init_pos)
        .init(init_vel)
        .init(init_age)
        .init(init_lifetime)
        .update(kill_aabb)
        .render(ColorOverLifetimeModifier {
            gradient: color_gradient,
            blend: ColorBlendMode::Overwrite,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: size_gradient,
            screen_space_size: false,
        })
        .render(OrientModifier::new(OrientMode::AlongVelocity))
}

/// Builds the `bevy_hanabi` GPU [`EffectAsset`] for ceiling-clipped drifting snow.
#[must_use]
pub fn build_snow_effect() -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(0.96, 0.98, 1.0, 0.0));
    color_gradient.add_key(0.12, Vec4::new(0.96, 0.98, 1.0, 0.82));
    color_gradient.add_key(0.85, Vec4::new(0.94, 0.97, 1.0, 0.78));
    color_gradient.add_key(1.0, Vec4::new(0.94, 0.97, 1.0, 0.0));

    let mut size_gradient = Gradient::new();
    size_gradient.add_key(0.0, Vec3::splat(2.4));
    size_gradient.add_key(1.0, Vec3::splat(1.8));

    let writer = ExprWriter::new();
    let spawn_radius = writer.add_property("spawn_radius", 420.0_f32.into());
    let wind = writer.add_property("wind", Vec3::new(18.0, 0.0, 8.0).into());
    let kill_center = writer.add_property("kill_center", Vec3::ZERO.into());
    let kill_half_size = writer.add_property("kill_half_size", Vec3::splat(512.0).into());

    let init_pos = SetPositionCircleModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        axis: writer.lit(Vec3::Y).expr(),
        radius: writer.prop(spawn_radius).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        (writer
            .lit(Vec3::new(-14.0, -62.0, -14.0))
            .uniform(writer.lit(Vec3::new(14.0, -42.0, 14.0)))
            + writer.prop(wind))
        .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(4.2).uniform(writer.lit(6.8)).expr(),
    );
    let update_drag = LinearDragModifier::new(writer.lit(0.25).expr());
    let update_wind = AccelModifier::new(
        (writer.prop(wind) * writer.lit(0.25) + writer.lit(Vec3::new(0.0, -12.0, 0.0))).expr(),
    );
    let kill_aabb = KillAabbModifier::new(
        writer.prop(kill_center).expr(),
        writer.prop(kill_half_size).expr(),
    );
    let roundness = writer.lit(1.0).expr();

    EffectAsset::new(1024, SpawnerSettings::rate(82.0.into()), writer.finish())
        .with_name("et_weather_snow")
        .with_simulation_space(SimulationSpace::Global)
        .with_alpha_mode(HanabiAlphaMode::Blend)
        .init(init_pos)
        .init(init_vel)
        .init(init_age)
        .init(init_lifetime)
        .update(update_drag)
        .update(update_wind)
        .update(kill_aabb)
        .render(ColorOverLifetimeModifier {
            gradient: color_gradient,
            blend: ColorBlendMode::Overwrite,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: size_gradient,
            screen_space_size: false,
        })
        .render(OrientModifier::new(OrientMode::FaceCameraPosition))
        .render(RoundModifier { roundness })
}

/// Startup system building GPU `bevy_hanabi` weather [`EffectAsset`] presets (gracefully skipped
/// in headless tests that do not register `Assets<EffectAsset>`).
pub fn init_weather_assets(mut commands: Commands, effects: Option<ResMut<Assets<EffectAsset>>>) {
    let Some(mut effects) = effects else {
        return;
    };
    let rain_effect = effects.add(build_rain_effect());
    let snow_effect = effects.add(build_snow_effect());

    commands.insert_resource(WeatherAssets {
        rain_effect,
        snow_effect,
    });
}

/// Drives the GPU `bevy_hanabi` rain/snow emitter around the active camera and updates its
/// ceiling-clipped kill bounds from [`SkyCeilingMap`].
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn tick_weather_particles(
    mut commands: Commands,
    config: Res<WeatherConfig>,
    quality: Res<VfxQuality>,
    ceiling: Res<SkyCeilingMap>,
    assets: Option<Res<WeatherAssets>>,
    cameras: Query<
        (&Camera, &GlobalTransform),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut emitters: Query<(
        Entity,
        &WeatherEmitter,
        &mut Transform,
        Option<&mut EffectSpawner>,
        Option<&mut EffectProperties>,
    )>,
    legacy_particles: Query<Entity, With<WeatherParticle>>,
    occlusion: Option<Res<WorldViewOcclusion>>,
) {
    for entity in &legacy_particles {
        commands.entity(entity).despawn();
    }

    if config.kind == WeatherKind::None {
        for (entity, _, _, _, _) in &emitters {
            commands.entity(entity).despawn();
        }
        return;
    }

    let Some(assets) = assets else {
        return;
    };

    // Behind an opaque menu / RoQ cinematic no world camera renders (#209): pause emission in
    // place (no viewer to follow, no new emitter) until the view is visible again.
    if occlusion
        .as_deref()
        .is_some_and(WorldViewOcclusion::is_occluded)
    {
        for (_, _, _, maybe_spawner, _) in &mut emitters {
            if let Some(mut spawner) = maybe_spawner
                && spawner.active
            {
                spawner.active = false;
            }
        }
        return;
    }

    let viewer = cameras
        .iter()
        .find(|(camera, _)| camera.is_active)
        .map_or(Vec3::ZERO, |(_, tf)| tf.translation());
    let clip = compute_weather_clip_volume(viewer, &config, &ceiling);
    let spawn_rate = weather_spawn_rate(config.kind, *quality, config.intensity);
    let spawner_settings = SpawnerSettings::rate(spawn_rate.max(0.0).into());
    let spawn_radius = config.spawn_radius.max(32.0);
    let active = clip.active && spawn_rate > 0.0;

    let mut matched = false;
    for (entity, emitter, mut transform, maybe_spawner, maybe_props) in &mut emitters {
        if emitter.kind != config.kind || matched {
            commands.entity(entity).despawn();
            continue;
        }
        matched = true;
        if transform.translation != clip.emitter_pos {
            transform.translation = clip.emitter_pos;
        }
        if let Some(mut spawner) = maybe_spawner {
            if spawner.active != active {
                spawner.active = active;
            }
            if spawner.settings != spawner_settings {
                spawner.settings = spawner_settings;
            }
        }
        if let Some(props) = maybe_props {
            let props =
                EffectProperties::set_if_changed(props, "spawn_radius", spawn_radius.into());
            let props = EffectProperties::set_if_changed(props, "wind", config.wind.into());
            let props =
                EffectProperties::set_if_changed(props, "kill_center", clip.kill_center.into());
            let _ = EffectProperties::set_if_changed(
                props,
                "kill_half_size",
                clip.kill_half_size.into(),
            );
        }
    }

    if !matched {
        let handle = match config.kind {
            WeatherKind::Rain => assets.rain_effect.clone(),
            WeatherKind::Snow => assets.snow_effect.clone(),
            WeatherKind::None => unreachable!(),
        };
        let props = EffectProperties::default().with_properties([
            ("spawn_radius".to_owned(), spawn_radius.into()),
            ("wind".to_owned(), config.wind.into()),
            ("kill_center".to_owned(), clip.kill_center.into()),
            ("kill_half_size".to_owned(), clip.kill_half_size.into()),
        ]);
        commands.spawn((
            Name::new("WeatherGpuEmitter"),
            WeatherEmitter { kind: config.kind },
            ParticleEffect::new(handle),
            EffectSpawner::new(&spawner_settings).with_active(active),
            props,
            Transform::from_translation(clip.emitter_pos),
        ));
    }
}

/// Synchronizes [`MapFogSettings`] to world [`Camera3d`] entities when fog configuration changes,
/// leaving [`SkyPortalCamera`]'s independent portal fog untouched.
pub fn sync_map_fog_to_cameras(
    mut commands: Commands,
    fog_settings: Res<MapFogSettings>,
    cameras: Query<Entity, (With<Camera3d>, Without<SkyPortalCamera>)>,
) {
    if !fog_settings.is_changed() {
        return;
    }
    for camera in &cameras {
        if let Some(ref fog) = fog_settings.fog {
            commands.entity(camera).insert(fog.clone());
        } else {
            commands.entity(camera).remove::<DistanceFog>();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspDrawVert, BspEntity, BspFace, BspFog, BspHeader, BspModel,
        BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
    };

    fn minimal_bsp_with_roof_and_courtyard() -> BspMap {
        // Worldspawn bounds: ET X in [0..256], Y in [0..256], Z in [0..256].
        // In Bevy Y-up: X in [0..256], Z in [-256..0], Y in [0..256].
        // Ground covers full [0..256, 0..256] at ET Z = 0 (Bevy Y = 0).
        // Bunker roof covers ET X in [0..128], Y in [0..128] at ET Z = 160 (Bevy Y = 160).
        // Sky brush sits at ET Z = 256 (must be ignored by SkyCeilingMap!).
        let mut draw_verts = Vec::new();
        let mut push_quad = |x0: f32, y0: f32, x1: f32, y1: f32, z: f32| -> i32 {
            let start = draw_verts.len() as i32;
            let corners = [
                glam::Vec3::new(x0, y0, z),
                glam::Vec3::new(x1, y0, z),
                glam::Vec3::new(x1, y1, z),
                glam::Vec3::new(x0, y1, z),
            ];
            for pos in corners {
                draw_verts.push(BspDrawVert {
                    position: pos,
                    uv0: glam::Vec2::ZERO,
                    uv1: glam::Vec2::ZERO,
                    normal: glam::Vec3::Z,
                    color: [255; 4],
                });
            }
            start
        };

        let ground_v = push_quad(0.0, 0.0, 256.0, 256.0, 0.0);
        let roof_v = push_quad(0.0, 0.0, 128.0, 128.0, 160.0);
        let sky_v = push_quad(0.0, 0.0, 256.0, 256.0, 256.0);

        let quad_indices = [0_i32, 1, 2, 0, 2, 3];
        let mut draw_indexes = Vec::new();
        draw_indexes.extend_from_slice(&quad_indices);
        draw_indexes.extend_from_slice(&quad_indices);
        draw_indexes.extend_from_slice(&quad_indices);

        let make_face = |shader_num: i32, first_vert: i32, first_index: i32| BspFace {
            shader_num,
            fog_num: -1,
            face_type: FaceType::Planar,
            first_vert,
            num_verts: 4,
            first_index,
            num_indexes: 6,
            lightmap_num: -1,
            lightmap_x: 0,
            lightmap_y: 0,
            lightmap_width: 0,
            lightmap_height: 0,
            lightmap_origin: glam::Vec3::ZERO,
            lightmap_vecs: [glam::Vec3::X, glam::Vec3::Y, glam::Vec3::Z],
            patch_width: 0,
            patch_height: 0,
        };

        let mut ws = BspEntity::default();
        ws.properties
            .insert("classname".to_owned(), "worldspawn".to_owned());
        ws.properties
            .insert("atmosphere".to_owned(), "T=RAIN,B=5 10,C=0.5".to_owned());
        ws.properties
            .insert("fogparms".to_owned(), "( 0.5 0.6 0.7 ) 2400".to_owned());

        BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: vec![ws],
            shaders: vec![
                BspShader {
                    name: "textures/bunker/concrete".to_owned(),
                    surface_flags: 0,
                    content_flags: CONTENTS_SOLID,
                },
                BspShader {
                    name: "textures/skies/sd_oasis".to_owned(),
                    surface_flags: SURF_SKY,
                    content_flags: 0,
                },
            ],
            planes: Vec::new(),
            nodes: Vec::new(),
            leaves: Vec::new(),
            leaf_faces: Vec::new(),
            leaf_brushes: Vec::new(),
            models: vec![BspModel {
                mins: glam::Vec3::new(0.0, 0.0, 0.0),
                maxs: glam::Vec3::new(256.0, 256.0, 256.0),
                first_face: 0,
                num_faces: 3,
                first_brush: 0,
                num_brushes: 0,
            }],
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            draw_verts,
            draw_indexes,
            fogs: vec![BspFog {
                shader: "textures/skies/sd_siwafog".to_owned(),
                brush_num: 0,
                visible_side: -1,
            }],
            faces: vec![
                make_face(0, ground_v, 0),
                make_face(0, roof_v, 6),
                make_face(1, sky_v, 12),
            ],
            lightmaps: Vec::new(),
            light_grid: LightGrid::empty(),
            vis_data: BspVisData::default(),
        }
    }

    #[test]
    fn sky_ceiling_map_clips_indoor_bunker_and_allows_outdoor_courtyard() {
        let bsp = minimal_bsp_with_roof_and_courtyard();
        let map = SkyCeilingMap::from_bsp(&bsp, 16.0);

        // Under bunker roof: ET (64, 64, 48) -> Bevy (64, 48, -64). Roof is at Y = 160.
        let inside_bunker = et_pos_to_bevy(glam::Vec3::new(64.0, 64.0, 48.0));
        assert!(map.is_sheltered(inside_bunker));
        assert!(map.should_clip_particle(inside_bunker));

        // Above bunker roof: ET (64, 64, 200) -> Bevy (64, 200, -64). Open to sky!
        let above_bunker = et_pos_to_bevy(glam::Vec3::new(64.0, 64.0, 200.0));
        assert!(!map.is_sheltered(above_bunker));
        assert!(!map.should_clip_particle(above_bunker));

        // Outdoor courtyard: ET (200, 200, 48) -> Bevy (200, 48, -200). Only ground at Y = 0
        // (sky brush at Y = 256 must NOT shelter the courtyard!).
        let courtyard_air = et_pos_to_bevy(glam::Vec3::new(200.0, 200.0, 48.0));
        assert!(!map.is_sheltered(courtyard_air));
        assert!(!map.should_clip_particle(courtyard_air));

        // Hitting courtyard ground at Y <= 0 clips the raindrop.
        let courtyard_ground = et_pos_to_bevy(glam::Vec3::new(200.0, 200.0, 0.0));
        assert!(map.should_clip_particle(courtyard_ground));
    }

    #[test]
    fn parses_map_weather_and_fog_parms() {
        let bsp = minimal_bsp_with_roof_and_courtyard();
        assert_eq!(detect_map_weather(&bsp), WeatherKind::Rain);

        let fog = build_map_fog_settings(&bsp).expect("worldspawn fogparms must build DistanceFog");
        let srgba = fog.color.to_srgba();
        assert!((srgba.red - 0.5).abs() < 1e-4);
        assert!((srgba.green - 0.6).abs() < 1e-4);
        assert!((srgba.blue - 0.7).abs() < 1e-4);
    }

    #[test]
    fn sync_map_fog_never_clobbers_sky_portal_camera() {
        let mut app = App::new();
        app.init_resource::<MapFogSettings>()
            .add_systems(Update, sync_map_fog_to_cameras);

        let portal_fog = DistanceFog {
            color: Color::srgb(0.1, 0.2, 0.9),
            falloff: FogFalloff::Linear {
                start: 100.0,
                end: 900.0,
            },
            ..default()
        };
        let main_cam = app.world_mut().spawn(Camera3d::default()).id();
        let portal_cam = app
            .world_mut()
            .spawn((Camera3d::default(), SkyPortalCamera, portal_fog.clone()))
            .id();

        // Applying underwater/map fog updates main camera only.
        app.world_mut().resource_mut::<MapFogSettings>().fog = Some(DistanceFog {
            color: Color::srgb(0.05, 0.4, 0.35),
            falloff: FogFalloff::Exponential { density: 0.004 },
            ..default()
        });
        app.update();

        let main_fog = app
            .world()
            .get::<DistanceFog>(main_cam)
            .expect("main camera gets map fog");
        assert_eq!(main_fog.color, Color::srgb(0.05, 0.4, 0.35));

        let portal_after = app
            .world()
            .get::<DistanceFog>(portal_cam)
            .expect("sky portal camera keeps its independent fog");
        assert_eq!(portal_after.color, portal_fog.color);

        // Clearing MapFogSettings removes fog from main camera without touching SkyPortalCamera.
        app.world_mut().resource_mut::<MapFogSettings>().fog = None;
        app.update();

        assert!(app.world().get::<DistanceFog>(main_cam).is_none());
        let portal_still = app
            .world()
            .get::<DistanceFog>(portal_cam)
            .expect("sky portal fog must survive MapFogSettings clear");
        assert_eq!(portal_still.color, portal_fog.color);
    }

    #[test]
    fn gpu_weather_emitter_clips_indoors_and_falls_back_when_effects_absent() {
        // 1. Headless fallback without Assets<EffectAsset> must not panic.
        let mut headless = App::new();
        headless
            .insert_resource(WeatherConfig {
                kind: WeatherKind::Rain,
                ..default()
            })
            .init_resource::<VfxQuality>()
            .init_resource::<SkyCeilingMap>()
            .add_systems(Startup, init_weather_assets)
            .add_systems(Update, tick_weather_particles);
        headless.update();
        assert!(headless.world().get_resource::<WeatherAssets>().is_none());

        // 2. With Assets<EffectAsset>, rain spawns a single GPU emitter (zero CPU cuboid meshes).
        let bsp = minimal_bsp_with_roof_and_courtyard();
        let ceiling = SkyCeilingMap::from_bsp(&bsp, 16.0);
        let mut app = App::new();
        app.init_resource::<Assets<EffectAsset>>()
            .insert_resource(WeatherConfig {
                kind: WeatherKind::Rain,
                ..default()
            })
            .init_resource::<VfxQuality>()
            .insert_resource(ceiling.clone())
            .add_systems(Startup, init_weather_assets)
            .add_systems(Update, tick_weather_particles);

        // Place camera outdoors in courtyard.
        let cam = app
            .world_mut()
            .spawn((
                Camera3d::default(),
                GlobalTransform::from(Transform::from_translation(et_pos_to_bevy(
                    glam::Vec3::new(200.0, 200.0, 48.0),
                ))),
            ))
            .id();
        app.update();

        let mut emitters = app
            .world_mut()
            .query::<(&WeatherEmitter, &ParticleEffect, &EffectSpawner)>();
        let collected: Vec<_> = emitters.iter(app.world()).collect();
        assert_eq!(collected.len(), 1);
        assert_eq!(collected[0].0.kind, WeatherKind::Rain);
        assert!(collected[0].2.active);

        let mut legacy = app.world_mut().query::<&WeatherParticle>();
        assert_eq!(legacy.iter(app.world()).count(), 0);

        // Ceiling-clip volume keeps kill AABB bottom at roof height when under a bunker roof.
        let indoor_clip = compute_weather_clip_volume(
            et_pos_to_bevy(glam::Vec3::new(64.0, 64.0, 48.0)),
            &WeatherConfig {
                kind: WeatherKind::Rain,
                ..default()
            },
            &ceiling,
        );
        let kill_min_y = indoor_clip.kill_center.y - indoor_clip.kill_half_size.y;
        assert!((kill_min_y - 160.0).abs() < 1e-3);

        // Switching to WeatherKind::None despawns the GPU emitter cleanly.
        app.world_mut()
            .entity_mut(cam)
            .insert(GlobalTransform::from(Transform::from_translation(
                et_pos_to_bevy(glam::Vec3::new(64.0, 64.0, 48.0)),
            )));
        app.world_mut().resource_mut::<WeatherConfig>().kind = WeatherKind::None;
        app.update();
        let mut emitters_after = app.world_mut().query::<&WeatherEmitter>();
        assert_eq!(emitters_after.iter(app.world()).count(), 0);
    }

    #[test]
    fn occluded_world_pauses_weather_emitter_until_visible() {
        let bsp = minimal_bsp_with_roof_and_courtyard();
        let mut app = App::new();
        app.init_resource::<Assets<EffectAsset>>()
            .insert_resource(WeatherConfig {
                kind: WeatherKind::Rain,
                ..default()
            })
            .init_resource::<VfxQuality>()
            .insert_resource(SkyCeilingMap::from_bsp(&bsp, 16.0))
            .insert_resource(WorldViewOcclusion::with_occluded(true))
            .add_systems(Startup, init_weather_assets)
            .add_systems(Update, tick_weather_particles);
        app.world_mut().spawn((
            Camera3d::default(),
            GlobalTransform::from(Transform::from_translation(et_pos_to_bevy(
                glam::Vec3::new(200.0, 200.0, 48.0),
            ))),
        ));
        let spawners = |app: &mut App| -> Vec<(bool, Vec3)> {
            let mut q = app
                .world_mut()
                .query_filtered::<(&EffectSpawner, &Transform), With<WeatherEmitter>>();
            q.iter(app.world())
                .map(|(s, tf)| (s.active, tf.translation))
                .collect()
        };

        // Behind an opaque menu no GPU emitter is created.
        app.update();
        assert!(spawners(&mut app).is_empty());

        // Visible: one active emitter.
        app.insert_resource(WorldViewOcclusion::with_occluded(false));
        app.update();
        let visible = spawners(&mut app);
        assert_eq!(visible.len(), 1);
        assert!(visible[0].0);

        // Occluded again (cinematic): emission pauses in place.
        app.insert_resource(WorldViewOcclusion::with_occluded(true));
        app.update();
        let paused = spawners(&mut app);
        assert_eq!(paused.len(), 1);
        assert!(!paused[0].0);
        assert_eq!(paused[0].1, visible[0].1);

        // And resumes once the view is visible.
        app.insert_resource(WorldViewOcclusion::with_occluded(false));
        app.update();
        assert!(spawners(&mut app)[0].0);
    }

    #[test]
    fn weather_emitter_snaps_to_sky_grid_cells() {
        let ceiling = SkyCeilingMap::from_grid(0.0, 0.0, 32.0, 8, 8, vec![f32::NEG_INFINITY; 64]);
        let config = WeatherConfig {
            kind: WeatherKind::Rain,
            ..default()
        };
        let a = compute_weather_clip_volume(Vec3::new(40.0, 10.0, 40.0), &config, &ceiling);
        let b = compute_weather_clip_volume(Vec3::new(62.0, 20.0, 35.0), &config, &ceiling);
        assert_eq!(a, b, "moving inside one sky cell must not move the emitter");
        assert_eq!((a.emitter_pos.x, a.emitter_pos.z), (48.0, 48.0));
        assert_eq!((a.kill_center.x, a.kill_center.z), (48.0, 48.0));

        let c = compute_weather_clip_volume(Vec3::new(70.0, 10.0, 40.0), &config, &ceiling);
        assert_eq!(c.emitter_pos.x, 80.0, "crossing a cell boundary re-centers");
    }

    #[derive(Resource, Default)]
    struct EmitterMoves(usize);

    fn count_emitter_moves(
        q: Query<(), (Changed<Transform>, With<WeatherEmitter>)>,
        mut moves: ResMut<EmitterMoves>,
    ) {
        moves.0 = q.iter().count();
    }

    #[test]
    fn weather_emitter_follows_active_camera_and_stays_unchanged_within_cell() {
        let mut app = App::new();
        app.init_resource::<Assets<EffectAsset>>()
            .init_resource::<EmitterMoves>()
            .insert_resource(WeatherConfig {
                kind: WeatherKind::Rain,
                ..default()
            })
            .init_resource::<VfxQuality>()
            .insert_resource(SkyCeilingMap::from_grid(
                0.0,
                0.0,
                32.0,
                8,
                8,
                vec![f32::NEG_INFINITY; 64],
            ))
            .add_systems(Startup, init_weather_assets)
            .add_systems(
                Update,
                (tick_weather_particles, count_emitter_moves).chain(),
            );
        // A parked inactive camera far away must not drive the emitter.
        app.world_mut().spawn((
            Camera3d::default(),
            Camera {
                is_active: false,
                ..default()
            },
            GlobalTransform::from(Transform::from_xyz(5000.0, 0.0, 5000.0)),
        ));
        let cam = app
            .world_mut()
            .spawn((
                Camera3d::default(),
                GlobalTransform::from(Transform::from_xyz(40.0, 10.0, 40.0)),
            ))
            .id();
        app.update();
        app.update();

        let mut emitters = app
            .world_mut()
            .query_filtered::<&Transform, With<WeatherEmitter>>();
        let tf = emitters.single(app.world()).expect("one emitter");
        assert_eq!((tf.translation.x, tf.translation.z), (48.0, 48.0));

        // Walking within the same cell must not touch the emitter Transform (no GPU upload).
        let move_cam = |app: &mut App, x: f32, z: f32| {
            app.world_mut()
                .entity_mut(cam)
                .insert(GlobalTransform::from(Transform::from_xyz(x, 12.0, z)));
            app.update();
            app.world().resource::<EmitterMoves>().0
        };
        assert_eq!(move_cam(&mut app, 60.0, 34.0), 0);
        assert_eq!(move_cam(&mut app, 33.0, 63.0), 0);
        // Crossing into the next cell re-centers the emitter once.
        assert_eq!(move_cam(&mut app, 70.0, 40.0), 1);
        let tf = emitters.single(app.world()).expect("one emitter");
        assert_eq!(tf.translation.x, 80.0);
    }
}
