//! Player and corpse `.char` selection (`CG_CharacterForClientinfo`, Covert Ops disguises).

use etgold_cgame::bg_public::{PW_OPS_CLASS_1, PW_OPS_DISGUISED};
use etgold_cgame::{CGameModule, Team as CgTeam, WeaponId};

use super::ET_CORPSE;
use super::ET_PLAYER;
use super::assets::LiveVisualRef;
use super::configstrings::MAX_CHARACTERS;
use super::configstrings::game_character;
use super::model_rotation;
use super::sync::FrameView;
use super::sync::SyncedEntity;
use super::sync::VisualExtras;
use crate::bridge::ClientGameSession;
use crate::render::CharacterAnimState;
use crate::render::characters::LeanInput;
use bevy::prelude::*;
use etgold_cgame::PlayerInfo;
use etgold_cgame::vehicles::interpolated_vehicle_move_with_registry;
use etgold_net::ENTITYNUM_NONE;
use etgold_net::TrajectoryType;
use etgold_physics::PERS_TEAM;
use etgold_physics::PmFlags;
use etgold_physics::STAT_PLAYER_CLASS;
use etgold_physics::SeatRole;
use std::borrow::Cow;

/// Stock `.char` files ([`etgold_models::character_file`]) as static strings, indexed
/// `[axis as usize][class]`: resolved for every player / corpse every frame, so they must not
/// allocate (#218).
const CHARACTER_FILES: [[&str; 5]; 2] = [
    [
        "characters/temperate/allied/soldier.char",
        "characters/temperate/allied/medic.char",
        "characters/temperate/allied/engineer.char",
        "characters/temperate/allied/fieldops.char",
        "characters/temperate/allied/cvops.char",
    ],
    [
        "characters/temperate/axis/soldier.char",
        "characters/temperate/axis/medic.char",
        "characters/temperate/axis/engineer.char",
        "characters/temperate/axis/fieldops.char",
        "characters/temperate/axis/cvops.char",
    ],
];

/// Stock character file for a team / class (`None` for an unknown class).
pub(super) fn character_file(axis: bool, class: usize) -> Option<&'static str> {
    CHARACTER_FILES[usize::from(axis)].get(class).copied()
}

/// `.char` for a live player (`CG_CharacterForClientinfo`), honouring a Covert Ops disguise
/// (`PW_OPS_DISGUISED`: opposite team, class from `PW_OPS_CLASS_*` bits).
#[must_use]
pub fn player_character(team: CgTeam, class: usize, powerups: i32) -> Option<&'static str> {
    // `BG_GetCharacter`: anything but Axis uses the Allied set; spectators have no body.
    if team == CgTeam::Spectator {
        return None;
    }
    let mut axis = team == CgTeam::Axis;
    let mut class = class;
    if powerups & (1 << PW_OPS_DISGUISED) != 0 {
        axis = !axis;
        class = ((powerups >> PW_OPS_CLASS_1) & 7) as usize;
    }
    character_file(axis, class)
}

/// `.char` for an `ET_CORPSE` (`modelindex` = team, `+4` when gibbed-able; `modelindex2` =
/// class).
#[must_use]
pub fn corpse_character(modelindex: i32, modelindex2: i32) -> Option<&'static str> {
    let team = if modelindex < 4 {
        modelindex
    } else {
        modelindex - 4
    };
    character_file(team == CgTeam::Axis as i32, modelindex2.max(0) as usize)
}

/// `BG_PlayerStateToEntityState` powerup bits: bit `i` set for every running
/// `ps->powerups[i]` (only the first 32 fit `entityState_t::powerups`).
#[must_use]
pub fn playerstate_powerup_bits(powerups: &[i32]) -> i32 {
    powerups
        .iter()
        .take(32)
        .enumerate()
        .filter(|(_, p)| **p != 0)
        .fold(0, |bits, (i, _)| bits | (1 << i))
}

/// Uniform team of a body (`TEAM_AXIS` / `TEAM_ALLIES`): its team, flipped by a Covert Ops
/// disguise (`CG_AddPlayerWeapon` team skins).
#[must_use]
pub fn uniform_team(team: CgTeam, powerups: i32) -> i32 {
    let team = team as i32;
    if powerups & (1 << PW_OPS_DISGUISED) == 0 {
        return team;
    }
    if team == CgTeam::Axis as i32 {
        CgTeam::Allies as i32
    } else {
        CgTeam::Axis as i32
    }
}

/// Team whose gun skin a third-person held weapon wears (`CG_AddPlayerWeapon`,
/// `cg_weapons.c:1680-1696`): flips while disguised (`PW_OPS_DISGUISED`), except `WP_SATCHEL`
/// which keeps the player's true team skin in third person as in first person (#397).
#[must_use]
pub fn held_weapon_skin_team(team: CgTeam, weapon: i32, powerups: i32) -> i32 {
    if weapon == WeaponId::Satchel.as_i32() {
        return team as i32;
    }
    uniform_team(team, powerups)
}

/// `ci->character` from the client's `ch` key (`CS_CHARACTERS` index), unless a disguise
/// overrides it (`CG_CharacterForClientinfo`).
pub(super) fn custom_player_character(
    session: &ClientGameSession,
    client: i32,
    powerups: i32,
) -> Option<&str> {
    if powerups & (1 << PW_OPS_DISGUISED) != 0 {
        return None;
    }
    let index = session.cgame.state.players.get(&client)?.character?;
    game_character(session, index)
}

/// Rank a player appears with: the spoofed `dr` rank while disguised (`PW_OPS_DISGUISED`).
const fn shown_rank(p: &PlayerInfo, powerups: i32) -> u8 {
    if powerups & (1 << PW_OPS_DISGUISED) != 0 {
        p.disguised_rank
    } else {
        p.rank
    }
}

/// `CG_Player`: the `.char` of a player / corpse (the team capsule when it has none), and the
/// team whose skin its held weapon wears.
pub(super) fn character_visual<'a>(
    view: &FrameView<'a>,
    e: &SyncedEntity<'_>,
    x: &mut VisualExtras,
) -> Option<(LiveVisualRef<'a>, Quat)> {
    let (session, ps, state) = (view.session, view.ps, e.state);
    let players = &session.cgame.state.players;
    let mut undressed = false;
    let (path, team, rank, powerups) = if e.e_type == ET_CORPSE {
        let s = state.map_or((0, 0), |s| (s.modelindex, s.modelindex2));
        let team = if s.0 % 4 == CgTeam::Axis as i32 {
            CgTeam::Axis
        } else {
            CgTeam::Allies
        };
        // `time2 == 1`: a Covert Ops took this corpse's uniform.
        undressed = state.is_some_and(|s| s.time2 == 1);
        // `BODY_CHARACTER` (`onFireStart`) indexes `CS_CHARACTERS`.
        let custom = state
            .filter(|s| (0..MAX_CHARACTERS).contains(&s.on_fire_start))
            .and_then(|s| game_character(session, s.on_fire_start));
        (custom.or_else(|| corpse_character(s.0, s.1)), team, 0, 0)
    } else if e.is_local {
        let team = match ps.persistant[PERS_TEAM] {
            1 => CgTeam::Axis,
            2 => CgTeam::Allies,
            _ => return None,
        };
        let class = ps.stats[STAT_PLAYER_CLASS].max(0) as usize;
        // `CG_CharacterForPlayerstate`: the predicted disguise powerups.
        let powerups = playerstate_powerup_bits(&ps.powerups);
        let rank = players
            .get(&ps.client_num)
            .map_or(0, |p| shown_rank(p, powerups));
        let path = custom_player_character(session, ps.client_num, powerups)
            .or_else(|| player_character(team, class, powerups));
        (path, team, rank, powerups)
    } else {
        let player = players.get(&e.num);
        let team = player.map_or(CgTeam::Free, |p| p.team);
        if team == CgTeam::Spectator {
            return None;
        }
        let class = player.map_or(0, |p| p.class as usize);
        let powerups = state.map_or(0, |s| s.powerups);
        let rank = player.map_or(0, |p| shown_rank(p, powerups));
        let path = custom_player_character(session, e.num, powerups)
            .or_else(|| player_character(team, class, powerups));
        (path, team, rank, powerups)
    };
    let held_weapon = if e.predicted() {
        ps.weapon
    } else {
        e.ent.map_or(0, |e| e.weapon)
    };
    x.character_team = Some(held_weapon_skin_team(team, held_weapon, powerups));
    Some(match path {
        Some(path) => (
            LiveVisualRef::Character {
                path: Cow::Borrowed(path),
                rank,
                undressed,
            },
            Quat::IDENTITY,
        ),
        None => {
            let yaw_only = glam::Vec3::new(0.0, e.angles_deg.y, 0.0);
            (LiveVisualRef::Player(team), model_rotation(yaw_only))
        }
    })
}

/// How a player riding a Native vehicle seat is drawn.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct VehicleSeatAnim {
    seated: bool,
    hide_personal_weapon: bool,
    locked_body_yaw: Option<f32>,
    /// Hull yaw of the vehicle (legs of sitting riders face roughly hull-forward).
    hull_yaw: Option<f32>,
    /// Mans a mounted MG (`SeatRole::Gunner`): stands at the gun like a W:ET tank gunner.
    mounted_mg: bool,
}

impl VehicleSeatAnim {
    fn for_seat(seat: Option<&etgold_physics::DynamicSeatSpec>, hull_yaw: f32) -> Self {
        let lock_body = seat.is_some_and(|s| {
            s.role == SeatRole::Driver
                || (s.role != SeatRole::Gunner
                    && !s.can_fire_personal_weapon
                    && !s.attached_to_turret)
        });
        Self {
            seated: true,
            hide_personal_weapon: seat.is_some_and(|s| !s.can_fire_personal_weapon),
            locked_body_yaw: lock_body.then_some(hull_yaw),
            hull_yaw: Some(hull_yaw),
            mounted_mg: seat.is_some_and(|s| s.role == SeatRole::Gunner),
        }
    }

    fn apply(self, anim: &mut CharacterAnimState) {
        anim.vehicle_seated = self.seated;
        anim.vehicle_hide_weapon = self.hide_personal_weapon;
        anim.vehicle_body_yaw = self.locked_body_yaw;
        anim.vehicle_hull_yaw = self.hull_yaw;
        anim.vehicle_mounted_mg = self.mounted_mg;
    }
}

/// Resolve how a player riding a Native vehicle is drawn (seated pose, hidden personal weapon,
/// locked body yaw, mounted-MG stance).
fn resolve_vehicle_seat_anim(
    session: &ClientGameSession,
    binding: Option<etgold_net::PlayerVehicleSeat>,
    predicted_local: bool,
) -> VehicleSeatAnim {
    if predicted_local && let Some(local) = session.cgame.prediction.seated_vehicle() {
        let seat = local.spec.seats.get(usize::from(local.seat_index));
        let mut anim = VehicleSeatAnim::for_seat(seat, local.state.hull_angles.y);
        // Unknown seat: keep the personal weapon hidden (matches the pre-seat-table behaviour).
        anim.hide_personal_weapon |= seat.is_none();
        return anim;
    }
    let Some(binding) = binding else {
        return VehicleSeatAnim::default();
    };
    let unresolved = VehicleSeatAnim {
        seated: true,
        ..VehicleSeatAnim::default()
    };
    let interp = session.cgame.interpolated_entities();
    let vehicle_ent = match interp.binary_search_by_key(&binding.vehicle_entity_num, |e| e.number) {
        Ok(idx) => interp.get(idx),
        Err(_) => interp
            .iter()
            .find(|e| e.number == binding.vehicle_entity_num),
    };
    let registry = &session.cgame.state.vehicle_defs;
    let Some((def_id, vehicle_move)) =
        vehicle_ent.and_then(|ent| interpolated_vehicle_move_with_registry(ent, registry))
    else {
        return unresolved;
    };
    let Some(spec) = registry.get_spec(def_id) else {
        return unresolved;
    };
    VehicleSeatAnim::for_seat(
        spec.seats.get(usize::from(binding.seat_index)),
        vehicle_move.hull_angles.y,
    )
}

/// Feeds a character rig its networked animation state, or the predicted playerstate for the
/// view body (`BG_PlayerStateToEntityState`).
pub(super) fn update_character_anim(
    anim: &mut CharacterAnimState,
    view: &FrameView<'_>,
    e: &SyncedEntity<'_>,
    team: i32,
) {
    let ps = view.ps;
    // Lean (`CG_PredictLean`): the predicted `ps->leanf` for the view body, ET:Legacy's
    // `STAT_PS_FLAGS` lean bits in `constantLight` for everyone else.
    let lean = if e.predicted() {
        LeanInput::Offset(ps.leanf)
    } else if view.legacy {
        LeanInput::Flags(e.state.map_or(0, |s| s.constant_light))
    } else {
        LeanInput::None
    };
    // With nobody to follow, a Native limbo camera still draws its own playerstate. A
    // followed teammate inherits the viewer's LIMBO bit and must keep their own animation.
    let flags = PmFlags::from_bits_truncate(ps.pm_flags as u32);
    let own_corpse =
        e.predicted() && flags.contains(PmFlags::LIMBO) && !flags.contains(PmFlags::FOLLOW);
    anim.set_presentation(team, e.e_type == ET_CORPSE || own_corpse, lean);
    let native_host =
        view.session.cgame.state.server_etgold_native
            || view.session.net.as_ref().is_some_and(|net| {
                net.config().profile == etgold_net::ProtocolProfile::EtGoldNative
            });
    anim.native_player = e.e_type == ET_PLAYER && native_host;
    anim.native_legacy_anims = native_host
        && view
            .session
            .cgame
            .state
            .server_fs_game
            .as_deref()
            .is_some_and(|game| game.eq_ignore_ascii_case("legacy"));
    let native = anim.native_player;
    let grounded = |ground| {
        ground != ENTITYNUM_NONE && !(native && ground == etgold_net::NATIVE_ENTITYNUM_NONE)
    };
    anim.corpse_anim_end = if e.e_type == ET_CORPSE && view.legacy {
        e.state.map_or(0, |s| s.effect1_time)
    } else {
        0
    };
    if e.predicted() {
        anim.set_entity_state(
            ps.legs_anim,
            ps.torso_anim,
            ps.viewangles,
            ps.movement_dir as f32,
            ps.e_flags,
            ps.weapon,
            ps.velocity,
        );
        anim.set_on_ground(Some(grounded(ps.ground_entity_num)));
        resolve_vehicle_seat_anim(
            view.session,
            etgold_net::decode_player_vehicle_seat(ps),
            true,
        )
        .apply(anim);
    } else if let Some(ent) = e.ent {
        resolve_vehicle_seat_anim(
            view.session,
            etgold_net::decode_entity_vehicle_seat(&ent.state),
            false,
        )
        .apply(anim);
        // When `next_snap` is temporarily absent for a `TR_INTERPOLATE` player, `ent.velocity`
        // drops to zero; fall back to the server's `pos.trDelta` velocity so travel lean and
        // locomotion speed do not snap to zero on a late snapshot.
        let velocity = if ent.velocity == glam::Vec3::ZERO
            && ent.state.pos.tr_type == TrajectoryType::Interpolate
            && ent.state.pos.tr_delta.is_finite()
        {
            ent.state.pos.tr_delta
        } else {
            ent.velocity
        };
        if ent.teleported {
            anim.reset_velocity_smoothing();
        }
        anim.set_entity_state(
            ent.state.legs_anim,
            ent.state.torso_anim,
            e.angles_deg,
            ent.state.angles2.y,
            ent.e_flags,
            ent.weapon,
            velocity,
        );
        // Only a live player's body has a meaningful ground entity (ragdoll landing).
        anim.set_on_ground(
            (e.e_type == ET_PLAYER).then_some(grounded(ent.state.ground_entity_num)),
        );
        if !e.is_local {
            anim.sample_remote_motion(view.cg_time_ms, e.origin);
        }
    }
}
