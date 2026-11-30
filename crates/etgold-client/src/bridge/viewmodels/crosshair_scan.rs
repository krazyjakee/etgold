//! Scene-aware crosshair entity identification (`CG_ScanForCrosshairEntity`) and Covert Ops
//! disguise identity resolution (`CG_DrawCrosshairNames`).

use etgold_cgame::entity_const::{
    EF_TAGCONNECT, ET_CONSTRUCTIBLE_MARKER, ET_MOVER, ET_PLAYER, PW_OPS_DISGUISED,
};
use etgold_cgame::{
    CGameModule, CGameRenderEvent, CGameState, InterpolatedEntity, MAX_CLIENTS,
    PlayerClass as CgClass, SkillCategory, Team as CgTeam,
};
use etgold_net::{PlayerState, Snapshot};
use etgold_physics::contents::{CONTENTS_BODY, CONTENTS_ITEM, CONTENTS_SOLID};
use etgold_physics::{
    ClipMap, CompositeWorld, DynamicEntityCollider, ENTITYNUM_WORLD, angle_vectors,
};

use super::{ui_class, ui_team};
use crate::bridge::ClientGameSession;
use crate::ui::state::CrosshairTarget;
use crate::ui::{HudViewModel, PlayerClass, Team};

/// `CG_ScanForCrosshairEntity` trace length.
const CROSSHAIR_RANGE: f32 = 8192.0;
/// Crosshair-target re-trace period (~30 Hz) instead of every render frame.
pub(super) const CROSSHAIR_SCAN_INTERVAL_MS: i32 = 33;
/// `VIEWLOCK_MEDIC` (`ps.viewlocked`).
const VIEWLOCK_MEDIC: i32 = 7;
/// `SK_FIELDOPS_ENEMY_RECOGNITION` (Signals level).
const SK_FIELDOPS_ENEMY_RECOGNITION: u8 = 4;

/// Rendered camera pose extracted from `CGameRenderEvent::CameraUpdate` (`cg.refdef`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CrosshairView {
    /// Camera origin in native id Tech 3 Z-up Quake units (`cg.refdef.vieworg`).
    pub origin: glam::Vec3,
    /// Camera view angles `[pitch, yaw, roll]` in degrees (`cg.refdefViewAngles`).
    pub angles_deg: glam::Vec3,
    /// Third-person / death camera (`cg.renderingThirdPerson`).
    pub third_person: bool,
}

/// Extracts the rendered camera view from `render` events, falling back to `predicted` eye
/// origin and view angles when no `CameraUpdate` was emitted this frame.
#[must_use]
pub fn crosshair_view_from_render(
    render: &[CGameRenderEvent],
    predicted: &PlayerState,
) -> CrosshairView {
    render
        .iter()
        .rev()
        .find_map(|ev| match ev {
            CGameRenderEvent::CameraUpdate {
                origin,
                angles_deg,
                third_person,
                ..
            } => Some(CrosshairView {
                origin: *origin,
                angles_deg: *angles_deg,
                third_person: *third_person,
            }),
            _ => None,
        })
        .unwrap_or(CrosshairView {
            origin: predicted.origin + glam::Vec3::new(0.0, 0.0, predicted.viewheight as f32),
            angles_deg: predicted.viewangles,
            third_person: false,
        })
}

/// Name, class, rank and team a player appears with under the crosshair.
pub(super) struct CrosshairIdentity {
    pub(super) name: String,
    pub(super) class: CgClass,
    pub(super) rank: u8,
    pub(super) team: CgTeam,
}

/// The identity a disguised Covert Ops wears: `disguiseClientNum` (ET:Legacy `dn` = a client
/// number) or vanilla's spoofed `dn` name / `dr` rank, the class in the powerups and the
/// viewer's team.
pub(super) fn disguise_identity(
    state: &CGameState,
    p: &etgold_cgame::PlayerInfo,
    powerups: i32,
    viewer_team: CgTeam,
) -> CrosshairIdentity {
    let class = CgClass::from_i32((powerups >> (PW_OPS_DISGUISED + 1)) & 7).unwrap_or(p.class);
    let victim = p
        .disguised_name
        .as_deref()
        .and_then(|dn| dn.parse::<i32>().ok())
        .and_then(|n| state.players.get(&n));
    let (name, rank) = match (victim, &p.disguised_name) {
        (Some(v), _) => (v.name.clone(), v.rank),
        (None, Some(name)) => (name.clone(), p.disguised_rank),
        (None, None) => (p.name.clone(), p.rank),
    };
    CrosshairIdentity {
        name,
        class,
        rank,
        team: viewer_team,
    }
}

/// Resolves a player crosshair target (`CG_DrawCrosshairNames` / `CG_DrawCrosshairHealthBar`),
/// preserving teammate, Covert Ops disguise, and Field Ops enemy-recognition presentation.
fn crosshair_player_target(
    client: i32,
    hud_team: Team,
    ps: &PlayerState,
    state: &CGameState,
    entities: &[InterpolatedEntity],
) -> Option<CrosshairTarget> {
    let p = state.players.get(&client)?;
    let spectator = hud_team == Team::Spectator;
    let mut shown = CrosshairIdentity {
        name: p.name.clone(),
        class: p.class,
        rank: p.rank,
        team: p.team,
    };
    if !spectator && ui_team(p.team) != hud_team {
        // `CG_DrawCrosshairNames`: a disguised Covert Ops shows his disguise; a Field Ops with
        // enemy recognition (Signals 4) reads "Disguised Enemy!" instead.
        let powerups = entities
            .iter()
            .find(|e| e.e_type == ET_PLAYER && e.client_num == client)
            .map_or(0, |e| e.state.powerups);
        if powerups & (1 << PW_OPS_DISGUISED) == 0 {
            return None;
        }
        let viewer = state.players.get(&ps.client_num);
        let recognises = viewer.is_some_and(|v| {
            v.class == CgClass::FieldOps
                && v.skill_levels[SkillCategory::Signals as usize] >= SK_FIELDOPS_ENEMY_RECOGNITION
        });
        if recognises {
            return Some(CrosshairTarget {
                client_num: client,
                name: "Disguised Enemy!".to_owned(),
                health: 0,
                max_health: 0,
                class: ui_class(p.class),
                rank: p.rank,
                team: ui_team(p.team),
                is_player: true,
            });
        }
        shown = disguise_identity(state, p, powerups, viewer.map_or(CgTeam::Free, |v| v.team));
    }
    // `CG_GetPlayerMaxHealth`: 100, +10 per Medic on the team (125 cap), +15 with Battle Sense 3.
    let medics = state
        .players
        .values()
        .filter(|m| m.team == p.team && m.class == CgClass::Medic)
        .count() as i32;
    let max_health = (100 + 10 * medics).min(125)
        + if p.skill_levels.first().copied().unwrap_or(0) >= 3 {
            15
        } else {
            0
        };
    let health = if ps.identify_client == client {
        if ps.identify_client_health > 156 {
            0
        } else {
            ps.identify_client_health
        }
    } else {
        state
            .team_info
            .get(&client)
            .map_or(max_health, |i| i.health)
    };
    Some(CrosshairTarget {
        client_num: client,
        name: shown.name,
        health,
        max_health: max_health.max(health),
        class: ui_class(shown.class),
        rank: shown.rank,
        team: ui_team(shown.team),
        is_player: true,
    })
}

/// Scene-aware `CG_ScanForCrosshairEntity` query against BSP world geometry and dynamic solid
/// entities (`CompositeWorld::box_trace`) along the rendered camera ray (`view`).
///
/// Closed doors and solid movers occlude players behind them; named `ET_MOVER` vehicles
/// (`effect1_time != 0`) report their `CS_SCRIPT_MOVER_NAMES` display name and `dl_intensity`
/// health (`0..=255`), and named `ET_CONSTRUCTIBLE_MARKER` entities report their
/// `CS_CONSTRUCTION_NAMES` display name.
#[must_use]
pub fn scan_crosshair_target(
    hud_team: Team,
    ps: &PlayerState,
    state: &CGameState,
    view: CrosshairView,
    clipmap: Option<&ClipMap>,
    entities: &[InterpolatedEntity],
    colliders: &[DynamicEntityCollider],
) -> Option<CrosshairTarget> {
    let spectator = hud_team == Team::Spectator;
    let shoutcaster = state.cast.is_shoutcaster(state.local_client_num);
    if view.third_person {
        if ps.viewlocked == VIEWLOCK_MEDIC {
            return crosshair_player_target(ps.viewlocked_ent_num, hud_team, ps, state, entities);
        }
        return None;
    }
    let (forward, _, _) = angle_vectors(view.angles_deg);
    let end = view.origin + forward * CROSSHAIR_RANGE;
    let empty = ClipMap::empty();
    let world = CompositeWorld {
        clipmap: clipmap.unwrap_or(&empty),
        entities: colliders,
    };
    let tr = world.box_trace(
        view.origin,
        end,
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        CONTENTS_SOLID | CONTENTS_BODY | CONTENTS_ITEM,
    );
    if tr.fraction >= 1.0 || tr.entity_num < 0 || tr.entity_num >= ENTITYNUM_WORLD {
        return None;
    }
    let mut ent = entities.iter().find(|e| e.number == tr.entity_num)?;
    if ent.e_flags & EF_TAGCONNECT != 0 {
        let parent_num = *state.tag_parents.get(&ent.number)?;
        ent = entities.iter().find(|e| e.number == parent_num)?;
    }
    if ent.number < i32::from(MAX_CLIENTS) {
        if spectator && shoutcaster {
            return None;
        }
        return crosshair_player_target(ent.client_num, hud_team, ps, state, entities);
    }
    match ent.e_type {
        ET_MOVER if ent.state.effect1_time != 0 => {
            if spectator && !shoutcaster {
                return None;
            }
            let name = state
                .objective_cs
                .entity_display_name(ent.number)
                .filter(|n| !n.is_empty())?;
            Some(CrosshairTarget {
                client_num: ent.number,
                name: name.to_owned(),
                health: ent.state.dl_intensity.clamp(0, 255),
                max_health: 255,
                class: PlayerClass::Soldier,
                rank: 0,
                team: Team::Spectator,
                is_player: false,
            })
        }
        ET_CONSTRUCTIBLE_MARKER => {
            if spectator {
                return None;
            }
            let name = state
                .objective_cs
                .entity_display_name(ent.number)
                .filter(|n| !n.is_empty())?;
            Some(CrosshairTarget {
                client_num: ent.number,
                name: name.to_owned(),
                health: 0,
                max_health: 0,
                class: PlayerClass::Soldier,
                rank: 0,
                team: Team::Spectator,
                is_player: false,
            })
        }
        _ => None,
    }
}

const fn collider_entity_num(collider: &DynamicEntityCollider) -> i32 {
    match *collider {
        DynamicEntityCollider::TempBox { entity_num, .. }
        | DynamicEntityCollider::InlineModel { entity_num, .. } => entity_num,
    }
}

/// The teammate or named map interactive under the crosshair (`CG_ScanForCrosshairEntity`).
pub(super) fn crosshair_target(
    hud: &HudViewModel,
    snap: &Snapshot,
    view: CrosshairView,
    session: &ClientGameSession,
    fallback_colliders: &mut Vec<DynamicEntityCollider>,
) -> Option<CrosshairTarget> {
    let entities = session.cgame.interpolated_entities();
    let cached = session.cgame.dynamic_colliders();
    let skip_client = snap.player_state.client_num;
    // Reuse the dynamic collider list built during `CGameRuntime::tick_frame_into` (which already
    // omits `snap.player_state.client_num`); fall back to rebuilding only if that client appears
    // in the cached slice.
    let colliders: &[DynamicEntityCollider] =
        if cached.iter().any(|c| collider_entity_num(c) == skip_client) {
            session.cgame.interpolator.build_dynamic_colliders_into(
                entities,
                skip_client,
                fallback_colliders,
            );
            fallback_colliders.as_slice()
        } else {
            cached
        };
    scan_crosshair_target(
        hud.team,
        &snap.player_state,
        &session.cgame.state,
        view,
        session.link.clipmap.as_deref(),
        entities,
        colliders,
    )
}
