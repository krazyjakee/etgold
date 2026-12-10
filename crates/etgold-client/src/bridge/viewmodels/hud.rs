//! HUD vitals, match timers and feedback from `cg.snap->ps` (`cg_draw_hud.c`).

use etgold_cgame::bg_public::{EF_AAGUN_ACTIVE, EF_MG42_ACTIVE, EF_MOUNTEDTANK};
use etgold_cgame::{
    CGameState, GameStateKind, PlayerClass as CgClass, Team as CgTeam, TeamLandmineSupply,
    WeaponId, calculate_charge_fraction, class_recharge_time_ms, rank_for_xp, rank_title,
};
use etgold_net::{ENTITYNUM_NONE, PlayerState};

use super::ammo::player_ammo_value;
use super::{
    EF_PRONE_MOVING, PERS_TEAM, PMF_FOLLOW, SPRINT_TIME_MAX, STAT_HEALTH, STAT_MAX_HEALTH,
    STAT_PLAYER_CLASS, STAT_SPRINTTIME, STAT_XP, WEAPON_RAISING, ceil_secs, floor_secs, set_str,
    ui_class, ui_team,
};
use crate::render::viewmodel::mounted_tank_uses_browning;
use crate::ui::spectator::PERS_RESPAWNS_LEFT;
use crate::ui::{ActiveVote, HudViewModel, Team};

/// Whether `e_flags` indicates the player is firing a mounted weapon (MG42, tank MG, or AA gun).
#[must_use]
pub const fn is_mounted_gun(e_flags: i32) -> bool {
    e_flags & (EF_MG42_ACTIVE | EF_MOUNTEDTANK | EF_AAGUN_ACTIVE) != 0
}

/// HUD weapon display name for `ps` on `game`, overriding the handheld weapon when on a mounted
/// gun (`CG_DrawWeaponIcon` / `EF_MG42_ACTIVE` / `EF_MOUNTEDTANK` / `EF_AAGUN_ACTIVE`).
#[must_use]
pub fn hud_weapon_display_name_for(
    game: etgold_physics::GameProfile,
    ps: &PlayerState,
    team: CgTeam,
    tank_density: Option<i32>,
) -> &'static str {
    if ps.e_flags & EF_MOUNTEDTANK != 0 {
        if mounted_tank_uses_browning(tank_density, team as i32) {
            "Browning"
        } else {
            "MG42"
        }
    } else if ps.e_flags & (EF_MG42_ACTIVE | EF_AAGUN_ACTIVE) != 0 {
        "MG42"
    } else if let Some(w) = WeaponId::from_i32(ps.weapon).filter(|w| *w != WeaponId::None) {
        w.def().name
    } else if let Some(meta) = etgold_cgame::mod_weapon_metadata_for(game, ps.weapon) {
        meta.display_name
    } else {
        ""
    }
}

/// Writes `ps` vitals into `hud` with optional mounted-tank density and `ET_GAMEMANAGER`
/// team landmine supply.
pub fn apply_player_state_with_context(
    hud: &mut HudViewModel,
    ps: &PlayerState,
    state: &CGameState,
    server_time_ms: i32,
    tank_density: Option<i32>,
    landmines: Option<TeamLandmineSupply>,
) {
    let stat = |i: usize| ps.stats.get(i).copied().map_or(0, i32::from);
    let team = CgTeam::from_i32(ps.persistant.get(PERS_TEAM).copied().map_or(0, i32::from));
    let class = CgClass::from_i32(stat(STAT_PLAYER_CLASS)).unwrap_or_default();

    hud.health = stat(STAT_HEALTH);
    hud.max_health = stat(STAT_MAX_HEALTH).max(1);
    hud.stamina = (stat(STAT_SPRINTTIME) as f32 / SPRINT_TIME_MAX).clamp(0.0, 1.0);
    hud.team = ui_team(team);
    hud.player_class = ui_class(class);

    let weapon_name = hud_weapon_display_name_for(state.game_profile, ps, team, tank_density);
    set_str(&mut hud.weapon_name, weapon_name);
    let ammo = player_ammo_value(ps, state, landmines);
    hud.ammo_clip = ammo.ammo;
    hud.ammo_reserve = ammo.clips;
    hud.ammo_akimbo = ammo.akimbo;
    hud.weapon_heat = (ps.cur_weap_heat as f32 / 255.0).clamp(0.0, 1.0);

    // #299: the playerstate client (the followed player while spectating), with its team's
    // `CS_CHARGETIMES` (the `CS_SERVERINFO` times until it arrives).
    let local = state.players.get(&ps.client_num);
    let skill = local.map_or(0, |p| p.active_class_skill_level());
    let charge = match team {
        CgTeam::Axis | CgTeam::Allies => state
            .team_charge_times
            .map_or(state.match_info.charge_config, |t| {
                t[usize::from(team == CgTeam::Allies)]
            }),
        _ => state.match_info.charge_config,
    };
    let recharge_ms = class_recharge_time_ms(class, skill, &charge);
    hud.charge_fraction =
        calculate_charge_fraction(ps.class_weapon_time, server_time_ms, recharge_ms);

    hud.xp = stat(STAT_XP).max(0);
    hud.rank = local.map_or_else(|| rank_for_xp(hud.xp), |p| p.rank);
    set_str(&mut hud.rank_name, rank_title(team, hud.rank));
    hud.yaw_deg = ps.viewangles.y.rem_euclid(360.0);
}

/// Writes match timers and the active vote into the HUD.
pub fn apply_match_state(hud: &mut HudViewModel, state: &CGameState, server_time_ms: i32) {
    let info = &state.match_info;
    hud.reinforce_secs = match hud.team {
        Team::Axis => ceil_secs(info.axis_respawn_remaining_ms(server_time_ms)),
        Team::Allies => ceil_secs(info.allies_respawn_remaining_ms(server_time_ms)),
        Team::Spectator => 0,
    };
    hud.round_time_secs = floor_secs(server_time_ms - info.level_start_time_ms);
    hud.round_limit_secs = (info.time_limit_min.max(0.0) * 60.0).round() as u32;

    let vote = state
        .active_vote
        .as_ref()
        .filter(|v| v.is_active(server_time_ms));
    match (vote, &mut hud.active_vote) {
        (None, slot) => *slot = None,
        // Same vote: refresh in place, keeping the local ballot (no per-frame clone).
        (Some(v), Some(current)) if current.description == v.vote_string => {
            current.yes_votes = v.yes_votes.max(0).unsigned_abs();
            current.no_votes = v.no_votes.max(0).unsigned_abs();
            current.time_left_secs = v.remaining_ms(server_time_ms).max(0) as f32 / 1000.0;
        }
        (Some(v), slot) => {
            *slot = Some(ActiveVote {
                description: v.vote_string.clone(),
                yes_votes: v.yes_votes.max(0).unsigned_abs(),
                no_votes: v.no_votes.max(0).unsigned_abs(),
                time_left_secs: v.remaining_ms(server_time_ms).max(0) as f32 / 1000.0,
                local_voted: None,
            });
        }
    }
}

/// Writes speed, spread, warmup, timers and lives (`cg.snap->ps`, `CS_WARMUP`).
pub fn apply_feedback_state(
    hud: &mut HudViewModel,
    ps: &PlayerState,
    predicted: &PlayerState,
    state: &CGameState,
    server_time_ms: i32,
) {
    let fb = &mut hud.feedback;
    let info = &state.match_info;
    fb.free_spectating = ps.persistant.get(PERS_TEAM).copied().map_or(0, i32::from) == 3
        && ps.pm_flags & PMF_FOLLOW == 0;
    fb.aim_spread = (ps.aim_spread_scale as f32 / 255.0).clamp(0.0, 1.0);
    fb.airborne = predicted.ground_entity_num == ENTITYNUM_NONE;
    let e_flags = ps.e_flags | predicted.e_flags;
    let mortar_aiming = matches!(
        WeaponId::from_i32(predicted.weapon),
        Some(WeaponId::MortarSet | WeaponId::Mortar2Set)
    ) && predicted.weaponstate != WEAPON_RAISING;
    fb.crosshair_suppressed =
        (e_flags & EF_PRONE_MOVING != 0) || (!is_mounted_gun(e_flags) && mortar_aiming);
    fb.speed_ups = predicted.velocity.length();
    fb.playing = info.game_state == GameStateKind::Playing;
    fb.warmup = matches!(
        info.game_state,
        GameStateKind::Warmup | GameStateKind::WarmupCountdown | GameStateKind::WaitingForPlayers
    );
    fb.waiting_for_players = info.game_state == GameStateKind::WaitingForPlayers;
    fb.warmup_countdown_secs = (info.game_state == GameStateKind::WarmupCountdown
        && info.warmup_end_time_ms > server_time_ms)
        .then(|| ceil_secs(info.warmup_end_time_ms - server_time_ms));
    fb.level_elapsed_ms = server_time_ms - info.level_start_time_ms;
    fb.time_limit_ms = (info.time_limit_min.max(0.0) * 60_000.0).round() as i32;
    let (enemy_ms, own_period, enemy_period) = match hud.team {
        Team::Axis => (
            info.allies_respawn_remaining_ms(server_time_ms),
            info.axis_reinforce_interval_ms,
            info.allies_reinforce_interval_ms,
        ),
        _ => (
            info.axis_respawn_remaining_ms(server_time_ms),
            info.allies_reinforce_interval_ms,
            info.axis_reinforce_interval_ms,
        ),
    };
    fb.enemy_reinforce_secs = ceil_secs(enemy_ms);
    fb.own_limbo_secs = floor_secs(own_period);
    fb.enemy_limbo_secs = floor_secs(enemy_period);
    // `CG_DrawLivesLeft`: read `cg.snap->ps.persistant[PERS_RESPAWNS_LEFT]` (`-1` = unlimited)
    // and only show during active non-LMS gameplay (warmup / pre-spawn leaves it at `0`).
    fb.lives_left = if fb.playing && info.gametype != etgold_cgame::objectives::GT_WOLF_LMS {
        ps.persistant
            .get(PERS_RESPAWNS_LEFT)
            .copied()
            .map(i32::from)
            .filter(|l| *l >= 0)
    } else {
        None
    };
}
