//! Dev Tools entity bounding-box visualization (`r_showbboxes`) and Entity Inspector data.

use std::collections::{HashMap, HashSet};

use bevy::prelude::*;
use etgold_bsp::BspMap;
use etgold_cgame::entity_const::{ET_CORPSE, ET_PLAYER, SOLID_BMODEL};
use etgold_cgame::{CGameModule, CGameRenderEvent, InterpolatedEntity};
use etgold_net::EntityState;

use super::LiveEntity;
use super::classify::{EntityVisualKind, entity_type_name, entity_visual_kind};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::et_to_bevy_pos;
use crate::ui::CvarStore;
use crate::ui::state::{DevToolsState, InspectedEntity, UiOverlays};

/// Unpack an entity's local ET Z-up bounding box `(mins, maxs)` from `entityState_t::solid`
/// (`SOLID_BMODEL` looks up the inline BSP model bounds; positive `solid` unpacks the standard
/// Quake 3 / W:ET 24-bit bbox encoding).
#[must_use]
pub fn unpack_entity_bbox(state: &EntityState, bsp: Option<&BspMap>) -> (glam::Vec3, glam::Vec3) {
    if state.solid == SOLID_BMODEL
        && let Some(bsp) = bsp
        && let Ok(idx) = usize::try_from(state.modelindex)
        && let Some(model) = bsp.models.get(idx)
    {
        return (model.mins, model.maxs);
    }
    if state.solid > 0 && state.solid != SOLID_BMODEL {
        let s = state.solid as u32;
        let x = (s & 255) as f32;
        let zd = ((s >> 8) & 255) as f32;
        let zu = ((s >> 16) & 255) as f32 - 32.0;
        if x > 0.0 {
            return (glam::Vec3::new(-x, -x, -zd), glam::Vec3::new(x, x, zu));
        }
    }
    if state.e_type == ET_PLAYER || state.e_type == ET_CORPSE {
        return (
            glam::Vec3::new(-18.0, -18.0, -24.0),
            glam::Vec3::new(18.0, 18.0, 48.0),
        );
    }
    (glam::Vec3::splat(-8.0), glam::Vec3::splat(8.0))
}

fn bbox_color_for_type(e_type: i32, selected: bool) -> Color {
    if selected {
        return Color::srgb(1.0, 0.15, 0.95);
    }
    match entity_visual_kind(e_type) {
        EntityVisualKind::Character => Color::srgb(0.95, 0.78, 0.25),
        EntityVisualKind::Missile => Color::srgb(0.95, 0.25, 0.20),
        EntityVisualKind::Item => Color::srgb(0.25, 0.92, 0.35),
        EntityVisualKind::Model | EntityVisualKind::Constructible => Color::srgb(0.25, 0.85, 0.95),
        EntityVisualKind::Cabinet(_) => Color::srgb(0.45, 0.95, 0.65),
        _ => Color::srgb(0.85, 0.85, 0.85),
    }
}

/// Draws wireframe bounding boxes for live entities when `r_showbboxes 1` is active.
/// Spotted / friendly landmines show W:ET's team marker flags instead of debug outlines.
#[allow(clippy::too_many_arguments)]
pub fn draw_entity_bboxes_system(
    mut gizmos: Gizmos,
    cvars: Option<Res<CvarStore>>,
    devtools: Option<Res<DevToolsState>>,
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<ClientGameSession>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    live_entities: Query<(&LiveEntity, &GlobalTransform)>,
    mut cached_cvar: Local<(Option<u64>, Option<bool>)>,
) {
    let cvar_show = cvars.as_ref().and_then(|c| {
        let cvar_gen = c.0.generation();
        if cached_cvar.0 != Some(cvar_gen) {
            cached_cvar.0 = Some(cvar_gen);
            cached_cvar.1 = c.0.get_bool("r_showbboxes");
        }
        cached_cvar.1
    });
    let show_bboxes = cvar_show
        .or_else(|| devtools.as_ref().map(|d| d.show_bboxes))
        .unwrap_or(false);
    if !show_bboxes {
        return;
    }

    let selected = devtools.as_ref().and_then(|d| d.selected_entity_num);
    let bsp = loaded_map.as_ref().and_then(|m| m.bsp.as_deref());

    if let (Some(frame), Some(session)) = (frame, session)
        && frame.active
    {
        let mut drawn = HashSet::new();
        for ent in session.cgame.interpolated_entities() {
            let (mins, maxs) = unpack_entity_bbox(&ent.state, bsp);
            let center_et = ent.origin + (mins + maxs) * 0.5;
            let size_et = (maxs - mins).abs().max(glam::Vec3::splat(2.0));
            let center_bevy = et_to_bevy_pos(center_et);
            let size_bevy = Vec3::new(size_et.x, size_et.z, size_et.y);
            let color = bbox_color_for_type(ent.state.e_type, selected == Some(ent.number));
            gizmos.cube(
                Transform::from_translation(center_bevy).with_scale(size_bevy),
                color,
            );
            drawn.insert(ent.number);
        }
        // Also cover any live entities present in EntitySync without an interpolated entry.
        for (live, tf) in &live_entities {
            if drawn.contains(&live.entity_num) {
                continue;
            }
            let color = if selected == Some(live.entity_num) {
                Color::srgb(1.0, 0.15, 0.95)
            } else {
                Color::srgb(0.85, 0.85, 0.85)
            };
            gizmos.cube(
                Transform::from_translation(tf.translation()).with_scale(Vec3::splat(24.0)),
                color,
            );
        }
    } else {
        for (live, tf) in &live_entities {
            let color = if selected == Some(live.entity_num) {
                Color::srgb(1.0, 0.15, 0.95)
            } else {
                Color::srgb(0.85, 0.85, 0.85)
            };
            gizmos.cube(
                Transform::from_translation(tf.translation()).with_scale(Vec3::splat(24.0)),
                color,
            );
        }
    }
}

/// Build the sorted [`InspectedEntity`] list for Dev Tools' Entity Inspector from the current
/// [`LiveFrame`] and [`ClientGameSession`].
#[must_use]
pub fn build_inspected_entities(
    frame: &LiveFrame,
    session: &ClientGameSession,
) -> Vec<InspectedEntity> {
    if !frame.active {
        return Vec::new();
    }
    let interpolated: HashMap<i32, &InterpolatedEntity> = session
        .cgame
        .interpolated_entities()
        .iter()
        .map(|e| (e.number, e))
        .collect();

    let mut by_num: HashMap<i32, InspectedEntity> = HashMap::new();
    for ev in &frame.output.render {
        let CGameRenderEvent::EntitySync {
            entity_num,
            origin,
            angles_deg,
            inline_model,
            model_path,
            weapon,
            e_type,
        } = ev
        else {
            continue;
        };

        let ent = interpolated.get(entity_num).copied();
        let model_info = if let Some(idx) = inline_model {
            format!("*{idx}")
        } else if let Some(path) = model_path.as_deref().filter(|s| !s.is_empty()) {
            path.to_owned()
        } else if let Some(e) = ent
            && e.state.modelindex > 0
        {
            session
                .cgame
                .state
                .model_path(e.state.modelindex as usize)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("model#{}", e.state.modelindex))
        } else {
            "(none)".to_owned()
        };

        let detail = if let Some(player) = session.cgame.state.players.get(entity_num) {
            format!(
                "{} | {:?} {:?} r{} | wp={:?} ef=0x{:x}",
                player.clean_name,
                player.team,
                player.class,
                player.rank,
                weapon.unwrap_or(player.weapon),
                ent.map_or(0, |e| e.e_flags),
            )
        } else if let Some(e) = ent {
            format!(
                "ef=0x{:x} solid={} frame={} wp={}",
                e.e_flags, e.state.solid, e.state.frame, e.weapon
            )
        } else {
            format!("wp={:?}", weapon)
        };

        by_num.insert(
            *entity_num,
            InspectedEntity {
                entity_num: *entity_num,
                entity_type: entity_type_name(*e_type).to_owned(),
                origin: [origin.x, origin.y, origin.z],
                angles: [angles_deg.x, angles_deg.y, angles_deg.z],
                model_info,
                detail,
            },
        );
    }

    let mut out: Vec<InspectedEntity> = by_num.into_values().collect();
    out.sort_by_key(|e| e.entity_num);
    out
}

/// Populates [`DevToolsState::inspected_entities`] from [`LiveFrame`] while the Dev Tools window
/// is open.
pub fn populate_devtools_inspector_system(
    overlays: Option<Res<UiOverlays>>,
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<ClientGameSession>>,
    devtools: Option<ResMut<DevToolsState>>,
) {
    let Some(mut devtools) = devtools else {
        return;
    };
    let open = overlays.as_ref().is_some_and(|o| o.show_dev_tools);
    if !open {
        if !devtools.inspected_entities.is_empty() {
            devtools.inspected_entities.clear();
        }
        return;
    }
    if let (Some(frame), Some(session)) = (frame, session) {
        devtools.inspected_entities = build_inspected_entities(&frame, &session);
    }
}
