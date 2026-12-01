//! `r_showbboxes` gizmos and the Dev Tools entity inspector (#124).

use std::collections::{HashMap, HashSet};

use bevy::prelude::*;
use etgold_cgame::{CGameModule, CGameRenderEvent, InterpolatedEntity};

use super::pvs::unpack_entity_bbox;
use super::{
    ET_AAGUN, ET_AIRSTRIKE_PLANE, ET_ALARMBOX, ET_BEAM, ET_BEAM_2, ET_CABINET_A, ET_CABINET_H,
    ET_CONSTRUCTIBLE, ET_CONSTRUCTIBLE_MARKER, ET_CORONA, ET_CORPSE, ET_EF_SPOTLIGHT, ET_EXPLOSIVE,
    ET_FIRE_COLUMN_SMOKE, ET_FLAMEBARREL, ET_FLAMETHROWER_CHUNK, ET_GAMEMODEL, ET_GENERAL, ET_ITEM,
    ET_MG42_BARREL, ET_MISSILE, ET_MOVER, ET_PLAYER, ET_PROP, ET_SMOKER, ET_TRAP, EntityVisualKind,
    LiveEntity, entity_visual_kind,
};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::et_to_bevy_pos;
use crate::ui::CvarStore;
use crate::ui::state::{DevToolsState, InspectedEntity, UiOverlays};

/// Human-readable W:ET `entityType_t` label for Dev Tools Entity Inspector.
#[must_use]
pub const fn entity_type_name(e_type: i32) -> &'static str {
    match e_type {
        ET_GENERAL => "ET_GENERAL",
        ET_PLAYER => "ET_PLAYER",
        ET_ITEM => "ET_ITEM",
        ET_MISSILE => "ET_MISSILE",
        ET_MOVER => "ET_MOVER",
        ET_BEAM => "ET_BEAM",
        6 => "ET_PORTAL",
        7 => "ET_SPEAKER",
        9 => "ET_TELEPORT_TRIGGER",
        10 => "ET_INVISIBLE",
        12 => "ET_OID_TRIGGER",
        13 => "ET_EXPLOSIVE_INDICATOR",
        ET_EXPLOSIVE => "ET_EXPLOSIVE",
        ET_EF_SPOTLIGHT => "ET_EF_SPOTLIGHT",
        ET_ALARMBOX => "ET_ALARMBOX",
        ET_CORONA => "ET_CORONA",
        ET_TRAP => "ET_TRAP",
        ET_GAMEMODEL => "ET_GAMEMODEL",
        ET_FLAMEBARREL => "ET_FLAMEBARREL",
        ET_FIRE_COLUMN_SMOKE => "ET_FIRE_COLUMN_SMOKE",
        25 => "ET_RAMJET",
        ET_FLAMETHROWER_CHUNK => "ET_FLAMETHROWER_CHUNK",
        ET_PROP => "ET_PROP",
        30 => "ET_CAMERA",
        32 => "ET_CONSTRUCTIBLE_INDICATOR",
        ET_CONSTRUCTIBLE => "ET_CONSTRUCTIBLE",
        ET_CONSTRUCTIBLE_MARKER => "ET_CONSTRUCTIBLE_MARKER",
        ET_BEAM_2 => "ET_BEAM_2",
        38 => "ET_TANK_INDICATOR",
        39 => "ET_TANK_INDICATOR_DEAD",
        ET_CORPSE => "ET_CORPSE",
        ET_SMOKER => "ET_SMOKER",
        43 => "ET_TEMPHEAD",
        ET_MG42_BARREL => "ET_MG42_BARREL",
        45 => "ET_TEMPLEGS",
        46 => "ET_TRIGGER_MULTIPLE",
        ET_AAGUN => "ET_AAGUN",
        ET_CABINET_H => "ET_CABINET_H",
        ET_CABINET_A => "ET_CABINET_A",
        59 => "ET_COMMANDMAP_MARKER",
        60 => "ET_WOLF_OBJECTIVE",
        ET_AIRSTRIKE_PLANE => "ET_AIRSTRIKE_PLANE",
        _ if e_type >= 62 => "ET_EVENT",
        _ => "ET_UNKNOWN",
    }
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

/// Draws wireframe bounding boxes for live entities when `r_showbboxes 1` is active (#124).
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
    mut drawn: Local<HashSet<i32>>,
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

    drawn.clear();
    if let (Some(frame), Some(session)) = (frame, session)
        && frame.active
    {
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
    }
    // Live entities without an interpolated entry (or every one while no cgame runs).
    for (live, tf) in &live_entities {
        if drawn.contains(&live.entity_num) {
            continue;
        }
        let color = bbox_color_for_type(-1, selected == Some(live.entity_num));
        gizmos.cube(
            Transform::from_translation(tf.translation()).with_scale(Vec3::splat(24.0)),
            color,
        );
    }
}

/// Build the sorted [`InspectedEntity`] list for Dev Tools' Entity Inspector from the current
/// [`LiveFrame`] and [`ClientGameSession`] (#124).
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
/// is open (#124).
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
