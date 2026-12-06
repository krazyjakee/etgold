//! Hybrid Lighting Pipeline: baked IBSP v47 HDR lightmaps, volumetric lightgrid sampling,
//! real-time directional sun with Cascaded Shadow Maps, and budgeted static point lights.

use bevy::camera::visibility::RenderLayers;
use bevy::light::DirectionalLightShadowMap;
use bevy::prelude::*;
use etgold_bsp::{BspEntity, BspMap};
use etgold_shader::{ShaderLibrary, SunLightDef};

use super::bsp_loader::{PvsCluster, PvsCullByLayers, all_scene_layers};
use super::coords::{et_to_bevy_normal, et_to_bevy_pos};
use super::presets::RenderSettings;

mod lightgrid;
mod lightmaps;
pub use lightgrid::{
    LIGHTGRID_DEFAULT_HULL_RADIUS, LightgridLit, LightgridTemplate,
    clear_model_material_cache_on_map_change_system, lightgrid_et_tint, multiply_srgb_colors,
    quantize_lightgrid_color, sample_lightgrid_directional_et, sample_lightgrid_volume_et_combined,
    sample_viewmodel_lightgrid_et, update_dynamic_lightgrid_system,
};
pub(crate) use lightgrid::{LightgridMaterialAssets, LightgridTargetData};
pub use lightmaps::{
    LightmapTile, MapLightmaps, build_map_lightmaps, f32_to_f16_bits, lightmap_texel_to_linear_hdr,
};

/// Default gamma-space lightmap / vertex-light overbright multiplier: ET:Legacy shifts lightmap
/// and vertex-colour bytes left by `r_mapOverBrightBits - tr.overbrightBits` (stock `2 - 0`)
/// in `R_ColorShiftLightingBytes`, i.e. `x4`, normalising by colour instead of saturating.
pub const DEFAULT_LIGHTMAP_OVERBRIGHT: f32 = 4.0;

/// Maximum number of static world point lights spawned from BSP entities at Ultra quality.
pub const MAX_STATIC_POINT_LIGHTS: usize = 32;

/// Render layer seen by no camera, only by the map sun's CSM cascades: the merged depth-only
/// world shadow casters ([`super::bsp_loader::SunShadowCasterBatch`], #213) live here, so the
/// per-material world batches can skip the shadow passes.
pub const SUN_SHADOW_CASTER_LAYER: usize = 27;

/// Render layers of the map sun: the main scene view (layer `0`, which also selects the views
/// it lights and the dynamic shadow casters) plus [`SUN_SHADOW_CASTER_LAYER`].
#[must_use]
pub fn sun_render_layers() -> RenderLayers {
    RenderLayers::from_layers(&[0, SUN_SHADOW_CASTER_LAYER])
}

/// Marker component for all entities spawned as part of the currently loaded map so they can
/// be cleanly despawned on map change.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct MapEntity;

/// Component attached to the map's primary directional sun light storing its calibrated base
/// illuminance for live preset scaling.
#[derive(Component, Debug, Clone, Copy)]
pub struct MapSunLight {
    /// Calibrated base illuminance in lux before preset multiplier.
    pub base_illuminance: f32,
}

/// Component attached to static world atmospheric point lights with their priority budget rank.
#[derive(Component, Debug, Clone, Copy)]
pub struct MapPointLight {
    /// Priority rank (`0` = highest priority); hidden when `budget_rank >= preset.max_point_lights`.
    /// Re-ranked by proximity on night maps (`render::night::night_lamp_budget_system`).
    pub budget_rank: usize,
    /// Static load-time priority rank ([`Self::budget_rank`] is restored to it outside night).
    pub static_rank: usize,
    /// True when sourced from a fire/flame/torch/campfire entity (eligible for Visual Lab flicker, `#191`).
    pub is_fire: bool,
    /// Unmodulated base luminous power in lumens.
    pub base_intensity: f32,
    /// Unmodulated base light colour.
    pub base_color: Color,
    /// Deterministic per-entity phase offset for organic flame flicker.
    pub flicker_phase: f32,
}

/// Locate the directional sun definition (`q3map_sun` / `q3map_sunExt`) for a [`BspMap`]
/// by inspecting sky shaders referenced by the map in [`ShaderLibrary`].
#[must_use]
pub fn find_map_sun_light(bsp: &BspMap, shaders: &ShaderLibrary) -> Option<SunLightDef> {
    // First pass: check shaders actually referenced by this BSP.
    for bsp_shader in &bsp.shaders {
        if let Some(def) = shaders.get(&bsp_shader.name)
            && def.is_sky()
            && let Some(sun) = def.sun_light
        {
            return Some(sun);
        }
    }

    // Second pass: check any referenced shader with a sun definition even if missing surfaceparm sky.
    for bsp_shader in &bsp.shaders {
        if let Some(def) = shaders.get(&bsp_shader.name)
            && let Some(sun) = def.sun_light
        {
            return Some(sun);
        }
    }

    None
}

/// Locate the sky `sunshader` name (e.g. `textures/skies_sd/full_moon2`) for a [`BspMap`].
#[must_use]
pub fn find_map_sun_shader<'a>(bsp: &BspMap, shaders: &'a ShaderLibrary) -> Option<&'a str> {
    for bsp_shader in &bsp.shaders {
        if let Some(def) = shaders.get(&bsp_shader.name)
            && def.is_sky()
            && let Some(sun_shader) = def.sun_shader.as_deref()
        {
            return Some(sun_shader);
        }
    }
    for bsp_shader in &bsp.shaders {
        if let Some(def) = shaders.get(&bsp_shader.name)
            && let Some(sun_shader) = def.sun_shader.as_deref()
        {
            return Some(sun_shader);
        }
    }
    None
}

/// Build a Bevy [`Transform`] whose forward direction (`-Z`) points along incoming sun rays
/// originating from `sun_dir_zup` (id Tech 3 vector pointing *toward* the sun).
#[must_use]
pub fn sun_transform_from_zup_dir(sun_dir_zup: glam::Vec3) -> Transform {
    let toward_sun = et_to_bevy_normal(sun_dir_zup);
    let dir = if toward_sun.is_finite() && toward_sun.length_squared() > 1e-6 {
        toward_sun.normalize()
    } else {
        Vec3::new(0.4, 0.85, 0.35).normalize()
    };
    let up = if dir.y.abs() > 0.98 { Vec3::X } else { Vec3::Y };
    Transform::from_translation(dir * 100.0).looking_at(Vec3::ZERO, up)
}

/// Candidate static point light extracted from BSP entity definitions.
#[derive(Debug, Clone, Copy)]
struct StaticLightCandidate {
    origin_et: glam::Vec3,
    color_rgb: [f32; 3],
    radius_et: f32,
    priority: f32,
    is_fire: bool,
}

/// Scan `bsp.entities` for static world light emitters (`light`, `corona`, torches/fires)
/// and return up to `max_lights` prioritized candidates.
fn extract_static_point_lights(bsp: &BspMap, max_lights: usize) -> Vec<StaticLightCandidate> {
    let mut candidates = Vec::new();

    for ent in &bsp.entities {
        let Some(classname) = ent.classname() else {
            continue;
        };
        let Some(origin_et) = ent.origin() else {
            continue;
        };
        if !origin_et.is_finite() {
            continue;
        }

        let lower = classname.to_ascii_lowercase();
        let is_explicit_light =
            lower == "light" || lower == "corona" || lower == "dlight" || lower == "lightjunior";
        let is_fire_or_lamp = lower.contains("fire")
            || lower.contains("flame")
            || lower.contains("torch")
            || lower.contains("campfire")
            || lower.contains("lamp");

        if !is_explicit_light && !is_fire_or_lamp {
            continue;
        }

        let raw_intensity = ent
            .get_f32("light")
            .filter(|v| v.is_finite())
            .or_else(|| ent.get_f32("_light").filter(|v| v.is_finite()))
            .unwrap_or_else(|| {
                if lower == "corona" {
                    // Honour `corona` `scale` so elevated streetlamps (e.g. `scale 3` on radar)
                    // reach the courtyard ground beneath them while small indoor bulbs stay local.
                    let scale = ent
                        .get_f32("scale")
                        .filter(|v| v.is_finite())
                        .unwrap_or(1.0)
                        .clamp(0.4, 4.0);
                    (200.0 * scale.sqrt()).clamp(160.0, 400.0)
                } else if is_fire_or_lamp {
                    240.0
                } else {
                    200.0
                }
            });
        if !raw_intensity.is_finite() || raw_intensity <= 1.0 {
            continue;
        }

        let color = parse_entity_light_color(ent, is_fire_or_lamp);
        let radius_et = (raw_intensity * 1.45).clamp(180.0, 768.0);
        // Prefer fire/coronas and brighter lights within our fixed pool budget.
        let bonus = if is_fire_or_lamp || lower == "corona" {
            1.5
        } else {
            1.0
        };

        let is_fire_only = lower.contains("fire")
            || lower.contains("flame")
            || lower.contains("torch")
            || lower.contains("campfire");
        candidates.push(StaticLightCandidate {
            origin_et,
            color_rgb: color,
            radius_et,
            priority: raw_intensity.min(100_000.0) * bonus,
            is_fire: is_fire_only,
        });
    }

    candidates.sort_by(|a, b| b.priority.total_cmp(&a.priority));
    candidates.truncate(max_lights);
    candidates
}

fn parse_entity_light_color(ent: &BspEntity, warm_default: bool) -> [f32; 3] {
    if let Some(c) = ent
        .get_vec3("_color")
        .or_else(|| ent.get_vec3("color"))
        .filter(|v| v.is_finite())
    {
        let max_c = c.x.max(c.y).max(c.z);
        if max_c > 1.0 && max_c.is_finite() {
            return [
                (c.x / max_c).clamp(0.0, 1.0),
                (c.y / max_c).clamp(0.0, 1.0),
                (c.z / max_c).clamp(0.0, 1.0),
            ];
        }
        return [
            c.x.clamp(0.0, 1.0),
            c.y.clamp(0.0, 1.0),
            c.z.clamp(0.0, 1.0),
        ];
    }

    if warm_default {
        [1.0, 0.68, 0.34]
    } else {
        [1.0, 0.93, 0.82]
    }
}

/// Reference `q3map_sun` intensity corresponding to standard outdoor daylight (`1_650` base lux).
const REFERENCE_SUN_INTENSITY: f32 = 150.0;

/// Calibrated base directional sun illuminance (lux) at [`REFERENCE_SUN_INTENSITY`] (`#317`).
const REFERENCE_SUN_BASE_LUX: f32 = 1_650.0;

/// Maps a sky shader's raw `q3map_sun` / `q3map_sunExt` `intensity` to a calibrated base
/// directional illuminance in lux before preset / mood multipliers (`#11`).
///
/// Spans the full dynamic range of stock and custom W:ET maps smoothly without flattening night
/// and overcast maps onto a shared floor: stormy night (`radar = 10` → ~233 lux), moonlit night
/// (`goldrush = 60` → ~739 lux), overcast (`railgun = 90` → ~1_043 lux, `battery = 140` → ~1_549),
/// blazing desert (`oasis = 180` → ~1_954 lux), up to bright custom skies (`250` → ~2_662 lux,
/// capped at `1.8×` reference).
#[must_use]
pub fn sun_base_illuminance_from_intensity(raw_intensity: f32) -> f32 {
    let raw = if raw_intensity.is_finite() {
        raw_intensity.max(0.0)
    } else {
        REFERENCE_SUN_INTENSITY
    };
    let normalized = raw / REFERENCE_SUN_INTENSITY;
    let factor = (0.08 + 0.92 * normalized).clamp(0.08, 1.80);
    REFERENCE_SUN_BASE_LUX * factor
}

/// Spawn the complete hybrid lighting setup for a loaded [`BspMap`]:
/// - Calibrated real-time [`DirectionalLight`] with Cascaded Shadow Maps derived from `q3map_sun`
/// - Budgeted pool of subtle atmospheric [`PointLight`]s from BSP entities
/// - Updated [`GlobalAmbientLight`] and [`DirectionalLightShadowMap`]
///
/// Returns the list of spawned light entity IDs.
pub fn spawn_map_lighting(
    commands: &mut Commands,
    bsp: &BspMap,
    shaders: &ShaderLibrary,
    settings: &RenderSettings,
    ambient: &mut GlobalAmbientLight,
    shadow_map: &mut DirectionalLightShadowMap,
) -> Vec<Entity> {
    let profile = settings.profile();
    let mut spawned = Vec::new();

    ambient.color = Color::srgb(0.95, 0.91, 0.85);
    ambient.brightness = profile.ambient_brightness;
    ambient.affects_lightmapped_meshes = false;
    shadow_map.size = profile.shadow_map_size;

    // 1. Directional Sun Light with Cascaded Shadow Maps tuned for Quake-unit world scale.
    let (sun_color, base_illuminance, sun_transform) = match find_map_sun_light(bsp, shaders) {
        Some(sun) => {
            let safe_rgb = if sun.color.is_finite() {
                sun.color
            } else {
                glam::Vec3::new(1.0, 0.96, 0.88)
            };
            let max_c = safe_rgb.x.max(safe_rgb.y).max(safe_rgb.z).max(1e-4);
            let norm_c = if max_c > 1.0 {
                safe_rgb / max_c
            } else {
                safe_rgb
            };
            let color = Color::srgb(
                norm_c.x.clamp(0.0, 1.0),
                norm_c.y.clamp(0.0, 1.0),
                norm_c.z.clamp(0.0, 1.0),
            );
            // Calibrate sun illuminance smoothly across stormy night -> blazing desert (#11) so
            // each map retains distinct specular highlights and dynamic-model shadow contrast.
            let base_lux = sun_base_illuminance_from_intensity(sun.intensity);
            let transform = sun_transform_from_zup_dir(sun.sun_direction_zup());
            tracing::info!(
                yaw = sun.yaw_deg,
                pitch = sun.pitch_deg,
                intensity = sun.intensity,
                base_lux,
                "spawned map directional sun from q3map_sun"
            );
            (color, base_lux, transform)
        }
        None => {
            let default_dir = glam::Vec3::new(0.45, 0.35, 0.82).normalize();
            (
                Color::srgb(1.0, 0.96, 0.88),
                1_600.0,
                sun_transform_from_zup_dir(default_dir),
            )
        }
    };

    let cascade_config = super::presets::sun_cascade_config(&profile);

    let sun_entity = commands
        .spawn((
            Name::new("MapSunLight"),
            MapEntity,
            MapSunLight { base_illuminance },
            DirectionalLight {
                color: sun_color,
                illuminance: base_illuminance * profile.sun_illuminance_scale,
                shadow_maps_enabled: profile.directional_shadows,
                // Baked BSP lightmaps supply diffuse GI & baked shadows; keep real-time sun
                // driving specular highlights, dynamic models, and crisp CSM shadows without
                // double-darkening lightmapped worldspawn geometry.
                affects_lightmapped_mesh_diffuse: false,
                shadow_depth_bias: 0.4,
                shadow_normal_bias: 2.5,
                ..default()
            },
            cascade_config,
            sun_transform,
            sun_render_layers(),
        ))
        .id();
    spawned.push(sun_entity);

    // 2. Budgeted pool of subtle atmospheric PointLights from BSP entities.
    let candidates = extract_static_point_lights(bsp, MAX_STATIC_POINT_LIGHTS);
    for (rank, light) in candidates.into_iter().enumerate() {
        let vis = if rank < profile.max_point_lights {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        };
        let pos_bevy = et_to_bevy_pos(light.origin_et);
        // Scale luminous power to Quake units (1m ≈ 36 units -> distance^2 is ~1300x larger).
        // Static BSP `light`/`corona` emitters are already baked into the BSP lightmap, so keep
        // `affects_lightmapped_mesh_diffuse: false` to provide specular highlights on wet/metallic
        // surfaces and illuminate dynamic models/players without double-lighting baked walls (#4).
        let lumens = (light.radius_et * light.radius_et * 360.0).clamp(6_000_000.0, 120_000_000.0);

        let base_color = Color::srgb(light.color_rgb[0], light.color_rgb[1], light.color_rgb[2]);
        let phase = (light.origin_et.x * 0.13 + light.origin_et.y * 0.29 + rank as f32 * 1.7)
            .rem_euclid(std::f32::consts::TAU);
        // PVS (#214): every cluster the light's range box touches. A light none of whose
        // clusters is potentially visible cannot reach a visible surface, so the PVS system
        // drops it from the views' render layers (the budget keeps owning `Visibility`).
        let reach = glam::Vec3::splat(light.radius_et);
        let pvs = PvsCluster::from_clusters(
            bsp.box_clusters(light.origin_et - reach, light.origin_et + reach),
        );
        let entity = commands
            .spawn((
                Name::new(format!("MapPointLight_{rank}")),
                MapEntity,
                MapPointLight {
                    budget_rank: rank,
                    static_rank: rank,
                    is_fire: light.is_fire,
                    base_intensity: lumens,
                    base_color,
                    flicker_phase: phase,
                },
                PointLight {
                    color: base_color,
                    intensity: lumens,
                    range: light.radius_et,
                    radius: 28.0,
                    shadow_maps_enabled: false,
                    affects_lightmapped_mesh_diffuse: false,
                    ..default()
                },
                Transform::from_translation(pos_bevy),
                vis,
                pvs,
                PvsCullByLayers,
                all_scene_layers(),
            ))
            .id();
        spawned.push(entity);
    }

    spawned
}

#[cfg(test)]
mod tests;
