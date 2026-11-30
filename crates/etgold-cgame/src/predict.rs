//! Client-side movement prediction (`CG_PredictPlayerState`), 64-slot `UserCmd` replay
//! (`CMD_BACKUP = 64`), and `cg_errordecay` smoothing.
//!
//! Converts `etgold_net::PlayerState` ↔ `etgold_physics::PmovePlayerState` (movement, events,
//! weapon state), replays all unacknowledged `UserCmd` frames through `etgold_physics::pmove`
//! against `&ClipMap` + dynamic entity colliders, and decays reconciliation errors over `100ms`
//! (snapping immediately on `EF_TELEPORT_BIT` or errors `> 128` Quake units).
//!
//! ET:Legacy parity features:
//! - per-command `pmoveExt_t` history (`oldpmext[]`, bug #166) so replays start from the same
//!   jump / prone / heat state the first prediction saw, carried forward across the replay;
//! - mounted MG42 / AA gun / tank MG view limits (`pmext->harc`, `varc`, `centerangles`) read
//!   from the mounted entity before every command;
//! - `CG_AdjustPositionForMover` for the predicted player (lifts, tanks) — movers collide at the
//!   snapshot time and the result is carried along to `cg.time`;
//! - `cg_optimizePrediction` (`backupStates` + [`prediction_ok`]), `cg_nopredict`, and
//!   `cg_showmiss` diagnostics, configured through [`PredictionConfig`];
//! - `CG_TouchTriggerPrediction` via [`touch_trigger_prediction`].

use std::sync::Arc;

use etgold_net::{
    CMD_BACKUP, CMD_MASK, EntityState, MAX_PS_EVENTS, PlayerState, UserCmd, angle2short,
    short2angle,
};
use etgold_physics::{
    Buttons, ClipMap, CompositeWorld, DynamicEntityCollider, EntityFlags, ForcedWeaponSelect,
    GameProfile, HOLDBREATHTIME, MAX_PERSISTANT, MAX_SPRINT_TIME, MAX_STATS, MAX_WEAPONS,
    PM_JUMP_DELAY, PmFlags, PmType, PmoveConfig, PmoveExt, PmoveInput, PmovePlayerState,
    STAND_MAXS, STAND_MINS, STAND_VIEWHEIGHT, STAT_AIRLEFT, STAT_HEALTH, STAT_SPRINTTIME, WButtons,
    WP_NUM_WEAPONS, pmove, pmove_final_time, weapon_has_type,
};
use glam::Vec3;
use tracing::info;

use crate::interp::{
    EF_TELEPORT_BIT, ENTITYNUM_MAX_NORMAL, ET_MOVER, InterpolatedEntity, SOLID_BMODEL,
    adjust_position_for_mover_num, carry_point_with_mover, entity_angles_at, entity_transform_at,
    interpolate_player_state, is_prediction_solid,
};
use crate::splines::SplinePaths;

/// Default prediction error decay window in milliseconds (`cg_errordecay = 100`).
pub const DEFAULT_ERROR_DECAY_MS: i32 = 100;

/// Prediction error threshold (Quake units) above which the client snaps immediately instead of
/// smoothing (`> 128.0` units, e.g. server teleports or respawn warps).
pub const MAX_PREDICT_ERROR_UNITS: f32 = 128.0;

/// Minimum reconciliation mismatch (Quake units) below which tiny float noise is ignored.
pub const MIN_PREDICT_ERROR_UNITS: f32 = 0.1;

/// Saved predicted states for `cg_optimizePrediction` (`MAX_BACKUP_STATES = CMD_BACKUP + 2`).
pub const MAX_BACKUP_STATES: usize = CMD_BACKUP + 2;

/// `stats[STAT_ANTIWARP_DELAY]`, ignored by [`prediction_ok`].
const STAT_ANTIWARP_DELAY: usize = 9;

/// `WEAPON_TYPE_MELEE`.
const WEAPON_TYPE_MELEE: i32 = 1;

/// `entityType_t::ET_OID_TRIGGER`.
pub const ET_OID_TRIGGER: i32 = 12;
/// `entityType_t::ET_CONSTRUCTIBLE`.
pub const ET_CONSTRUCTIBLE: i32 = 33;

/// `cg_showmiss` bit: report prediction misses, errors and resets.
pub const SHOWMISS_ERRORS: i32 = 1;
/// `cg_showmiss` bit: report predicted / played-back command counts per frame.
pub const SHOWMISS_COUNTS: i32 = 2;
/// `cg_showmiss` bit: trace `[cmd serverTime : cg.time]` per frame.
pub const SHOWMISS_TIMES: i32 = 4;
/// `cg_showmiss` bit: detail which `CG_PredictionOk` check failed.
pub const SHOWMISS_DETAIL: i32 = 8;

/// Human-readable [`prediction_ok`] codes (`predictionStrings[]`).
pub const PREDICTION_STRINGS: [&str; 28] = [
    "OK",
    "PM TYPE FLAGS TIME",
    "origin",
    "velocity",
    "eFlags",
    "weapon time",
    "groundEntityNum",
    "--",
    "speed || delta_angles",
    "anim || timer",
    "--",
    "eventSequence",
    "events || eventParms",
    "externalEvent",
    "clientNum",
    "weapon || weaponState",
    "viewangles",
    "viewheight",
    "damage event ...",
    "stats",
    "persistant",
    "powerups",
    "ammo",
    "viewlocked",
    "onFireStart",
    "--",
    "--",
    "grenadeTimeLeft",
];

/// Prediction cvars (`cg_optimizePrediction`, `cg_nopredict`, `cg_showmiss`), set by callers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PredictionConfig {
    /// `cg_optimizePrediction`: reuse saved states and only predict new commands. ET:Legacy
    /// only: vanilla 2.60b `cg_predict.c` has no such cvar (its `CG_PredictionOk` is never
    /// called) and replays every command from the snapshot, so a server state within the
    /// 0.1-unit tolerance always replaces the client's own.
    pub optimize_prediction: bool,
    /// `cg_nopredict`: show the snapshot state with the latest command's view angles.
    pub no_predict: bool,
    /// `cg_showmiss` bitmask ([`SHOWMISS_ERRORS`] ...); messages go to `tracing` and
    /// [`PredictionStats::messages`].
    pub show_miss: i32,
    /// `cg.demoPlayback`: demo playback just copies the moves (interpolated snapshot
    /// playerstates, like following).
    pub demo_playback: bool,
}

/// Per-pass diagnostics (`numPredicted`, `numPlayedBack`, `cg_showmiss` output).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PredictionStats {
    /// Commands simulated with `Pmove` on the last pass.
    pub num_predicted: usize,
    /// Commands restored from `backupStates` on the last pass.
    pub num_played_back: usize,
    /// Last non-zero [`prediction_ok`] code that forced a full predict (`0` if none).
    pub last_mismatch: i32,
    /// The last pass could not replay from the snapshot: the commands right after its
    /// `commandTime` already left the `CMD_BACKUP` ring ("exceeded PACKET_BACKUP on commands",
    /// e.g. while a map change stalls the snapshots). Like ET:Legacy (and vanilla, which
    /// comments the freeze out), prediction still runs from the oldest buffered command.
    pub exceeded_cmd_backup: bool,
    /// `cg_showmiss` messages produced by the last pass.
    pub messages: Vec<String>,
}

/// Inputs describing the frame being predicted.
#[derive(Debug, Clone, Copy)]
pub struct PredictionFrame<'a> {
    /// `cg.physicsTime`: server time of the snapshot the authoritative state came from.
    pub physics_time: i32,
    /// `cg.time`.
    pub cg_time: i32,
    /// Snapshot entities; brush models are used for collision at `physics_time` and for
    /// `CG_AdjustPositionForMover`.
    pub entities: &'a [EntityState],
}

/// Convert a wire `playerState_t.pm_type` integer into [`PmType`].
#[must_use]
pub const fn net_pm_type_to_physics(pm_type: i32) -> PmType {
    match pm_type {
        1 => PmType::Noclip,
        2 => PmType::Spectator,
        3 => PmType::Dead,
        4 => PmType::Freeze,
        5 => PmType::Intermission,
        _ => PmType::Normal,
    }
}

/// Convert a [`PmType`] back into its Protocol 84 wire `pm_type` integer.
#[must_use]
pub const fn physics_pm_type_to_net(pm_type: PmType) -> i32 {
    match pm_type {
        PmType::Normal => 0,
        PmType::Noclip => 1,
        PmType::Spectator => 2,
        PmType::Dead => 3,
        PmType::Freeze => 4,
        PmType::Intermission => 5,
    }
}

fn delta_angles_of(ps: &PlayerState) -> Vec3 {
    Vec3::new(
        short2angle(ps.delta_angles[0] as i16),
        short2angle(ps.delta_angles[1] as i16),
        short2angle(ps.delta_angles[2] as i16),
    )
}

const DEFAULT_RUN_SPEED_SCALE: f32 = 0.8;
const DEFAULT_SPRINT_SPEED_SCALE: f32 = 1.1;
const DEFAULT_CROUCH_SPEED_SCALE: f32 = 0.25;
const DEFAULT_FRICTION: f32 = 1.0;
const DEFAULT_CROUCH_MAX_Z: f32 = 24.0;
const DEFAULT_STAND_VIEW_HEIGHT: f32 = 40.0;
const DEFAULT_CROUCH_VIEW_HEIGHT: f32 = 16.0;
const DEFAULT_DEAD_VIEW_HEIGHT: f32 = -16.0;

/// Convert a networked [`etgold_net::PlayerState`] into an [`etgold_physics::PmovePlayerState`].
///
/// Non-networked state (`pmoveExt_t`, water level, previous command) starts at defaults; the
/// predictor restores [`PmovePlayerState::ext`] from its per-command history.
#[must_use]
pub fn player_state_to_pmove(ps: &PlayerState) -> PmovePlayerState {
    let mut stats = [0_i32; MAX_STATS];
    for (dst, &src) in stats.iter_mut().zip(ps.stats.iter()) {
        *dst = i32::from(src);
    }
    let mut persistant = [0_i32; MAX_PERSISTANT];
    for (dst, &src) in persistant.iter_mut().zip(ps.persistant.iter()) {
        *dst = i32::from(src);
    }
    let mut ammo = [0_i32; MAX_WEAPONS];
    let mut ammoclip = [0_i32; MAX_WEAPONS];
    for (dst, &src) in ammo.iter_mut().zip(ps.ammo.iter()) {
        *dst = i32::from(src);
    }
    for (dst, &src) in ammoclip.iter_mut().zip(ps.ammoclip.iter()) {
        *dst = i32::from(src);
    }

    let unset_bounds = ps.mins == Vec3::ZERO && ps.maxs == Vec3::ZERO;
    let mins = if unset_bounds { STAND_MINS } else { ps.mins };
    // `ps->maxs` is the server's standing (or death) box; the active `pm->maxs` of a living
    // player follows the stance (`PM_CheckProne` / `PM_CheckDuck` recompute it every slice, but
    // `PM_UpdateViewAngles` traces with the previous box before that).
    let ps_maxs = if unset_bounds { STAND_MAXS } else { ps.maxs };
    let mut maxs = ps_maxs;
    // Networked stance parameters; synthetic states that never carried them get spawn values.
    let unset_scales = ps.run_speed_scale == 0.0
        && ps.sprint_speed_scale == 0.0
        && ps.crouch_speed_scale == 0.0
        && ps.friction == 0.0;
    let (run_speed_scale, sprint_speed_scale, crouch_speed_scale, friction) = if unset_scales {
        (
            DEFAULT_RUN_SPEED_SCALE,
            DEFAULT_SPRINT_SPEED_SCALE,
            DEFAULT_CROUCH_SPEED_SCALE,
            DEFAULT_FRICTION,
        )
    } else {
        (
            ps.run_speed_scale,
            ps.sprint_speed_scale,
            ps.crouch_speed_scale,
            ps.friction,
        )
    };
    let unset_heights = ps.crouch_max_z == 0.0
        && ps.stand_view_height == 0.0
        && ps.crouch_view_height == 0.0
        && ps.dead_view_height == 0.0;
    let (crouch_max_z, stand_view_height, crouch_view_height, dead_view_height) = if unset_heights {
        (
            DEFAULT_CROUCH_MAX_Z,
            DEFAULT_STAND_VIEW_HEIGHT,
            DEFAULT_CROUCH_VIEW_HEIGHT,
            DEFAULT_DEAD_VIEW_HEIGHT,
        )
    } else {
        (
            ps.crouch_max_z,
            ps.stand_view_height,
            ps.crouch_view_height,
            ps.dead_view_height,
        )
    };
    if ps.pm_type == 0 {
        if ps.e_flags as u32 & EntityFlags::PRONE.bits() != 0 {
            maxs.z = 16.0;
        } else if ps.pm_flags as u32 & PmFlags::DUCKED.bits() != 0 {
            maxs.z = crouch_max_z;
        }
    }
    let view_height = if ps.viewheight == 0 && unset_bounds {
        STAND_VIEWHEIGHT
    } else {
        ps.viewheight
    };

    let mut events = [0_i32; MAX_PS_EVENTS];
    let mut event_parms = [0_i32; MAX_PS_EVENTS];
    events.copy_from_slice(&ps.events[..MAX_PS_EVENTS]);
    event_parms.copy_from_slice(&ps.event_parms[..MAX_PS_EVENTS]);

    PmovePlayerState {
        origin: ps.origin,
        velocity: ps.velocity,
        view_angles: ps.viewangles,
        mins,
        maxs,
        view_height,
        pm_type: net_pm_type_to_physics(ps.pm_type),
        // Retain every reference `PMF_*` / `EF_*` bit (including any not modelled locally) so a
        // predict/apply round-trip never drops server-owned flags.
        pm_flags: PmFlags::from_bits_retain(ps.pm_flags as u32),
        pm_time: ps.pm_time,
        command_time: ps.command_time,
        ground_entity_num: ps.ground_entity_num,
        water_level: 0,
        water_type: 0,
        sprint_time: stats[STAT_SPRINTTIME],
        sprinting: false,
        eflags: EntityFlags::from_bits_retain(ps.e_flags as u32),
        leanf: ps.leanf,
        stats,
        // `ps.speed == 0` (immobilized) and `ps.gravity == 0` (`g_gravity 0`) are real server
        // values; only synthetic states without a player box get spawn defaults.
        speed: if unset_bounds && ps.speed <= 0 {
            320
        } else {
            ps.speed
        },
        gravity: if unset_bounds && ps.gravity == 0 {
            800
        } else {
            ps.gravity
        },
        powerups: ps.powerups,
        delta_angles: delta_angles_of(ps),
        old_buttons: Buttons::empty(),
        old_wbuttons: WButtons::empty(),
        bob_cycle: ps.bob_cycle,
        movement_dir: ps.movement_dir,
        event_sequence: ps.event_sequence,
        events,
        event_parms,
        weapon: ps.weapon,
        weaponstate: ps.weaponstate,
        next_weapon: ps.next_weapon,
        weapon_time: ps.weapon_time,
        weapon_delay: ps.weapon_delay,
        grenade_time_left: ps.grenade_time_left,
        weap_anim: ps.weap_anim,
        weapons: ps.weapons,
        ammo,
        ammoclip,
        aim_spread_scale: ps.aim_spread_scale,
        // `aimSpreadScaleFloat` is not networked; resume from the integer value.
        aim_spread_scale_float: ps.aim_spread_scale as f32,
        cur_weap_heat: ps.cur_weap_heat,
        viewlocked: ps.viewlocked,
        class_weapon_time: ps.class_weapon_time,
        last_fire_time: 0,
        persistant,
        old_cmd: None,
        ext: PmoveExt::default(),
        run_speed_scale,
        sprint_speed_scale,
        crouch_speed_scale,
        friction,
        crouch_max_z,
        stand_view_height,
        crouch_view_height,
        dead_view_height,
        stand_maxs_z: ps_maxs.z,
        jump_time: 0,
        sprint_exert_time: 0,
        forced_weapon_select: None,
    }
}

/// `Q_atoi` / `atoi`: leading optional sign and digits, `0` otherwise.
fn atoi(s: &str) -> i32 {
    let s = s.trim_start();
    let (neg, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let mut v: i64 = 0;
    for b in digits.bytes().take_while(u8::is_ascii_digit) {
        v = (v * 10 + i64::from(b - b'0')).min(i64::from(i32::MAX));
    }
    (if neg { -v } else { v }) as i32
}

/// `ANGLE2SHORT(angle)` as stored in the unsigned 16-bit `playerState_t.delta_angles` netfield.
#[inline]
fn delta_angle_to_wire(angle: f32) -> i32 {
    i32::from(angle2short(angle) as u16)
}

#[inline]
fn clamp_i16(v: i32) -> i16 {
    v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

/// Write simulated [`PmovePlayerState`] fields back into a [`PlayerState`].
pub fn apply_pmove_to_player_state(pm: &PmovePlayerState, ps: &mut PlayerState) {
    ps.origin = pm.origin;
    ps.velocity = pm.velocity;
    ps.viewangles = pm.view_angles;
    ps.mins = pm.mins;
    // `ps->maxs` stays the game's standing / death box: the stance box (`PM_CheckDuck` /
    // `PM_CheckProne`) only lives in `pm->maxs`.
    ps.maxs = Vec3::new(pm.maxs.x, pm.maxs.y, pm.stand_maxs_z);
    ps.viewheight = pm.view_height;
    ps.pm_type = physics_pm_type_to_net(pm.pm_type);
    ps.pm_flags = pm.pm_flags.bits() as i32;
    ps.pm_time = pm.pm_time;
    ps.command_time = pm.command_time;
    ps.ground_entity_num = pm.ground_entity_num;
    ps.leanf = pm.leanf;
    ps.speed = pm.speed;
    ps.gravity = pm.gravity;
    ps.e_flags = pm.eflags.bits() as i32;

    // Only rewrite `delta_angles` when pmove changed them (recoil / mover yaw), keeping the
    // server's exact wire encoding otherwise. The wire field is an unsigned 16-bit value
    // (`0..=65535`), so `ANGLE2SHORT` must not sign-extend.
    if pm.delta_angles != delta_angles_of(ps) {
        for (dst, angle) in ps.delta_angles.iter_mut().zip(pm.delta_angles.to_array()) {
            *dst = delta_angle_to_wire(angle);
        }
    }

    ps.bob_cycle = pm.bob_cycle;
    ps.movement_dir = pm.movement_dir;
    ps.event_sequence = pm.event_sequence;
    ps.events[..MAX_PS_EVENTS].copy_from_slice(&pm.events);
    ps.event_parms[..MAX_PS_EVENTS].copy_from_slice(&pm.event_parms);

    ps.weapon = pm.weapon;
    ps.weaponstate = pm.weaponstate;
    ps.next_weapon = pm.next_weapon;
    ps.weapon_time = pm.weapon_time;
    ps.weapon_delay = pm.weapon_delay;
    ps.grenade_time_left = pm.grenade_time_left;
    ps.weap_anim = pm.weap_anim;
    ps.weapons = pm.weapons;
    for (dst, &src) in ps.ammo.iter_mut().zip(pm.ammo.iter()) {
        *dst = clamp_i16(src);
    }
    for (dst, &src) in ps.ammoclip.iter_mut().zip(pm.ammoclip.iter()) {
        *dst = clamp_i16(src);
    }
    ps.aim_spread_scale = pm.aim_spread_scale;
    ps.cur_weap_heat = pm.cur_weap_heat;
    ps.viewlocked = pm.viewlocked;
    ps.class_weapon_time = pm.class_weapon_time;

    for (dst, &src) in ps.stats.iter_mut().zip(pm.stats.iter()) {
        *dst = clamp_i16(src);
    }
    ps.stats[STAT_SPRINTTIME] = clamp_i16(pm.sprint_time);
}

/// Convert a wire [`UserCmd`] into an [`etgold_physics::PmoveInput`].
#[must_use]
pub fn usercmd_to_pmove_input(cmd: &UserCmd) -> PmoveInput {
    PmoveInput {
        server_time: cmd.server_time,
        buttons: Buttons::from_bits_truncate(u32::from(cmd.buttons)),
        wbuttons: WButtons::from_bits_truncate(u32::from(cmd.wbuttons)),
        forward_move: cmd.forward_move,
        right_move: cmd.right_move,
        up_move: cmd.up_move,
        angles: Vec3::new(
            short2angle(cmd.angles[0] as i16),
            short2angle(cmd.angles[1] as i16),
            short2angle(cmd.angles[2] as i16),
        ),
        weapon: i32::from(cmd.weapon),
        double_tap: i32::from(cmd.double_tap),
    }
}

/// Convert a [`PmoveInput`] into a quantized wire [`UserCmd`] (useful for client input sampling
/// and deterministic tests). `weapon` overrides [`PmoveInput::weapon`].
#[must_use]
pub fn pmove_input_to_usercmd(input: &PmoveInput, weapon: u8) -> UserCmd {
    let mut cmd = UserCmd {
        server_time: input.server_time,
        buttons: (input.buttons.bits() & 0xff) as u8,
        wbuttons: (input.wbuttons.bits() & 0xff) as u8,
        weapon,
        flags: 0,
        angles: [0; 3],
        forward_move: input.forward_move,
        right_move: input.right_move,
        up_move: input.up_move,
        double_tap: input.double_tap.clamp(0, 255) as u8,
        ident_client: 0,
    };
    cmd.set_view_angles(input.angles.x, input.angles.y, input.angles.z);
    cmd
}

/// Compare a snapshot playerstate with a saved prediction (`CG_PredictionOk`).
///
/// Returns `0` when the saved state can be reused, otherwise the reference's mismatch code
/// (see [`PREDICTION_STRINGS`]).
#[must_use]
pub fn prediction_ok(ps1: &PlayerState, ps2: &PlayerState) -> i32 {
    prediction_ok_inner(ps1, ps2, false, false)
}

#[allow(clippy::too_many_lines)]
fn prediction_ok_inner(
    ps1: &PlayerState,
    ps2: &PlayerState,
    ignore_anims: bool,
    ignore_stamina: bool,
) -> i32 {
    if ps2.pm_type != ps1.pm_type || ps2.pm_flags != ps1.pm_flags || ps2.pm_time != ps1.pm_time {
        return 1;
    }
    if (ps2.origin - ps1.origin).length_squared() > 0.01 {
        return 2;
    }
    if (ps2.velocity - ps1.velocity).length_squared() > 0.01 {
        return 3;
    }
    if ps2.e_flags != ps1.e_flags {
        return 4;
    }
    if ps2.weapon_time != ps1.weapon_time {
        return 5;
    }
    if ps2.ground_entity_num != ps1.ground_entity_num {
        return 6;
    }
    if ps2.speed != ps1.speed || ps2.delta_angles != ps1.delta_angles {
        return 8;
    }
    if !ignore_anims
        && (ps2.legs_timer != ps1.legs_timer
            || ps2.legs_anim != ps1.legs_anim
            || ps2.torso_timer != ps1.torso_timer
            || ps2.torso_anim != ps1.torso_anim)
    {
        return 9;
    }
    if (ps2.event_sequence ^ ps1.event_sequence) & 0xff != 0 {
        return 11;
    }
    if ps2.events != ps1.events || ps2.event_parms != ps1.event_parms {
        return 12;
    }
    if ps2.client_num != ps1.client_num {
        return 14;
    }
    if ps2.weapon != ps1.weapon || ps2.weaponstate != ps1.weaponstate {
        return 15;
    }
    if (ps2.viewangles - ps1.viewangles).abs().max_element() > 1.0 {
        return 16;
    }
    if ps2.viewheight != ps1.viewheight {
        return 17;
    }
    if ps2.damage_event != ps1.damage_event
        || ps2.damage_yaw != ps1.damage_yaw
        || ps2.damage_pitch != ps1.damage_pitch
        || ps2.damage_count != ps1.damage_count
    {
        return 18;
    }
    if ps2
        .stats
        .iter()
        .zip(ps1.stats.iter())
        .enumerate()
        .any(|(i, (a, b))| {
            a != b
                && i != STAT_ANTIWARP_DELAY
                && !(ignore_stamina && (i == STAT_SPRINTTIME || i == STAT_AIRLEFT))
        })
    {
        return 19;
    }
    if ps2.persistant != ps1.persistant {
        return 20;
    }
    if ps2.powerups != ps1.powerups {
        return 21;
    }
    let ammo_differs = ps2
        .ammo
        .iter()
        .zip(ps1.ammo.iter())
        .zip(ps2.ammoclip.iter().zip(ps1.ammoclip.iter()))
        .enumerate()
        .any(|(i, ((a2, a1), (c2, c1)))| {
            (a2 != a1 || c2 != c1)
                && i < WP_NUM_WEAPONS
                && !weapon_has_type(i as i32, WEAPON_TYPE_MELEE)
        });
    if ammo_differs {
        return 22;
    }
    if ps1.viewlocked != ps2.viewlocked || ps1.viewlocked_ent_num != ps2.viewlocked_ent_num {
        return 23;
    }
    if ps1.on_fire_start != ps2.on_fire_start {
        return 24;
    }
    if ps1.grenade_time_left != ps2.grenade_time_left {
        return 27;
    }
    0
}

/// [`prediction_ok`] for a state saved by `cg_optimizePrediction`.
///
/// `etgold_physics::pmove` does not run the animation scripts (`BG_AnimScriptAnimation`), so a
/// saved prediction keeps the legs / torso anims and timers of the snapshot it started from;
/// the reference's code `9` would then fail on every animation transition. Those fields are
/// ignored when comparing.
///
/// On vanilla `etmain` the stamina and breath slots are prediction-only (the server never sends
/// them), so they are ignored too.
fn saved_prediction_ok(snap: &PlayerState, saved: &PlayerState, game: GameProfile) -> i32 {
    prediction_ok_inner(snap, saved, true, !game.is_legacy())
}

/// A trigger volume considered by [`touch_trigger_prediction`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TriggerVolume {
    /// Entity number.
    pub entity_num: i32,
    /// `entityType_t`.
    pub e_type: i32,
    /// World-space bounds minimum (model bounds + lerp origin).
    pub mins: Vec3,
    /// World-space bounds maximum.
    pub maxs: Vec3,
    /// `ET_CONSTRUCTIBLE` already built (`aiState`); skipped.
    pub constructed: bool,
}

/// Whether `ps` is eligible to touch objective / constructible triggers
/// (`CG_TouchTriggerPrediction`).
#[inline]
pub(crate) fn can_touch_triggers(ps: &PlayerState) -> bool {
    if ps.stats[STAT_HEALTH] <= 0 {
        return false;
    }
    let spectator =
        ps.pm_type == 2 || PmFlags::from_bits_retain(ps.pm_flags as u32).contains(PmFlags::LIMBO);
    ps.pm_type == 0 || spectator
}

/// Whether a player box `(pmins, pmaxs)` touches `trigger` expanded by 48 units
/// (`BG_BBoxCollision`).
#[inline]
pub(crate) fn trigger_volume_touched(pmins: Vec3, pmaxs: Vec3, trigger: &TriggerVolume) -> bool {
    if trigger.e_type != ET_OID_TRIGGER
        && !(trigger.e_type == ET_CONSTRUCTIBLE && !trigger.constructed)
    {
        return false;
    }
    let mins = trigger.mins - Vec3::splat(48.0);
    let maxs = trigger.maxs + Vec3::splat(48.0);
    // `BG_BBoxCollision`.
    pmins.cmple(maxs).all() && pmaxs.cmpge(mins).all()
}

/// Predicted trigger contacts (`CG_TouchTriggerPrediction`): objective / constructible trigger
/// volumes (expanded by 48 units) overlapping the predicted player box.
///
/// Returns the touched trigger entity numbers. Dead players and non-normal, non-spectator
/// movement modes touch nothing.
#[must_use]
pub fn touch_trigger_prediction(ps: &PlayerState, triggers: &[TriggerVolume]) -> Vec<i32> {
    if !can_touch_triggers(ps) {
        return Vec::new();
    }

    let pmins = ps.origin + ps.mins;
    let pmaxs = ps.origin + ps.maxs;
    triggers
        .iter()
        .filter(|t| trigger_volume_touched(pmins, pmaxs, t))
        .map(|t| t.entity_num)
        .collect()
}

/// One `cg_optimizePrediction` saved state (`cg.backupStates[]`).
#[derive(Debug, Clone)]
struct BackupState {
    ps: PlayerState,
    pm: PmovePlayerState,
}

/// World-space `(origin, angles_deg)` pose of a moving brush entity (id Tech 3 Z-up).
pub type MoverPose = (Vec3, Vec3);

/// Client-side movement predictor with a 64-slot `UserCmd` ring buffer (`CMD_BACKUP = 64`),
/// authoritative snapshot reconciliation, and `cg_errordecay` smoothing.
#[derive(Debug, Clone)]
pub struct PredictionState {
    cmd_buffer: [UserCmd; CMD_BACKUP],
    /// `oldpmext[]`: `pmoveExt_t` as it was just before each buffered command first ran.
    ext_history: Box<[PmoveExt; CMD_BACKUP]>,
    ext_captured_cmd: i32,
    latest_ext: PmoveExt,
    cmd_number: i32,
    predicted_ps: PlayerState,
    predicted_pmove: PmovePlayerState,
    predicted_error: Vec3,
    predicted_error_time: i32,
    /// Raw reconciliation shift measured by the latest prediction pass (`old - new` at the
    /// previous prediction's command time; zero when no error was measured). Lets render-side
    /// sub-tick interpolation move its cached previous-tick origin onto the corrected chain.
    frame_correction: Vec3,
    /// `(mover_num, render_origin, render_angles)` used to carry the predicted player at the end
    /// of the previous prediction pass. Keeps error measurement and sub-tick interpolation
    /// aligned across snapshot promotions, spline node transitions, and sub-ms render steps.
    last_mover_pose: Option<(i32, Vec3, Vec3)>,
    /// Frame-to-frame `(prev_pose, curr_pose)` of the mover the player rode on both the previous
    /// and current prediction passes, for [`Self::take_frame_mover_step`].
    frame_mover_step: Option<(MoverPose, MoverPose)>,
    /// Smoothing decay window in milliseconds (`cg_errordecay`, default `100`).
    pub error_decay_ms: i32,
    /// Magnitude (Quake units) of the latest server-vs-client prediction error (for netgraph).
    pub last_prediction_error: f32,
    /// Physics configuration (`pmove_fixed`, `pmove_msec`, gravity, etc.).
    pub pmove_config: PmoveConfig,
    /// Prediction cvars (`cg_optimizePrediction`, `cg_nopredict`, `cg_showmiss`).
    pub config: PredictionConfig,
    /// Diagnostics of the latest prediction pass.
    pub stats: PredictionStats,
    last_snapshot_eflags: i32,
    last_replayed_count: usize,
    last_cg_time: i32,
    // `cg_optimizePrediction` state.
    backup_states: Vec<Option<BackupState>>,
    backup_state_top: usize,
    backup_state_tail: usize,
    last_predicted_command: i32,
    last_physics_time: i32,
    valid: bool,
    // Reusable scratch buffer and per-snapshot cache for `SOLID_BMODEL` mover colliders.
    mover_colliders_scratch: Vec<DynamicEntityCollider>,
    cached_movers: Vec<DynamicEntityCollider>,
    cached_mover_mask: [u64; 16],
    cached_mover_has_extra: bool,
    cached_movers_key: Option<(i32, i32, usize, usize, usize)>,
    /// Map spline paths for `TR_SPLINE` / `TR_LINEAR_PATH` movers (collision, rider carry and
    /// the mounted tank's angles); kept across [`Self::reset`].
    pub splines: Arc<SplinePaths>,
    /// `cg_entities[ps.clientNum].tagParent` (`CS_TAGCONNECTS`): the tank the local player's
    /// entity is attached to, whose angles centre the tank MG (`EF_MOUNTEDTANK`).
    pub local_tag_parent: Option<i32>,
    /// Root `ET_MOVER` entity carrying [`Self::local_tag_parent`] (usually the same entity, or
    /// the tank hull when the player is tag-connected to a turret child). Used to carry an
    /// `EF_MOUNTEDTANK` gunner smoothly when `ground_entity_num` is `ENTITYNUM_NONE`.
    pub local_tag_mover: Option<i32>,
    /// Latest forced weapon switch's `cg.weaponSelect` update from the commands predicted in
    /// the last pass ([`Self::take_forced_weapon_select`]).
    forced_weapon_select: Option<ForcedWeaponSelect>,
    /// The previous snapshot's local player was dead (vanilla stamina reset on respawn).
    last_snapshot_dead: bool,
    /// Whether the last snapshot's playerstate had `PMF_RESPAWNED`.
    last_snapshot_respawned: bool,
    /// Whether `CS_MODINFO` explicitly supplied `fp` (`g_fixedphysics`), taking precedence over
    /// `CS_SERVERINFO` mod keys (`b_fixedphysics` / `g_fixedphysics`).
    modinfo_sets_fixed_physics: bool,
}

/// Mounted-weapon view limits refreshed before every command (`CG_PredictPlayerState` sets
/// them on `cg.pmext`; the server re-reads them in `ClientThink_real`).
#[derive(Debug, Clone, Copy, PartialEq)]
enum MountedArcs {
    /// MG42 / AA gun (`ps.viewlocked_entNum`): `harc = origin2[0]`, `varc = origin2[1]`,
    /// `centerangles = AngleNormalize180(angles2)`.
    Gun {
        harc: f32,
        varc: f32,
        centerangles: Vec3,
    },
    /// Tank MG: the tank's yaw and pitch (`tank->lerpAngles`).
    Tank { yaw: f32, pitch: f32 },
}

impl MountedArcs {
    fn apply(self, ext: &mut PmoveExt) {
        match self {
            Self::Gun {
                harc,
                varc,
                centerangles,
            } => {
                ext.harc = harc;
                ext.varc = varc;
                ext.centerangles = centerangles;
            }
            Self::Tank { yaw, pitch } => {
                ext.centerangles.y = yaw;
                ext.centerangles.x = pitch;
            }
        }
    }
}

/// `AngleNormalize360`.
fn angle_normalize_360(angle: f32) -> f32 {
    (360.0_f32 / 65536.0) * (((angle * (65536.0_f32 / 360.0)) as i32 & 65535) as f32)
}

/// `AngleNormalize180`.
fn angle_normalize_180(angle: f32) -> f32 {
    let a = angle_normalize_360(angle);
    if a > 180.0 { a - 360.0 } else { a }
}

impl Default for PredictionState {
    fn default() -> Self {
        Self::new(PmoveConfig::default())
    }
}

impl PredictionState {
    /// Create a fresh [`PredictionState`] with the given [`PmoveConfig`].
    #[must_use]
    pub fn new(pmove_config: PmoveConfig) -> Self {
        Self {
            cmd_buffer: [UserCmd::default(); CMD_BACKUP],
            ext_history: Box::new([PmoveExt::default(); CMD_BACKUP]),
            ext_captured_cmd: i32::MIN,
            latest_ext: PmoveExt::default(),
            cmd_number: 0,
            predicted_ps: PlayerState::default(),
            predicted_pmove: PmovePlayerState::default(),
            predicted_error: Vec3::ZERO,
            predicted_error_time: 0,
            frame_correction: Vec3::ZERO,
            last_mover_pose: None,
            frame_mover_step: None,
            error_decay_ms: DEFAULT_ERROR_DECAY_MS,
            last_prediction_error: 0.0,
            pmove_config,
            config: PredictionConfig::default(),
            stats: PredictionStats::default(),
            last_snapshot_eflags: 0,
            last_replayed_count: 0,
            last_cg_time: 0,
            backup_states: vec![None; MAX_BACKUP_STATES],
            backup_state_top: 0,
            backup_state_tail: 0,
            last_predicted_command: 0,
            last_physics_time: i32::MIN,
            valid: false,
            mover_colliders_scratch: Vec::new(),
            cached_movers: Vec::new(),
            cached_mover_mask: [0; 16],
            cached_mover_has_extra: false,
            cached_movers_key: None,
            splines: Arc::default(),
            local_tag_parent: None,
            local_tag_mover: None,
            forced_weapon_select: None,
            last_snapshot_dead: false,
            last_snapshot_respawned: false,
            modinfo_sets_fixed_physics: false,
        }
    }

    /// Reset all prediction buffers and error smoothing state (e.g. on map load / disconnect).
    pub fn reset(&mut self) {
        let pmove_config = self.pmove_config;
        let config = self.config;
        let error_decay_ms = self.error_decay_ms;
        let splines = std::mem::take(&mut self.splines);
        let local_tag_parent = self.local_tag_parent;
        let local_tag_mover = self.local_tag_mover;
        *self = Self::new(pmove_config);
        self.config = config;
        self.error_decay_ms = error_decay_ms;
        self.splines = splines;
        self.local_tag_parent = local_tag_parent;
        self.local_tag_mover = local_tag_mover;
    }

    /// Invalidate cached `SOLID_BMODEL` prediction colliders (call when a new snapshot arrives
    /// or map splines are replaced).
    pub fn invalidate_mover_cache(&mut self) {
        self.cached_movers_key = None;
    }

    /// Refresh the cached `SOLID_BMODEL` colliders evaluated at `time` when the snapshot,
    /// `local_client`, or map splines changed; returns `true` if any solid brush model exists.
    fn update_mover_cache(
        &mut self,
        entities: &[EntityState],
        time: i32,
        local_client: i32,
    ) -> bool {
        let key = (
            time,
            local_client,
            entities.as_ptr() as usize,
            entities.len(),
            Arc::as_ptr(&self.splines) as usize,
        );
        if self.cached_movers_key != Some(key) {
            self.cached_movers.clear();
            self.cached_mover_mask = [0; 16];
            self.cached_mover_has_extra = false;
            for m in entities {
                if m.solid == SOLID_BMODEL
                    && m.modelindex > 0
                    && m.number != local_client
                    && is_prediction_solid(m)
                {
                    // `EF_PATH_LINK` train cars sit behind their parents (#142).
                    let (origin, angles_deg) =
                        entity_transform_at(m, time, entities, &self.splines);
                    self.cached_movers.push(DynamicEntityCollider::InlineModel {
                        entity_num: m.number,
                        model_idx: m.modelindex as usize,
                        origin,
                        angles_deg,
                    });
                    if let Ok(u) = usize::try_from(m.number)
                        && u < 1024
                    {
                        self.cached_mover_mask[u >> 6] |= 1u64 << (u & 63);
                    } else {
                        self.cached_mover_has_extra = true;
                    }
                }
            }
            self.cached_movers_key = Some(key);
        }
        !self.cached_movers.is_empty()
    }

    /// The mounted weapon's view limits for `ps` (`BG_PlayerMounted`), if any.
    fn mounted_arcs(
        &self,
        ps: &PlayerState,
        frame: &PredictionFrame<'_>,
        rendered_entities: &[InterpolatedEntity],
    ) -> Option<MountedArcs> {
        let flags = EntityFlags::from_bits_truncate(ps.e_flags as u32);
        let find = |num: i32| find_entity_by_num(frame.entities, num);
        if flags.intersects(EntityFlags::MG42_ACTIVE | EntityFlags::AAGUN_ACTIVE) {
            let gun = find(ps.viewlocked_ent_num)?;
            let a = gun.angles2;
            return Some(MountedArcs::Gun {
                harc: gun.origin2.x,
                varc: gun.origin2.y,
                centerangles: Vec3::new(
                    angle_normalize_180(a.x),
                    angle_normalize_180(a.y),
                    angle_normalize_180(a.z),
                ),
            });
        }
        if flags.contains(EntityFlags::MOUNTEDTANK) {
            let parent = self.local_tag_parent?;
            let angles = find_interpolated_by_num(rendered_entities, parent)
                .map(|e| e.angles)
                .or_else(|| {
                    find(parent).map(|tank| entity_angles_at(tank, frame.cg_time, &self.splines))
                })?;
            return Some(MountedArcs::Tank {
                yaw: angles.y,
                pitch: angles.x,
            });
        }
        None
    }

    /// Apply the `CS_MODINFO` configstring (`CG_ParseModInfo`): `fp` (`g_fixedphysics`),
    /// `fpv` (`g_fixedphysicsfps`) and `pd` (`g_pronedelay`) feed `Pmove`. Absent keys (e.g.
    /// vanilla `etmain`) mean `0`, like `Q_atoi("")`.
    pub fn apply_modinfo(&mut self, info: &str) {
        let find = |key: &str| -> Option<&str> {
            let mut it = info.trim_start_matches('\\').split('\\');
            while let (Some(k), Some(v)) = (it.next(), it.next()) {
                if k.eq_ignore_ascii_case(key) {
                    return Some(v);
                }
            }
            None
        };
        let get = |key: &str| find(key).map_or(0, atoi);
        self.modinfo_sets_fixed_physics = find("fp").is_some();
        self.pmove_config.fixed_physics = get("fp") != 0;
        self.pmove_config.fixed_physics_fps = get("fpv");
        self.pmove_config.pronedelay = get("pd");
    }

    /// Apply mod-specific movement physics hints from `CS_SERVERINFO` (`b_fixedphysics` /
    /// `g_fixedphysics` / `g_fixedphysicsfps`, ETJump no-jump-delay, and explicit `g_jumpDelay` /
    /// `b_jumpDelay`) without altering stock `etmain` or ET:Legacy (`CS_MODINFO` `fp`) behavior.
    pub fn apply_serverinfo(&mut self, info: &str, gamename: Option<&str>, fs_game: Option<&str>) {
        let find = |key: &str| -> Option<&str> {
            let mut it = info.trim_start_matches('\\').split('\\');
            while let (Some(k), Some(v)) = (it.next(), it.next()) {
                if k.eq_ignore_ascii_case(key) {
                    return Some(v);
                }
            }
            None
        };
        if !self.modinfo_sets_fixed_physics
            && let Some(fp) = find("g_fixedphysics").or_else(|| find("b_fixedphysics"))
        {
            let enabled = atoi(fp) != 0;
            self.pmove_config.fixed_physics = enabled;
            if enabled {
                let fps = find("g_fixedphysicsfps")
                    .or_else(|| find("b_fixedphysicsfps"))
                    .map(atoi)
                    .filter(|&v| v > 0)
                    .unwrap_or(125);
                self.pmove_config.fixed_physics_fps = fps;
            }
        }
        let is_etjump = gamename
            .into_iter()
            .chain(fs_game)
            .any(|g| g.trim().eq_ignore_ascii_case("etjump"));
        self.pmove_config.jump_delay_ms =
            if let Some(delay) = find("g_jumpDelay").or_else(|| find("b_jumpDelay")) {
                atoi(delay).max(0)
            } else if is_etjump
                || find("g_noJumpDelay")
                    .or_else(|| find("b_noJumpDelay"))
                    .is_some_and(|v| atoi(v) != 0)
            {
                0
            } else {
                PM_JUMP_DELAY
            };
    }

    /// Record a locally generated [`UserCmd`] into the 64-slot ring buffer, returning its
    /// monotonic command number (`1..`).
    ///
    /// `cmd.weapon` is in the server's numbering (it is the usercmd sent on the wire); it is
    /// stored in the internal (ET:Legacy) numbering pmove uses.
    pub fn record_usercmd(&mut self, mut cmd: UserCmd) -> i32 {
        let weapon = self
            .pmove_config
            .game
            .weapon_from_wire(i32::from(cmd.weapon));
        cmd.weapon = u8::try_from(weapon).unwrap_or(0);
        self.cmd_number += 1;
        let idx = (self.cmd_number as usize) & CMD_MASK;
        self.cmd_buffer[idx] = cmd;
        self.cmd_number
    }

    /// Current monotonic `UserCmd` sequence number (`0` if none recorded).
    #[must_use]
    pub const fn current_cmd_number(&self) -> i32 {
        self.cmd_number
    }

    /// Number of `UserCmd`s simulated with `Pmove` on the most recent prediction pass.
    #[must_use]
    pub const fn last_replayed_count(&self) -> usize {
        self.last_replayed_count
    }

    /// Borrow the latest raw predicted [`PlayerState`] (without `cg_errordecay` visual offset).
    #[must_use]
    pub const fn predicted_player_state(&self) -> &PlayerState {
        &self.predicted_ps
    }

    /// `cg.pmext.silencedSideArm` from the latest prediction (bit 0 silenced pistol, bit 1
    /// rifle grenade attached), used to keep weapon selection in sync with attachments.
    #[must_use]
    pub const fn silenced_side_arm(&self) -> i32 {
        self.latest_ext.silenced_side_arm
    }

    /// The `cg.weaponSelect` update of the latest forced weapon switch (set MG without prone,
    /// scoped rifle unscope, empty satchel detonator) the last prediction pass ran into, if
    /// any (`PmoveSingle`'s `#ifdef CGAMEDLL` blocks). Taking it clears it.
    pub fn take_forced_weapon_select(&mut self) -> Option<ForcedWeaponSelect> {
        self.forced_weapon_select.take()
    }

    /// Borrow the latest [`PmovePlayerState`] produced by `etgold_physics::pmove`.
    #[must_use]
    pub const fn predicted_pmove_state(&self) -> &PmovePlayerState {
        &self.predicted_pmove
    }

    /// Current remaining un-decayed error vector stored at `predicted_error_time`.
    #[must_use]
    pub const fn raw_error(&self) -> Vec3 {
        self.predicted_error
    }

    /// Raw origin shift (`old - new`) the latest prediction pass applied when it reconciled
    /// last frame's prediction with the replay (zero if nothing was measured this pass).
    ///
    /// The visible part of this shift is hidden by [`Self::decayed_error_offset`]; render-side
    /// caches of earlier predicted origins (sub-tick interpolation) must subtract it so they
    /// stay on the same chain as [`Self::predicted_player_state`]. Taking it clears it, so a
    /// frame without a prediction pass never re-applies a stale shift.
    pub fn take_frame_correction(&mut self) -> Vec3 {
        std::mem::take(&mut self.frame_correction)
    }

    /// Frame-to-frame `(prev_pose, curr_pose)` of the mover the player rode on both the previous
    /// and current prediction passes (`None` when not riding a mover or when switching movers).
    ///
    /// Render-side sub-tick interpolation carries its cached tick origins by this step so the
    /// vehicle's continuous motion is never lagged or beat-aliased by `com_maxfps` tick blending
    /// while the player's own movement on the vehicle stays sub-tick smooth. Taking it clears it.
    pub fn take_frame_mover_step(&mut self) -> Option<(MoverPose, MoverPose)> {
        self.frame_mover_step.take()
    }

    /// Reconcile against `authoritative_ps` and replay all buffered `UserCmd`s with
    /// `cmd.server_time > authoritative_ps.command_time` through `etgold_physics::pmove`.
    ///
    /// Compatibility wrapper around [`Self::predict`] without mover information; the snapshot
    /// time is approximated by `authoritative_ps.command_time`.
    pub fn predict_player_state(
        &mut self,
        authoritative_ps: &PlayerState,
        cg_time_ms: i32,
        clipmap: &ClipMap,
        dynamic_colliders: &[DynamicEntityCollider],
    ) -> &PlayerState {
        let frame = PredictionFrame {
            physics_time: authoritative_ps.command_time,
            cg_time: cg_time_ms,
            entities: &[],
        };
        self.predict(authoritative_ps, &frame, clipmap, dynamic_colliders)
    }

    fn miss(&mut self, bit: i32, msg: impl FnOnce() -> String) {
        if self.config.show_miss & bit != 0 {
            let text = msg();
            info!(target: "cg_showmiss", "{text}");
            self.stats.messages.push(text);
        }
    }

    /// Full `CG_PredictPlayerState`: replay unacknowledged commands from `authoritative_ps`,
    /// reuse saved states with `cg_optimizePrediction`, measure and decay prediction errors, and
    /// carry the result along with the ground mover to `frame.cg_time`.
    pub fn predict(
        &mut self,
        authoritative_ps: &PlayerState,
        frame: &PredictionFrame<'_>,
        clipmap: &ClipMap,
        dynamic_colliders: &[DynamicEntityCollider],
    ) -> &PlayerState {
        self.predict_interpolated(authoritative_ps, None, frame, clipmap, dynamic_colliders)
    }

    /// [`Self::predict`] with the next snapshot's playerstate (`(next_ps, next_server_time)`,
    /// `cg.nextSnap`) so following (`PMF_FOLLOW`), `cg_nopredict` and intermission blend the
    /// two snapshots (`CG_InterpolatePlayerState`) instead of showing `authoritative_ps` as is.
    /// Pass `None` across a hard cut (`cg.nextFrameTeleport`: follow switch, server restart or
    /// teleport). Following never replays usercmds.
    pub fn predict_interpolated(
        &mut self,
        authoritative_ps: &PlayerState,
        next: Option<(&PlayerState, i32)>,
        frame: &PredictionFrame<'_>,
        clipmap: &ClipMap,
        dynamic_colliders: &[DynamicEntityCollider],
    ) -> &PlayerState {
        self.predict_interpolated_with_rendered(
            authoritative_ps,
            next,
            frame,
            &[],
            clipmap,
            dynamic_colliders,
        )
    }

    /// [`Self::predict_interpolated`] using the frame's already-interpolated `rendered_entities`
    /// (`SnapshotInterpolator::interpolate_entities_into`) as the target mover poses for
    /// `CG_AdjustPositionForMover`.
    ///
    /// Aligning mover carry with `rendered_entities` eliminates:
    /// - spline-node / `TR_LINEAR_STOP` backwards-carry clamping when `pred_snap == next_snap`
    ///   (`cg_time < physics_time`) and the vehicle started a new trajectory at `next_snap`;
    /// - 1 ms staircase mismatch against sub-ms rendered movers;
    /// - missing carry on `TR_INTERPOLATE` movers;
    /// - 20 Hz snapshot stepping for `EF_MOUNTEDTANK` gunners (`ground_entity_num == NONE`).
    #[allow(clippy::too_many_lines)]
    pub fn predict_interpolated_with_rendered(
        &mut self,
        authoritative_ps: &PlayerState,
        next: Option<(&PlayerState, i32)>,
        frame: &PredictionFrame<'_>,
        rendered_entities: &[InterpolatedEntity],
        clipmap: &ClipMap,
        dynamic_colliders: &[DynamicEntityCollider],
    ) -> &PlayerState {
        let cg_time = frame.cg_time;
        let cg_old_time = if self.valid {
            self.last_cg_time
        } else {
            cg_time
        };
        self.last_cg_time = cg_time;
        self.stats.num_predicted = 0;
        self.stats.num_played_back = 0;
        self.stats.last_mismatch = 0;
        self.stats.exceeded_cmd_backup = false;
        self.stats.messages.clear();
        self.frame_correction = Vec3::ZERO;
        self.frame_mover_step = None;

        // `cg.thisFrameTeleport` (`CG_TransitionSnapshot`): the teleport bit flipped between the
        // previous snapshot and this one. A snapshot keeps its `eFlags` for every frame it is
        // current, so comparing with the last seen value detects each flip exactly once, even
        // when the teleport snapshot repeats `ps.commandTime` (respawn / `setviewpos` in limbo,
        // packet loss, `sv_fps 20`).
        let teleported = self.valid
            && ((authoritative_ps.e_flags ^ self.last_snapshot_eflags) & EF_TELEPORT_BIT) != 0;
        self.last_snapshot_eflags = authoritative_ps.e_flags;
        self.forced_weapon_select = None;
        let game = self.pmove_config.game;

        // Vanilla `etmain` stamina, breath and the jump delay only live in the predicted
        // `pmext`; `ClientSpawn` clears the server's (`memset(client, 0, ...)`, then a full
        // `sprintTime`), so do the same when the snapshot shows the player alive again or
        // freshly spawned (`PMF_RESPAWNED`, also after `map_restart`).
        let dead = authoritative_ps.stats[STAT_HEALTH] <= 0
            || authoritative_ps.pm_type == physics_pm_type_to_net(PmType::Dead)
            || PmFlags::from_bits_retain(authoritative_ps.pm_flags as u32).contains(PmFlags::LIMBO);
        let respawned = PmFlags::from_bits_retain(authoritative_ps.pm_flags as u32)
            .contains(PmFlags::RESPAWNED);
        if !game.is_legacy()
            && ((self.last_snapshot_dead && !dead) || (respawned && !self.last_snapshot_respawned))
        {
            for ext in std::iter::once(&mut self.latest_ext).chain(self.ext_history.iter_mut()) {
                ext.sprint_time = MAX_SPRINT_TIME as f32;
                ext.air_left = HOLDBREATHTIME;
                ext.jump_time = 0;
            }
        }
        self.last_snapshot_dead = dead;
        self.last_snapshot_respawned = respawned;

        // First frame: guarantee a valid predicted state (`cg.validPPS`).
        if !self.valid {
            self.predicted_ps.clone_from(authoritative_ps);
            self.predicted_pmove = player_state_to_pmove(authoritative_ps);
            self.predicted_error = Vec3::ZERO;
            self.predicted_error_time = cg_time;
            self.last_prediction_error = 0.0;
            self.last_mover_pose = None;
        }
        if teleported {
            self.predicted_error = Vec3::ZERO;
            self.predicted_error_time = cg_time;
            self.last_prediction_error = 0.0;
            self.last_mover_pose = None;
            self.miss(SHOWMISS_ERRORS, || {
                "CG_PredictPlayerState: PredictionTeleport".to_owned()
            });
        }

        let pm_flags = PmFlags::from_bits_retain(authoritative_ps.pm_flags as u32);

        // Following another player (or demo playback) just shows the snapshot; `cg_nopredict`
        // and intermission use the snapshot with the latest command's view angles.
        let following = pm_flags.contains(PmFlags::FOLLOW) || self.config.demo_playback;
        if following
            || self.config.no_predict
            || authoritative_ps.pm_type == physics_pm_type_to_net(PmType::Intermission)
        {
            let mut ps = match next {
                Some((next_ps, next_time)) if next_time > frame.physics_time => {
                    // `cg.frameInterpolation` stays inside the snapshot pair: never
                    // extrapolate a followed / demo / nopredict playerstate.
                    let frac = ((cg_time - frame.physics_time) as f32
                        / (next_time - frame.physics_time) as f32)
                        .clamp(0.0, 1.0);
                    interpolate_player_state(authoritative_ps, next_ps, frac, !following)
                }
                _ => authoritative_ps.clone(),
            };
            if following {
                // The followed player's view is the server's; no local error to smooth.
                self.predicted_error = Vec3::ZERO;
                self.predicted_error_time = cg_time;
            }
            if !following && self.cmd_number > 0 {
                let cmd = self.cmd_buffer[(self.cmd_number as usize) & CMD_MASK];
                let input = usercmd_to_pmove_input(&cmd);
                let mut pm = player_state_to_pmove(&ps);
                pm.ext = self.latest_ext;
                if let Some(mount) = self.mounted_arcs(authoritative_ps, frame, rendered_entities) {
                    mount.apply(&mut pm.ext);
                }
                // The latest command covers everything since the snapshot's last processed
                // command; that span bounds the mounted MG42 / set mortar turn rate.
                let frametime = (cmd.server_time - ps.command_time).clamp(0, 1000) as f32 * 0.001;
                etgold_physics::wet_move::pm_update_view_angles_with_world(
                    &mut pm,
                    &input,
                    frametime,
                    clipmap,
                    etgold_physics::MASK_PLAYERSOLID,
                );
                ps.viewangles = pm.view_angles;
                self.latest_ext = pm.ext;
            }
            self.last_mover_pose = None;
            self.predicted_pmove = player_state_to_pmove(&ps);
            self.predicted_ps = ps;
            self.last_replayed_count = 0;
            self.valid = true;
            return &self.predicted_ps;
        }

        // Save only the fields needed to detect prediction errors before running pmove.
        let old_command_time = self.predicted_ps.command_time;
        let old_origin = self.predicted_ps.origin;
        let current = self.cmd_number;

        // If we don't have the commands right after the snapshot, we can't accurately predict a
        // current position. ET:Legacy only reports it (`cg_showmiss`) and predicts on from the
        // oldest command; the map_restart check keeps commands newer than `cg.time` out.
        let oldest_buffered = current - CMD_BACKUP as i32 + 1;
        if oldest_buffered >= 1 {
            let oldest = self.cmd_buffer[(oldest_buffered as usize) & CMD_MASK].server_time;
            if oldest > authoritative_ps.command_time && oldest < cg_time {
                self.stats.exceeded_cmd_backup = true;
                self.miss(SHOWMISS_ERRORS, || {
                    "CG_PredictPlayerState: exceeded PACKET_BACKUP on commands".to_owned()
                });
            }
        }

        // Fill in the current cmd with the latest prediction from `cg.pmext` (#166), once per
        // command number. `cg.pmext` is the state after the last predicted command, i.e. the
        // one every command recorded since then starts from (several commands may have been
        // recorded between two predictions); the replay below refines the later ones.
        if current > 0 && self.ext_captured_cmd != current {
            let oldest = current - CMD_BACKUP as i32 + 1;
            let first = if self.ext_captured_cmd != i32::MIN && self.ext_captured_cmd < current {
                (self.ext_captured_cmd + 1).max(oldest)
            } else {
                current
            };
            for cmd_num in first..=current {
                self.ext_history[(cmd_num as usize) & CMD_MASK] = self.latest_ext;
            }
            self.ext_captured_cmd = current;
        }
        let mount = self.mounted_arcs(authoritative_ps, frame, rendered_entities);

        // Brush models collide at the snapshot time (`CG_ClipMoveToEntities` evaluates them at
        // `cg.physicsTime`); boxes such as players use their interpolated origin.
        // `cg_pmove.trace` is `CG_TraceCapsule` (world + entities, capsule), except spectators
        // use `CG_TraceCapsule_World` (world only); `CompositeWorld` sweeps capsules.
        let spectator = authoritative_ps.pm_type == physics_pm_type_to_net(PmType::Spectator);
        let use_mover_colliders = !spectator
            && !frame.entities.is_empty()
            && self.update_mover_cache(
                frame.entities,
                frame.physics_time,
                authoritative_ps.client_num,
            );
        let mut mover_colliders = std::mem::take(&mut self.mover_colliders_scratch);
        if use_mover_colliders {
            mover_colliders.clear();
            mover_colliders.reserve(dynamic_colliders.len() + self.cached_movers.len());
            for &c in dynamic_colliders {
                let num = match c {
                    DynamicEntityCollider::TempBox { entity_num, .. }
                    | DynamicEntityCollider::InlineModel { entity_num, .. } => entity_num,
                };
                let shadowed = if let Ok(u) = usize::try_from(num)
                    && u < 1024
                {
                    (self.cached_mover_mask[u >> 6] & (1u64 << (u & 63))) != 0
                } else if self.cached_mover_has_extra {
                    self.cached_movers.iter().any(|m| match *m {
                        DynamicEntityCollider::InlineModel { entity_num, .. }
                        | DynamicEntityCollider::TempBox { entity_num, .. } => entity_num == num,
                    })
                } else {
                    false
                };
                if !shadowed {
                    mover_colliders.push(c);
                }
            }
            mover_colliders.extend_from_slice(&self.cached_movers);
        }
        let colliders: &[DynamicEntityCollider] = if spectator {
            &[]
        } else if use_mover_colliders {
            &mover_colliders
        } else {
            dynamic_colliders
        };
        let world = CompositeWorld {
            clipmap,
            entities: colliders,
        };

        let mut cfg = self.pmove_config;
        cfg.client_prediction = true;

        let mut pm_state = player_state_to_pmove(authoritative_ps);
        pm_state.ext = self.latest_ext;
        let physics_time = frame.physics_time;

        // `cg_optimizePrediction` (ET:Legacy): decide which command to start predicting from.
        let optimize = self.config.optimize_prediction && game.is_legacy();
        let mut predict_cmd = 0;
        let mut state_index = 0;
        let full_predict_from = current - CMD_BACKUP as i32 + 1;
        if optimize {
            if teleported || self.stats.exceeded_cmd_backup {
                self.last_predicted_command = 0;
                self.backup_state_tail = self.backup_state_top;
                predict_cmd = full_predict_from;
            } else if physics_time == self.last_physics_time {
                // No new information: incremental predict.
                predict_cmd = self.last_predicted_command + 1;
            } else {
                let mut error = true;
                let mut i = self.backup_state_top;
                while i != self.backup_state_tail {
                    let code = self.backup_states[i]
                        .as_ref()
                        .filter(|saved| saved.ps.command_time == authoritative_ps.command_time)
                        .map(|saved| saved_prediction_ok(authoritative_ps, &saved.ps, game));
                    if let Some(code) = code {
                        if code != 0 {
                            self.stats.last_mismatch = code;
                            self.miss(SHOWMISS_ERRORS, || {
                                let what = PREDICTION_STRINGS.get(code as usize).unwrap_or(&"--");
                                format!(
                                    "CG_PredictPlayerState: errorcode {code} '{what}' at cg.time: {cg_time}"
                                )
                            });
                            break;
                        }
                        // Almost exact: use it as the starting point (clone only on match).
                        if let Some(saved) = self.backup_states[i].as_ref() {
                            pm_state.clone_from(&saved.pm);
                        }
                        self.backup_state_top = (i + 1) % MAX_BACKUP_STATES;
                        predict_cmd = self.last_predicted_command + 1;
                        error = false;
                        break;
                    }
                    i = (i + 1) % MAX_BACKUP_STATES;
                }
                if error {
                    self.last_predicted_command = 0;
                    self.backup_state_tail = self.backup_state_top;
                    predict_cmd = full_predict_from;
                }
            }
            self.last_physics_time = physics_time;
            state_index = self.backup_state_top;
        }

        // The latest command tells us which commands are from a previous map_restart.
        let latest_server_time = self.cmd_buffer[(current.max(0) as usize) & CMD_MASK].server_time;

        // Run cmds.
        let mut moved = false;
        let mut predict_error = self.valid && !teleported;
        let mut replayed = 0usize;
        let mut snapshot_ps: Option<PlayerState> = None;
        let oldest = full_predict_from.max(1);
        let mut ext_seeded = false;
        let mut pending_playback_idx: Option<usize> = None;
        for cmd_num in oldest..=current.max(0) {
            let idx = (cmd_num as usize) & CMD_MASK;
            let cmd = self.cmd_buffer[idx];

            let (cur_command_time, cur_mounted, cur_origin, cur_ground, cur_ext) =
                match pending_playback_idx
                    .and_then(|saved_idx| self.backup_states[saved_idx].as_ref())
                {
                    Some(saved) => (
                        saved.pm.command_time,
                        saved.pm.is_mounted(),
                        saved.pm.origin,
                        saved.pm.ground_entity_num,
                        saved.pm.ext,
                    ),
                    None => (
                        pm_state.command_time,
                        pm_state.is_mounted(),
                        pm_state.origin,
                        pm_state.ground_entity_num,
                        pm_state.ext,
                    ),
                };

            // Check for a prediction error from last frame once the replay reaches the time
            // the previous prediction ended at.
            if predict_error && cur_command_time == old_command_time {
                predict_error = false;
                self.measure_error(
                    cur_mounted,
                    cur_origin,
                    cur_ground,
                    old_origin,
                    frame,
                    authoritative_ps,
                    cg_old_time,
                );
            }

            // Don't do anything if the time is before the snapshot player time.
            if cmd.server_time <= cur_command_time {
                if cmd.server_time == cur_command_time {
                    if let Some(saved_idx) = pending_playback_idx.take()
                        && let Some(saved) = self.backup_states[saved_idx].as_ref()
                    {
                        pm_state.clone_from(&saved.pm);
                    }
                    // Seed edge-triggered state from the acknowledged command.
                    let acked = usercmd_to_pmove_input(&cmd);
                    pm_state.old_buttons = acked.buttons;
                    pm_state.old_wbuttons = acked.wbuttons;
                    pm_state.old_cmd = Some((acked.server_time, acked.angles));
                }
                continue;
            }
            // Don't do anything if the command was from a previous map_restart.
            if cmd.server_time > latest_server_time {
                continue;
            }

            let input = usercmd_to_pmove_input(&cmd);

            // A missing or misaligned saved state is re-predicted from here forward rather than
            // playing back a stale saved pose (which causes local rubber-banding when `CMD_BACKUP`
            // rolls or `pmove_fixed` changes).
            let mut run = !optimize
                || cmd_num >= predict_cmd
                || (state_index + 1) % MAX_BACKUP_STATES == self.backup_state_top;
            if !run {
                match self.backup_states[state_index].as_ref() {
                    Some(saved)
                        if saved.ps.command_time == pmove_final_time(&cfg, input.server_time) => {}
                    Some(_) => {
                        self.miss(SHOWMISS_ERRORS, || "saved state miss".to_owned());
                        predict_cmd = cmd_num;
                        self.backup_state_tail = state_index;
                        run = true;
                    }
                    None => {
                        run = true;
                    }
                }
            }
            if run {
                if let Some(saved_idx) = pending_playback_idx.take()
                    && let Some(saved) = self.backup_states[saved_idx].as_ref()
                {
                    pm_state.clone_from(&saved.pm);
                }
                // `oldpmext` (#166): start from the ext saved just before the first unacknowledged
                // command ran, then carry what `Pmove` produces across the replay (recording it for
                // later frames), so a corrected command's jump / prone / heat state reaches the
                // commands after it instead of being replaced by stale history.
                if ext_seeded {
                    self.ext_history[idx] = pm_state.ext;
                } else {
                    pm_state.ext = self.ext_history[idx];
                    ext_seeded = true;
                }
                if let Some(mount) = mount {
                    mount.apply(&mut pm_state.ext);
                }
                // `cg_pmove.oldcmd = trap_GetUserCmd(cmdNum - 1)`: always the previous usercmd,
                // even when that one was skipped (`pmove_fixed` rounding) and never ran `Pmove`.
                // The oldest replayed command's predecessor slot has been overwritten, so it
                // keeps the seeded / saved `old_cmd`.
                if cmd_num > 1 && (cmd_num > full_predict_from || pm_state.old_cmd.is_none()) {
                    let prev =
                        usercmd_to_pmove_input(&self.cmd_buffer[(idx + CMD_MASK) & CMD_MASK]);
                    pm_state.old_cmd = Some((prev.server_time, prev.angles));
                }
                // `g_debugMove`-style tracing keeps only the newest command's slices.
                if etgold_physics::pm_debug::level() > 0 {
                    etgold_physics::pm_debug::clear();
                }
                pm_state.forced_weapon_select = None;
                pmove(&mut pm_state, &input, &world, &cfg);
                if let Some(forced) = pm_state.forced_weapon_select {
                    self.forced_weapon_select = Some(forced);
                }
                pm_state.old_buttons = input.buttons;
                pm_state.old_wbuttons = input.wbuttons;
                replayed += 1;
                self.stats.num_predicted += 1;

                if optimize {
                    self.last_predicted_command = cmd_num;
                    if (state_index + 1) % MAX_BACKUP_STATES != self.backup_state_top {
                        let snap_ps = snapshot_ps.get_or_insert_with(|| authoritative_ps.clone());
                        apply_pmove_to_player_state(&pm_state, snap_ps);
                        match &mut self.backup_states[state_index] {
                            Some(slot) => {
                                slot.ps.clone_from(snap_ps);
                                slot.pm.clone_from(&pm_state);
                            }
                            slot @ None => {
                                *slot = Some(BackupState {
                                    ps: snap_ps.clone(),
                                    pm: pm_state.clone(),
                                });
                            }
                        }
                        state_index = (state_index + 1) % MAX_BACKUP_STATES;
                        self.backup_state_tail = state_index;
                    }
                }
            } else {
                if ext_seeded {
                    self.ext_history[idx] = cur_ext;
                } else {
                    ext_seeded = true;
                }
                self.stats.num_played_back += 1;
                if self.backup_states[state_index].is_some() {
                    pending_playback_idx = Some(state_index);
                }
                state_index = (state_index + 1) % MAX_BACKUP_STATES;
            }
            moved = true;
        }

        if let Some(saved_idx) = pending_playback_idx.take()
            && let Some(saved) = self.backup_states[saved_idx].as_ref()
        {
            pm_state.clone_from(&saved.pm);
        }

        // Release `world`'s borrow of `mover_colliders` and return the scratch allocation.
        self.mover_colliders_scratch = mover_colliders;

        // The last command may have brought the replay to the time last frame's prediction
        // ended at (fewer commands than frames): compare there too, still once per frame. A
        // snapshot that acknowledges commands beyond everything we predicted has no state at
        // a common time to compare, so (like the reference) it measures no error.
        if predict_error && pm_state.command_time == old_command_time {
            self.measure_error(
                pm_state.is_mounted(),
                pm_state.origin,
                pm_state.ground_entity_num,
                old_origin,
                frame,
                authoritative_ps,
                cg_old_time,
            );
        }

        let stats = (self.stats.num_predicted, self.stats.num_played_back);
        self.miss(SHOWMISS_COUNTS, || {
            format!(
                "cg.time: {cg_time}, numPredicted: {}, numPlayedBack: {}",
                stats.0, stats.1
            )
        });
        self.miss(SHOWMISS_TIMES, || {
            format!("[{} : {cg_time}]", pm_state.command_time)
        });

        self.last_replayed_count = replayed;
        self.valid = true;

        if !moved {
            self.miss(SHOWMISS_ERRORS, || {
                "CG_PredictPlayerState: not moved".to_owned()
            });
            // Every command is acknowledged: show the snapshot, still carried along with the
            // ground mover to `cg.time` so riders do not snap back to `cg.physicsTime` on the
            // frames where no new command was recorded.
            self.apply_mover_carry(&mut pm_state, frame, rendered_entities);
            self.predicted_ps.clone_from(authoritative_ps);
            self.predicted_ps.origin = pm_state.origin;
            if pm_state.delta_angles.y != delta_angles_of(authoritative_ps).y {
                self.predicted_ps.viewangles.y = pm_state.view_angles.y;
                self.predicted_ps.delta_angles[1] = delta_angle_to_wire(pm_state.delta_angles.y);
            }
            self.predicted_pmove = pm_state;
            return &self.predicted_ps;
        }

        // Restore pmext.
        self.latest_ext = pm_state.ext;

        // Adjust for the movement of the ground entity (or mounted tank hull).
        self.apply_mover_carry(&mut pm_state, frame, rendered_entities);

        self.predicted_ps.clone_from(authoritative_ps);
        apply_pmove_to_player_state(&pm_state, &mut self.predicted_ps);
        self.predicted_pmove = pm_state;
        &self.predicted_ps
    }

    /// Active mover `(entity_num, apply_yaw)` carrying `pm_state`: the ground entity when standing
    /// on a mover, or the tank's root mover when `EF_MOUNTEDTANK` leaves `ground_entity_num` as
    /// `ENTITYNUM_NONE` (tank gunners aim in world yaw, so `apply_yaw` is `false`).
    fn active_rider_mover(
        &self,
        eflags: EntityFlags,
        ground_entity_num: i32,
    ) -> Option<(i32, bool)> {
        let mounted_tank = eflags.contains(EntityFlags::MOUNTEDTANK);
        if ground_entity_num > 0 && ground_entity_num < ENTITYNUM_MAX_NORMAL {
            Some((ground_entity_num, !mounted_tank))
        } else if mounted_tank {
            self.local_tag_mover
                .or(self.local_tag_parent)
                .filter(|&n| n > 0 && n < ENTITYNUM_MAX_NORMAL)
                .map(|n| (n, false))
        } else {
            None
        }
    }

    /// Mover `(origin, angles)` at `frame.physics_time` from `frame.entities` (where `pmove`
    /// collided and `authoritative_ps` originated).
    fn mover_pose_at_physics_time(
        &self,
        mover_num: i32,
        frame: &PredictionFrame<'_>,
    ) -> Option<MoverPose> {
        if mover_num <= 0 || mover_num >= ENTITYNUM_MAX_NORMAL {
            return None;
        }
        let mover =
            find_entity_by_num(frame.entities, mover_num).filter(|e| e.e_type == ET_MOVER)?;
        Some(entity_transform_at(
            mover,
            frame.physics_time,
            frame.entities,
            &self.splines,
        ))
    }

    /// `(old_pose_at_physics_time, new_pose_at_render_time)` for `mover_num`.
    ///
    /// Prefers the frame's already-interpolated `rendered_entities` pose so riders stay locked to
    /// the rendered vehicle across spline node transitions, `TR_INTERPOLATE` movers, and sub-ms
    /// render frames; falls back to evaluating `frame.entities` at `frame.cg_time` when no
    /// rendered list was supplied.
    fn resolve_mover_poses(
        &self,
        mover_num: i32,
        frame: &PredictionFrame<'_>,
        rendered_entities: &[InterpolatedEntity],
    ) -> Option<(MoverPose, MoverPose)> {
        let old_pose = self.mover_pose_at_physics_time(mover_num, frame)?;
        let new_pose = find_interpolated_by_num(rendered_entities, mover_num)
            .filter(|e| e.e_type == ET_MOVER)
            .map(|e| (e.origin, e.angles))
            .unwrap_or_else(|| {
                let mover = find_entity_by_num(frame.entities, mover_num)
                    .expect("validated in mover_pose_at_physics_time");
                entity_transform_at(mover, frame.cg_time, frame.entities, &self.splines)
            });
        Some((old_pose, new_pose))
    }

    /// Carry `pm_state` along with its ground mover / mounted tank to the rendered pose and record
    /// the frame-to-frame mover step for sub-tick interpolation.
    fn apply_mover_carry(
        &mut self,
        pm_state: &mut PmovePlayerState,
        frame: &PredictionFrame<'_>,
        rendered_entities: &[InterpolatedEntity],
    ) {
        let current_mover = self.carry_with_ground_mover(pm_state, frame, rendered_entities);
        self.frame_mover_step = match (self.last_mover_pose, current_mover) {
            (Some((prev_num, prev_orig, prev_ang)), Some((curr_num, curr_orig, curr_ang)))
                if prev_num == curr_num =>
            {
                Some(((prev_orig, prev_ang), (curr_orig, curr_ang)))
            }
            _ => None,
        };
        self.last_mover_pose = current_mover;
    }

    /// `CG_AdjustPositionForMover` from `cg.physicsTime` to the rendered mover pose for the
    /// predicted player's ground entity or mounted tank hull.
    fn carry_with_ground_mover(
        &self,
        pm_state: &mut PmovePlayerState,
        frame: &PredictionFrame<'_>,
        rendered_entities: &[InterpolatedEntity],
    ) -> Option<(i32, Vec3, Vec3)> {
        if frame.entities.is_empty() {
            return None;
        }
        let (mover_num, apply_yaw) =
            self.active_rider_mover(pm_state.eflags, pm_state.ground_entity_num)?;
        let (old_pose, new_pose) = self.resolve_mover_poses(mover_num, frame, rendered_entities)?;
        let (origin, delta_angles) = carry_point_with_mover(pm_state.origin, old_pose, new_pose);
        pm_state.origin = origin;
        if apply_yaw && delta_angles.y != 0.0 {
            pm_state.delta_angles.y += delta_angles.y;
            pm_state.view_angles.y += delta_angles.y;
        }
        Some((mover_num, new_pose.0, new_pose.1))
    }

    /// `cg_errordecay` bookkeeping shared by both error paths.
    fn apply_error(&mut self, delta: Vec3, cg_time: i32, cg_old_time: i32) {
        let len = delta.length();
        self.last_prediction_error = len;
        if len > MAX_PREDICT_ERROR_UNITS {
            // Large warp / respawn: snap immediately.
            self.predicted_error = Vec3::ZERO;
            self.predicted_error_time = cg_time;
            return;
        }
        if len > MIN_PREDICT_ERROR_UNITS {
            self.miss(SHOWMISS_ERRORS, || format!("Prediction miss: {len}"));
            if self.error_decay_ms > 0 {
                let t = cg_time - self.predicted_error_time;
                let f = ((self.error_decay_ms - t) as f32 / self.error_decay_ms as f32).max(0.0);
                if f > 0.0 {
                    self.miss(SHOWMISS_ERRORS, || format!("Double prediction decay: {f}"));
                }
                self.predicted_error *= f;
            } else {
                self.predicted_error = Vec3::ZERO;
            }
            self.predicted_error += delta;
            self.predicted_error_time = cg_old_time;
        }
    }

    /// Compare last frame's final prediction with the replay at the same command time,
    /// adjusted for the ground mover (`CG_PredictPlayerState` error check).
    #[allow(clippy::too_many_arguments)]
    fn measure_error(
        &mut self,
        is_mounted: bool,
        origin: Vec3,
        ground_entity_num: i32,
        old_origin: Vec3,
        frame: &PredictionFrame<'_>,
        authoritative_ps: &PlayerState,
        cg_old_time: i32,
    ) {
        if is_mounted {
            // No prediction errors here, we're locked in place.
            self.predicted_error = Vec3::ZERO;
            self.last_prediction_error = 0.0;
            return;
        }
        let adjusted = if let Some((prev_mover, prev_origin, prev_angles)) = self.last_mover_pose
            && prev_mover == ground_entity_num
            && let Some(old_pose) = self.mover_pose_at_physics_time(ground_entity_num, frame)
        {
            carry_point_with_mover(origin, old_pose, (prev_origin, prev_angles)).0
        } else {
            adjust_position_for_mover_num(
                origin,
                ground_entity_num,
                frame.entities,
                frame.physics_time,
                cg_old_time,
                authoritative_ps.origin,
                &self.splines,
            )
            .0
        };
        if old_origin != adjusted {
            self.miss(SHOWMISS_ERRORS, || "Prediction error.".to_owned());
        }
        self.frame_correction = old_origin - adjusted;
        self.apply_error(old_origin - adjusted, frame.cg_time, cg_old_time);
    }

    /// Compute the remaining linear `cg_errordecay` visual offset at `cg_time_ms`.
    #[must_use]
    pub fn decayed_error_offset(&self, cg_time_ms: i32) -> Vec3 {
        if self.error_decay_ms <= 0 || self.predicted_error == Vec3::ZERO {
            return Vec3::ZERO;
        }
        let elapsed = cg_time_ms - self.predicted_error_time;
        if elapsed <= 0 {
            return self.predicted_error;
        }
        if elapsed >= self.error_decay_ms {
            return Vec3::ZERO;
        }
        let remaining_frac = (self.error_decay_ms - elapsed) as f32 / self.error_decay_ms as f32;
        self.predicted_error * remaining_frac
    }

    /// Return the visually smoothed player origin (`predicted_ps.origin + decayed_error_offset`).
    #[must_use]
    pub fn smoothed_origin(&self, cg_time_ms: i32) -> Vec3 {
        self.predicted_ps.origin + self.decayed_error_offset(cg_time_ms)
    }
}

fn find_entity_by_num(entities: &[EntityState], number: i32) -> Option<&EntityState> {
    match entities.binary_search_by_key(&number, |e| e.number) {
        Ok(idx) => Some(&entities[idx]),
        Err(_) => entities.iter().find(|e| e.number == number),
    }
}

fn find_interpolated_by_num(
    entities: &[InterpolatedEntity],
    number: i32,
) -> Option<&InterpolatedEntity> {
    match entities.binary_search_by_key(&number, |e| e.number) {
        Ok(idx) => Some(&entities[idx]),
        Err(_) => entities.iter().find(|e| e.number == number),
    }
}

/// Replace / add colliders for solid brush-model entities (`SOLID_BMODEL`, any `eType`)
/// positioned at `time`: `CG_ClipMoveToEntities` evaluates their `currentState` trajectories at
/// `cg.physicsTime`, while boxes keep their interpolated origin. Entities `CG_BuildSolidList`
/// leaves out ([`is_prediction_solid`]) are never added. Reuses scratch buffers; returns
/// `false` if `entities` contains no such brush model (allowing the caller to borrow `base`
/// directly with zero copies).
#[cfg(test)]
fn fill_colliders_with_movers_at(
    base: &[DynamicEntityCollider],
    entities: &[EntityState],
    time: i32,
    local_client: i32,
    splines: &SplinePaths,
    mover_indices: &mut Vec<usize>,
    out: &mut Vec<DynamicEntityCollider>,
) -> bool {
    mover_indices.clear();
    for (idx, e) in entities.iter().enumerate() {
        if e.solid == SOLID_BMODEL
            && e.modelindex > 0
            && e.number != local_client
            && is_prediction_solid(e)
        {
            mover_indices.push(idx);
        }
    }
    if mover_indices.is_empty() {
        return false;
    }

    // Ensure mover indices are ordered by ascending `entity.number` for O(log M) binary search.
    if mover_indices
        .windows(2)
        .any(|w| entities[w[0]].number > entities[w[1]].number)
    {
        mover_indices.sort_unstable_by_key(|&idx| entities[idx].number);
    }

    out.clear();
    out.reserve(base.len() + mover_indices.len());
    for &c in base {
        let num = match c {
            DynamicEntityCollider::TempBox { entity_num, .. }
            | DynamicEntityCollider::InlineModel { entity_num, .. } => entity_num,
        };
        if mover_indices
            .binary_search_by_key(&num, |&idx| entities[idx].number)
            .is_err()
        {
            out.push(c);
        }
    }
    for &idx in &*mover_indices {
        let m = &entities[idx];
        // `EF_PATH_LINK` train cars sit behind their parents (#142).
        let (origin, angles_deg) = entity_transform_at(m, time, entities, splines);
        out.push(DynamicEntityCollider::InlineModel {
            entity_num: m.number,
            model_idx: m.modelindex as usize,
            origin,
            angles_deg,
        });
    }
    true
}

#[cfg(test)]
mod tests {
    use etgold_net::{Trajectory, TrajectoryType};
    use etgold_physics::{ENTITYNUM_NONE, MAX_SPRINT_TIME};

    use super::*;
    use crate::interp::normalize_angle_360;

    fn standing_player_state(origin: Vec3, command_time: i32) -> PlayerState {
        let mut ps = PlayerState {
            origin,
            command_time,
            mins: STAND_MINS,
            maxs: STAND_MAXS,
            viewheight: STAND_VIEWHEIGHT,
            speed: 320,
            gravity: 800,
            ground_entity_num: ENTITYNUM_NONE,
            ..PlayerState::default()
        };
        ps.stats[STAT_SPRINTTIME] = MAX_SPRINT_TIME as i16;
        // A living player: the engine locks view angles and movement at `health <= 0`.
        ps.stats[STAT_HEALTH] = 100;
        ps
    }

    #[test]
    fn prediction_replays_64_slot_ring_and_matches_exact_server_state() {
        let cm = ClipMap::empty();
        let cfg = PmoveConfig {
            pmove_fixed: true,
            pmove_msec: 8,
            ..PmoveConfig::default()
        };

        let initial_ps = standing_player_state(Vec3::new(0.0, 0.0, 1000.0), 0);
        let mut server_pm = player_state_to_pmove(&initial_ps);
        let mut predictor = PredictionState::new(cfg);

        // Push 70 commands (wrapping the 64-slot ring buffer!) while stepping an identical server.
        let mut all_cmds = Vec::with_capacity(70);
        for tick in 1..=70 {
            let input = PmoveInput {
                server_time: tick * 8,
                forward_move: 127,
                right_move: 64,
                angles: Vec3::new(0.0, 15.0, 0.0),
                ..PmoveInput::default()
            };
            let cmd = pmove_input_to_usercmd(&input, 3);
            all_cmds.push(cmd);
            predictor.record_usercmd(cmd);
            // Server uses the exact same quantized wire cmd!
            let server_input = usercmd_to_pmove_input(&cmd);
            pmove(&mut server_pm, &server_input, &cm, &cfg);

            // Feed initial snapshot at tick 1.
            if tick == 1 {
                predictor.predict_player_state(&initial_ps, tick * 8, &cm, &[]);
            }
        }

        // Now deliver an authoritative snapshot at tick 40 (30 unacked commands remain in buffer).
        let mut mid_pm = player_state_to_pmove(&initial_ps);
        for cmd in &all_cmds[..40] {
            let input = usercmd_to_pmove_input(cmd);
            pmove(&mut mid_pm, &input, &cm, &cfg);
        }
        let mut mid_ps = initial_ps.clone();
        apply_pmove_to_player_state(&mid_pm, &mut mid_ps);

        let predicted_origin = predictor
            .predict_player_state(&mid_ps, 70 * 8, &cm, &[])
            .origin;
        assert_eq!(predictor.last_replayed_count(), 30);
        assert!(
            (predicted_origin - server_pm.origin).length() < 1e-4,
            "predicted={:?} server={:?}",
            predicted_origin,
            server_pm.origin
        );
    }

    #[test]
    fn error_decay_smooths_over_100ms_and_snaps_on_teleport_or_large_error() {
        let cm = ClipMap::empty();
        let mut predictor = PredictionState::new(PmoveConfig::default());

        let base_ps = standing_player_state(Vec3::new(0.0, 0.0, 500.0), 1000);
        predictor.predict_player_state(&base_ps, 1000, &cm, &[]);

        // Push command at 1050ms and predict locally.
        let mut cmd = UserCmd {
            server_time: 1050,
            forward_move: 127,
            ..UserCmd::default()
        };
        cmd.set_view_angles(0.0, 0.0, 0.0);
        predictor.record_usercmd(cmd);
        let local_origin = predictor
            .predict_player_state(&base_ps, 1050, &cm, &[])
            .origin;

        // Server acknowledges 1050ms but nudged player by +20 units on X.
        let mut nudged_ps = predictor.predicted_player_state().clone();
        nudged_ps.origin.x += 20.0;
        predictor.predict_player_state(&nudged_ps, 1050, &cm, &[]);

        assert!((predictor.last_prediction_error - 20.0).abs() < 1e-3);
        // At t=1050 (0ms elapsed), smoothed origin equals previous local_origin.
        assert!((predictor.smoothed_origin(1050).x - local_origin.x).abs() < 1e-3);
        // At t=1100 (50ms elapsed = half of 100ms decay), error is halved (-10 units).
        assert!((predictor.decayed_error_offset(1100).x - (-10.0)).abs() < 1e-3);
        // At t=1150 (100ms elapsed), error is completely decayed to 0.
        assert_eq!(predictor.decayed_error_offset(1150), Vec3::ZERO);

        // Large error (> 128 units) snaps immediately without smoothing.
        let mut cmd = UserCmd {
            server_time: 1200,
            ..UserCmd::default()
        };
        cmd.set_view_angles(0.0, 0.0, 0.0);
        predictor.record_usercmd(cmd);
        predictor.predict_player_state(&nudged_ps, 1200, &cm, &[]);
        let mut warped_ps = predictor.predicted_player_state().clone();
        warped_ps.origin.x += 250.0;
        predictor.predict_player_state(&warped_ps, 1200, &cm, &[]);
        assert!(predictor.last_prediction_error > 128.0);
        assert_eq!(predictor.decayed_error_offset(1200), Vec3::ZERO);

        // EF_TELEPORT_BIT flip also snaps immediately even for small displacement.
        let mut tp_ps = warped_ps.clone();
        tp_ps.command_time = 1250;
        tp_ps.origin.x += 12.0;
        tp_ps.e_flags ^= EF_TELEPORT_BIT;
        predictor.predict_player_state(&tp_ps, 1250, &cm, &[]);
        assert_eq!(predictor.last_prediction_error, 0.0);
        assert_eq!(predictor.decayed_error_offset(1250), Vec3::ZERO);
    }

    #[test]
    fn prediction_ok_reports_reference_codes() {
        let a = standing_player_state(Vec3::ZERO, 100);
        assert_eq!(prediction_ok(&a, &a.clone()), 0);

        let mut b = a.clone();
        b.origin.x += 0.2;
        assert_eq!(prediction_ok(&a, &b), 2);

        let mut c = a.clone();
        c.weapon_time = 50;
        assert_eq!(prediction_ok(&a, &c), 5);

        let mut d = a.clone();
        d.event_sequence += 1;
        assert_eq!(prediction_ok(&a, &d), 11);

        let mut e = a.clone();
        e.stats[STAT_ANTIWARP_DELAY] = 5;
        assert_eq!(prediction_ok(&a, &e), 0, "STAT_ANTIWARP_DELAY is ignored");

        let mut f = a.clone();
        f.ammoclip[1] = 3; // WP_KNIFE is melee and not predicted.
        assert_eq!(prediction_ok(&a, &f), 0);
        f.ammoclip[3] = 3; // WP_MP40.
        assert_eq!(prediction_ok(&a, &f), 22);
    }

    #[test]
    fn nopredict_shows_snapshot_with_latest_command_angles() {
        let cm = ClipMap::empty();
        let mut predictor = PredictionState::new(PmoveConfig::default());
        predictor.config.no_predict = true;
        let base = standing_player_state(Vec3::new(0.0, 0.0, 500.0), 1000);
        let mut cmd = UserCmd {
            server_time: 1050,
            forward_move: 127,
            ..UserCmd::default()
        };
        cmd.set_view_angles(0.0, 90.0, 0.0);
        predictor.record_usercmd(cmd);
        let ps = predictor
            .predict_player_state(&base, 1050, &cm, &[])
            .clone();
        assert_eq!(ps.origin, base.origin, "no movement is predicted");
        assert!((ps.viewangles.y - 90.0).abs() < 0.01);
        assert_eq!(predictor.last_replayed_count(), 0);
    }

    #[test]
    fn demo_playback_copies_snapshot_moves_without_command_angles() {
        let cm = ClipMap::empty();
        let mut predictor = PredictionState::new(PmoveConfig::default());
        predictor.config.demo_playback = true;
        let base = standing_player_state(Vec3::new(0.0, 0.0, 500.0), 1000);
        let mut cmd = UserCmd {
            server_time: 1050,
            forward_move: 127,
            ..UserCmd::default()
        };
        cmd.set_view_angles(0.0, 90.0, 0.0);
        predictor.record_usercmd(cmd);
        let ps = predictor
            .predict_player_state(&base, 1050, &cm, &[])
            .clone();
        assert_eq!(ps.origin, base.origin, "no movement is predicted");
        assert_eq!(
            ps.viewangles, base.viewangles,
            "demo keeps the recorded view"
        );
        assert_eq!(predictor.last_replayed_count(), 0);
    }

    #[test]
    fn showmiss_reports_prediction_misses() {
        let cm = ClipMap::empty();
        let mut predictor = PredictionState::new(PmoveConfig::default());
        predictor.config.show_miss = SHOWMISS_ERRORS | SHOWMISS_COUNTS;
        let base = standing_player_state(Vec3::new(0.0, 0.0, 500.0), 1000);
        predictor.predict_player_state(&base, 1000, &cm, &[]);
        let mut cmd = UserCmd {
            server_time: 1050,
            ..UserCmd::default()
        };
        cmd.set_view_angles(0.0, 0.0, 0.0);
        predictor.record_usercmd(cmd);
        predictor.predict_player_state(&base, 1050, &cm, &[]);
        let mut nudged = predictor.predicted_player_state().clone();
        nudged.origin.y += 5.0;
        predictor.predict_player_state(&nudged, 1050, &cm, &[]);
        assert!(
            predictor
                .stats
                .messages
                .iter()
                .any(|m| m.starts_with("Prediction miss")),
            "{:?}",
            predictor.stats.messages
        );
        assert!(
            predictor
                .stats
                .messages
                .iter()
                .any(|m| m.contains("numPredicted"))
        );
    }

    #[test]
    fn touch_trigger_prediction_expands_objective_triggers() {
        let mut ps = standing_player_state(Vec3::new(0.0, 0.0, 24.0), 0);
        ps.stats[STAT_HEALTH] = 100;
        let near = TriggerVolume {
            entity_num: 70,
            e_type: ET_OID_TRIGGER,
            mins: Vec3::new(60.0, -8.0, 0.0),
            maxs: Vec3::new(80.0, 8.0, 64.0),
            constructed: false,
        };
        let far = TriggerVolume {
            entity_num: 71,
            mins: Vec3::new(200.0, -8.0, 0.0),
            maxs: Vec3::new(220.0, 8.0, 64.0),
            ..near
        };
        let built = TriggerVolume {
            entity_num: 72,
            e_type: ET_CONSTRUCTIBLE,
            constructed: true,
            ..near
        };
        assert_eq!(touch_trigger_prediction(&ps, &[near, far, built]), vec![70]);
        ps.stats[STAT_HEALTH] = 0;
        assert!(touch_trigger_prediction(&ps, &[near]).is_empty());
    }

    /// #262: a followed playerstate is blended inside the snapshot pair, never extrapolated
    /// when `cg.time` falls outside `[snap, nextSnap]`.
    #[test]
    fn followed_playerstate_lerp_is_clamped_to_the_snapshot_pair() {
        let clipmap = ClipMap::empty();
        let mut prev = standing_player_state(Vec3::ZERO, 1000);
        prev.pm_flags = PmFlags::FOLLOW.bits() as i32;
        let mut next = prev.clone();
        next.origin = Vec3::new(100.0, 0.0, 0.0);
        let mut predictor = PredictionState::new(PmoveConfig::default());
        for (cg_time, x) in [(1025, 50.0), (1100, 100.0), (900, 0.0)] {
            let frame = PredictionFrame {
                physics_time: 1000,
                cg_time,
                entities: &[],
            };
            let ps =
                predictor.predict_interpolated(&prev, Some((&next, 1050)), &frame, &clipmap, &[]);
            assert!(
                (ps.origin.x - x).abs() < 1e-3,
                "cg_time {cg_time}: {:?}",
                ps.origin
            );
        }
    }

    /// Hold fire with the mobile MG42 (`WP_MOBILE_MG42 = 30`) at `tick * 8` ms.
    fn mg42_fire(tick: i32) -> UserCmd {
        let input = PmoveInput {
            server_time: tick * 8,
            buttons: Buttons::ATTACK,
            weapon: 30,
            ..PmoveInput::default()
        };
        pmove_input_to_usercmd(&input, 30)
    }

    #[test]
    fn replay_carries_pmove_ext_after_bursts_and_snapshot_corrections() {
        let cm = ClipMap::empty();
        let cfg = PmoveConfig {
            pmove_fixed: true,
            pmove_msec: 8,
            ..PmoveConfig::default()
        };
        let mut initial = standing_player_state(Vec3::new(0.0, 0.0, 1000.0), 0);
        initial.weapon = 30;
        initial.weapons[0] = 1 << 30;
        initial.ammoclip[30] = 150;
        initial.ammo[30] = 300;
        let cmds: Vec<UserCmd> = (1..=12).map(mg42_fire).collect();

        // The server runs every command once; the MG42 heat lives only in `pmoveExt_t`.
        let mut server = player_state_to_pmove(&initial);
        let mut server_after = Vec::new();
        for cmd in &cmds {
            pmove(&mut server, &usercmd_to_pmove_input(cmd), &cm, &cfg);
            server_after.push(server.clone());
        }
        let snapshot = |pm: &PmovePlayerState| {
            let mut ps = initial.clone();
            apply_pmove_to_player_state(pm, &mut ps);
            ps
        };
        let heat = |p: &PredictionState| p.predicted_pmove_state().ext.weap_heat[30];

        let mut predictor = PredictionState::new(cfg);
        for cmd in &cmds[..4] {
            predictor.record_usercmd(*cmd);
        }
        predictor.predict_player_state(&initial, 4 * 8, &cm, &[]);
        let expected = server_after[3].ext.weap_heat[30];
        assert!((heat(&predictor) - expected).abs() < 1e-3);

        // A burst of eight commands before the next prediction, which acknowledges command 4:
        // every new command starts from the ext the last prediction ended with.
        for cmd in &cmds[4..] {
            predictor.record_usercmd(*cmd);
        }
        predictor.predict_player_state(&snapshot(&server_after[3]), 12 * 8, &cm, &[]);
        let expected = server_after[11].ext.weap_heat[30];
        assert!(expected > 60.0, "two MG42 shots: {expected}");
        let predicted = heat(&predictor);
        assert!((predicted - expected).abs() < 1e-3, "{predicted}");

        // The server corrects command 8 (the gun is ready 40ms earlier, so command 9 fires):
        // commands 9..=12 replay from the corrected state and carry the new heat forward.
        let mut corrected = server_after[7].clone();
        corrected.weapon_time -= 40;
        let mut resim = corrected.clone();
        for cmd in &cmds[8..] {
            pmove(&mut resim, &usercmd_to_pmove_input(cmd), &cm, &cfg);
        }
        predictor.predict_player_state(&snapshot(&corrected), 12 * 8, &cm, &[]);
        let expected = resim.ext.weap_heat[30];
        assert!(expected > server_after[11].ext.weap_heat[30] + 40.0);
        let predicted = heat(&predictor);
        assert!((predicted - expected).abs() < 1e-3, "{predicted}");
    }

    fn aim(server_time: i32, pitch: f32, yaw: f32) -> UserCmd {
        let input = PmoveInput {
            server_time,
            angles: Vec3::new(pitch, yaw, 0.0),
            ..PmoveInput::default()
        };
        pmove_input_to_usercmd(&input, 0)
    }

    fn mounted(flags: EntityFlags, view: Vec3) -> PlayerState {
        let mut ps = standing_player_state(Vec3::new(0.0, 0.0, 1000.0), 1000);
        ps.e_flags = flags.bits() as i32;
        ps.viewangles = view;
        ps
    }

    #[test]
    fn mounted_mg42_and_tank_mg_view_limits_come_from_the_mounted_entity() {
        let cm = ClipMap::empty();
        let cfg = PmoveConfig {
            pmove_fixed: true,
            pmove_msec: 8,
            ..PmoveConfig::default()
        };

        // Fixed MG42 (entity 80): `origin2 = (harc 30, varc 20)`, centred on yaw 200.
        let gun = EntityState {
            number: 80,
            origin2: Vec3::new(30.0, 20.0, 0.0),
            angles2: Vec3::new(0.0, 200.0, 0.0),
            ..EntityState::default()
        };
        let entities = [gun];
        let frame = PredictionFrame {
            physics_time: 1000,
            cg_time: 1160,
            entities: &entities,
        };
        let mut ps = mounted(EntityFlags::MG42_ACTIVE, Vec3::new(0.0, 200.0, 0.0));
        ps.viewlocked_ent_num = 80;
        let mut predictor = PredictionState::new(cfg);
        // The mouse keeps turning right 5 degrees a command: a held `cmd.angles` does not keep
        // turning the gun, since each clamp folds the rest into `delta_angles` (`bg_pmove.c`
        // `PM_UpdateViewAngles`).
        for tick in 1..=20 {
            predictor.record_usercmd(aim(1000 + tick * 8, 0.0, 200.0 + tick as f32 * 5.0));
        }
        // Turning at `MG42_YAWSPEED` (2.4 degrees per 8 ms) until the 30-degree arc stops it
        // at 230.
        let yaw = predictor.predict(&ps, &frame, &cm, &[]).viewangles.y;
        assert!((normalize_angle_360(yaw) - 230.0).abs() < 0.1, "{yaw}");

        // `cg_nopredict`: the latest command turns the gun as far as the time it covers allows
        // (50ms at 300 deg/s), inside the gun's arc.
        let mut predictor = PredictionState::new(cfg);
        predictor.config.no_predict = true;
        predictor.record_usercmd(aim(1050, 0.0, 210.0));
        let yaw = predictor.predict(&ps, &frame, &cm, &[]).viewangles.y;
        assert!((normalize_angle_360(yaw) - 210.0).abs() < 0.1, "{yaw}");

        // Tank MG on a tank pitched 10 degrees, aiming 60 degrees off its yaw: the pitch limit is
        // `14 + cos(60) * 10 = 19` on every command (re-seeded, no decay toward 14).
        let tank = EntityState {
            number: 70,
            apos: Trajectory {
                tr_base: Vec3::new(10.0, 45.0, 0.0),
                ..Trajectory::default()
            },
            ..EntityState::default()
        };
        let entities = [tank];
        let frame = PredictionFrame {
            physics_time: 1000,
            cg_time: 1080,
            entities: &entities,
        };
        let ps = mounted(EntityFlags::MOUNTEDTANK, Vec3::new(0.0, 105.0, 0.0));
        let mut predictor = PredictionState::new(cfg);
        predictor.local_tag_parent = Some(70);
        for tick in 1..=10 {
            predictor.record_usercmd(aim(1000 + tick * 8, 40.0, 105.0));
        }
        let pitch = predictor.predict(&ps, &frame, &cm, &[]).viewangles.x;
        assert!((pitch - 19.0).abs() < 0.1, "{pitch}");
    }

    #[test]
    fn spline_movers_collide_where_their_path_puts_them() {
        let lump: [&[(&str, &str)]; 2] = [
            &[
                ("classname", "info_train_spline_main"),
                ("targetname", "a"),
                ("target", "b"),
                ("origin", "0 0 0"),
            ],
            &[
                ("classname", "info_train_spline_main"),
                ("targetname", "b"),
                ("origin", "0 256 0"),
            ],
        ];
        let splines = SplinePaths::from_map_entities(lump.iter().map(|e| e.iter().copied()));
        let truck = EntityState {
            number: 60,
            e_type: ET_MOVER,
            solid: SOLID_BMODEL,
            modelindex: 3,
            effect2_time: 1,
            pos: Trajectory {
                tr_type: TrajectoryType::Spline,
                tr_type_raw: TrajectoryType::Spline.as_i32(),
                tr_time: 1000,
                tr_duration: 1000,
                tr_base: Vec3::ZERO,
                tr_delta: Vec3::new(999.0, 0.0, 0.0),
            },
            ..EntityState::default()
        };
        let (mut indices, mut out) = (Vec::new(), Vec::new());
        let entities = [truck];
        assert!(fill_colliders_with_movers_at(
            &[],
            &entities,
            1500,
            0,
            &splines,
            &mut indices,
            &mut out,
        ));
        let DynamicEntityCollider::InlineModel { origin, .. } = out[0] else {
            panic!("expected an inline model collider, got {:?}", out[0]);
        };
        assert!((origin - Vec3::new(0.0, 128.0, 0.0)).length() < 1e-3);
    }

    #[test]
    fn every_solid_brush_model_collides_at_physics_time() {
        // `CG_ClipMoveToEntities` evaluates every `SOLID_BMODEL` (not just `ET_MOVER`) at
        // `cg.physicsTime`, and never collides with what `CG_BuildSolidList` left out.
        let none = SplinePaths::default();
        let pos = Trajectory {
            tr_type: TrajectoryType::Linear,
            tr_type_raw: TrajectoryType::Linear.as_i32(),
            tr_time: 1000,
            tr_duration: 0,
            tr_base: Vec3::ZERO,
            tr_delta: Vec3::new(100.0, 0.0, 0.0),
        };
        let bmodel = |number: i32, e_type: i32, e_flags: i32| EntityState {
            number,
            e_type,
            e_flags,
            solid: SOLID_BMODEL,
            modelindex: 2,
            pos,
            ..EntityState::default()
        };
        let entities = [
            // An `ET_GENERAL` brush (func_static style), solid.
            bmodel(70, 0, 0),
            // An objective info trigger and a not-yet-built (`EF_NONSOLID_BMODEL`) constructible.
            bmodel(71, ET_OID_TRIGGER, 0),
            bmodel(72, ET_CONSTRUCTIBLE, 0x2),
        ];
        // The interpolated (`cg.time`) collider for entity 70.
        let base = [DynamicEntityCollider::InlineModel {
            entity_num: 70,
            model_idx: 2,
            origin: Vec3::new(55.0, 0.0, 0.0),
            angles_deg: Vec3::ZERO,
        }];
        let (mut indices, mut out) = (Vec::new(), Vec::new());
        assert!(fill_colliders_with_movers_at(
            &base,
            &entities,
            1500,
            0,
            &none,
            &mut indices,
            &mut out,
        ));
        assert_eq!(out.len(), 1, "{out:?}");
        let DynamicEntityCollider::InlineModel {
            entity_num, origin, ..
        } = out[0]
        else {
            panic!("expected an inline model collider, got {:?}", out[0]);
        };
        assert_eq!(entity_num, 70);
        assert!((origin - Vec3::new(50.0, 0.0, 0.0)).length() < 1e-3);
    }

    fn idle_cmd(server_time: i32) -> UserCmd {
        let mut cmd = UserCmd {
            server_time,
            ..UserCmd::default()
        };
        cmd.set_view_angles(0.0, 0.0, 0.0);
        cmd
    }

    #[test]
    fn etmain_stamina_is_predicted_from_pmext_history_not_the_stat_slot() {
        // #228: vanilla never networks stamina; its `stats[8]` is `STAT_XP`. Prediction keeps
        // `pmext->sprintTime` per command and replays from it.
        let clipmap = ClipMap::empty();
        let cfg = PmoveConfig {
            game: GameProfile::Etmain,
            ..PmoveConfig::default()
        };
        let mut pred = PredictionState::new(cfg);
        let mut ps = standing_player_state(Vec3::new(0.0, 0.0, 24.0), 1000);
        ps.stats[STAT_SPRINTTIME] = 0;
        let sprint = |t: i32| UserCmd {
            server_time: t,
            buttons: Buttons::SPRINT.bits() as u8,
            forward_move: 127,
            ..UserCmd::default()
        };
        for t in (1008..=1400).step_by(8) {
            pred.record_usercmd(sprint(t));
        }
        let first = pred.predict_player_state(&ps, 1400, &clipmap, &[]).stats[STAT_SPRINTTIME];
        assert!((17_900..20_000).contains(&first), "{first}");
        // The same snapshot again with more commands: replayed from the history, not reset.
        for t in (1408..=1600).step_by(8) {
            pred.record_usercmd(sprint(t));
        }
        let second = pred.predict_player_state(&ps, 1600, &clipmap, &[]).stats[STAT_SPRINTTIME];
        assert!(second < first, "{second} vs {first}");

        // ET:Legacy re-seeds from the server's stat.
        let mut pred = PredictionState::default();
        for t in (1008..=1400).step_by(8) {
            pred.record_usercmd(sprint(t));
        }
        let legacy = pred.predict_player_state(&ps, 1400, &clipmap, &[]).stats[STAT_SPRINTTIME];
        assert!(legacy < first, "{legacy}");
    }

    /// #306: vanilla `ClientSpawn` zeroes the server's `pmext`, so after a (re)spawn, e.g. a
    /// `map_restart`, the predicted jump delay starts over too (ET:Legacy keeps its rules).
    #[test]
    fn etmain_respawn_clears_the_predicted_jump_delay() {
        let clipmap = ClipMap::empty();
        for (game, cleared) in [(GameProfile::Etmain, true), (GameProfile::Legacy, false)] {
            let mut pred = PredictionState::new(PmoveConfig {
                game,
                ..PmoveConfig::default()
            });
            let ps = standing_player_state(Vec3::new(0.0, 0.0, 24.0), 1000);
            pred.predict_player_state(&ps, 1000, &clipmap, &[]);
            pred.latest_ext.jump_time = 990;
            pred.ext_history.iter_mut().for_each(|e| e.jump_time = 990);

            // Same life: the delay is kept.
            let ps = standing_player_state(Vec3::new(0.0, 0.0, 24.0), 1050);
            pred.predict_player_state(&ps, 1050, &clipmap, &[]);
            assert_eq!(pred.latest_ext.jump_time, 990, "{game:?}");

            let mut spawn = standing_player_state(Vec3::new(0.0, 0.0, 24.0), 1100);
            spawn.pm_flags = PmFlags::RESPAWNED.bits() as i32;
            pred.predict_player_state(&spawn, 1100, &clipmap, &[]);
            let expected = if cleared { 0 } else { 990 };
            assert_eq!(pred.latest_ext.jump_time, expected, "{game:?}");
            assert!(pred.ext_history.iter().all(|e| e.jump_time == expected));
        }
    }

    /// #306: with more than `CMD_BACKUP` usercmds after the snapshot (snapshots stalled by a
    /// slow map load), the commands right after its `commandTime` are gone. Vanilla 2.60b and
    /// ET:Legacy `cg_predict.c` only report "exceeded PACKET_BACKUP on commands" and predict on;
    /// the pass is flagged so the live oracles can tell it apart from a real miss.
    #[test]
    fn exceeding_the_command_backup_is_reported() {
        let clipmap = ClipMap::empty();
        let mut pred = PredictionState::default();
        pred.config.show_miss = SHOWMISS_ERRORS;
        let ps = standing_player_state(Vec3::new(0.0, 0.0, 24.0), 1000);
        let walk = |t: i32| UserCmd {
            server_time: t,
            forward_move: 127,
            ..UserCmd::default()
        };
        // `cmdNum = current - CMD_BACKUP + 1` must still be at or before the snapshot.
        let mut t = 1000;
        pred.record_usercmd(walk(t));
        for _ in 1..CMD_BACKUP {
            t += 8;
            pred.record_usercmd(walk(t));
        }
        pred.predict_player_state(&ps, t, &clipmap, &[]);
        assert!(!pred.stats.exceeded_cmd_backup, "{:?}", pred.stats.messages);

        t += 8;
        pred.record_usercmd(walk(t));
        pred.predict_player_state(&ps, t, &clipmap, &[]);
        assert!(pred.stats.exceeded_cmd_backup);
        assert!(
            pred.stats
                .messages
                .iter()
                .any(|m| m.contains("exceeded PACKET_BACKUP on commands")),
            "{:?}",
            pred.stats.messages
        );
        // Still predicted from the oldest buffered command, not frozen at the snapshot.
        assert_eq!(pred.predicted_player_state().command_time, t);

        // A newer snapshot brings the commands back into the ring.
        let ps = standing_player_state(Vec3::new(0.0, 0.0, 24.0), t - 80);
        pred.predict_player_state(&ps, t, &clipmap, &[]);
        assert!(!pred.stats.exceeded_cmd_backup);
    }

    #[test]
    fn etmain_usercmd_weapons_are_recorded_in_the_internal_numbering() {
        let cfg = PmoveConfig {
            game: GameProfile::Etmain,
            ..PmoveConfig::default()
        };
        let mut pred = PredictionState::new(cfg);
        let n = pred.record_usercmd(UserCmd {
            server_time: 1008,
            weapon: 31, // vanilla WP_MOBILE_MG42
            ..UserCmd::default()
        });
        assert_eq!(pred.cmd_buffer[(n as usize) & CMD_MASK].weapon, 30);
    }

    #[test]
    fn delta_angles_are_written_as_unsigned_wire_shorts() {
        let snap = standing_player_state(Vec3::ZERO, 1000);
        let mut pm = player_state_to_pmove(&snap);
        // Recoil / pitch clamp / mover yaw pushed `delta_angles` into 180..360 degrees.
        pm.delta_angles = Vec3::new(-10.0, -90.0, 0.0);
        let mut predicted = snap.clone();
        apply_pmove_to_player_state(&pm, &mut predicted);
        assert_eq!(predicted.delta_angles, [63716, 49152, 0]);
        let wire = 0..=0xffff;
        assert!(predicted.delta_angles.iter().all(|v| wire.contains(v)));
        // The round trip reads the same angles back.
        let back = player_state_to_pmove(&predicted);
        assert!((back.delta_angles - pm.delta_angles).abs().max_element() < 0.01);

        // The server sends the same unsigned 16-bit values: `CG_PredictionOk` passes.
        let mut server = snap;
        server.delta_angles = [63716, 49152, 0];
        assert_eq!(prediction_ok(&server, &predicted), 0);
    }

    #[test]
    fn zero_speed_zero_gravity_and_standing_maxs_survive_the_round_trip() {
        let mut ps = standing_player_state(Vec3::ZERO, 1000);
        ps.speed = 0; // immobilized
        ps.gravity = 0; // `g_gravity 0`
        ps.pm_flags = PmFlags::DUCKED.bits() as i32;
        let pm = player_state_to_pmove(&ps);
        assert_eq!((pm.speed, pm.gravity), (0, 0));
        assert_eq!(
            pm.maxs.z, DEFAULT_CROUCH_MAX_Z,
            "the active box follows the stance"
        );
        let mut back = ps.clone();
        apply_pmove_to_player_state(&pm, &mut back);
        assert_eq!((back.speed, back.gravity), (0, 0));
        assert_eq!(back.maxs, STAND_MAXS, "`ps.maxs` keeps the standing box");
        assert_eq!(prediction_ok(&ps, &back), 0);
        assert_eq!(player_state_to_pmove(&back).stand_maxs_z, STAND_MAXS.z);

        // Synthetic states without a player box still get spawn defaults.
        let pm = player_state_to_pmove(&PlayerState::default());
        assert_eq!((pm.speed, pm.gravity), (320, 800));
    }

    /// #306: vanilla 2.60b `cg_predict.c` never calls `CG_PredictionOk`: every frame replays
    /// from the snapshot, so a server state within the 0.1-unit tolerance still replaces the
    /// client's own instead of letting tiny differences pile up. ET:Legacy keeps the saved one.
    #[test]
    fn etmain_always_replays_from_the_snapshot() {
        let cm = ClipMap::empty();
        let frame = |physics_time, cg_time| PredictionFrame {
            physics_time,
            cg_time,
            entities: &[],
        };
        for (game, reused) in [(GameProfile::Legacy, true), (GameProfile::Etmain, false)] {
            let mut predictor = PredictionState::new(PmoveConfig {
                game,
                ..PmoveConfig::default()
            });
            predictor.config.optimize_prediction = true;
            let snap = standing_player_state(Vec3::new(0.0, 0.0, 500.0), 1000);
            predictor.predict(&snap, &frame(1000, 1000), &cm, &[]);
            predictor.record_usercmd(idle_cmd(1008));
            let saved = predictor
                .predict(&snap, &frame(1000, 1008), &cm, &[])
                .clone();

            // The server acknowledges 1008 0.05 units away from the prediction.
            let mut next = saved.clone();
            next.origin.x += 0.05;
            predictor.record_usercmd(idle_cmd(1016));
            let ps = predictor
                .predict(&next, &frame(1050, 1016), &cm, &[])
                .clone();
            let from_server = ps.origin.x - saved.origin.x > 0.04;
            assert_eq!(from_server, !reused, "{game:?}: {:?}", ps.origin);
        }
    }

    #[test]
    fn optimize_prediction_reuses_saved_states_across_animation_changes() {
        let cm = ClipMap::empty();
        let mut predictor = PredictionState::new(PmoveConfig::default());
        predictor.config.optimize_prediction = true;
        let mut snap = standing_player_state(Vec3::new(0.0, 0.0, 500.0), 1000);
        snap.legs_anim = 1;
        snap.torso_anim = 2;
        let frame = |physics_time, cg_time| PredictionFrame {
            physics_time,
            cg_time,
            entities: &[],
        };
        predictor.predict(&snap, &frame(1000, 1000), &cm, &[]);
        predictor.record_usercmd(idle_cmd(1008));
        let saved = predictor
            .predict(&snap, &frame(1000, 1008), &cm, &[])
            .clone();

        // The next snapshot acknowledges 1008 exactly as predicted, but the server's animation
        // scripts moved on: the saved state is still reusable.
        let mut next = saved;
        next.legs_anim = 7;
        next.legs_timer = 250;
        next.torso_anim = 9;
        next.torso_timer = 100;
        predictor.record_usercmd(idle_cmd(1016));
        let ps = predictor
            .predict(&next, &frame(1050, 1016), &cm, &[])
            .clone();
        assert_eq!(
            predictor.stats.last_mismatch, 0,
            "no code 9 on anim changes"
        );
        assert_eq!(predictor.stats.num_predicted, 1, "only the new command ran");
        assert_eq!(
            (ps.legs_anim, ps.torso_anim),
            (7, 9),
            "anims follow the snapshot"
        );
    }

    #[test]
    fn teleport_bit_on_a_repeated_command_time_still_snaps() {
        let cm = ClipMap::empty();
        let mut predictor = PredictionState::new(PmoveConfig::default());
        predictor.config.optimize_prediction = true;
        predictor.config.show_miss = SHOWMISS_ERRORS;
        let snap = standing_player_state(Vec3::new(0.0, 0.0, 500.0), 1000);
        predictor.record_usercmd(idle_cmd(1008));
        let frame = |physics_time, cg_time| PredictionFrame {
            physics_time,
            cg_time,
            entities: &[],
        };
        predictor.predict(&snap, &frame(1000, 1008), &cm, &[]);

        // Respawn / `setviewpos` on a snapshot that repeats `ps.commandTime`.
        let mut tp = snap;
        tp.origin.x += 60.0;
        tp.e_flags ^= EF_TELEPORT_BIT;
        predictor.predict(&tp, &frame(1050, 1016), &cm, &[]);
        let ps = predictor.predicted_player_state().clone();
        assert_eq!(predictor.last_prediction_error, 0.0);
        assert_eq!(predictor.raw_error(), Vec3::ZERO);
        assert_eq!(predictor.smoothed_origin(1016), ps.origin);
        assert!((ps.origin.x - 60.0).abs() < 1e-3);
        assert_eq!(
            predictor.stats.num_predicted, 1,
            "saved states were flushed"
        );
        let teleport_reported = |p: &PredictionState| {
            p.stats
                .messages
                .iter()
                .any(|m| m.contains("PredictionTeleport"))
        };
        assert!(teleport_reported(&predictor));

        // The same snapshot on the next frame is not a second teleport.
        predictor.predict(&tp, &frame(1050, 1020), &cm, &[]);
        assert!(!teleport_reported(&predictor));
    }

    #[test]
    fn snapshot_ahead_of_the_prediction_is_not_a_prediction_error() {
        let cm = ClipMap::empty();
        let mut predictor = PredictionState::new(PmoveConfig::default());
        let snap = standing_player_state(Vec3::new(0.0, 0.0, 500.0), 1000);
        predictor.record_usercmd(idle_cmd(1008));
        predictor.predict_player_state(&snap, 1008, &cm, &[]);

        // A stall: the server acknowledges commands beyond everything predicted, after real
        // travel. No state exists at a common time, so nothing is smoothed.
        let mut ahead = snap;
        ahead.command_time = 1100;
        ahead.origin.x += 60.0;
        predictor.predict_player_state(&ahead, 1100, &cm, &[]);
        assert_eq!(predictor.raw_error(), Vec3::ZERO);
        assert_eq!(predictor.smoothed_origin(1100), ahead.origin);
    }

    #[test]
    fn error_is_measured_when_the_last_command_reaches_the_previous_prediction() {
        let cm = ClipMap::empty();
        let mut predictor = PredictionState::new(PmoveConfig::default());
        let snap = standing_player_state(Vec3::new(0.0, 0.0, 500.0), 1000);
        predictor.record_usercmd(idle_cmd(1008));
        predictor.predict_player_state(&snap, 1008, &cm, &[]);
        let old = predictor.predicted_player_state().origin;

        // No new command this frame, but a corrected snapshot at the same command time.
        let mut nudged = snap;
        nudged.origin.y += 3.0;
        predictor.predict_player_state(&nudged, 1012, &cm, &[]);
        let new = predictor.predicted_player_state().origin;
        assert!((predictor.last_prediction_error - 3.0).abs() < 1e-3);
        assert!((predictor.raw_error() - (old - new)).length() < 1e-3);
    }

    #[test]
    fn caught_up_frames_keep_riding_the_ground_mover() {
        let cm = ClipMap::empty();
        let lift = EntityState {
            number: 60,
            e_type: ET_MOVER,
            pos: Trajectory {
                tr_type: TrajectoryType::Linear,
                tr_type_raw: TrajectoryType::Linear.as_i32(),
                tr_time: 1000,
                tr_duration: 0,
                tr_base: Vec3::ZERO,
                tr_delta: Vec3::new(100.0, 0.0, 0.0),
            },
            ..EntityState::default()
        };
        let entities = [lift];
        let mut snap = standing_player_state(Vec3::new(0.0, 0.0, 24.0), 1000);
        snap.ground_entity_num = 60;
        let mut predictor = PredictionState::new(PmoveConfig::default());
        predictor.record_usercmd(idle_cmd(1000));
        let frame = PredictionFrame {
            physics_time: 1000,
            cg_time: 1050,
            entities: &entities,
        };
        // Every command is acknowledged (`!moved`): the rider is still carried to `cg.time`.
        let ps = predictor.predict(&snap, &frame, &cm, &[]).clone();
        assert_eq!(predictor.last_replayed_count(), 0);
        assert!(
            (ps.origin - Vec3::new(5.0, 0.0, 24.0)).length() < 1e-3,
            "{:?}",
            ps.origin
        );
    }

    #[test]
    fn mounted_tank_gunner_rides_tank_mover_without_turning_view_yaw() {
        let cm = ClipMap::empty();
        let tank = EntityState {
            number: 70,
            e_type: ET_MOVER,
            pos: Trajectory {
                tr_type: TrajectoryType::Linear,
                tr_type_raw: TrajectoryType::Linear.as_i32(),
                tr_time: 1000,
                tr_duration: 0,
                tr_base: Vec3::ZERO,
                tr_delta: Vec3::new(100.0, 0.0, 0.0),
            },
            apos: Trajectory {
                tr_type: TrajectoryType::Linear,
                tr_type_raw: TrajectoryType::Linear.as_i32(),
                tr_time: 1000,
                tr_duration: 0,
                tr_base: Vec3::ZERO,
                tr_delta: Vec3::new(0.0, 90.0, 0.0),
            },
            ..EntityState::default()
        };
        let entities = [tank];
        let mut snap = mounted(EntityFlags::MOUNTEDTANK, Vec3::new(0.0, 45.0, 0.0));
        snap.origin = Vec3::new(0.0, 0.0, 64.0);
        snap.ground_entity_num = ENTITYNUM_NONE;
        let mut predictor = PredictionState::new(PmoveConfig::default());
        predictor.local_tag_parent = Some(70);
        predictor.record_usercmd(aim(1008, 0.0, 45.0));

        let frame = PredictionFrame {
            physics_time: 1000,
            cg_time: 1050,
            entities: &entities,
        };
        let ps = predictor.predict(&snap, &frame, &cm, &[]).clone();
        // Carried +5 units along +X with the tank despite `ground_entity_num == ENTITYNUM_NONE`,
        // while keeping the gunner's world aim yaw (not spun by the hull's yaw).
        assert!(
            (ps.origin - Vec3::new(5.0, 0.0, 64.0)).length() < 1e-3,
            "{:?}",
            ps.origin
        );
        assert!(
            (normalize_angle_360(ps.viewangles.y) - 45.0).abs() < 0.1,
            "{:?}",
            ps.viewangles
        );
    }

    #[test]
    fn mover_carry_uses_rendered_pose_across_spline_node_transition() {
        // When `pred_snap == next_snap` (`physics_time = 1050`) starts a new `TR_LINEAR_STOP` /
        // spline node at `tr_time = 1050`, evaluating `next_snap` backwards to `cg_time = 1020`
        // would clamp at `t = 1050` and freeze the rider. Using the rendered entity pose from
        // `snap` carries smoothly and measures zero phantom error across the boundary.
        let cm = ClipMap::empty();
        let next_tank = EntityState {
            number: 60,
            e_type: ET_MOVER,
            pos: Trajectory {
                tr_type: TrajectoryType::LinearStop,
                tr_type_raw: TrajectoryType::LinearStop.as_i32(),
                tr_time: 1050,
                tr_duration: 1000,
                tr_base: Vec3::new(105.0, 0.0, 0.0),
                tr_delta: Vec3::new(100.0, 0.0, 0.0),
            },
            ..EntityState::default()
        };
        let entities = [next_tank];
        let mut next_ps = standing_player_state(Vec3::new(105.0, 0.0, 24.0), 1000);
        next_ps.ground_entity_num = 60;
        let rendered_at = |x: f32| {
            [InterpolatedEntity {
                number: 60,
                e_type: ET_MOVER,
                e_flags: 0,
                origin: Vec3::new(x, 0.0, 0.0),
                angles: Vec3::ZERO,
                velocity: Vec3::new(100.0, 0.0, 0.0),
                inline_model_index: None,
                model_index: 0,
                weapon: 0,
                client_num: 0,
                team_num: 0,
                teleported: false,
                state: next_tank,
            }]
        };
        let mut predictor = PredictionState::new(PmoveConfig::default());
        predictor.record_usercmd(idle_cmd(1000));

        let frame1 = PredictionFrame {
            physics_time: 1050,
            cg_time: 1020,
            entities: &entities,
        };
        let ps1 = predictor
            .predict_interpolated_with_rendered(
                &next_ps,
                None,
                &frame1,
                &rendered_at(102.0),
                &cm,
                &[],
            )
            .clone();
        assert!(
            (ps1.origin - Vec3::new(102.0, 0.0, 24.0)).length() < 1e-3,
            "{:?}",
            ps1.origin
        );

        let frame2 = PredictionFrame {
            physics_time: 1050,
            cg_time: 1030,
            entities: &entities,
        };
        let ps2 = predictor
            .predict_interpolated_with_rendered(
                &next_ps,
                None,
                &frame2,
                &rendered_at(103.0),
                &cm,
                &[],
            )
            .clone();
        assert!(
            (ps2.origin - Vec3::new(103.0, 0.0, 24.0)).length() < 1e-3,
            "{:?}",
            ps2.origin
        );
        assert!(
            predictor.last_prediction_error < 1e-3,
            "err={}",
            predictor.last_prediction_error
        );
        let step = predictor
            .take_frame_mover_step()
            .expect("frame mover step recorded");
        assert!(((step.1.0 - step.0.0) - Vec3::new(1.0, 0.0, 0.0)).length() < 1e-3);
    }
}
