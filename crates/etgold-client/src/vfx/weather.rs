//! Atmospheric/distance map fog derived from BSP `fogParms` and ceiling-clipped
//! rain/snow weather simulation.

use std::borrow::Cow;

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::pbr::{DistanceFog, FogFalloff};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy_hanabi::{
    AccelModifier, AlphaMode as HanabiAlphaMode, Attribute, ColorBlendMask, ColorBlendMode,
    ColorOverLifetimeModifier, CompiledParticleEffect, EffectAsset, EffectMaterial,
    EffectProperties, EffectSimulation, EffectSpawner, EvalContext, ExprError, ExprHandle,
    ExprWriter, Gradient, KillAabbModifier, Modifier, ModifierContext, Module, OrientMode,
    OrientModifier, ParticleEffect, RenderContext as HanabiRenderContext, RenderModifier,
    SetAttributeModifier, SetPositionCircleModifier, ShaderWriter, ShapeDimension, SimulationSpace,
    SizeOverLifetimeModifier, SlotDimension, SpawnerSettings,
};
use etgold_bsp::{BspMap, FaceType};
use etgold_shader::ShaderLibrary;
use serde::{Deserialize, Serialize};

use crate::render::SkyPortalCamera;
use crate::render::lighting::f32_to_f16_bits;
use crate::render::occlusion::WorldViewOcclusion;
use crate::vfx::particles::VfxQuality;
use crate::vfx::{HanabiTextureBindGeneration, et_pos_to_bevy};

/// Default horizontal cell size (world units) for [`SkyCeilingMap`].
pub const DEFAULT_SKY_CELL_SIZE: f32 = 16.0;

/// Quake 3 / W:ET surface flag for sky brushes (`SURF_SKY`).
const SURF_SKY: i32 = 0x4;
/// Quake 3 / W:ET surface flag for non-rendered helper brushes (`SURF_NODRAW`).
const SURF_NODRAW: i32 = 0x80;
/// Quake 3 / W:ET surface flag for non-solid surfaces (`SURF_NONSOLID`).
const SURF_NONSOLID: i32 = 0x4000;
/// Quake 3 / W:ET content flag for solid structural geometry (`CONTENTS_SOLID`).
const CONTENTS_SOLID: i32 = 0x1;
/// Non-roof volume content flags (liquids, fog, clips, portals, triggers, origins).
const CONTENTS_NON_ROOF_VOLUME: i32 = 0x8 // CONTENTS_LAVA
    | 0x10 // CONTENTS_SLIME
    | 0x20 // CONTENTS_WATER
    | 0x40 // CONTENTS_FOG
    | 0x8000 // CONTENTS_AREAPORTAL
    | 0x1_0000 // CONTENTS_PLAYERCLIP
    | 0x2_0000 // CONTENTS_MONSTERCLIP
    | 0x4_0000 // CONTENTS_TELEPORTER
    | 0x8_0000 // CONTENTS_JUMPPAD
    | 0x10_0000 // CONTENTS_CLUSTERPORTAL
    | 0x100_0000 // CONTENTS_ORIGIN
    | 0x4000_0000; // CONTENTS_TRIGGER
/// Detail / translucent content flags commonly set on opaque W:ET roof / shed brushwork.
const CONTENTS_DETAIL_OR_TRANS: i32 = 0x0800_0000 | 0x2000_0000;
/// Minimum horizontal footprint (Quake units) for a face to shelter columns below it; tiny
/// caps such as lamppost tops or thin fence posts smaller than this on both XZ axes are skipped.
const MIN_CEILING_FACE_SPAN: f32 = 24.0;

/// Active map weather precipitation kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum WeatherKind {
    #[default]
    None,
    Rain,
    Snow,
}

/// Default horizontal spawn radius (Quake units) for rain multi-depth layers.
pub const DEFAULT_RAIN_SPAWN_RADIUS: f32 = 900.0;
/// Horizontal half-extent (Quake units) of the viewer-centred square snow volume. Flakes leaving
/// one side re-enter on the opposite one, so the snowfall follows the viewer at constant density.
pub const DEFAULT_SNOW_SPAWN_RADIUS: f32 = 540.0;
/// GPU particle buffer capacity for rain streaks.
pub const RAIN_EFFECT_CAPACITY: u32 = 4096;
/// GPU particle buffer capacity for drifting snowflakes (exceeds the 9,600-flake airborne
/// population of an `Ultra` blizzard, and Railgun's ~5,760 at `D=2400`).
pub const SNOW_EFFECT_CAPACITY: u32 = 10_240;
/// Airborne snowflakes per unit of [`VfxQuality::weather_particle_budget`]: a flake is a fleck
/// of a few pixels, far cheaper to draw than a rain streak, and snowfall only looks like
/// snowfall when the air is full of them.
pub const SNOW_FLAKES_PER_BUDGET: f32 = 2.0;
/// Minimum and maximum base rain streak length (Quake units) before `W=` / wind modulation.
pub const RAIN_STREAK_LENGTH_RANGE: (f32, f32) = (92.0, 140.0);
/// Minimum and maximum base rain streak width (Quake units) before `W=` modulation.
pub const RAIN_STREAK_WIDTH_RANGE: (f32, f32) = (0.18, 0.25);
/// Smallest and largest snowflake billboard (Quake units). Sizes are cubically skewed towards the
/// small end, so most flakes are fine crystals with the occasional large clump.
pub const SNOW_FLAKE_SIZE_RANGE: (f32, f32) = (1.0, 3.4);
/// Still-air fall speed (Quake units / second) of the smallest and the largest flake.
pub const SNOW_FALL_SPEED_RANGE: (f32, f32) = (38.0, 64.0);
/// Population-weighted mean fall speed (Quake units / second), converting an airborne flake
/// count into the top-of-column spawn rate that sustains it.
pub const SNOW_MEAN_FALL_SPEED: f32 = 44.0;
/// Depth (Quake units) of the slab under the emitter in which flakes appear once the column is
/// filled; from there every flake falls all the way to the ground or a roof.
pub const SNOW_SPAWN_SLAB_HEIGHT: f32 = 48.0;
/// Shortest and longest flake lifetime (seconds): a backstop far longer than any fall to the
/// ground, so flakes land instead of fading out in mid-air.
pub const SNOW_FLAKE_LIFETIME_RANGE: (f32, f32) = (60.0, 80.0);
/// Brightness of airborne flakes on a deep-night map relative to a daylight one.
pub const SNOW_NIGHT_BRIGHTNESS: f32 = 0.38;
/// Duration (seconds) of the burst that fills the whole snow column on map load, after a
/// teleport, or when the viewer returns from deep indoors.
pub const SNOW_PREFILL_DURATION_SEC: f32 = 0.40;

/// Runtime weather configuration resource.
#[derive(Resource, Debug, Clone)]
pub struct WeatherConfig {
    pub kind: WeatherKind,
    pub intensity: f32,
    pub wind: Vec3,
    pub spawn_radius: f32,
    pub spawn_height: f32,
    /// Active `W=` drop weight from worldspawn `atmosphere` (`1.0` default), modulating rain
    /// streak length and width across calm/gust cycles.
    pub drop_weight: f32,
}

impl Default for WeatherConfig {
    fn default() -> Self {
        Self {
            kind: WeatherKind::None,
            intensity: 1.0,
            wind: Vec3::new(18.0, 0.0, 8.0),
            spawn_radius: DEFAULT_RAIN_SPAWN_RADIUS,
            spawn_height: 360.0,
            drop_weight: 1.0,
        }
    }
}

/// Effective horizontal spawn radius for `config` (for snow, the half-extent of its square
/// volume), capping snow to [`DEFAULT_SNOW_SPAWN_RADIUS`] when using the wider rain default so
/// snowflakes stay dense across foreground and midground.
#[must_use]
pub fn effective_spawn_radius(config: &WeatherConfig) -> f32 {
    let radius = config.spawn_radius.max(32.0);
    match config.kind {
        WeatherKind::Snow => radius.min(DEFAULT_SNOW_SPAWN_RADIUS),
        WeatherKind::Rain | WeatherKind::None => radius,
    }
}

/// Computes `(length_scale, width_scale)` multipliers for rain streaks from the active atmosphere
/// `W=` drop weight and horizontal wind speed (`WeatherConfig::wind`).
#[must_use]
pub fn rain_streak_scale(drop_weight: f32, wind: Vec3) -> Vec2 {
    let weight = if drop_weight.is_finite() {
        drop_weight.clamp(0.4, 2.5)
    } else {
        1.0
    };
    let wind_speed = Vec2::new(wind.x, wind.z).length();
    let wind_boost = if wind_speed.is_finite() {
        (wind_speed / 600.0).clamp(0.0, 0.12)
    } else {
        0.0
    };
    let length_scale = (0.86 + 0.14 * weight + wind_boost).clamp(0.85, 1.25);
    let width_scale = (0.94 + 0.06 * weight).clamp(0.92, 1.12);
    Vec2::new(length_scale, width_scale)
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
    /// Highest downward-facing solid surface Y (ceiling / roof underside) per column, or
    /// `f32::NEG_INFINITY` when nothing overhangs the column. Everything at or below it is under
    /// a roof, including the ceiling itself, even when the roof's top face was never drawn
    /// (`common/caulk`) and [`Self::heights`] therefore only reaches the ceiling.
    undersides: Vec<f32>,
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
            undersides: Vec::new(),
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
            undersides: vec![f32::NEG_INFINITY; expected],
        }
    }

    /// Computes a [`SkyCeilingMap`] from an IBSP v47 [`BspMap`] by rasterizing all opaque
    /// non-sky world surfaces into Bevy `(X, Z)` columns and recording the highest roof/ground
    /// elevation `Y` per cell.
    #[must_use]
    pub fn from_bsp(map: &BspMap, cell_size: f32) -> Self {
        Self::from_bsp_with_shaders(map, None, cell_size)
    }

    /// Computes a [`SkyCeilingMap`] from `map`, optionally consulting `shaders` so opaque roofs
    /// authored with `surfaceparm trans` or `SURF_NONSOLID` (e.g. Radar's wooden sheds and
    /// `misc_model` roofs) shelter interiors while alpha-cutout foliage, grates, glass, decals,
    /// and sky/volume brushes are excluded.
    #[must_use]
    pub fn from_bsp_with_shaders(
        map: &BspMap,
        shaders: Option<&ShaderLibrary>,
        cell_size: f32,
    ) -> Self {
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
            undersides: vec![f32::NEG_INFINITY; width * depth],
        };

        let skip_shader: Vec<bool> = map
            .shaders
            .iter()
            .map(|sh| should_skip_ceiling_shader(sh, shaders))
            .collect();

        // Map inline brush submodels (`*1..`) to their world entity origin and skip dynamic movers
        // (doors, trains, vehicles) so moving brush submodels do not bake static phantom roofs.
        let mut face_offsets: Vec<Option<glam::Vec3>> =
            vec![Some(glam::Vec3::ZERO); map.faces.len()];
        if map.models.len() > 1 {
            let mut submodel_placement: std::collections::HashMap<usize, Option<glam::Vec3>> =
                std::collections::HashMap::new();
            for ent in &map.entities {
                let Some(idx) = ent.inline_model_index() else {
                    continue;
                };
                if idx == 0 {
                    continue;
                }
                let class = ent.classname().unwrap_or("");
                let is_mover = class.eq_ignore_ascii_case("script_mover")
                    || class.eq_ignore_ascii_case("func_train")
                    || class.eq_ignore_ascii_case("func_plat")
                    || class.eq_ignore_ascii_case("func_bobbing")
                    || class.eq_ignore_ascii_case("func_pendulum")
                    || class.to_ascii_lowercase().starts_with("func_door");
                let placement = if is_mover {
                    None
                } else {
                    Some(
                        ent.origin()
                            .filter(|o| o.is_finite())
                            .unwrap_or(glam::Vec3::ZERO),
                    )
                };
                submodel_placement.entry(idx).or_insert(placement);
            }
            for (model_idx, model) in map.models.iter().enumerate().skip(1) {
                let Ok(first_face) = usize::try_from(model.first_face) else {
                    continue;
                };
                let Ok(num_faces) = usize::try_from(model.num_faces) else {
                    continue;
                };
                let placement = submodel_placement
                    .get(&model_idx)
                    .copied()
                    .unwrap_or(Some(glam::Vec3::ZERO));
                let end = first_face.saturating_add(num_faces).min(face_offsets.len());
                for slot in &mut face_offsets[first_face..end] {
                    *slot = placement;
                }
            }
        }

        // Rasterize non-sky opaque roof/ground faces from draw_verts/draw_indexes onto the grid.
        for (face_index, face) in map.faces.iter().enumerate() {
            let Some(origin_offset) = face_offsets.get(face_index).copied().flatten() else {
                continue;
            };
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

            // Skip tiny horizontal caps (e.g. lamppost tops, fence posts) so a narrow prop never
            // acts like a full ceiling cell roof over the ground around its base.
            let (mut fmin_x, mut fmax_x) = (f32::INFINITY, f32::NEG_INFINITY);
            let (mut fmin_z, mut fmax_z) = (f32::INFINITY, f32::NEG_INFINITY);
            for v in verts {
                let p = et_pos_to_bevy(v.position + origin_offset);
                if p.is_finite() {
                    fmin_x = fmin_x.min(p.x);
                    fmax_x = fmax_x.max(p.x);
                    fmin_z = fmin_z.min(p.z);
                    fmax_z = fmax_z.max(p.z);
                }
            }
            if !fmin_x.is_finite()
                || ((fmax_x - fmin_x) < MIN_CEILING_FACE_SPAN
                    && (fmax_z - fmin_z) < MIN_CEILING_FACE_SPAN)
            {
                continue;
            }

            // Bezier patches: rasterize the tessellated surface, not just its control points,
            // so curved roofs / arches leave no holes for rain to fall through.
            if face.face_type == FaceType::Patch
                && let Ok(patch) = map.tessellate_face(face_index, 4)
            {
                for tri in patch.indices.as_chunks::<3>().0 {
                    let (Some(v0), Some(v1), Some(v2)) = (
                        patch.vertices.get(tri[0] as usize),
                        patch.vertices.get(tri[1] as usize),
                        patch.vertices.get(tri[2] as usize),
                    ) else {
                        continue;
                    };
                    let p0 = et_pos_to_bevy(v0.position + origin_offset);
                    let p1 = et_pos_to_bevy(v1.position + origin_offset);
                    let p2 = et_pos_to_bevy(v2.position + origin_offset);
                    if (p1 - p0).cross(p2 - p0).normalize_or_zero().y.abs() < 0.25 {
                        continue;
                    }
                    let underside = faces_down(v0.normal, v1.normal, v2.normal);
                    ceiling.rasterize_triangle(p0, p1, p2, underside);
                }
                continue;
            }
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
                    let p0 = et_pos_to_bevy(v0.position + origin_offset);
                    let p1 = et_pos_to_bevy(v1.position + origin_offset);
                    let p2 = et_pos_to_bevy(v2.position + origin_offset);
                    // Skip near-vertical walls so wall faces do not elevate outdoor columns.
                    let tri_normal = (p1 - p0).cross(p2 - p0).normalize_or_zero();
                    if tri_normal.y.abs() < 0.25 {
                        continue;
                    }
                    let underside = faces_down(v0.normal, v1.normal, v2.normal);
                    ceiling.rasterize_triangle(p0, p1, p2, underside);
                }
            } else {
                // Fallback for patches without index triangles: stamp control-point vertices.
                for v in verts {
                    if v.normal.z.abs() < 0.25 {
                        continue;
                    }
                    let p = et_pos_to_bevy(v.position + origin_offset);
                    ceiling.raise_point(p.x, p.y, p.z);
                    if v.normal.z < -0.25 {
                        ceiling.raise_underside(p.x, p.y, p.z);
                    }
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

    /// Records a downward-facing surface (ceiling / roof underside) at `(x, z)`, keeping the
    /// maximum elevation. It is a solid surface too, so it also raises the column height.
    pub fn raise_underside(&mut self, x: f32, y: f32, z: f32) {
        self.raise_point(x, y, z);
        if let Some(idx) = self.cell_index(x, z)
            && self.undersides.get(idx).is_some_and(|u| y > *u)
        {
            self.undersides[idx] = y;
        }
    }

    /// Returns the highest roof underside / ceiling elevation `Y` over Bevy `(x, z)`, if any
    /// solid surface overhangs that column.
    #[must_use]
    pub fn underside_height_at(&self, x: f32, z: f32) -> Option<f32> {
        let idx = self.cell_index(x, z)?;
        let u = *self.undersides.get(idx)?;
        u.is_finite().then_some(u)
    }

    /// Per-column roof underside elevations, parallel to the heights of [`Self::raw_grid`]
    /// (`f32::NEG_INFINITY` where nothing overhangs the column).
    #[must_use]
    pub fn raw_undersides(&self) -> &[f32] {
        &self.undersides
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

    /// Rasterizes a solid triangle into the column heights; `underside` marks a downward-facing
    /// one (ceiling / roof underside), which is also recorded in the underside heights.
    fn rasterize_triangle(&mut self, p0: Vec3, p1: Vec3, p2: Vec3, underside: bool) {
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

        let denom = (p1.z - p2.z) * (p0.x - p2.x) + (p2.x - p1.x) * (p0.z - p2.z);
        if denom.abs() < 1e-6 {
            return;
        }
        let inv_denom = 1.0 / denom;
        let mut covered_any = false;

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
                    if underside && y > self.undersides[idx] {
                        self.undersides[idx] = y;
                    }
                    covered_any = true;
                }
            }
        }

        // Only stamp vertices as a fallback for narrow roof strips that miss every cell center,
        // so normal sloped hills record true cell-center elevation rather than uphill peak bias.
        if !covered_any {
            for p in [p0, p1, p2] {
                if underside {
                    self.raise_underside(p.x, p.y, p.z);
                } else {
                    self.raise_point(p.x, p.y, p.z);
                }
            }
        }
    }
}

/// Whether a triangle with these BSP vertex normals (ET Z-up) faces down: a ceiling or roof
/// underside rather than a floor, roof top or terrain.
fn faces_down(n0: glam::Vec3, n1: glam::Vec3, n2: glam::Vec3) -> bool {
    n0.z + n1.z + n2.z < -0.75
}

/// Returns `true` when `sh` should be excluded from [`SkyCeilingMap`] roof/ground rasterization
/// (sky, nodraw/helper brushes, liquids/fog/triggers, alpha-cutout foliage/grates, glass, decals),
/// while retaining opaque roofs authored with `surfaceparm trans` or `SURF_NONSOLID`.
fn should_skip_ceiling_shader(sh: &etgold_bsp::BspShader, shaders: Option<&ShaderLibrary>) -> bool {
    let lower = sh.name.to_ascii_lowercase();
    let is_sky = (sh.surface_flags & SURF_SKY) != 0 || lower.contains("sky");
    let is_nodraw = (sh.surface_flags & SURF_NODRAW) != 0
        || lower.starts_with("textures/common/")
        || lower.starts_with("common/");
    let is_volume = (sh.content_flags & CONTENTS_NON_ROOF_VOLUME) != 0;
    if is_sky || is_nodraw || is_volume {
        return true;
    }

    if let Some(def) = shaders.and_then(|lib| lib.get(&sh.name)) {
        return def.is_sky()
            || def.is_nodraw()
            || def.polygon_offset
            || def.pbr_hint.is_water
            || def.pbr_hint.is_glass
            || crate::render::material::map_alpha_mode(def) != AlphaMode::Opaque;
    }

    // Fallback when no ShaderLibrary is provided (or shader is unscripted): allow solid brushwork
    // and opaque detail/`surfaceparm trans` roofs while filtering obvious foliage/sfx/glass names.
    let non_solid_non_roof = sh.content_flags != 0
        && (sh.content_flags & (CONTENTS_SOLID | CONTENTS_DETAIL_OR_TRANS)) == 0;
    if non_solid_non_roof {
        return true;
    }
    let detail_or_trans_only = (sh.content_flags & CONTENTS_DETAIL_OR_TRANS) != 0
        && (sh.content_flags & CONTENTS_SOLID) == 0;
    if (sh.surface_flags & SURF_NONSOLID) != 0 || detail_or_trans_only {
        const SKIP_TOKENS: [&str; 22] = [
            "foliage", "leaf", "leaves", "branch", "pine", "tree", "bush", "grass", "plant",
            "fern", "vine", "decal", "sfx", "effect", "flare", "beam", "corona", "glass", "window",
            "water", "grate", "fence",
        ];
        if SKIP_TOKENS.iter().any(|tok| lower.contains(tok)) {
            return true;
        }
    }
    false
}

/// Detects [`WeatherKind`] from W:ET `worldspawn` `"atmosphere"` entity metadata
/// (e.g. `"T=RAIN,..."` or `"T=SNOW,..."`).
#[must_use]
pub fn detect_map_weather(map: &BspMap) -> WeatherKind {
    map_atmosphere(map).map_or(WeatherKind::None, |a| a.kind)
}

/// Parsed worldspawn `"atmosphere"` (`CG_EffectParse`) of `map`.
#[must_use]
pub fn map_atmosphere(map: &BspMap) -> Option<AtmosphereParams> {
    map.worldspawn()
        .and_then(|ws| ws.get("atmosphere"))
        .and_then(AtmosphereParams::parse)
}

/// `cg_atmosphericEffects` (`0` off, `0..1` scales the drop count, `>= 1` full).
pub const ATMOSPHERIC_EFFECTS_CVAR: &str = "cg_atmosphericEffects";

/// `CG_EffectParse` atmosphere description: `T=RAIN|SNOW` followed by `B=` base-weather
/// seconds, `C=` change seconds, `G=` gust seconds, `BV=` / `GV=` base / gust horizontal drop
/// velocity, `W=` base / gust drop weight, `D=` base / gust drop count, `H=` height offset.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AtmosphereParams {
    pub kind: WeatherKind,
    pub base_secs: (f32, f32),
    pub change_secs: (f32, f32),
    pub gust_secs: (f32, f32),
    /// Z-up horizontal velocity `(x, y)` of drops in calm weather.
    pub base_vec: glam::Vec2,
    /// Z-up horizontal velocity `(x, y)` of drops during a gust.
    pub gust_vec: glam::Vec2,
    pub base_weight: f32,
    pub gust_weight: f32,
    pub base_drops: f32,
    pub gust_drops: f32,
    pub height_offset: i32,
}

impl AtmosphereParams {
    /// `CG_EffectParse` defaults (`B=5 10`, `C=1`, `G=0 2`, `BV=0 0`, `GV=100 100`, `W=0.7 1.5`,
    /// `D=300`).
    #[must_use]
    pub const fn defaults(kind: WeatherKind) -> Self {
        Self {
            kind,
            base_secs: (5.0, 10.0),
            change_secs: (1.0, 1.0),
            gust_secs: (0.0, 2.0),
            base_vec: glam::Vec2::ZERO,
            gust_vec: glam::Vec2::new(100.0, 100.0),
            base_weight: 0.7,
            gust_weight: 1.5,
            base_drops: 300.0,
            gust_drops: 300.0,
            height_offset: 0,
        }
    }

    /// Parses an atmosphere string; it must start with `T=RAIN` or `T=SNOW`.
    #[must_use]
    pub fn parse(effect: &str) -> Option<Self> {
        let mut out: Option<Self> = None;
        for part in effect.split(',') {
            let Some((key, value)) = part.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            let Some(params) = out.as_mut() else {
                // The first key must be the type.
                if !key.eq_ignore_ascii_case("T") {
                    return None;
                }
                let kind = if value.eq_ignore_ascii_case("RAIN") {
                    WeatherKind::Rain
                } else if value.eq_ignore_ascii_case("SNOW") {
                    WeatherKind::Snow
                } else {
                    return None;
                };
                out = Some(Self::defaults(kind));
                continue;
            };
            // `CG_EP_ParseFloats`: one value fills both.
            let mut nums = value
                .split_whitespace()
                .map(|v| v.parse::<f32>().unwrap_or(0.0));
            let a = nums.next().unwrap_or(0.0);
            let b = nums.next().unwrap_or(a);
            match key.to_ascii_uppercase().as_str() {
                "B" => params.base_secs = (a, b),
                "C" => params.change_secs = (a, b),
                "G" => params.gust_secs = (a, b),
                "BV" => params.base_vec = glam::Vec2::new(a, b),
                "GV" => params.gust_vec = glam::Vec2::new(a, b),
                "W" => (params.base_weight, params.gust_weight) = (a, b),
                "D" => (params.base_drops, params.gust_drops) = (a, b),
                "H" => params.height_offset = (a as i32).max(0),
                _ => {}
            }
        }
        out
    }
}

/// Gust cycle of `CG_EffectGust` / `CG_EffectGustCurrent`: calm for `B` seconds, ramping over
/// `C` seconds to the gust (`GV`, gust drop count) for `G` seconds and back.
#[derive(Resource, Debug, Clone, Default)]
pub struct AtmosphereState {
    pub params: Option<AtmosphereParams>,
    map_key: usize,
    base_end: f64,
    gust_start: f64,
    gust_end: f64,
    base_start: f64,
    rng: u32,
}

impl AtmosphereState {
    fn roll(&mut self) -> f32 {
        crate::vfx::routing::next_roll(&mut self.rng)
    }

    fn range(&mut self, (lo, hi): (f32, f32)) -> f64 {
        f64::from(lo + (hi - lo).max(0.0) * self.roll())
    }

    /// `CG_EffectGust`: schedules the next calm -> gust -> calm cycle starting at `now`.
    pub fn schedule_gust(&mut self, now: f64) {
        let Some(p) = self.params else {
            return;
        };
        self.base_end = now + self.range(p.base_secs);
        self.gust_start = self.base_end + self.range(p.change_secs);
        self.gust_end = self.gust_start + self.range(p.gust_secs);
        self.base_start = self.gust_end + self.range(p.change_secs);
    }

    fn gust_fraction(&mut self, now: f64) -> Option<(AtmosphereParams, f32)> {
        let p = self.params?;
        let frac = if now < self.base_end {
            0.0
        } else if now < self.gust_start {
            ((now - self.base_end) / (self.gust_start - self.base_end).max(1e-3)).clamp(0.0, 1.0)
                as f32
        } else if now < self.gust_end {
            1.0
        } else {
            let f = (1.0 - (now - self.gust_end) / (self.base_start - self.gust_end).max(1e-3))
                .clamp(0.0, 1.0) as f32;
            if now >= self.base_start {
                self.schedule_gust(now);
            }
            f
        };
        Some((p, frac))
    }

    /// `CG_EffectGustCurrent`: `(Z-up horizontal drop velocity, drop count)` at `now`,
    /// rescheduling once the cycle ends.
    pub fn current(&mut self, now: f64) -> Option<(glam::Vec2, f32)> {
        let (vec, drops, _) = self.current_with_weight(now)?;
        Some((vec, drops))
    }

    /// `CG_EffectGustCurrent` including interpolated `W=` drop weight:
    /// `(Z-up horizontal drop velocity, drop count, drop weight)` at `now`.
    pub fn current_with_weight(&mut self, now: f64) -> Option<(glam::Vec2, f32, f32)> {
        let (p, f) = self.gust_fraction(now)?;
        Some((
            p.base_vec.lerp(p.gust_vec, f),
            p.base_drops + (p.gust_drops - p.base_drops) * f,
            p.base_weight + (p.gust_weight - p.base_weight) * f,
        ))
    }
}

/// Reference drop count giving [`WeatherConfig::intensity`] `1.0` (stock maps use `D=1000` for
/// rain and `D=2000` for snow).
const fn reference_drops(kind: WeatherKind) -> f32 {
    match kind {
        WeatherKind::Snow => 2000.0,
        WeatherKind::Rain | WeatherKind::None => 1000.0,
    }
}

/// Precipitation scale from `cg_atmosphericEffects` (`CG_AddAtmosphericEffects`).
#[must_use]
pub fn atmospheric_effects_scale(value: f32) -> f32 {
    if value <= 0.0 { 0.0 } else { value.min(1.0) }
}

/// `Startup`: registers `cg_atmosphericEffects` (archived; vanilla 2.60b default `1`).
pub fn register_weather_cvars_system(cvars: Option<ResMut<crate::ui::CvarStore>>) {
    if let Some(mut cvars) = cvars {
        let _ = cvars.0.register(
            "cg_atmosphericEffects",
            "1",
            etgold_cvar::CvarFlags::ARCHIVE,
        );
    }
}

/// `Update`: parses the loaded map's atmosphere, runs the gust cycle, and drives
/// [`WeatherConfig`] density / wind and `cg_atmosphericEffects`.
pub fn update_atmosphere_system(
    time: Res<Time>,
    loaded_map: Option<Res<crate::render::bsp_loader::LoadedMapAssets>>,
    cvars: Option<Res<crate::ui::CvarStore>>,
    mut state: ResMut<AtmosphereState>,
    mut config: ResMut<WeatherConfig>,
) {
    let now = time.elapsed_secs_f64();
    let bsp = loaded_map.as_deref().and_then(|m| m.bsp.as_ref());
    let key = bsp.map_or(0, |b| std::sync::Arc::as_ptr(b) as usize);
    if key != state.map_key {
        state.map_key = key;
        state.params = bsp.and_then(|b| map_atmosphere(b));
        state.rng = (key as u32) | 1;
        state.schedule_gust(now);
    }
    let scale = cvars
        .as_deref()
        .and_then(|c| c.0.get_str(ATMOSPHERIC_EFFECTS_CVAR))
        .and_then(|v| v.trim().parse::<f32>().ok())
        .map_or(1.0, atmospheric_effects_scale);
    let Some((vec, drops, weight)) = state.current_with_weight(now) else {
        return;
    };
    let kind = state.params.map_or(WeatherKind::None, |p| p.kind);
    let intensity = (drops / reference_drops(kind)).clamp(0.05, 2.0) * scale;
    let drop_weight = weight.clamp(0.4, 2.5);
    // The rain effect adds `wind * 2.2` to the drop velocity (Bevy `(x, -y)`).
    let wind = Vec3::new(vec.x, 0.0, -vec.y) / 2.2;
    if (config.intensity - intensity).abs() > 1e-3
        || (config.drop_weight - drop_weight).abs() > 1e-3
        || config.wind.distance(wind) > 0.05
    {
        config.intensity = intensity;
        config.drop_weight = drop_weight;
        config.wind = wind;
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
    /// Tiny droplet crown where a raindrop hits the ground / a roof.
    pub rain_splash: Handle<EffectAsset>,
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
    /// Mean height (Quake units) a particle falls from the emitter before it lands on the
    /// ground or a roof, averaged over the spawn footprint.
    pub mean_fall_height: f32,
}

impl WeatherClipVolume {
    /// Full vertical column height from the emitter ceiling down to the volume floor
    /// (`emitter_pos.y - kill_min_y`), used by [`WeatherColumnInitModifier`] so precipitation
    /// populates foreground, midground, and sky immediately.
    #[must_use]
    pub fn spawn_column_height(&self) -> f32 {
        let kill_min_y = self.kill_center.y - self.kill_half_size.y;
        (self.emitter_pos.y - kill_min_y).max(64.0)
    }
}

/// Texture slot name for the per-column [`SkyCeilingMap`] GPU heightfield bound on weather
/// emitters so precipitation clips cleanly at every roof and ground surface.
pub const WEATHER_CEILING_SLOT: &str = "etgold_weather_ceiling";

/// `bevy_hanabi` init modifier that distributes each newly spawned precipitation particle across
/// the full vertical sky-to-ground column above its `(x, z)` [`SkyCeilingMap`] roof/ground height.
///
/// Spawning across `[max(min_y, ceiling_y + margin), emitter_y]` populates foreground, midground,
/// and sky immediately on map load and during fast camera motion without ever spawning beneath
/// roofs or bunkers.
#[derive(Debug, Clone, Copy, PartialEq, Reflect)]
pub struct WeatherColumnInitModifier {
    /// Index of the [`WEATHER_CEILING_SLOT`] texture slot in the effect module.
    pub slot: u32,
    /// `Vec4` property expression `(origin_x, origin_z, inv_world_width, inv_world_depth)`.
    pub ceiling_bounds: ExprHandle,
    /// `f32` property expression for the vertical column height (`emitter_pos.y - min_y`).
    pub column_height: ExprHandle,
    /// Vertical clearance above the column's roof/ground height (Quake units).
    pub margin: f32,
}

impl WeatherColumnInitModifier {
    /// Generates init-shader WGSL distributing `particle.position.y` over the open column above
    /// `material_texture_{slot}`.
    #[must_use]
    pub fn init_code(&self, bounds_expr: &str, column_height_expr: &str) -> String {
        let slot = self.slot;
        let margin = self.margin.max(0.0);
        format!(
            "    // WeatherColumnInitModifier (sky-to-ground column spawn clipped by SkyCeilingMap)
    {{
        let wci_top = (transform * vec4<f32>(particle.position, 1.0)).xyz;
        let wci_bounds = {bounds_expr};
        var wci_floor_y = wci_top.y - max({column_height_expr}, 32.0);
        if (wci_bounds.z > 0.0 && wci_bounds.w > 0.0) {{
            let wci_uv = (wci_top.xz - wci_bounds.xy) * wci_bounds.zw;
            if (wci_uv.x >= 0.0 && wci_uv.x <= 1.0 && wci_uv.y >= 0.0 && wci_uv.y <= 1.0) {{
                let wci_dims = vec2<i32>(textureDimensions(material_texture_{slot}));
                let wci_coord = clamp(
                    vec2<i32>(floor(wci_uv * vec2<f32>(wci_dims))),
                    vec2<i32>(0),
                    wci_dims - vec2<i32>(1),
                );
                let wci_sample = textureLoad(material_texture_{slot}, wci_coord, 0);
                if (wci_sample.g > 0.5) {{
                    wci_floor_y = max(wci_floor_y, wci_sample.r + {margin:.2});
                }}
            }}
        }}
        let wci_span = max(wci_top.y - wci_floor_y, 0.0);
        particle.position.y = particle.position.y - frand() * wci_span;
    }}
"
        )
    }
}

impl Modifier for WeatherColumnInitModifier {
    fn context(&self) -> ModifierContext {
        ModifierContext::Init
    }

    fn attributes(&self) -> Cow<'_, [Attribute]> {
        Cow::Borrowed(&[Attribute::POSITION])
    }

    fn boxed_clone(&self) -> Box<dyn Modifier> {
        Box::new(*self)
    }

    fn apply(&self, module: &mut Module, context: &mut ShaderWriter) -> Result<(), ExprError> {
        let bounds_expr = context.eval(module, self.ceiling_bounds)?;
        let column_height_expr = context.eval(module, self.column_height)?;
        context.main_code += &self.init_code(&bounds_expr, &column_height_expr);
        Ok(())
    }
}

/// `bevy_hanabi` update modifier that kills each precipitation particle in the compute shader
/// against its own `(x, z)` column in [`SkyCeilingMap`].
///
/// Unlike a single flat [`KillAabbModifier`] bottom plane (which either lets rain fall through
/// roofs when outdoors or erases all outdoor rain as soon as the viewer steps indoors), per-column
/// GPU lookup keeps outdoor rain visible through doorways and windows while immediately reaping
/// and recycling any drop that spawns beneath or reaches a roof or ground surface.
#[derive(Debug, Clone, Copy, PartialEq, Reflect)]
pub struct WeatherCeilingClipModifier {
    /// Index of the [`WEATHER_CEILING_SLOT`] texture slot in the effect module.
    pub slot: u32,
    /// `Vec4` property expression `(origin_x, origin_z, inv_world_width, inv_world_depth)`.
    pub ceiling_bounds: ExprHandle,
    /// Vertical clearance above the ceiling/ground height (Quake units) so the lower half of an
    /// elongated rain streak does not poke through a thin roof.
    pub margin: f32,
}

impl WeatherCeilingClipModifier {
    /// Generates update-shader WGSL killing particles at or below `material_texture_{slot}`.
    #[must_use]
    pub fn update_code(&self, bounds_expr: &str) -> String {
        let slot = self.slot;
        let margin = self.margin.max(0.0);
        format!(
            "    // WeatherCeilingClipModifier (per-column SkyCeilingMap compute kill)
    {{
        let wc_bounds = {bounds_expr};
        if (wc_bounds.z > 0.0 && wc_bounds.w > 0.0) {{
            let wc_next = particle.position + particle.velocity * sim_params.delta_time;
            let wc_uv = (wc_next.xz - wc_bounds.xy) * wc_bounds.zw;
            if (wc_uv.x >= 0.0 && wc_uv.x <= 1.0 && wc_uv.y >= 0.0 && wc_uv.y <= 1.0) {{
                let wc_dims = vec2<i32>(textureDimensions(material_texture_{slot}));
                let wc_coord = clamp(
                    vec2<i32>(floor(wc_uv * vec2<f32>(wc_dims))),
                    vec2<i32>(0),
                    wc_dims - vec2<i32>(1),
                );
                let wc_sample = textureLoad(material_texture_{slot}, wc_coord, 0);
                if (wc_sample.g > 0.5 && min(particle.position.y, wc_next.y) <= wc_sample.r + {margin:.2}) {{
                    is_alive = false;
                }}
            }}
        }}
    }}
"
        )
    }
}

impl Modifier for WeatherCeilingClipModifier {
    fn context(&self) -> ModifierContext {
        ModifierContext::Update
    }

    fn attributes(&self) -> Cow<'_, [Attribute]> {
        Cow::Borrowed(&[Attribute::POSITION, Attribute::VELOCITY])
    }

    fn boxed_clone(&self) -> Box<dyn Modifier> {
        Box::new(*self)
    }

    fn apply(&self, module: &mut Module, context: &mut ShaderWriter) -> Result<(), ExprError> {
        let bounds_expr = context.eval(module, self.ceiling_bounds)?;
        context.main_code += &self.update_code(&bounds_expr);
        Ok(())
    }
}

/// `bevy_hanabi` render modifier shaping raindrop billboards into slender, feathered, motion-blurred
/// rain streaks with smooth near-camera and far-distance atmospheric attenuation.
#[derive(Debug, Clone, Copy, PartialEq, Default, Reflect)]
pub struct RainStreakRenderModifier;

impl RainStreakRenderModifier {
    /// Vertex-shader WGSL fading rain streaks smoothly near the camera lens and out to ~960 units,
    /// modulating streak length by fall/wind velocity, and expanding sub-pixel quads to a
    /// resolution- and FOV-aware minimum footprint (`>= 2.8 px`) with energy-conserving coverage
    /// attenuation so slanted streaks stay continuous without MSAA.
    #[must_use]
    pub fn vertex_code() -> &'static str {
        "    // RainStreakRenderModifier (near/far fade, velocity stretch & screen-space AA)
    {
        let rain_dist = length(position - get_camera_position_effect_space());
        let rain_near = smoothstep(56.0, 160.0, rain_dist);
        let rain_far = 1.0 - smoothstep(560.0, 960.0, rain_dist);
        let rain_speed_scale = clamp(length(particle.velocity) / 860.0, 0.92, 1.14);
        size.x = size.x * rain_speed_scale;
        let rain_clip = transform_position_simulation_to_clip(position);
        let rain_depth = max(rain_clip.w, 1.0);
        let rain_px_scale = max(view.viewport.w * abs(view.clip_from_view[1][1]), 1.0);
        let rain_world_per_px = (2.0 * rain_depth) / rain_px_scale;
        let rain_phys_w = max(size.y, 1e-4);
        let rain_aa_w = max(rain_phys_w, rain_world_per_px * 2.8);
        let rain_coverage = clamp(rain_phys_w / rain_aa_w, 0.0, 1.0);
        let rain_aa_alpha = mix(rain_coverage, sqrt(rain_coverage), 0.25);
        size.y = rain_aa_w;
        color.a = color.a * rain_near * rain_far * rain_aa_alpha;
    }
"
    }

    /// Fragment-shader WGSL tapering streak width with a C1-smooth anti-aliased cross-section and
    /// length fade with a subdued sky-catch sheen.
    #[must_use]
    pub fn fragment_code() -> &'static str {
        "    // RainStreakRenderModifier (smooth AA streak cross-section & subtle droplet sheen)
    {
        let rain_across = max(0.0, 1.0 - abs(uv.y * 2.0 - 1.0));
        let rain_width = smoothstep(0.0, 1.0, rain_across);
        let rain_length = smoothstep(0.0, 0.65, uv.x) * (1.0 - smoothstep(0.86, 1.0, uv.x));
        let rain_core = rain_width * rain_width * smoothstep(0.48, 0.90, uv.x);
        let rain_alpha = color.a * rain_width * rain_length;
        if (rain_alpha < 0.005) {
            discard;
        }
        color = vec4<f32>(
            color.rgb + vec3<f32>(0.02, 0.025, 0.03) * rain_core,
            rain_alpha,
        );
    }
"
    }
}

impl Modifier for RainStreakRenderModifier {
    fn context(&self) -> ModifierContext {
        ModifierContext::Render
    }

    fn as_render(&self) -> Option<&dyn RenderModifier> {
        Some(self)
    }

    fn as_render_mut(&mut self) -> Option<&mut dyn RenderModifier> {
        Some(self)
    }

    fn into_boxed_render(self: Box<Self>) -> Option<Box<dyn RenderModifier>> {
        Some(self)
    }

    fn attributes(&self) -> Cow<'_, [Attribute]> {
        Cow::Borrowed(&[Attribute::POSITION, Attribute::VELOCITY])
    }

    fn boxed_clone(&self) -> Box<dyn Modifier> {
        Box::new(*self)
    }

    fn apply(&self, _module: &mut Module, context: &mut ShaderWriter) -> Result<(), ExprError> {
        Err(ExprError::InvalidModifierContext(
            context.modifier_context(),
            ModifierContext::Render,
            "",
        ))
    }
}

impl RenderModifier for RainStreakRenderModifier {
    fn apply_render(
        &self,
        _module: &mut Module,
        context: &mut HanabiRenderContext,
    ) -> Result<(), ExprError> {
        context.set_needs_uv();
        context.vertex_code += Self::vertex_code();
        context.fragment_code += Self::fragment_code();
        Ok(())
    }

    fn boxed_render_clone(&self) -> Box<dyn RenderModifier> {
        Box::new(*self)
    }

    fn as_modifier(&self) -> &dyn Modifier {
        self
    }
}

/// `bevy_hanabi` init modifier giving every snowflake its own character: a size skewed towards
/// fine crystals, the matching still-air fall speed, a random flutter phase, the emitter's
/// current reset epoch and the ambient brightness.
///
/// Uses [`Attribute::F32_0`] (flutter phase, `0..1`), [`Attribute::F32_1`] (reset epoch) and
/// [`Attribute::F32_2`] (ambient brightness).
#[derive(Debug, Clone, Copy, PartialEq, Reflect)]
pub struct SnowFlakeInitModifier {
    /// `Vec3` property expression for the prevailing wind velocity.
    pub wind: ExprHandle,
    /// `f32` property expression for the emitter's reset epoch.
    pub epoch: ExprHandle,
    /// `f32` property expression for the ambient flake brightness.
    pub light: ExprHandle,
}

impl SnowFlakeInitModifier {
    /// Generates the init-shader WGSL for one new flake.
    #[must_use]
    pub fn init_code(wind_expr: &str, epoch_expr: &str, light_expr: &str) -> String {
        let (size_min, size_max) = SNOW_FLAKE_SIZE_RANGE;
        let size_span = size_max - size_min;
        let (fall_min, fall_max) = SNOW_FALL_SPEED_RANGE;
        format!(
            "    // SnowFlakeInitModifier (per-flake size class, fall speed & flutter phase)
    {{
        let sfi_roll = frand();
        let sfi_class = sfi_roll * sfi_roll * sfi_roll;
        particle.size = {size_min:.2} + {size_span:.2} * sfi_class;
        particle.f32_0 = frand();
        particle.f32_1 = {epoch_expr};
        particle.f32_2 = {light_expr};
        let sfi_jitter = (frand3() - vec3<f32>(0.5)) * vec3<f32>(14.0, 6.0, 14.0);
        let sfi_fall = mix({fall_min:.1}, {fall_max:.1}, sfi_class);
        particle.velocity = {wind_expr} + sfi_jitter - vec3<f32>(0.0, sfi_fall, 0.0);
    }}
"
        )
    }
}

impl Modifier for SnowFlakeInitModifier {
    fn context(&self) -> ModifierContext {
        ModifierContext::Init
    }

    fn attributes(&self) -> Cow<'_, [Attribute]> {
        Cow::Borrowed(&[
            Attribute::SIZE,
            Attribute::VELOCITY,
            Attribute::F32_0,
            Attribute::F32_1,
            Attribute::F32_2,
        ])
    }

    fn boxed_clone(&self) -> Box<dyn Modifier> {
        Box::new(*self)
    }

    fn apply(&self, module: &mut Module, context: &mut ShaderWriter) -> Result<(), ExprError> {
        let wind_expr = context.eval(module, self.wind)?;
        let epoch_expr = context.eval(module, self.epoch)?;
        let light_expr = context.eval(module, self.light)?;
        context.main_code += &Self::init_code(&wind_expr, &epoch_expr, &light_expr);
        Ok(())
    }
}

/// `bevy_hanabi` update modifier moving snowflakes the way real ones fall: each flake relaxes
/// towards its own terminal fall speed carried by the wind, is pushed around by a slowly evolving
/// field of large eddies and smaller swirls (so neighbouring flakes move together), and flutters
/// from side to side at its own rhythm.
///
/// It also keeps the snowfall centred on the viewer without respawning it: a flake leaving the
/// square volume around `center` re-enters on the opposite side. Flakes below the volume, and
/// those from before the last emitter reset (teleport), are reaped.
#[derive(Debug, Clone, Copy, PartialEq, Reflect)]
pub struct SnowDriftModifier {
    /// `Vec3` property expression for the prevailing wind velocity.
    pub wind: ExprHandle,
    /// `Vec3` property expression for the centre of the snow volume.
    pub center: ExprHandle,
    /// `Vec3` property expression for the half-extents of the kill volume (only `y` is used).
    pub kill_half_size: ExprHandle,
    /// `f32` property expression for the horizontal half-extent of the wrap volume.
    pub half_extent: ExprHandle,
    /// `f32` property expression for the emitter's reset epoch.
    pub epoch: ExprHandle,
    /// `f32` property expression for the ambient flake brightness.
    pub light: ExprHandle,
}

impl SnowDriftModifier {
    /// Generates the update-shader WGSL; arguments are the evaluated property expressions in
    /// field order.
    #[must_use]
    pub fn update_code(
        wind_expr: &str,
        center_expr: &str,
        kill_half_size_expr: &str,
        half_extent_expr: &str,
        epoch_expr: &str,
        light_expr: &str,
    ) -> String {
        let (size_min, size_max) = SNOW_FLAKE_SIZE_RANGE;
        let inv_size_span = 1.0 / (size_max - size_min).max(1e-3);
        let (fall_min, fall_max) = SNOW_FALL_SPEED_RANGE;
        format!(
            "    // SnowDriftModifier (terminal fall, coherent eddies, flutter & viewer-volume wrap)
    {{
        let sd_time = sim_params.time;
        let sd_wind = {wind_expr};
        let sd_class = clamp((particle.size - {size_min:.2}) * {inv_size_span:.5}, 0.0, 1.0);
        // Stronger wind breaks into stronger turbulence.
        let sd_turb = 1.0 + clamp(length(sd_wind.xz) / 48.0, 0.0, 1.5);
        // Large eddies (~20 m across) that slowly evolve, shared by every flake inside them.
        let sd_p = particle.position * 0.0058;
        let sd_eddy = vec3<f32>(
            sin(sd_p.z * 1.31 + sd_time * 0.29)
                + 0.55 * sin(sd_p.y * 2.17 - sd_time * 0.43 + sd_p.x * 0.9),
            0.35 * sin(sd_p.x * 1.7 + sd_p.z * 1.4 + sd_time * 0.33),
            cos(sd_p.x * 1.19 - sd_time * 0.25)
                + 0.55 * sin(sd_p.y * 1.93 + sd_time * 0.37 - sd_p.z * 0.8),
        );
        // Smaller, faster swirls (~5 m) riding on the eddies.
        let sd_q = particle.position * 0.031;
        let sd_swirl = vec3<f32>(
            sin(sd_q.z + sd_q.y * 0.7 + sd_time * 0.9),
            0.5 * sin(sd_q.x * 0.8 - sd_q.z * 0.6 + sd_time * 0.7),
            cos(sd_q.x - sd_q.y * 0.6 - sd_time * 0.8),
        );
        // Each flake rocks from side to side at its own pace; big clumps swing wider and slower,
        // and every flake sinks a little faster through the middle of a swing.
        let sd_swing = particle.age * mix(2.6, 1.5, sd_class) + particle.f32_0 * 6.2831853;
        let sd_flutter = vec3<f32>(
            sin(sd_swing),
            0.0,
            cos(sd_swing * 0.77 + particle.f32_0 * 11.0),
        ) * mix(7.0, 13.0, sd_class);
        let sd_fall = mix({fall_min:.1}, {fall_max:.1}, sd_class)
            * (1.0 - 0.14 * sin(sd_swing * 2.0 + 1.3));
        let sd_target = sd_wind
            + sd_eddy * (7.0 * sd_turb)
            + sd_swirl * (4.0 * sd_turb)
            + sd_flutter
            - vec3<f32>(0.0, sd_fall, 0.0);
        // Flakes weigh almost nothing: they take up the air's motion within a fraction of a
        // second.
        particle.velocity = mix(
            sd_target,
            particle.velocity,
            exp(-3.5 * sim_params.delta_time),
        );
        particle.f32_2 = {light_expr};

        let sd_center = {center_expr};
        let sd_half = max({half_extent_expr}, 32.0);
        let sd_rel = particle.position.xz - sd_center.xz;
        if (abs(sd_rel.x) > sd_half || abs(sd_rel.y) > sd_half) {{
            let sd_span = 2.0 * sd_half;
            let sd_wrapped = sd_rel - sd_span * floor((sd_rel + vec2<f32>(sd_half)) / sd_span);
            particle.position.x = sd_center.x + sd_wrapped.x;
            particle.position.z = sd_center.z + sd_wrapped.y;
        }}
        let sd_floor_y = sd_center.y - {kill_half_size_expr}.y;
        if (particle.position.y < sd_floor_y || abs(particle.f32_1 - {epoch_expr}) > 0.5) {{
            is_alive = false;
        }}
    }}
"
        )
    }
}

impl Modifier for SnowDriftModifier {
    fn context(&self) -> ModifierContext {
        ModifierContext::Update
    }

    fn attributes(&self) -> Cow<'_, [Attribute]> {
        Cow::Borrowed(&[
            Attribute::POSITION,
            Attribute::VELOCITY,
            Attribute::AGE,
            Attribute::SIZE,
            Attribute::F32_0,
            Attribute::F32_1,
            Attribute::F32_2,
        ])
    }

    fn boxed_clone(&self) -> Box<dyn Modifier> {
        Box::new(*self)
    }

    fn apply(&self, module: &mut Module, context: &mut ShaderWriter) -> Result<(), ExprError> {
        let wind_expr = context.eval(module, self.wind)?;
        let center_expr = context.eval(module, self.center)?;
        let kill_half_size_expr = context.eval(module, self.kill_half_size)?;
        let half_extent_expr = context.eval(module, self.half_extent)?;
        let epoch_expr = context.eval(module, self.epoch)?;
        let light_expr = context.eval(module, self.light)?;
        context.main_code += &Self::update_code(
            &wind_expr,
            &center_expr,
            &kill_half_size_expr,
            &half_extent_expr,
            &epoch_expr,
            &light_expr,
        );
        Ok(())
    }
}

/// `bevy_hanabi` render modifier drawing snowflakes as fine, soft-edged flecks the way a camera
/// sees them: slightly smeared along their motion, glinting as they tumble, kept small close to
/// the viewer and thinning to faint specks in the distance.
///
/// Reads the per-flake attributes written by [`SnowFlakeInitModifier`] / [`SnowDriftModifier`]
/// and replaces the billboard orientation set by a preceding [`OrientModifier`].
#[derive(Debug, Clone, Copy, PartialEq, Default, Reflect)]
pub struct SnowFlakeRenderModifier;

impl SnowFlakeRenderModifier {
    /// Vertex-shader WGSL: distance / lifetime fades, tumbling glint, near-viewer size easing, a
    /// resolution-aware minimum footprint with matching coverage attenuation, and a short
    /// motion smear along the flake's on-screen velocity.
    #[must_use]
    pub fn vertex_code() -> &'static str {
        "    // SnowFlakeRenderModifier (fades, glint, size easing, screen-space AA & motion smear)
    {
        let snow_to = position - get_camera_position_effect_space();
        let snow_dist = max(length(snow_to), 1.0);
        let snow_view = snow_to / snow_dist;
        let snow_near = smoothstep(18.0, 60.0, snow_dist);
        // Fully faded before the edge of the viewer-centred volume, hiding the wrap-around.
        let snow_far = 1.0 - smoothstep(360.0, 530.0, snow_dist);
        let snow_life = smoothstep(0.0, 0.6, particle.age)
            * (1.0 - smoothstep(particle.lifetime - 2.0, particle.lifetime, particle.age));
        // Tumbling crystals catch and lose the light.
        let snow_glint = 0.84 + 0.16 * sin(
            particle.age * (2.1 + particle.f32_0 * 2.4) + particle.f32_0 * 19.0,
        );
        // Flakes are drawn larger than life so they still read at a distance; ease that
        // exaggeration off towards the viewer, where it would turn them into cotton balls.
        let snow_scale = mix(0.45, 1.0, smoothstep(30.0, 200.0, snow_dist));
        var snow_width = size.x * snow_scale;
        var snow_alpha = 1.0;
        // Never let a flake shrink below a couple of pixels; dim it by the lost coverage instead
        // so distant snow reads as a fine haze of specks rather than shimmering.
        let snow_clip = transform_position_simulation_to_clip(position);
        let snow_px_scale = max(view.viewport.w * abs(view.clip_from_view[1][1]), 1.0);
        let snow_world_per_px = (2.0 * max(snow_clip.w, 1.0)) / snow_px_scale;
        let snow_min_width = snow_world_per_px * 2.4;
        let snow_coverage = clamp(snow_width / snow_min_width, 0.0, 1.0);
        snow_alpha = snow_alpha * mix(snow_coverage * snow_coverage, snow_coverage, 0.35);
        snow_width = max(snow_width, snow_min_width);
        // Smear the flake along its on-screen motion over the exposure time.
        var snow_length = snow_width;
        let snow_slide = particle.velocity - snow_view * dot(particle.velocity, snow_view);
        let snow_speed = length(snow_slide);
        if (snow_speed > 1.0) {
            axis_x = snow_slide / snow_speed;
            axis_y = cross(snow_view, axis_x);
            axis_z = -snow_view;
            snow_length = snow_width + snow_speed * 0.011;
            snow_alpha = snow_alpha * snow_width / snow_length;
        }
        size = vec3<f32>(snow_length, snow_width, 1.0);
        color = vec4<f32>(
            vec3<f32>(0.90, 0.93, 0.98) * (particle.f32_2 * snow_glint),
            0.92 * snow_alpha * snow_near * snow_far * snow_life,
        );
    }
"
    }

    /// Fragment-shader WGSL shaping each flake as a soft clump: dense at the heart and feathered
    /// smoothly to nothing at the rim, with no hard disc edge.
    #[must_use]
    pub fn fragment_code() -> &'static str {
        "    // SnowFlakeRenderModifier (soft feathered flake profile)
    {
        let snow_q = uv * 2.0 - vec2<f32>(1.0);
        let snow_r2 = dot(snow_q, snow_q);
        if (snow_r2 >= 1.0) {
            discard;
        }
        let snow_body = (1.0 - snow_r2) * (1.0 - snow_r2);
        let snow_alpha = color.a * snow_body;
        if (snow_alpha < 0.004) {
            discard;
        }
        color = vec4<f32>(color.rgb, snow_alpha);
    }
"
    }
}

impl Modifier for SnowFlakeRenderModifier {
    fn context(&self) -> ModifierContext {
        ModifierContext::Render
    }

    fn as_render(&self) -> Option<&dyn RenderModifier> {
        Some(self)
    }

    fn as_render_mut(&mut self) -> Option<&mut dyn RenderModifier> {
        Some(self)
    }

    fn into_boxed_render(self: Box<Self>) -> Option<Box<dyn RenderModifier>> {
        Some(self)
    }

    fn attributes(&self) -> Cow<'_, [Attribute]> {
        Cow::Borrowed(&[
            Attribute::POSITION,
            Attribute::VELOCITY,
            Attribute::AGE,
            Attribute::LIFETIME,
            Attribute::SIZE,
            Attribute::F32_0,
            Attribute::F32_2,
        ])
    }

    fn boxed_clone(&self) -> Box<dyn Modifier> {
        Box::new(*self)
    }

    fn apply(&self, _module: &mut Module, context: &mut ShaderWriter) -> Result<(), ExprError> {
        Err(ExprError::InvalidModifierContext(
            context.modifier_context(),
            ModifierContext::Render,
            "",
        ))
    }
}

impl RenderModifier for SnowFlakeRenderModifier {
    fn apply_render(
        &self,
        _module: &mut Module,
        context: &mut HanabiRenderContext,
    ) -> Result<(), ExprError> {
        context.set_needs_uv();
        context.vertex_code += Self::vertex_code();
        context.fragment_code += Self::fragment_code();
        Ok(())
    }

    fn boxed_render_clone(&self) -> Box<dyn RenderModifier> {
        Box::new(*self)
    }

    fn as_modifier(&self) -> &dyn Modifier {
        self
    }
}

/// Fixed side length of the persistent GPU ceiling heightfield texture (`512x512` `Rg16Float`,
/// 1 MiB VRAM) so map-change updates via `Assets<Image>::get_mut` preserve the exact
/// `TextureDescriptor` and Bevy's `GpuImage::prepare_asset` writes pixels in-place without
/// recreating the `Texture` / `TextureView` cached in `bevy_hanabi`'s `@group(2)` bind groups
/// (`#352`, `#370`).
const WEATHER_CEILING_TEX_SIZE: u32 = 512;

/// Encodes `ceiling` into a fixed-size `256x256` 2D `Rg16Float` image (`R = ceiling_y`,
/// `G = 1` valid / `0` open, `ImageFilterMode::Nearest`, `RenderAssetUsages::RENDER_WORLD`) plus
/// `(origin_x, origin_z, inv_world_width, inv_world_depth)` bounds for GPU clipping and surface
/// weather shading (`#352`, `#370`). Fills an open-sky (`G = 0`) texture when `ceiling` is empty.
#[must_use]
pub fn build_weather_ceiling_texture(ceiling: &SkyCeilingMap) -> (Image, Vec4) {
    let make_image = |bytes: Vec<u8>| {
        let mut image = Image::new(
            Extent3d {
                width: WEATHER_CEILING_TEX_SIZE,
                height: WEATHER_CEILING_TEX_SIZE,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            bytes,
            TextureFormat::Rg16Float,
            RenderAssetUsages::RENDER_WORLD,
        );
        image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
            label: Some("etgold_weather_ceiling_map".to_owned()),
            address_mode_u: ImageAddressMode::ClampToEdge,
            address_mode_v: ImageAddressMode::ClampToEdge,
            address_mode_w: ImageAddressMode::ClampToEdge,
            mag_filter: ImageFilterMode::Nearest,
            min_filter: ImageFilterMode::Nearest,
            mipmap_filter: ImageFilterMode::Nearest,
            ..default()
        });
        image
    };

    let tex_side = WEATHER_CEILING_TEX_SIZE as usize;
    let zero_f16 = f32_to_f16_bits(0.0).to_le_bytes();
    let one_f16 = f32_to_f16_bits(1.0).to_le_bytes();
    let mut bytes = Vec::with_capacity(tex_side * tex_side * 4);

    if let Some((width, depth, origin_x, origin_z, cell_size, heights)) = ceiling.raw_grid()
        && width > 0
        && depth > 0
        && heights.iter().any(|h| h.is_finite())
    {
        for ty in 0..tex_side {
            let gy0 = (ty * depth) / tex_side;
            let gy1 = (((ty + 1) * depth) / tex_side).max(gy0 + 1).min(depth);
            for tx in 0..tex_side {
                let gx0 = (tx * width) / tex_side;
                let gx1 = (((tx + 1) * width) / tex_side).max(gx0 + 1).min(width);
                // Conservative max height over the source cells mapped to this texel so
                // raindrops never leak through roofs on maps wider than 256 cells.
                let mut best_h = f32::NEG_INFINITY;
                for gy in gy0..gy1 {
                    let row = gy * width;
                    for gx in gx0..gx1 {
                        let h = heights[row + gx];
                        if h.is_finite() && h > best_h {
                            best_h = h;
                        }
                    }
                }
                if best_h.is_finite() {
                    bytes.extend_from_slice(
                        &f32_to_f16_bits(best_h.clamp(-60_000.0, 60_000.0)).to_le_bytes(),
                    );
                    bytes.extend_from_slice(&one_f16);
                } else {
                    bytes.extend_from_slice(&zero_f16);
                    bytes.extend_from_slice(&zero_f16);
                }
            }
        }
        let world_w = (width as f32 * cell_size).max(1.0);
        let world_d = (depth as f32 * cell_size).max(1.0);
        let bounds = Vec4::new(origin_x, origin_z, 1.0 / world_w, 1.0 / world_d);
        return (make_image(bytes), bounds);
    }

    bytes.resize(tex_side * tex_side * 4, 0);
    (make_image(bytes), Vec4::ZERO)
}

/// Cached GPU texture state for [`SkyCeilingMap`] and snow pre-fill / reset state inside
/// [`tick_weather_particles`].
#[derive(Debug, Default)]
pub struct WeatherCeilingGpuCache {
    image: Option<Handle<Image>>,
    bounds: Vec4,
    dims: (usize, usize),
    last_viewer: Option<Vec3>,
    snow_prefill_remaining: f32,
    /// Reset epoch stamped on new flakes; bumping it reaps every older flake (teleport).
    snow_epoch: f32,
    /// Seconds the snow emitter has been paused with the viewer deep indoors, while the flakes
    /// already in the air kept landing.
    snow_idle_secs: f32,
    cached_clip: Option<(IVec3, WeatherKind, WeatherClipVolume)>,
}

/// Computes the GPU weather emitter transform and [`KillAabbModifier`] volume around `viewer`
/// (Bevy Y-up) using [`SkyCeilingMap`].
///
/// Individual particles are clipped per `(x, z)` column against [`SkyCeilingMap`] on the GPU via
/// [`WeatherCeilingClipModifier`], so stepping indoors keeps outdoor precipitation falling down to
/// courtyard ground level (visible through doorways and windows) while zero drops render under any
/// roof. Deep interiors with no open sky anywhere within viewing range still pause emission.
///
/// Placement is snapped to the [`SkyCeilingMap`] grid (cell centers in XZ, cell multiples rounded
/// up in Y) so walking inside a cell does not rewrite the emitter [`Transform`] /
/// `EffectProperties` (a GPU upload) every frame (#215).
#[must_use]
pub fn compute_weather_clip_volume(
    viewer: Vec3,
    config: &WeatherConfig,
    ceiling: &SkyCeilingMap,
) -> WeatherClipVolume {
    let radius = effective_spawn_radius(config);
    let height = config.spawn_height.max(64.0);
    let sheltered = ceiling.is_sheltered(viewer);
    let (cell_x, cell_z) = ceiling.snap_to_cell_center(viewer.x, viewer.z);
    let cs = ceiling.cell_size();
    let snapped_y = (viewer.y / cs).ceil() * cs;

    // Sample surrounding rings around the snapped cell center to find the lowest nearby ground
    // elevation and detect whether open sky is within viewing distance when sheltered indoors.
    let mut lowest_ground = f32::INFINITY;
    let mut has_nearby_sky = !sheltered;
    if !sheltered && let Some(g) = ceiling.ceiling_height_at(cell_x, cell_z) {
        lowest_ground = lowest_ground.min(g);
    }
    let probe_rings = [0.12, 0.28, 0.55, 0.85, 1.15];
    const PROBE_ANGLES: usize = 12;
    for ring in probe_rings {
        let probe_r = radius * ring;
        for i in 0..PROBE_ANGLES {
            let angle = (i as f32) * (std::f32::consts::TAU / PROBE_ANGLES as f32);
            let px = cell_x + angle.cos() * probe_r;
            let pz = cell_z + angle.sin() * probe_r;
            let probe = Vec3::new(px, snapped_y, pz);
            if !ceiling.is_sheltered(probe) {
                has_nearby_sky = true;
                if let Some(g) = ceiling.ceiling_height_at(px, pz) {
                    lowest_ground = lowest_ground.min(g);
                }
            }
        }
    }

    let min_y = if lowest_ground.is_finite() {
        lowest_ground.min(snapped_y - 128.0)
    } else {
        snapped_y - 320.0
    };
    let active = has_nearby_sky;

    let max_y = (min_y + height + 96.0).max(snapped_y + height + 32.0);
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
        mean_fall_height: mean_fall_height(ceiling, emitter_pos, radius, min_y),
    }
}

/// Mean height (Quake units) precipitation falls from `top` (Bevy Y-up) before reaching the
/// [`SkyCeilingMap`] surface below, sampled over the square footprint of half-extent
/// `half_extent` around it. Columns with no recorded surface fall to `floor_y`.
#[must_use]
pub fn mean_fall_height(ceiling: &SkyCeilingMap, top: Vec3, half_extent: f32, floor_y: f32) -> f32 {
    const SAMPLES_PER_AXIS: usize = 12;
    let deepest = (top.y - floor_y).max(64.0);
    if !deepest.is_finite() || !half_extent.is_finite() {
        return 64.0;
    }
    let step = 2.0 * half_extent / SAMPLES_PER_AXIS as f32;
    let mut sum = 0.0;
    for iz in 0..SAMPLES_PER_AXIS {
        let z = top.z - half_extent + (iz as f32 + 0.5) * step;
        for ix in 0..SAMPLES_PER_AXIS {
            let x = top.x - half_extent + (ix as f32 + 0.5) * step;
            let fall = ceiling
                .ceiling_height_at(x, z)
                .map_or(deepest, |surface_y| top.y - surface_y);
            sum += fall.clamp(0.0, deepest);
        }
    }
    (sum / (SAMPLES_PER_AXIS * SAMPLES_PER_AXIS) as f32).max(64.0)
}

/// Open column height (Quake units) [`weather_spawn_rate`] assumes for snow.
pub const SNOW_REFERENCE_COLUMN_HEIGHT: f32 = 480.0;

/// Computes the GPU precipitation spawn rate (particles / second) for `(kind, quality, intensity)`.
///
/// Snow is quoted for a [`SNOW_REFERENCE_COLUMN_HEIGHT`] column; the emitter uses
/// [`snow_spawn_rate`] with the actual column height around the viewer.
#[must_use]
pub fn weather_spawn_rate(kind: WeatherKind, quality: VfxQuality, intensity: f32) -> f32 {
    let budget = (quality.weather_particle_budget() as f32) * intensity.clamp(0.0, 2.0);
    if budget <= 0.0 {
        return 0.0;
    }
    match kind {
        WeatherKind::None => 0.0,
        WeatherKind::Rain => (budget / 0.90).clamp(1.0, 2800.0),
        WeatherKind::Snow => snow_spawn_rate(
            snow_flake_population(quality, intensity),
            SNOW_REFERENCE_COLUMN_HEIGHT,
        ),
    }
}

/// Number of snowflakes kept airborne around the viewer for `(quality, intensity)`.
#[must_use]
pub fn snow_flake_population(quality: VfxQuality, intensity: f32) -> f32 {
    let budget = (quality.weather_particle_budget() as f32) * intensity.clamp(0.0, 2.0);
    if budget.is_finite() && budget > 0.0 {
        (budget * SNOW_FLAKES_PER_BUDGET).min(SNOW_EFFECT_CAPACITY as f32 * 0.95)
    } else {
        0.0
    }
}

/// Spawn rate (flakes / second) at the top of a `column_height` tall column that keeps
/// `population` flakes airborne: every flake falls the whole column, so the rate is the
/// population divided by the mean time a flake takes to land.
#[must_use]
pub fn snow_spawn_rate(population: f32, column_height: f32) -> f32 {
    if !population.is_finite() || population <= 0.0 {
        return 0.0;
    }
    let column = if column_height.is_finite() {
        column_height.max(64.0)
    } else {
        SNOW_REFERENCE_COLUMN_HEIGHT
    };
    (population * SNOW_MEAN_FALL_SPEED / column).max(1.0)
}

/// Ambient brightness of airborne snowflakes for a map's raw night factor (`0` daylight ..
/// `1` deep night): flakes are lit by the sky, so they dim with it instead of glowing.
#[must_use]
pub fn snow_flake_light(night_factor: f32) -> f32 {
    let night = crate::render::night::night_weight(night_factor);
    1.0 + (SNOW_NIGHT_BRIGHTNESS - 1.0) * night
}

/// Builds the `bevy_hanabi` GPU [`EffectAsset`] for per-column ceiling-clipped rain streaks.
#[must_use]
pub fn build_rain_effect() -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(0.56, 0.63, 0.70, 0.0));
    color_gradient.add_key(0.08, Vec4::new(0.56, 0.63, 0.70, 0.14));
    color_gradient.add_key(0.86, Vec4::new(0.52, 0.59, 0.66, 0.115));
    color_gradient.add_key(1.0, Vec4::new(0.52, 0.59, 0.66, 0.0));

    let writer = ExprWriter::new();
    let spawn_radius = writer.add_property("spawn_radius", DEFAULT_RAIN_SPAWN_RADIUS.into());
    let spawn_column_height = writer.add_property("spawn_column_height", 480.0_f32.into());
    let wind = writer.add_property("wind", Vec3::new(18.0, 0.0, 8.0).into());
    let streak_scale = writer.add_property("streak_scale", Vec2::ONE.into());
    let kill_center = writer.add_property("kill_center", Vec3::ZERO.into());
    let kill_half_size = writer.add_property("kill_half_size", Vec3::splat(1024.0).into());
    let ceiling_bounds = writer.add_property("ceiling_bounds", Vec4::ZERO.into());

    let init_pos = SetPositionCircleModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        axis: writer.lit(Vec3::Y).expr(),
        radius: writer.prop(spawn_radius).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        (writer
            .lit(Vec3::new(-24.0, -980.0, -24.0))
            .uniform(writer.lit(Vec3::new(24.0, -740.0, 24.0)))
            + writer.prop(wind) * writer.lit(2.2))
        .expr(),
    );
    let init_size = SetAttributeModifier::new(
        Attribute::SIZE2,
        (writer
            .lit(Vec2::new(
                RAIN_STREAK_LENGTH_RANGE.0,
                RAIN_STREAK_WIDTH_RANGE.0,
            ))
            .uniform(writer.lit(Vec2::new(
                RAIN_STREAK_LENGTH_RANGE.1,
                RAIN_STREAK_WIDTH_RANGE.1,
            )))
            * writer.prop(streak_scale))
        .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.55).uniform(writer.lit(0.90)).expr(),
    );
    let kill_aabb = KillAabbModifier::new(
        writer.prop(kill_center).expr(),
        writer.prop(kill_half_size).expr(),
    );
    let ceiling_bounds_expr = writer.prop(ceiling_bounds).expr();
    let spawn_column_height_expr = writer.prop(spawn_column_height).expr();

    let mut module = writer.finish();
    module.add_texture_slot(WEATHER_CEILING_SLOT, SlotDimension::D2);
    let ceiling_slot = module
        .texture_layout()
        .get_slot_by_name(WEATHER_CEILING_SLOT)
        .unwrap_or(0) as u32;
    let init_column = WeatherColumnInitModifier {
        slot: ceiling_slot,
        ceiling_bounds: ceiling_bounds_expr,
        column_height: spawn_column_height_expr,
        margin: 48.0,
    };
    let ceiling_clip = WeatherCeilingClipModifier {
        slot: ceiling_slot,
        ceiling_bounds: ceiling_bounds_expr,
        margin: 48.0,
    };

    EffectAsset::new(
        RAIN_EFFECT_CAPACITY,
        SpawnerSettings::rate(900.0.into()),
        module,
    )
    .with_name("et_weather_rain")
    .with_simulation_space(SimulationSpace::Global)
    .with_alpha_mode(HanabiAlphaMode::Blend)
    .init(init_pos)
    .init(init_column)
    .init(init_vel)
    .init(init_size)
    .init(init_age)
    .init(init_lifetime)
    .update(kill_aabb)
    .update(ceiling_clip)
    .render(ColorOverLifetimeModifier {
        gradient: color_gradient,
        blend: ColorBlendMode::Overwrite,
        mask: ColorBlendMask::RGBA,
    })
    .render(OrientModifier::new(OrientMode::AlongVelocity))
    .render(RainStreakRenderModifier)
}

/// Builds the `bevy_hanabi` GPU [`EffectAsset`] for snowfall: flakes enter at the top of a
/// viewer-centred square volume, drift down through turbulent air ([`SnowDriftModifier`]) and
/// land on the ground or a roof ([`WeatherCeilingClipModifier`]).
#[must_use]
pub fn build_snow_effect() -> EffectAsset {
    let writer = ExprWriter::new();
    let spawn_radius = writer.add_property("spawn_radius", DEFAULT_SNOW_SPAWN_RADIUS.into());
    let spawn_column_height =
        writer.add_property("spawn_column_height", SNOW_REFERENCE_COLUMN_HEIGHT.into());
    let wind = writer.add_property("wind", Vec3::new(18.0, 0.0, 8.0).into());
    let kill_center = writer.add_property("kill_center", Vec3::ZERO.into());
    let kill_half_size = writer.add_property("kill_half_size", Vec3::splat(768.0).into());
    let ceiling_bounds = writer.add_property("ceiling_bounds", Vec4::ZERO.into());
    let flake_epoch = writer.add_property("flake_epoch", 0.0_f32.into());
    let flake_light = writer.add_property("flake_light", 1.0_f32.into());

    // Uniform over the square footprint that `SnowDriftModifier` wraps flakes around.
    let init_pos = SetAttributeModifier::new(
        Attribute::POSITION,
        (writer
            .lit(Vec3::new(-1.0, 0.0, -1.0))
            .uniform(writer.lit(Vec3::new(1.0, 0.0, 1.0)))
            * writer.prop(spawn_radius))
        .expr(),
    );
    let init_flake = SnowFlakeInitModifier {
        wind: writer.prop(wind).expr(),
        epoch: writer.prop(flake_epoch).expr(),
        light: writer.prop(flake_light).expr(),
    };
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer
            .lit(SNOW_FLAKE_LIFETIME_RANGE.0)
            .uniform(writer.lit(SNOW_FLAKE_LIFETIME_RANGE.1))
            .expr(),
    );
    let update_drift = SnowDriftModifier {
        wind: writer.prop(wind).expr(),
        center: writer.prop(kill_center).expr(),
        kill_half_size: writer.prop(kill_half_size).expr(),
        half_extent: writer.prop(spawn_radius).expr(),
        epoch: writer.prop(flake_epoch).expr(),
        light: writer.prop(flake_light).expr(),
    };
    let ceiling_bounds_expr = writer.prop(ceiling_bounds).expr();
    let spawn_column_height_expr = writer.prop(spawn_column_height).expr();

    let mut module = writer.finish();
    module.add_texture_slot(WEATHER_CEILING_SLOT, SlotDimension::D2);
    let ceiling_slot = module
        .texture_layout()
        .get_slot_by_name(WEATHER_CEILING_SLOT)
        .unwrap_or(0) as u32;
    let init_column = WeatherColumnInitModifier {
        slot: ceiling_slot,
        ceiling_bounds: ceiling_bounds_expr,
        column_height: spawn_column_height_expr,
        margin: 2.0,
    };
    let ceiling_clip = WeatherCeilingClipModifier {
        slot: ceiling_slot,
        ceiling_bounds: ceiling_bounds_expr,
        margin: 2.0,
    };

    EffectAsset::new(
        SNOW_EFFECT_CAPACITY,
        SpawnerSettings::rate(180.0.into()),
        module,
    )
    .with_name("et_weather_snow")
    .with_simulation_space(SimulationSpace::Global)
    .with_alpha_mode(HanabiAlphaMode::Blend)
    .init(init_pos)
    .init(init_column)
    .init(init_flake)
    .init(init_age)
    .init(init_lifetime)
    .update(update_drift)
    .update(ceiling_clip)
    .render(OrientModifier::new(OrientMode::FaceCameraPosition))
    .render(SnowFlakeRenderModifier)
}

/// Startup system building GPU `bevy_hanabi` weather [`EffectAsset`] presets (gracefully skipped
/// in headless tests that do not register `Assets<EffectAsset>`).
pub fn init_weather_assets(mut commands: Commands, effects: Option<ResMut<Assets<EffectAsset>>>) {
    let Some(mut effects) = effects else {
        return;
    };
    let rain_effect = effects.add(build_rain_effect());
    let snow_effect = effects.add(build_snow_effect());
    let rain_splash = effects.add(build_rain_splash_effect());

    commands.insert_resource(WeatherAssets {
        rain_effect,
        snow_effect,
        rain_splash,
    });
}

/// Drives the GPU `bevy_hanabi` rain/snow emitter around the active camera and updates its
/// per-column [`SkyCeilingMap`] GPU texture and kill bounds.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn tick_weather_particles(
    mut commands: Commands,
    time: Option<Res<Time>>,
    config: Res<WeatherConfig>,
    quality: Res<VfxQuality>,
    ceiling: Res<SkyCeilingMap>,
    assets: Option<Res<WeatherAssets>>,
    mut images: Option<ResMut<Assets<Image>>>,
    mut bind_gen: Option<ResMut<HanabiTextureBindGeneration>>,
    mut runtime: Option<ResMut<crate::render::visual_lab::VisualLabRuntimeAssets>>,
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
        Option<&mut EffectMaterial>,
    )>,
    legacy_particles: Query<Entity, With<WeatherParticle>>,
    (compiled_emitters, hanabi_clock): (
        Query<&CompiledParticleEffect, With<WeatherEmitter>>,
        Option<Res<Time<EffectSimulation>>>,
    ),
    occlusion: Option<Res<WorldViewOcclusion>>,
    night: Option<Res<crate::render::night::NightLighting>>,
    mut ceiling_gpu: Local<WeatherCeilingGpuCache>,
) {
    for entity in &legacy_particles {
        commands.entity(entity).despawn();
    }

    if config.kind == WeatherKind::None {
        for (entity, _, _, _, _, _) in &emitters {
            commands.entity(entity).despawn();
        }
        ceiling_gpu.last_viewer = None;
        ceiling_gpu.snow_prefill_remaining = 0.0;
        ceiling_gpu.snow_idle_secs = 0.0;
        ceiling_gpu.cached_clip = None;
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
        for (_, _, _, maybe_spawner, _, _) in &mut emitters {
            if let Some(mut spawner) = maybe_spawner
                && spawner.active
            {
                spawner.active = false;
            }
        }
        return;
    }

    // Keep the persistent GPU ceiling heightfield texture synchronized in-place whenever
    // SkyCeilingMap loads/changes so Hanabi's cached bind group never dangles on a replaced
    // Handle<Image> (#352). Share the same 256x256 Rg16Float handle with VisualLabRuntimeAssets
    // so only one GPU ceiling texture is uploaded per map (#370).
    let dims = ceiling.dimensions();
    if let Some(images) = images.as_deref_mut()
        && (ceiling_gpu.image.is_none() || ceiling_gpu.dims != dims || ceiling.is_changed())
    {
        if ceiling_gpu.image.is_none()
            && let Some(shared) = runtime.as_deref().and_then(|rt| rt.ceiling_texture.clone())
        {
            ceiling_gpu.image = Some(shared);
        }
        let (img, bounds) = build_weather_ceiling_texture(&ceiling);
        match ceiling_gpu.image.as_ref() {
            Some(handle) => {
                if let Some(mut slot) = images.get_mut(handle) {
                    *slot = img;
                } else {
                    ceiling_gpu.image = Some(images.add(img));
                }
            }
            None => {
                ceiling_gpu.image = Some(images.add(img));
            }
        }
        ceiling_gpu.bounds = bounds;
        ceiling_gpu.dims = dims;
        let valid = bounds.z > 0.0 && bounds.w > 0.0;
        let runtime_needs_sync = runtime.as_deref().is_some_and(|rt| {
            rt.ceiling_texture != ceiling_gpu.image
                || rt.ceiling_bounds != bounds
                || rt.ceiling_valid != valid
        });
        if runtime_needs_sync && let Some(rt) = runtime.as_deref_mut() {
            rt.ceiling_texture = ceiling_gpu.image.clone();
            rt.ceiling_bounds = bounds;
            rt.ceiling_valid = valid;
        }
        if let Some(bind_gen) = bind_gen.as_deref_mut() {
            bind_gen.bump();
        }
        ceiling_gpu.cached_clip = None;
    }

    let viewer = cameras
        .iter()
        .find(|(camera, _)| camera.is_active)
        .map_or(Vec3::ZERO, |(_, tf)| tf.translation());
    let clip_cell = (viewer / 32.0).floor().as_ivec3();
    let clip = match ceiling_gpu.cached_clip {
        Some((cell, kind, cached)) if cell == clip_cell && kind == config.kind => cached,
        _ => {
            let computed = compute_weather_clip_volume(viewer, &config, &ceiling);
            ceiling_gpu.cached_clip = Some((clip_cell, config.kind, computed));
            computed
        }
    };
    let spawn_radius = effective_spawn_radius(&config);
    let column_height = clip.spawn_column_height();
    let streak_scale = rain_streak_scale(config.drop_weight, config.wind);
    let is_snow = config.kind == WeatherKind::Snow;
    let snow_population = snow_flake_population(*quality, config.intensity);
    let base_spawn_rate = if is_snow {
        snow_spawn_rate(snow_population, clip.mean_fall_height)
    } else {
        weather_spawn_rate(config.kind, *quality, config.intensity)
    };
    let active = clip.active && base_spawn_rate > 0.0;

    let has_matching_emitter = emitters
        .iter()
        .any(|(_, e, _, _, _, _)| e.kind == config.kind);
    let dt = time
        .as_deref()
        .map_or(1.0 / 60.0, |t| crate::vfx::clamp_visual_dt(t.delta_secs()));
    if is_snow {
        let jumped = ceiling_gpu
            .last_viewer
            .is_some_and(|prev| prev.distance(viewer) > spawn_radius * 0.5);
        if jumped {
            // A teleport: the flakes wrapped around the new position no longer match its
            // terrain, so reap them all and fill the column afresh.
            ceiling_gpu.snow_epoch = (ceiling_gpu.snow_epoch + 1.0) % 1024.0;
        }
        if !has_matching_emitter || jumped {
            ceiling_gpu.snow_prefill_remaining = SNOW_PREFILL_DURATION_SEC;
            ceiling_gpu.snow_idle_secs = 0.0;
        } else if !active {
            ceiling_gpu.snow_idle_secs += dt;
        } else if ceiling_gpu.snow_idle_secs > 0.0 {
            // Back from deep indoors: top the column up by the share of flakes that landed
            // while nothing was spawning.
            let landed = (ceiling_gpu.snow_idle_secs * SNOW_MEAN_FALL_SPEED
                / clip.mean_fall_height.max(64.0))
            .clamp(0.0, 1.0);
            ceiling_gpu.snow_prefill_remaining = ceiling_gpu
                .snow_prefill_remaining
                .max(SNOW_PREFILL_DURATION_SEC * landed);
            ceiling_gpu.snow_idle_secs = 0.0;
        }
    } else {
        ceiling_gpu.snow_prefill_remaining = 0.0;
        ceiling_gpu.snow_idle_secs = 0.0;
    }
    ceiling_gpu.last_viewer = Some(viewer);

    // Snow normally enters through a thin slab at the top of the column and falls all the way
    // down; only a pre-fill burst seeds the whole column at once. The burst is timed from the
    // moment the GPU effect starts consuming spawns (its pipelines compile asynchronously),
    // otherwise it would be spent on an effect that cannot emit yet. Without the Hanabi plugin
    // (headless) nothing ever reports readiness, so there is nothing to wait for.
    let prefilling = is_snow && active && ceiling_gpu.snow_prefill_remaining > 0.0;
    let emitter_ready = has_matching_emitter
        && (hanabi_clock.is_none()
            || compiled_emitters
                .iter()
                .all(CompiledParticleEffect::is_ready));
    let effective_spawn_rate = if prefilling {
        if emitter_ready {
            ceiling_gpu.snow_prefill_remaining = (ceiling_gpu.snow_prefill_remaining - dt).max(0.0);
        }
        (snow_population / SNOW_PREFILL_DURATION_SEC).max(base_spawn_rate)
    } else {
        base_spawn_rate
    };
    let spawn_column_height = if is_snow && !prefilling {
        SNOW_SPAWN_SLAB_HEIGHT
    } else {
        column_height
    };
    let flake_epoch = ceiling_gpu.snow_epoch;
    let flake_light = snow_flake_light(night.as_deref().map_or(0.0, |n| n.night_factor));
    let spawner_settings = SpawnerSettings::rate(effective_spawn_rate.max(0.0).into());
    let ceiling_bounds = ceiling_gpu.bounds;
    let ceiling_image = ceiling_gpu.image.clone();

    let mut matched = false;
    for (entity, emitter, mut transform, maybe_spawner, maybe_props, maybe_mat) in &mut emitters {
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
            let props = EffectProperties::set_if_changed(
                props,
                "spawn_column_height",
                spawn_column_height.into(),
            );
            let props = EffectProperties::set_if_changed(props, "wind", config.wind.into());
            let props = match config.kind {
                WeatherKind::Rain => {
                    EffectProperties::set_if_changed(props, "streak_scale", streak_scale.into())
                }
                WeatherKind::Snow => {
                    let props =
                        EffectProperties::set_if_changed(props, "flake_epoch", flake_epoch.into());
                    EffectProperties::set_if_changed(props, "flake_light", flake_light.into())
                }
                WeatherKind::None => props,
            };
            let props =
                EffectProperties::set_if_changed(props, "kill_center", clip.kill_center.into());
            let props = EffectProperties::set_if_changed(
                props,
                "kill_half_size",
                clip.kill_half_size.into(),
            );
            let _ =
                EffectProperties::set_if_changed(props, "ceiling_bounds", ceiling_bounds.into());
        }
        if let Some(img) = ceiling_image.as_ref() {
            match maybe_mat {
                Some(mut mat) => {
                    if mat.images.first() != Some(img) {
                        mat.images = vec![img.clone()];
                    }
                }
                None => {
                    commands.entity(entity).insert(EffectMaterial {
                        images: vec![img.clone()],
                    });
                }
            }
        }
    }

    if !matched {
        let handle = match config.kind {
            WeatherKind::Rain => assets.rain_effect.clone(),
            WeatherKind::Snow => assets.snow_effect.clone(),
            WeatherKind::None => unreachable!(),
        };
        let mut prop_list = vec![
            ("spawn_radius".to_owned(), spawn_radius.into()),
            ("spawn_column_height".to_owned(), spawn_column_height.into()),
            ("wind".to_owned(), config.wind.into()),
            ("kill_center".to_owned(), clip.kill_center.into()),
            ("kill_half_size".to_owned(), clip.kill_half_size.into()),
            ("ceiling_bounds".to_owned(), ceiling_bounds.into()),
        ];
        match config.kind {
            WeatherKind::Rain => prop_list.push(("streak_scale".to_owned(), streak_scale.into())),
            WeatherKind::Snow => {
                prop_list.push(("flake_epoch".to_owned(), flake_epoch.into()));
                prop_list.push(("flake_light".to_owned(), flake_light.into()));
            }
            WeatherKind::None => {}
        }
        let props = EffectProperties::default().with_properties(prop_list);
        let mut ec = commands.spawn((
            Name::new("WeatherGpuEmitter"),
            WeatherEmitter { kind: config.kind },
            ParticleEffect::new(handle),
            EffectSpawner::new(&spawner_settings).with_active(active),
            props,
            Transform::from_translation(clip.emitter_pos),
        ));
        if let Some(img) = ceiling_image {
            ec.insert(EffectMaterial { images: vec![img] });
        }
    }
}

/// Builds the one-shot droplet crown of a raindrop striking a surface.
#[must_use]
pub fn build_rain_splash_effect() -> EffectAsset {
    let mut colors = Gradient::new();
    colors.add_key(0.0, Vec4::new(0.56, 0.63, 0.70, 0.28));
    colors.add_key(1.0, Vec4::new(0.56, 0.63, 0.70, 0.0));
    let mut sizes = Gradient::new();
    sizes.add_key(0.0, Vec3::new(0.9, 0.9, 1.0));
    sizes.add_key(1.0, Vec3::new(0.45, 0.45, 1.0));
    let writer = ExprWriter::new();
    let init_pos = SetPositionCircleModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        axis: writer.lit(Vec3::Y).expr(),
        radius: writer.lit(1.5).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        writer
            .lit(Vec3::new(-20.0, 26.0, -20.0))
            .uniform(writer.lit(Vec3::new(20.0, 52.0, 20.0)))
            .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.18).uniform(writer.lit(0.3)).expr(),
    );
    let gravity = AccelModifier::new(writer.lit(Vec3::new(0.0, -520.0, 0.0)).expr());
    EffectAsset::new(16, SpawnerSettings::once(5.0.into()), writer.finish())
        .with_name("et_weather_rain_splash")
        .with_simulation_space(SimulationSpace::Global)
        .with_alpha_mode(HanabiAlphaMode::Blend)
        .init(init_pos)
        .init(init_vel)
        .init(init_age)
        .init(init_lifetime)
        .update(gravity)
        .render(ColorOverLifetimeModifier {
            gradient: colors,
            blend: ColorBlendMode::Overwrite,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: sizes,
            screen_space_size: false,
        })
        .render(OrientModifier::new(OrientMode::FaceCameraPosition))
        .render(crate::vfx::soft_particles::SoftPuffModifier::SOFT)
}

/// Pooled splash emitter marker.
#[derive(Component, Debug, Clone, Copy)]
pub struct RainSplash;

/// Concurrent splash emitters around the viewer (re-triggered round-robin).
pub const MAX_RAIN_SPLASHES: usize = 16;

/// Splashes per second around the viewer for `intensity` / `quality`.
#[must_use]
pub fn rain_splash_rate(kind: WeatherKind, quality: VfxQuality, intensity: f32) -> f32 {
    if kind != WeatherKind::Rain {
        return 0.0;
    }
    55.0 * quality.particle_density_scale() * intensity.clamp(0.0, 2.0)
}

/// Splash state: round-robin emitter ring and the fractional spawn accumulator.
#[derive(Default)]
pub struct RainSplashState {
    ring: Vec<Entity>,
    cursor: usize,
    accum: f32,
    rng: u32,
}

/// `Update`: raindrops strike the surface under each `SkyCeilingMap` column around the viewer
/// (the column's highest solid surface: open ground, or the roof sheltering it) with a small
/// droplet crown.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn spawn_rain_splashes_system(
    mut commands: Commands,
    time: Res<Time>,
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
    mut splashes: Query<(&mut Transform, &mut EffectSpawner), With<RainSplash>>,
    occlusion: Option<Res<WorldViewOcclusion>>,
    mut state: Local<RainSplashState>,
) {
    let rate = rain_splash_rate(config.kind, *quality, config.intensity);
    let hidden = occlusion
        .as_deref()
        .is_some_and(WorldViewOcclusion::is_occluded);
    if rate <= 0.0 || hidden {
        if config.kind != WeatherKind::Rain {
            for e in state.ring.drain(..) {
                commands.entity(e).try_despawn();
            }
        }
        state.accum = 0.0;
        return;
    }
    let Some(assets) = assets else {
        return;
    };
    let Some(viewer) = cameras
        .iter()
        .find(|(camera, _)| camera.is_active)
        .map(|(_, tf)| tf.translation())
    else {
        return;
    };
    // Cap per-frame dt and fractional accumulator so a frame hitch / alt-tab cannot trigger
    // hundreds of splash resets in a single frame or poison the accumulator on non-finite dt.
    let dt = crate::vfx::clamp_visual_dt(time.delta_secs());
    state.accum = (state.accum + rate * dt).min(4.0);
    let radius = config.spawn_radius.clamp(64.0, 600.0) * 0.6;
    while state.accum >= 1.0 {
        state.accum -= 1.0;
        let a = crate::vfx::routing::next_roll(&mut state.rng) * std::f32::consts::TAU;
        let r = crate::vfx::routing::next_roll(&mut state.rng).sqrt() * radius;
        let (x, z) = (viewer.x + a.cos() * r, viewer.z + a.sin() * r);
        let Some(y) = ceiling.ceiling_height_at(x, z) else {
            continue;
        };
        let pos = Vec3::new(x, y + 1.0, z);
        if state.ring.len() < MAX_RAIN_SPLASHES {
            let e = commands
                .spawn((
                    Name::new("RainSplash"),
                    RainSplash,
                    ParticleEffect::new(assets.rain_splash.clone()),
                    EffectSpawner::new(&SpawnerSettings::once(5.0.into())),
                    Transform::from_translation(pos),
                ))
                .id();
            state.ring.push(e);
            continue;
        }
        let slot = state.cursor % state.ring.len();
        state.cursor = state.cursor.wrapping_add(1);
        if let Ok((mut tf, mut spawner)) = splashes.get_mut(state.ring[slot]) {
            tf.translation = pos;
            spawner.reset();
        }
    }
}

/// Synchronizes [`MapFogSettings`] to world [`Camera3d`] entities when fog configuration changes,
/// leaving [`SkyPortalCamera`] and [`MultiviewCamera`] (including UI preview cameras) untouched.
///
/// On maps with liquids the cameras keep an inert fog instead of losing [`DistanceFog`] while no
/// fog applies, so diving underwater reuses the pipelines warmed behind the loading screen.
pub fn sync_map_fog_to_cameras(
    mut commands: Commands,
    fog_settings: Res<MapFogSettings>,
    fog_state: Option<Res<crate::render::fog::GlobalFogState>>,
    cameras: Query<
        Entity,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut last_keep_fog_pipeline: Local<bool>,
) {
    let keep_fog_pipeline = fog_state.as_deref().is_some_and(|f| f.has_liquid);
    if !fog_settings.is_changed() && keep_fog_pipeline == *last_keep_fog_pipeline {
        return;
    }
    *last_keep_fog_pipeline = keep_fog_pipeline;
    for camera in &cameras {
        if let Some(ref fog) = fog_settings.fog {
            commands.entity(camera).insert(fog.clone());
        } else if keep_fog_pipeline {
            commands
                .entity(camera)
                .insert(crate::render::fog::inert_distance_fog());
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
    fn sky_ceiling_map_tracks_roof_undersides_apart_from_top_surfaces() {
        let mut map = SkyCeilingMap::from_grid(0.0, 0.0, 16.0, 4, 4, Vec::new());
        let near = |got: Option<f32>, want: f32| got.is_some_and(|h| (h - want).abs() < 1e-3);
        let tri = |y: f32| {
            [
                Vec3::new(-100.0, y, -100.0),
                Vec3::new(400.0, y, -100.0),
                Vec3::new(-100.0, y, 400.0),
            ]
        };
        // Ground: a top surface that nothing overhangs.
        let [a, b, c] = tri(0.0);
        map.rasterize_triangle(a, b, c, false);
        assert!(near(map.ceiling_height_at(8.0, 8.0), 0.0));
        assert_eq!(map.underside_height_at(8.0, 8.0), None);
        // A ceiling whose roof top is never drawn: both the column's top and an underside.
        let [a, b, c] = tri(128.0);
        map.rasterize_triangle(a, b, c, true);
        assert!(near(map.ceiling_height_at(8.0, 8.0), 128.0));
        assert!(near(map.underside_height_at(8.0, 8.0), 128.0));
        // A drawn roof top above it raises the column, not the underside.
        let [a, b, c] = tri(144.0);
        map.rasterize_triangle(a, b, c, false);
        assert!(near(map.ceiling_height_at(8.0, 8.0), 144.0));
        assert!(near(map.underside_height_at(8.0, 8.0), 128.0));

        assert_eq!(map.raw_undersides().len(), 16);
        assert!(SkyCeilingMap::empty().raw_undersides().is_empty());
        assert!(faces_down(
            glam::Vec3::NEG_Z,
            glam::Vec3::NEG_Z,
            glam::Vec3::NEG_Z
        ));
        assert!(!faces_down(glam::Vec3::Z, glam::Vec3::Z, glam::Vec3::Z));
        assert!(!faces_down(glam::Vec3::X, glam::Vec3::X, glam::Vec3::X));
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
    fn liquid_maps_keep_an_inert_fog_so_diving_never_recompiles_pipelines() {
        let mut app = App::new();
        app.init_resource::<MapFogSettings>()
            .insert_resource(crate::render::fog::GlobalFogState {
                has_liquid: true,
                ..Default::default()
            })
            .add_systems(Update, sync_map_fog_to_cameras);
        let cam = app.world_mut().spawn(Camera3d::default()).id();

        // A fogless map with water: the camera carries the inert fog before anyone dives.
        app.update();
        let inert = app
            .world()
            .get::<DistanceFog>(cam)
            .expect("inert fog on a liquid map");
        assert_eq!(inert.color.alpha(), 0.0);

        // Underwater fog replaces it; surfacing restores the inert fog instead of removing it.
        app.world_mut().resource_mut::<MapFogSettings>().fog = Some(DistanceFog {
            color: Color::srgb(0.06, 0.16, 0.21),
            ..default()
        });
        app.update();
        assert_eq!(
            app.world().get::<DistanceFog>(cam).unwrap().color,
            Color::srgb(0.06, 0.16, 0.21)
        );
        app.world_mut().resource_mut::<MapFogSettings>().fog = None;
        app.update();
        assert_eq!(
            app.world().get::<DistanceFog>(cam).unwrap().color.alpha(),
            0.0
        );

        // Switching to a map without liquids drops the fog pipeline again.
        app.world_mut()
            .resource_mut::<crate::render::fog::GlobalFogState>()
            .has_liquid = false;
        app.update();
        assert!(app.world().get::<DistanceFog>(cam).is_none());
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

        // Standing indoors next to the open courtyard keeps the emitter active and extends
        // kill_min_y down to courtyard ground level so outdoor rain remains visible through
        // doorways/windows (per-column GPU clipping prevents any drop from rendering under the
        // bunker roof).
        let indoor_clip = compute_weather_clip_volume(
            et_pos_to_bevy(glam::Vec3::new(64.0, 64.0, 48.0)),
            &WeatherConfig {
                kind: WeatherKind::Rain,
                ..default()
            },
            &ceiling,
        );
        assert!(
            indoor_clip.active,
            "rain outside must remain visible from an indoor doorway/bunker edge"
        );
        let kill_min_y = indoor_clip.kill_center.y - indoor_clip.kill_half_size.y;
        assert!(
            kill_min_y <= 0.0,
            "kill volume must reach outdoor ground level (got {kill_min_y})"
        );

        // Standing deep inside a huge sheltered interior with no nearby sky pauses emission.
        let deep_bunker =
            SkyCeilingMap::from_grid(-2048.0, -2048.0, 64.0, 64, 64, vec![200.0; 64 * 64]);
        let deep_clip = compute_weather_clip_volume(
            Vec3::new(0.0, 48.0, 0.0),
            &WeatherConfig {
                kind: WeatherKind::Rain,
                spawn_radius: 420.0,
                ..default()
            },
            &deep_bunker,
        );
        assert!(
            !deep_clip.active,
            "deep indoor areas with no nearby sky pause rain"
        );

        // GPU ceiling texture & shader code sanity checks (#370).
        let (tex, bounds) = build_weather_ceiling_texture(&ceiling);
        assert_eq!(tex.texture_descriptor.format, TextureFormat::Rg16Float);
        assert_eq!(tex.asset_usage, RenderAssetUsages::RENDER_WORLD);
        assert_eq!(
            tex.data.as_ref().map(Vec::len),
            Some((WEATHER_CEILING_TEX_SIZE * WEATHER_CEILING_TEX_SIZE * 4) as usize)
        );
        assert!(matches!(
            tex.sampler,
            ImageSampler::Descriptor(ref desc)
                if desc.mag_filter == ImageFilterMode::Nearest
                    && desc.min_filter == ImageFilterMode::Nearest
        ));
        assert!(bounds.z > 0.0 && bounds.w > 0.0);
        let clip_wgsl = WeatherCeilingClipModifier {
            slot: 0,
            ceiling_bounds: ExprWriter::new().lit(Vec4::ZERO).expr(),
            margin: 18.0,
        }
        .update_code("properties[properties_array_index].ceiling_bounds");
        assert!(clip_wgsl.contains("textureLoad(material_texture_0"));
        assert!(clip_wgsl.contains("wc_sample.r + 18.00"));
        assert!(clip_wgsl.contains("is_alive = false;"));
        let rain_frag = RainStreakRenderModifier::fragment_code();
        assert!(rain_frag.contains("rain_length"));
        assert!(!rain_frag.contains("smoothstep(1.0, 0.84"));
        assert!(!rain_frag.contains("pow("));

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

    #[test]
    fn rain_and_snow_effects_generate_valid_hanabi_shaders() {
        let rain_asset = build_rain_effect();
        assert_eq!(rain_asset.capacity(), RAIN_EFFECT_CAPACITY);
        let rain = bevy_hanabi::EffectShaderSources::generate(&rain_asset, None, 0)
            .expect("rain shaders must generate cleanly");
        assert!(
            rain.init_shader_source
                .contains("textureLoad(material_texture_0"),
            "rain init shader must clip column spawn against SkyCeilingMap"
        );
        assert!(
            rain.init_shader_source.contains("spawn_column_height"),
            "rain init shader must span full spawn_column_height"
        );
        assert!(
            rain.init_shader_source.contains("streak_scale"),
            "rain init shader must modulate per-drop streak size by streak_scale"
        );
        assert!(
            rain.update_shader_source
                .contains("textureLoad(material_texture_0"),
            "rain update shader must sample SkyCeilingMap material_texture_0"
        );
        assert!(
            rain.update_shader_source
                .contains("properties[properties_array_index].ceiling_bounds"),
            "rain update shader must read ceiling_bounds property"
        );
        assert!(
            rain.update_shader_source.contains("is_alive = false;"),
            "rain update shader must reap ceiling-clipped drops"
        );
        assert!(
            !rain.render_shader_source.contains("properties_array_index"),
            "vfx_render.wesl does not define properties_array_index"
        );
        assert!(rain.render_shader_source.contains("rain_dist"));
        assert!(rain.render_shader_source.contains("rain_across"));
        assert!(rain.render_shader_source.contains("rain_speed_scale"));
        assert!(
            rain.layout_flags
                .contains(bevy_hanabi::LayoutFlags::NEEDS_UV)
        );

        let snow_asset = build_snow_effect();
        assert!(
            snow_asset.capacity() >= 4096,
            "snow particle buffer capacity must be >= 4096 for Railgun D=2400 (got {})",
            snow_asset.capacity()
        );
        for attr in [
            Attribute::POSITION,
            Attribute::VELOCITY,
            Attribute::AGE,
            Attribute::LIFETIME,
            Attribute::SIZE,
            Attribute::F32_0,
            Attribute::F32_1,
            Attribute::F32_2,
        ] {
            assert!(
                snow_asset.particle_layout().contains(attr),
                "snow particle layout must store {attr:?}"
            );
        }
        let snow = bevy_hanabi::EffectShaderSources::generate(&snow_asset, None, 0)
            .expect("snow shaders must generate cleanly");
        assert!(
            snow.init_shader_source
                .contains("textureLoad(material_texture_0"),
            "snow init shader must clip full-column spawn against SkyCeilingMap"
        );
        assert!(
            snow.init_shader_source.contains("spawn_column_height"),
            "snow init shader must distribute across the spawn_column_height slab / column"
        );
        assert!(
            snow.init_shader_source.contains("particle.size")
                && snow.init_shader_source.contains("sfi_class"),
            "snow init shader must give every flake its own size class"
        );
        assert!(
            snow.init_shader_source.contains("flake_epoch"),
            "snow init shader must stamp flakes with the emitter reset epoch"
        );
        assert!(
            snow.update_shader_source
                .contains("textureLoad(material_texture_0")
        );
        assert!(
            snow.update_shader_source.contains("sd_eddy")
                && snow.update_shader_source.contains("sd_flutter"),
            "snow update shader must drift flakes through turbulent air"
        );
        assert!(
            snow.update_shader_source.contains("sd_wrapped"),
            "snow update shader must wrap flakes around the viewer-centred volume"
        );
        assert!(
            snow.update_shader_source.contains("flake_epoch")
                && snow.update_shader_source.contains("flake_light"),
            "snow update shader must read the reset epoch and ambient brightness"
        );
        assert!(!snow.render_shader_source.contains("properties_array_index"));
        assert!(
            snow.render_shader_source.contains("snow_body"),
            "snow must render with the soft feathered SnowFlakeRenderModifier profile"
        );
        assert!(
            snow.render_shader_source.contains("snow_coverage")
                && snow.render_shader_source.contains("snow_scale")
                && snow.render_shader_source.contains("snow_slide"),
            "snow vertex shader must apply screen-space AA, near size easing and motion smear"
        );
        assert!(
            !snow.render_shader_source.contains("SoftPuffModifier"),
            "snow must not use diffuse SoftPuffModifier::SOFT"
        );
        assert!(
            snow.layout_flags
                .contains(bevy_hanabi::LayoutFlags::NEEDS_UV)
        );

        let splash_asset = build_rain_splash_effect();
        let splash = bevy_hanabi::EffectShaderSources::generate(&splash_asset, None, 0)
            .expect("rain splash shaders must generate cleanly");
        assert!(
            splash
                .layout_flags
                .contains(bevy_hanabi::LayoutFlags::NEEDS_UV)
        );
        let splash_src = &splash.render_shader_source;
        assert!(!splash_src.contains("properties_array_index"));
    }

    #[test]
    fn radar_rain_streaks_and_weight_scaling_match_stock_envelope() {
        let cfg = WeatherConfig::default();
        assert!(
            cfg.spawn_radius >= 850.0,
            "rain spawn_radius must cover multi-depth layers (got {})",
            cfg.spawn_radius
        );
        const {
            assert!(RAIN_STREAK_LENGTH_RANGE.0 >= 90.0 && RAIN_STREAK_LENGTH_RANGE.1 <= 160.0);
            assert!(RAIN_STREAK_WIDTH_RANGE.0 >= 0.18 && RAIN_STREAK_WIDTH_RANGE.1 <= 0.28);
        }

        let calm_scale = rain_streak_scale(1.0, Vec3::new(14.0, 0.0, -45.0));
        let gust_scale = rain_streak_scale(2.0, Vec3::new(40.0, 0.0, -90.0));
        assert!(
            gust_scale.x > calm_scale.x,
            "higher W= gust weight & wind must lengthen streaks"
        );
        assert!(
            gust_scale.y > calm_scale.y,
            "higher W= gust weight must slightly thicken streaks"
        );
        let calm_min_len = RAIN_STREAK_LENGTH_RANGE.0 * calm_scale.x;
        let gust_max_len = RAIN_STREAK_LENGTH_RANGE.1 * gust_scale.x;
        assert!((90.0..=115.0).contains(&calm_min_len));
        assert!((140.0..=180.0).contains(&gust_max_len));
        let gust_max_w = RAIN_STREAK_WIDTH_RANGE.1 * gust_scale.y;
        assert!(
            gust_max_w <= 0.28,
            "streak width stays razor-fine: {gust_max_w}"
        );

        let vert = RainStreakRenderModifier::vertex_code();
        assert!(vert.contains("smoothstep(56.0, 160.0"));
        assert!(vert.contains("smoothstep(560.0, 960.0"));
        assert!(vert.contains("rain_world_per_px"));
        assert!(vert.contains("rain_coverage"));
        assert!(vert.contains("rain_aa_alpha"));
        let frag = RainStreakRenderModifier::fragment_code();
        assert!(frag.contains("smoothstep(0.0, 1.0, rain_across)"));
        assert!(frag.contains("vec3<f32>(0.02, 0.025, 0.03)"));
        assert!(!frag.contains("vec3<f32>(0.07, 0.09, 0.11)"));
    }

    #[test]
    fn railgun_snow_capacity_column_fill_and_prefill_burst() {
        // 1. Capacity exceeds Railgun D=2400 airborne population (~5,760 flakes) and the spawn
        //    rate replaces exactly the flakes that land.
        let railgun_population = snow_flake_population(VfxQuality::Ultra, 1.2);
        assert!((railgun_population - 2880.0 * SNOW_FLAKES_PER_BUDGET).abs() < 1.0);
        assert!(
            (build_snow_effect().capacity() as f32) > railgun_population,
            "snow capacity must exceed Railgun airborne population ({railgun_population})"
        );
        assert!(
            (build_snow_effect().capacity() as f32) > snow_flake_population(VfxQuality::Ultra, 2.0)
        );
        assert_eq!(snow_flake_population(VfxQuality::Ultra, 0.0), 0.0);
        let rate_480 = snow_spawn_rate(railgun_population, 480.0);
        assert!((rate_480 * 480.0 / SNOW_MEAN_FALL_SPEED - railgun_population).abs() < 1.0);
        assert!(snow_spawn_rate(railgun_population, 960.0) < rate_480);
        assert_eq!(snow_spawn_rate(0.0, 480.0), 0.0);
        assert!(snow_spawn_rate(railgun_population, f32::NAN).is_finite());
        assert!(
            (weather_spawn_rate(WeatherKind::Snow, VfxQuality::Ultra, 1.2)
                - snow_spawn_rate(railgun_population, SNOW_REFERENCE_COLUMN_HEIGHT))
            .abs()
                < 1e-3
        );
        const {
            assert!(SNOW_FLAKE_SIZE_RANGE.0 >= 0.5 && SNOW_FLAKE_SIZE_RANGE.1 <= 4.0);
            assert!(SNOW_FLAKE_SIZE_RANGE.0 < SNOW_FLAKE_SIZE_RANGE.1);
            assert!(SNOW_FALL_SPEED_RANGE.0 < SNOW_MEAN_FALL_SPEED);
            assert!(SNOW_MEAN_FALL_SPEED < SNOW_FALL_SPEED_RANGE.1);
            // Flakes must outlive the fall down a very tall column instead of fading mid-air.
            assert!(SNOW_FLAKE_LIFETIME_RANGE.0 * SNOW_FALL_SPEED_RANGE.0 >= 2000.0);
        }
        // Flakes are lit by the sky: full brightness by day, dimmed on deep-night maps.
        assert!((snow_flake_light(0.0) - 1.0).abs() < 1e-6);
        assert!((snow_flake_light(1.0) - SNOW_NIGHT_BRIGHTNESS).abs() < 1e-6);
        assert!((snow_flake_light(f32::NAN) - 1.0).abs() < 1e-6);

        // 2. Vertical column spans sky to ground and clips under bunker roofs.
        let bsp = minimal_bsp_with_roof_and_courtyard();
        let ceiling = SkyCeilingMap::from_bsp(&bsp, 16.0);
        let snow_cfg = WeatherConfig {
            kind: WeatherKind::Snow,
            intensity: 1.2,
            ..default()
        };
        let clip = compute_weather_clip_volume(
            et_pos_to_bevy(glam::Vec3::new(200.0, 200.0, 48.0)),
            &snow_cfg,
            &ceiling,
        );
        assert!(
            clip.spawn_column_height() >= 450.0,
            "snow column must span full sky-to-ground height (got {})",
            clip.spawn_column_height()
        );
        let init_wgsl = WeatherColumnInitModifier {
            slot: 0,
            ceiling_bounds: ExprWriter::new().lit(Vec4::ZERO).expr(),
            column_height: ExprWriter::new().lit(480.0_f32).expr(),
            margin: 2.0,
        }
        .init_code(
            "properties[properties_array_index].ceiling_bounds",
            "properties[properties_array_index].spawn_column_height",
        );
        assert!(init_wgsl.contains("textureLoad(material_texture_0"));
        assert!(init_wgsl.contains("wci_sample.r + 2.00"));
        assert!(init_wgsl.contains("frand() * wci_span"));

        // 3. SnowFlakeRenderModifier draws soft flecks that fade out before the volume edge.
        let snow_frag = SnowFlakeRenderModifier::fragment_code();
        assert!(snow_frag.contains("snow_body"));
        assert!(!snow_frag.contains("pow("));
        let snow_vert = SnowFlakeRenderModifier::vertex_code();
        assert!(snow_vert.contains("snow_min_width"));
        assert!(snow_vert.contains("smoothstep(18.0, 60.0"));
        assert!(snow_vert.contains("smoothstep(360.0, 530.0"));
        const {
            assert!(DEFAULT_SNOW_SPAWN_RADIUS >= 530.0);
        }
        let drift = SnowDriftModifier::update_code("W", "C", "K", "H", "E", "L");
        assert!(drift.contains("let sd_wind = W;"));
        assert!(drift.contains("let sd_floor_y = sd_center.y - K.y;"));
        assert!(drift.contains("abs(particle.f32_1 - E) > 0.5"));
        assert!(drift.contains("particle.f32_2 = L;"));
        let flake_init = SnowFlakeInitModifier::init_code("W", "E", "L");
        assert!(flake_init.contains("particle.f32_1 = E;"));
        assert!(flake_init.contains("sfi_roll * sfi_roll * sfi_roll"));

        // 4. Fresh snow emitter fills the whole column in a short burst, then settles to the
        //    top-of-column rate that replaces landing flakes.
        let mut app = App::new();
        app.init_resource::<Assets<EffectAsset>>()
            .insert_resource(snow_cfg)
            .init_resource::<VfxQuality>()
            .insert_resource(ceiling)
            .add_systems(Startup, init_weather_assets)
            .add_systems(Update, tick_weather_particles);
        app.world_mut().spawn((
            Camera3d::default(),
            GlobalTransform::from(Transform::from_translation(et_pos_to_bevy(
                glam::Vec3::new(200.0, 200.0, 48.0),
            ))),
        ));
        app.update();

        // The roofed bunker shortens the mean fall, so flakes land (and are replaced) sooner.
        assert!(clip.mean_fall_height >= 64.0);
        assert!(clip.mean_fall_height <= clip.spawn_column_height());
        let railgun_rate = snow_spawn_rate(railgun_population, clip.mean_fall_height);
        let prefill_rate = railgun_population / SNOW_PREFILL_DURATION_SEC;
        assert!(prefill_rate > railgun_rate * 4.0);
        {
            let mut q = app
                .world_mut()
                .query_filtered::<&EffectSpawner, With<WeatherEmitter>>();
            let spawner = q.single(app.world()).expect("snow emitter");
            assert!(spawner.active);
            assert_eq!(spawner.settings, SpawnerSettings::rate(prefill_rate.into()));
        }

        let settle_frames = (SNOW_PREFILL_DURATION_SEC * 60.0).ceil() as usize + 3;
        for _ in 0..settle_frames {
            app.update();
        }
        {
            let mut q = app
                .world_mut()
                .query_filtered::<&EffectSpawner, With<WeatherEmitter>>();
            let spawner = q.single(app.world()).expect("snow emitter");
            assert_eq!(spawner.settings, SpawnerSettings::rate(railgun_rate.into()));
        }
    }

    #[test]
    fn sky_ceiling_map_includes_opaque_trans_roofs_and_skips_foliage_and_pole_caps() {
        let mut bsp = minimal_bsp_with_roof_and_courtyard();
        // Change the bunker roof shader to an opaque `surfaceparm trans` wooden shed roof
        // (`CONTENTS_TRANSLUCENT`, no `CONTENTS_SOLID`), matching Radar's barn brushwork.
        bsp.shaders[0] = BspShader {
            name: "textures/radar/wood_roof_trans".to_owned(),
            surface_flags: 0,
            content_flags: CONTENTS_DETAIL_OR_TRANS,
        };
        // Add a tiny 12x12 lamppost cap at Z = 200 in the outdoor courtyard (ET 200, 200).
        let cap_v = bsp.draw_verts.len() as i32;
        for (x, y) in [
            (194.0, 194.0),
            (206.0, 194.0),
            (206.0, 206.0),
            (194.0, 206.0),
        ] {
            bsp.draw_verts.push(BspDrawVert {
                position: glam::Vec3::new(x, y, 200.0),
                uv0: glam::Vec2::ZERO,
                uv1: glam::Vec2::ZERO,
                normal: glam::Vec3::Z,
                color: [255; 4],
            });
        }
        let cap_idx = bsp.draw_indexes.len() as i32;
        bsp.draw_indexes.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
        bsp.faces.push(BspFace {
            shader_num: 0,
            fog_num: -1,
            face_type: FaceType::Planar,
            first_vert: cap_v,
            num_verts: 4,
            first_index: cap_idx,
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
        });

        let mut shaders = ShaderLibrary::new();
        shaders.add_script(
            r#"
            textures/radar/wood_roof_trans
            {
                surfaceparm trans
                implicitMap textures/wood/wood_m05a.tga
            }
            "#,
        );
        let map = SkyCeilingMap::from_bsp_with_shaders(&bsp, Some(&shaders), 16.0);

        // Opaque `surfaceparm trans` roof must shelter the barn interior at ET (64, 64, 48).
        assert!(map.is_sheltered(et_pos_to_bevy(glam::Vec3::new(64.0, 64.0, 48.0))));
        // Tiny 12x12 pole cap at Z = 200 must NOT turn the courtyard into a sheltered room.
        assert!(!map.is_sheltered(et_pos_to_bevy(glam::Vec3::new(200.0, 200.0, 48.0))));
    }
}

#[cfg(test)]
mod atmosphere_tests {
    use super::*;

    #[test]
    fn atmosphere_parser_reads_every_cg_effectparse_key() {
        let p = AtmosphereParams::parse(
            "T=RAIN,B=5 10,C=0.5 2,G=0.5 2,BV=30 100,GV=20 80,W=1 2,D=1000 1200,H=512",
        )
        .expect("rain");
        assert_eq!(p.kind, WeatherKind::Rain);
        assert_eq!(p.base_secs, (5.0, 10.0));
        assert_eq!(p.change_secs, (0.5, 2.0));
        assert_eq!(p.gust_secs, (0.5, 2.0));
        assert_eq!(p.base_vec, glam::Vec2::new(30.0, 100.0));
        assert_eq!(p.gust_vec, glam::Vec2::new(20.0, 80.0));
        assert_eq!((p.base_weight, p.gust_weight), (1.0, 2.0));
        assert_eq!((p.base_drops, p.gust_drops), (1000.0, 1200.0));
        assert_eq!(p.height_offset, 512);
        // Single values fill both slots; defaults apply to missing keys.
        let s = AtmosphereParams::parse("T=SNOW,C=0.5,D=2000").expect("snow");
        assert_eq!(s.kind, WeatherKind::Snow);
        assert_eq!(s.change_secs, (0.5, 0.5));
        assert_eq!(s.gust_vec, glam::Vec2::new(100.0, 100.0));
        // The type must come first (`"Atmospheric effect must start with a type."`).
        assert!(AtmosphereParams::parse("B=5 10,T=RAIN").is_none());
        assert!(AtmosphereParams::parse("T=HAIL").is_none());
    }

    #[test]
    fn gust_cycle_moves_from_base_to_gust_wind_and_back() {
        let mut state = AtmosphereState {
            params: AtmosphereParams::parse("T=RAIN,B=2,C=1,G=3,BV=0 0,GV=200 0,W=1 2,D=500 1500"),
            rng: 7,
            ..AtmosphereState::default()
        };
        state.schedule_gust(0.0);
        let (calm, calm_drops, calm_weight) = state.current_with_weight(1.0).unwrap();
        assert_eq!(calm, glam::Vec2::ZERO);
        assert_eq!(calm_drops, 500.0);
        assert_eq!(calm_weight, 1.0);
        let (ramp, _, ramp_weight) = state.current_with_weight(2.5).unwrap();
        assert!(
            ramp.x > 0.0 && ramp.x < 200.0,
            "ramping into the gust: {ramp:?}"
        );
        assert!(
            ramp_weight > 1.0 && ramp_weight < 2.0,
            "ramping drop weight: {ramp_weight}"
        );
        let (gust, gust_drops, gust_weight) = state.current_with_weight(4.5).unwrap();
        assert_eq!(gust, glam::Vec2::new(200.0, 0.0));
        assert_eq!(gust_drops, 1500.0);
        assert_eq!(gust_weight, 2.0);
        // After the cycle ends a new one is scheduled from calm.
        let _ = state.current(7.5);
        let (again, _) = state.current(7.6).unwrap();
        assert_eq!(again, glam::Vec2::ZERO);
    }

    #[test]
    fn rain_splashes_follow_rain_intensity_only() {
        assert_eq!(
            rain_splash_rate(WeatherKind::Snow, VfxQuality::Ultra, 1.0),
            0.0
        );
        assert_eq!(
            rain_splash_rate(WeatherKind::Rain, VfxQuality::Enhanced, 0.0),
            0.0
        );
        assert!(
            rain_splash_rate(WeatherKind::Rain, VfxQuality::Enhanced, 1.0)
                > rain_splash_rate(WeatherKind::Rain, VfxQuality::Classic, 1.0)
        );
    }

    #[test]
    fn atmospheric_effects_cvar_disables_and_scales_precipitation() {
        assert_eq!(atmospheric_effects_scale(0.0), 0.0);
        assert_eq!(atmospheric_effects_scale(-1.0), 0.0);
        assert!((atmospheric_effects_scale(0.5) - 0.5).abs() < 1e-6);
        assert_eq!(atmospheric_effects_scale(2.0), 1.0);
    }
}
