//! Atmospheric/distance map fog derived from BSP `fogParms` and ceiling-clipped
//! rain/snow weather simulation.

use bevy::pbr::{DistanceFog, FogFalloff};
use bevy::prelude::*;
use etgold_bsp::{BspMap, FaceType};
use etgold_shader::ShaderLibrary;
use serde::{Deserialize, Serialize};

use crate::render::SkyPortalCamera;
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

        // Rasterize non-sky solid faces from draw_verts/draw_indexes onto the ceiling grid.
        for face in &map.faces {
            if !matches!(
                face.face_type,
                FaceType::Planar | FaceType::Mesh | FaceType::Patch
            ) {
                continue;
            }
            let shader = map.shaders.get(face.shader_num as usize);
            if let Some(sh) = shader {
                let is_sky = (sh.surface_flags & SURF_SKY) != 0
                    || sh.name.to_ascii_lowercase().contains("sky");
                let is_nodraw = (sh.surface_flags & SURF_NODRAW) != 0;
                let is_nonsolid = (sh.surface_flags & SURF_NONSOLID) != 0
                    || (sh.content_flags != 0 && (sh.content_flags & CONTENTS_SOLID) == 0);
                if is_sky || is_nodraw || is_nonsolid {
                    continue;
                }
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

/// Shared meshes/materials for ceiling-clipped weather particles.
#[derive(Resource, Clone)]
pub struct WeatherAssets {
    pub rain_mesh: Handle<Mesh>,
    pub rain_material: Handle<StandardMaterial>,
    pub snow_mesh: Handle<Mesh>,
    pub snow_material: Handle<StandardMaterial>,
}

/// Component attached to active raindrop/snowflake entities.
#[derive(Component, Debug, Clone, Copy)]
pub struct WeatherParticle {
    pub kind: WeatherKind,
    pub velocity: Vec3,
    pub phase: f32,
}

/// Startup system building weather particle meshes and materials.
pub fn init_weather_assets(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let rain_mesh = meshes.add(Cuboid::new(0.28, 16.0, 0.28));
    let rain_material = materials.add(StandardMaterial {
        base_color: Color::srgba(0.75, 0.84, 0.95, 0.45),
        unlit: true,
        alpha_mode: AlphaMode::Blend,
        ..default()
    });
    let snow_mesh = meshes.add(Cuboid::new(1.6, 1.6, 1.6));
    let snow_material = materials.add(StandardMaterial {
        base_color: Color::srgba(0.96, 0.98, 1.0, 0.82),
        unlit: true,
        alpha_mode: AlphaMode::Blend,
        ..default()
    });

    commands.insert_resource(WeatherAssets {
        rain_mesh,
        rain_material,
        snow_mesh,
        snow_material,
    });
}

/// Simulates falling rain/snow around the active camera and clips particles against [`SkyCeilingMap`].
#[allow(clippy::too_many_arguments)]
pub fn tick_weather_particles(
    mut commands: Commands,
    time: Res<Time>,
    config: Res<WeatherConfig>,
    quality: Res<VfxQuality>,
    ceiling: Res<SkyCeilingMap>,
    assets: Option<Res<WeatherAssets>>,
    cameras: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut particles: Query<(Entity, &mut Transform, &WeatherParticle)>,
    mut seed: Local<u64>,
) {
    if config.kind == WeatherKind::None {
        for (entity, _, _) in &particles {
            commands.entity(entity).despawn();
        }
        return;
    }

    let Some(assets) = assets else {
        return;
    };

    let viewer = cameras
        .iter()
        .next()
        .map_or(Vec3::ZERO, GlobalTransform::translation);
    let dt = time.delta_secs();
    let elapsed = time.elapsed_secs();
    let mut active_count = 0usize;

    for (entity, mut transform, particle) in &mut particles {
        if particle.kind != config.kind {
            commands.entity(entity).despawn();
            continue;
        }

        let mut vel = particle.velocity + config.wind;
        if particle.kind == WeatherKind::Snow {
            vel.x += (elapsed * 1.9 + particle.phase).sin() * 14.0;
            vel.z += (elapsed * 1.5 + particle.phase).cos() * 14.0;
        }
        transform.translation += vel * dt;

        let horiz_dist_sq = (transform.translation.x - viewer.x).powi(2)
            + (transform.translation.z - viewer.z).powi(2);
        let too_far = horiz_dist_sq > (config.spawn_radius * 1.25).powi(2);
        let clipped = ceiling.should_clip_particle(transform.translation);
        let fell_below_view = transform.translation.y < viewer.y - 320.0;

        if too_far || clipped || fell_below_view {
            if let Some(pos) = sample_unclipped_spawn_pos(
                viewer,
                config.spawn_radius,
                config.spawn_height,
                &ceiling,
                &mut seed,
            ) {
                transform.translation = pos;
                active_count += 1;
            } else {
                commands.entity(entity).despawn();
            }
        } else {
            active_count += 1;
        }
    }

    let target_count =
        ((quality.weather_particle_budget() as f32) * config.intensity.clamp(0.0, 2.0)) as usize;
    let to_spawn = target_count.saturating_sub(active_count).min(32);

    for _ in 0..to_spawn {
        let Some(pos) = sample_unclipped_spawn_pos(
            viewer,
            config.spawn_radius,
            config.spawn_height,
            &ceiling,
            &mut seed,
        ) else {
            continue;
        };

        let (mesh, mat, vel) = match config.kind {
            WeatherKind::Rain => (
                assets.rain_mesh.clone(),
                assets.rain_material.clone(),
                Vec3::new(0.0, -540.0, 0.0),
            ),
            WeatherKind::Snow => (
                assets.snow_mesh.clone(),
                assets.snow_material.clone(),
                Vec3::new(0.0, -52.0, 0.0),
            ),
            WeatherKind::None => unreachable!(),
        };
        let phase = next_unit_f32(&mut seed) * std::f32::consts::TAU;

        commands.spawn((
            Mesh3d(mesh),
            MeshMaterial3d(mat),
            Transform::from_translation(pos),
            WeatherParticle {
                kind: config.kind,
                velocity: vel,
                phase,
            },
        ));
    }
}

fn sample_unclipped_spawn_pos(
    viewer: Vec3,
    radius: f32,
    height: f32,
    ceiling: &SkyCeilingMap,
    seed: &mut u64,
) -> Option<Vec3> {
    for _ in 0..4 {
        let angle = next_unit_f32(seed) * std::f32::consts::TAU;
        let r = next_unit_f32(seed).sqrt() * radius;
        let x = viewer.x + angle.cos() * r;
        let z = viewer.z + angle.sin() * r;
        let y = viewer.y + height * (0.45 + 0.55 * next_unit_f32(seed));
        let candidate = Vec3::new(x, y, z);
        if !ceiling.should_clip_particle(candidate) {
            return Some(candidate);
        }
    }
    None
}

fn next_unit_f32(seed: &mut u64) -> f32 {
    if *seed == 0 {
        *seed = 0x9E37_79B9_7F4A_7C15;
    }
    let mut x = *seed;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *seed = x;
    ((x >> 40) as f32) / ((1u64 << 24) as f32)
}

/// Synchronizes [`MapFogSettings`] to all [`Camera3d`] entities when fog configuration changes.
pub fn sync_map_fog_to_cameras(
    mut commands: Commands,
    fog_settings: Res<MapFogSettings>,
    cameras: Query<Entity, With<Camera3d>>,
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
}
