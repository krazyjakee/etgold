//! Pooled scripted / dynamite dynamic lights (`CS_DLIGHTS`, `CG_DynamiteTrail`) and the
//! full-screen `CS_SCREENFADE` overlay (`CG_DrawFlashFade`).

use std::collections::{HashMap, HashSet};

use bevy::prelude::*;
use etgold_cgame::CGameRenderEvent;

use super::{FirstPersonViewModel, LiveEntity, ScreenFadeOverlay, ScriptedDlight};
use crate::render::{InlineBrushModel, et_to_bevy_pos};

/// Upper cap on concurrent scripted / dynamite dynamic `PointLight`s.
pub(super) const MAX_SCRIPTED_DLIGHTS: usize = 16;

/// Peak intensity (lumens in Quake-unit space) of a scripted `dlight` at `intensity = 1.0`.
/// Scaled by [`crate::vfx::lights::COMBAT_LIGHT_QUAKE_UNIT_SCALE`] (~1296x) so scripted map
/// dlights match combat dynamic lights at Quake-unit world scale.
pub(super) const SCRIPTED_DLIGHT_LUMENS: f32 =
    60_000.0 * crate::vfx::lights::COMBAT_LIGHT_QUAKE_UNIT_SCALE;

/// The `CS_SCREENFADE` overlay (disjoint from the viewmodel visibility query).
pub(super) type ScreenFadeQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut BackgroundColor, &'static mut Visibility),
    (With<ScreenFadeOverlay>, Without<FirstPersonViewModel>),
>;

/// Show the black `CS_SCREENFADE` overlay at `alpha` (spawned on first use, behind the HUD).
pub(super) fn sync_screen_fade(
    commands: &mut Commands,
    overlay: &mut ScreenFadeQuery<'_, '_>,
    alpha: f32,
) {
    let alpha = alpha.clamp(0.0, 1.0);
    let color = BackgroundColor(Color::srgba(0.0, 0.0, 0.0, alpha));
    let visibility = if alpha > 0.0 {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    };
    if overlay.is_empty() {
        if alpha > 0.0 {
            commands.spawn((
                ScreenFadeOverlay,
                Node {
                    position_type: PositionType::Absolute,
                    width: Val::Percent(100.0),
                    height: Val::Percent(100.0),
                    ..default()
                },
                color,
                visibility,
                GlobalZIndex(-1),
            ));
        }
        return;
    }
    for (mut bg, mut vis) in overlay.iter_mut() {
        bg.set_if_neq(color);
        vis.set_if_neq(visibility);
    }
}

/// Pooled scripted dlights (disjoint from live entities and brush models).
pub(super) type ScriptedDlightQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Transform, &'static mut PointLight),
    (
        With<ScriptedDlight>,
        Without<LiveEntity>,
        Without<InlineBrushModel>,
    ),
>;

/// One pooled entity light of a frame: a `CS_DLIGHTS` light style or a dynamite dlight.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameLight {
    /// Pool key: the entity number of scripted lights, `-(n + 1)` for dynamite `n`.
    pub key: i32,
    /// ET origin.
    pub origin: glam::Vec3,
    /// Linear RGB.
    pub color: [f32; 3],
    /// Brightness (`1.0` = full).
    pub intensity: f32,
    /// Radius (units).
    pub radius: f32,
}

/// The `CGameRenderEvent::ScriptedLight`s (`CG_AddLightstyle` dlights) of `render`.
pub(super) fn scripted_frame_lights(
    render: &[CGameRenderEvent],
) -> impl Iterator<Item = FrameLight> + '_ {
    render.iter().filter_map(|ev| match ev {
        CGameRenderEvent::ScriptedLight {
            entity_num,
            origin,
            color,
            intensity,
            radius,
        } => Some(FrameLight {
            key: *entity_num,
            origin: *origin,
            color: *color,
            intensity: *intensity,
            radius: *radius,
        }),
        _ => None,
    })
}

/// `CG_DynamiteTrail` (`REF_FORCE_DLIGHT`, radius 320): armed dynamite (`effect1Time` = arm
/// time) pulses red ever faster over its 30 s fuse; unarmed dynamite glows yellow, fading out
/// over 15.5 s from when it was first drawn (`trailTime`).
#[must_use]
pub fn dynamite_light(
    entity_num: i32,
    origin: glam::Vec3,
    effect1_time: i32,
    first_seen_ms: i32,
    now_ms: i32,
) -> FrameLight {
    let (color, intensity) = if effect1_time != 0 {
        let elapsed = now_ms.saturating_sub(effect1_time) as f32;
        let mult = 0.004 * elapsed / 30_000.0;
        ([1.0, 0.0, 0.0], (elapsed * mult).sin().abs())
    } else {
        let mult = 1.0 - now_ms.saturating_sub(first_seen_ms) as f32 / 15_500.0;
        ([1.0, 1.0, 0.0], mult.clamp(0.0, 1.0))
    };
    FrameLight {
        key: -(entity_num + 1),
        origin,
        color,
        intensity,
        radius: 320.0,
    }
}

/// Collects this frame's dynamic lights into `out`: ordinary scripted `CS_DLIGHTS` obey
/// `dynamic_lights` (`r_dynamiclight`), while dynamite fuse glow (`REF_FORCE_DLIGHT` in
/// `CG_DynamiteTrail`) is always preserved even when `r_dynamiclight 0`.
pub fn collect_frame_lights(
    render: &[CGameRenderEvent],
    dynamite: &[(i32, glam::Vec3, i32)],
    dynamite_seen: &mut HashMap<i32, i32>,
    cg_time_ms: i32,
    dynamic_lights: bool,
    out: &mut Vec<FrameLight>,
) {
    out.clear();
    if dynamic_lights {
        out.extend(scripted_frame_lights(render));
    }
    dynamite_seen.retain(|num, _| dynamite.iter().any(|(n, ..)| n == num));
    for &(entity_num, origin, effect1_time) in dynamite {
        let seen = *dynamite_seen.entry(entity_num).or_insert(cg_time_ms);
        out.push(dynamite_light(
            entity_num,
            origin,
            effect1_time,
            seen,
            cg_time_ms,
        ));
    }
}

/// Returns `true` when `light` has finite coordinates, colour, radius and positive intensity.
fn is_valid_frame_light(light: &FrameLight) -> bool {
    light.origin.is_finite()
        && light.intensity.is_finite()
        && light.intensity > 0.0
        && light.radius.is_finite()
        && light.color.iter().all(|c| c.is_finite())
}

/// Distance-attenuated brightness score for selecting the top [`MAX_SCRIPTED_DLIGHTS`].
fn scripted_light_priority(light: &FrameLight, viewer_et: glam::Vec3) -> f32 {
    let dist_sq = light.origin.distance_squared(viewer_et);
    let range_sq = (light.radius * light.radius).max(1.0);
    light.intensity / (1.0 + dist_sq / range_sq)
}

/// Pooled point lights for this frame's [`FrameLight`]s, capped at [`MAX_SCRIPTED_DLIGHTS`]
/// keeping the closest/brightest lights to `viewer_et`. `seen` is scratch space.
pub(super) fn sync_scripted_dlights(
    commands: &mut Commands,
    frame_lights: &[FrameLight],
    viewer_et: glam::Vec3,
    pool: &mut HashMap<i32, Entity>,
    lights: &mut ScriptedDlightQuery<'_, '_>,
    seen: &mut HashSet<i32>,
) {
    seen.clear();
    let viewer_et = if viewer_et.is_finite() {
        viewer_et
    } else {
        glam::Vec3::ZERO
    };
    let mut selected_indices: Vec<usize> = Vec::new();
    let use_selection = frame_lights.len() > MAX_SCRIPTED_DLIGHTS;
    if use_selection {
        selected_indices.extend(
            frame_lights
                .iter()
                .enumerate()
                .filter(|(_, l)| is_valid_frame_light(l))
                .map(|(i, _)| i),
        );
        if selected_indices.len() > MAX_SCRIPTED_DLIGHTS {
            selected_indices.select_nth_unstable_by(MAX_SCRIPTED_DLIGHTS, |&a, &b| {
                let sa = scripted_light_priority(&frame_lights[a], viewer_et);
                let sb = scripted_light_priority(&frame_lights[b], viewer_et);
                sb.total_cmp(&sa)
            });
            selected_indices.truncate(MAX_SCRIPTED_DLIGHTS);
        }
    }
    let iter_len = if use_selection {
        selected_indices.len()
    } else {
        frame_lights.len()
    };
    for pos in 0..iter_len {
        let light = if use_selection {
            &frame_lights[selected_indices[pos]]
        } else {
            &frame_lights[pos]
        };
        if !use_selection && !is_valid_frame_light(light) {
            continue;
        }
        let FrameLight {
            key: entity_num,
            origin,
            color,
            intensity,
            radius,
        } = light;
        seen.insert(*entity_num);
        let transform = Transform::from_translation(et_to_bevy_pos(*origin));
        let light = PointLight {
            color: Color::linear_rgb(color[0], color[1], color[2]),
            intensity: intensity * SCRIPTED_DLIGHT_LUMENS,
            range: radius.max(1.0),
            shadow_maps_enabled: false,
            ..default()
        };
        if let Some(&entity) = pool.get(entity_num)
            && let Ok((mut t, mut l)) = lights.get_mut(entity)
        {
            t.set_if_neq(transform);
            if l.color != light.color
                || (l.intensity - light.intensity).abs() > 1.0
                || (l.range - light.range).abs() > 0.5
            {
                *l = light;
            }
            continue;
        }
        let entity = commands
            .spawn((
                ScriptedDlight {
                    entity_num: *entity_num,
                },
                light,
                transform,
                Visibility::Inherited,
            ))
            .id();
        pool.insert(*entity_num, entity);
    }
    pool.retain(|num, entity| {
        let keep = seen.contains(num);
        if !keep {
            commands.entity(*entity).despawn();
        }
        keep
    });
}
