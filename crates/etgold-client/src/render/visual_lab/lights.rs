//! Visual Lab dynamic lights (`#191`): organic flame flicker and the budgeted dynamic
//! point-light shadow casters.

use bevy::prelude::*;

use super::VisualLabConfig;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::lighting::MapPointLight;
use crate::render::presets::RenderSettings;
use crate::render::sky::SkyPortalCamera;
use crate::vfx::CombatLightPool;

/// Hard cap on simultaneous shadow-casting dynamic/fire point lights (`#191`).
pub const MAX_DYNAMIC_SHADOW_LIGHTS: usize = 2;

/// Applies organic flame flicker to fire/torch `MapPointLight`s (`#191`) and enforces a strict
/// shadow-caster budget (`<= MAX_DYNAMIC_SHADOW_LIGHTS`) across nearby fire and combat lights.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_visual_lab_lights_system(
    time: Res<Time>,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    combat_pool: Option<Res<CombatLightPool>>,
    cameras: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut map_lights: Query<(Entity, &MapPointLight, &GlobalTransform, &mut PointLight)>,
    mut combat_lights: Query<&mut PointLight, Without<MapPointLight>>,
    mut was_flicker: Local<bool>,
    mut was_shadows: Local<bool>,
) {
    let eff = config.effective(settings.preset, loaded_map.map_name.as_deref());
    let profile = settings.profile();
    let allow_shadows = eff.dynamic_shadows && profile.directional_shadows;

    // 1. Flame/torch organic flicker (#191)
    if eff.light_flicker {
        let t = time.elapsed_secs();
        for (_, meta, _, mut light) in &mut map_lights {
            if !meta.is_fire {
                continue;
            }
            let p = meta.flicker_phase;
            let wave = 1.0
                + 0.09 * (t * 7.3 + p).sin()
                + 0.05 * (t * 13.7 + p * 1.7).sin()
                + 0.03 * (t * 23.1 + p * 0.6).cos();
            let scale = wave.clamp(0.82, 1.18);
            light.intensity = meta.base_intensity * scale;
            let base = meta.base_color.to_srgba();
            let warm_shift = ((scale - 1.0) * 0.18).clamp(-0.04, 0.04);
            light.color = Color::srgb(
                (base.red + warm_shift).clamp(0.0, 1.0),
                (base.green + warm_shift * 0.5).clamp(0.0, 1.0),
                base.blue,
            );
        }
        *was_flicker = true;
    } else if *was_flicker {
        for (_, meta, _, mut light) in &mut map_lights {
            if meta.is_fire {
                light.intensity = meta.base_intensity;
                light.color = meta.base_color;
            }
        }
        *was_flicker = false;
    }

    // 2. Budgeted dynamic point-light shadow casters (hard cap MAX_DYNAMIC_SHADOW_LIGHTS, #191)
    if allow_shadows {
        let viewer_pos = cameras
            .iter()
            .next()
            .map_or(Vec3::ZERO, GlobalTransform::translation);

        // Candidate tuple: (score, is_combat, entity)
        let mut candidates: Vec<(f32, bool, Entity)> = Vec::new();
        if let Some(pool) = combat_pool.as_deref() {
            for active in pool.active_lights() {
                if let Some(ent) = active.entity {
                    let score = active.priority_score(viewer_pos) * 1.5;
                    candidates.push((score, true, ent));
                }
            }
        }
        for (ent, meta, tf, light) in &map_lights {
            if !meta.is_fire || meta.budget_rank >= profile.max_point_lights {
                continue;
            }
            let dist_sq = tf.translation().distance_squared(viewer_pos);
            let range_sq = (light.range * light.range).max(1.0);
            if dist_sq > range_sq * 2.5 {
                continue;
            }
            let score = light.intensity / (1.0 + dist_sq / range_sq);
            candidates.push((score, false, ent));
        }

        candidates.sort_by(|a, b| b.0.total_cmp(&a.0));
        candidates.truncate(MAX_DYNAMIC_SHADOW_LIGHTS);

        for (ent, _, _, mut light) in &mut map_lights {
            let want = candidates.iter().any(|&(_, is_c, e)| !is_c && e == ent);
            if light.shadow_maps_enabled != want {
                light.shadow_maps_enabled = want;
            }
        }
        if let Some(pool) = combat_pool.as_deref() {
            for active in pool.active_lights() {
                if let Some(ent) = active.entity
                    && let Ok(mut light) = combat_lights.get_mut(ent)
                {
                    let want = candidates.iter().any(|&(_, is_c, e)| is_c && e == ent);
                    if light.shadow_maps_enabled != want {
                        light.shadow_maps_enabled = want;
                    }
                }
            }
        }
        *was_shadows = true;
    } else if *was_shadows {
        for (_, _, _, mut light) in &mut map_lights {
            if light.shadow_maps_enabled {
                light.shadow_maps_enabled = false;
            }
        }
        for mut light in &mut combat_lights {
            if light.shadow_maps_enabled {
                light.shadow_maps_enabled = false;
            }
        }
        *was_shadows = false;
    }
}
