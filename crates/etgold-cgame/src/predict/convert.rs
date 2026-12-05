//! Protocol 84 `playerState_t` / `usercmd_t` <-> `etgold-physics` pmove state conversion.

use super::*;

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

pub(super) fn delta_angles_of(ps: &PlayerState) -> Vec3 {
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
pub(super) const DEFAULT_CROUCH_MAX_Z: f32 = 24.0;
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

/// `ANGLE2SHORT(angle)` as stored in the unsigned 16-bit `playerState_t.delta_angles` netfield.
#[inline]
pub(super) fn delta_angle_to_wire(angle: f32) -> i32 {
    i32::from(angle2short(angle) as u16)
}

/// `PM_UpdateViewAngles`' pitch limit in `ANGLE2SHORT` units (just under 88 degrees).
const PITCH_LIMIT_SHORT: i32 = 16000;

/// View angles of a seated Native vehicle occupant from usercmd `cmd_angles` and
/// `delta_angles` (unsigned 16-bit wire values), applying `PM_UpdateViewAngles`' `±16000` pitch
/// clamp, which seated occupants otherwise skip because they do not run `bg_pmove`.
///
/// Like the reference, a clamped pitch rebases `delta_angles[PITCH]` so that `cmd + delta` sits
/// on the limit. Without the rebase, mouse pitch keeps adding up past the limit until
/// `cmd + delta` wraps through `±180°` as an `i16`, and the view flips between looking straight
/// down and straight up.
#[cfg(test)]
pub(super) fn seated_view_angles(cmd_angles: [i32; 3], delta_angles: &mut [i32; 3]) -> Vec3 {
    seated_view_angles_clamped(cmd_angles, delta_angles, -89.0, 89.0, None)
}

/// [`seated_view_angles`] clamped to explicit seat pitch limits `[pitch_min_deg, pitch_max_deg]`
/// (clamped within `±16000` shorts) and optional relative yaw limits `(base_yaw, yaw_min, yaw_max)`,
/// rebasing `delta_angles` so scrolling past a seat's stops never accumulates dead space.
pub(super) fn seated_view_angles_clamped(
    cmd_angles: [i32; 3],
    delta_angles: &mut [i32; 3],
    pitch_min_deg: f32,
    pitch_max_deg: f32,
    yaw_clamp: Option<(f32, f32, f32)>,
) -> Vec3 {
    let lo = i32::from(angle2short(pitch_min_deg)).clamp(-PITCH_LIMIT_SHORT, PITCH_LIMIT_SHORT);
    let hi = i32::from(angle2short(pitch_max_deg)).clamp(-PITCH_LIMIT_SHORT, PITCH_LIMIT_SHORT);
    let (min_short, max_short) = (lo.min(hi), lo.max(hi));
    let mut out = [0.0f32; 3];
    for (axis, angle) in out.iter_mut().enumerate() {
        let cmd = i32::from(cmd_angles[axis] as i16);
        let mut short = i32::from(cmd.wrapping_add(delta_angles[axis]) as i16);
        if axis == 0 && !(min_short..=max_short).contains(&short) {
            short = short.clamp(min_short, max_short);
            delta_angles[axis] = i32::from(short.wrapping_sub(cmd) as i16 as u16);
        } else if axis == 1
            && let Some((base_yaw, yaw_min, yaw_max)) = yaw_clamp
        {
            let world_yaw = short2angle(short as i16);
            let rel = etgold_physics::shortest_deg_delta(base_yaw, world_yaw);
            if rel < yaw_min || rel > yaw_max {
                let clamped_deg =
                    etgold_physics::normalize_deg_360(base_yaw + rel.clamp(yaw_min, yaw_max));
                short = i32::from(angle2short(clamped_deg));
                delta_angles[axis] = i32::from(short.wrapping_sub(cmd) as i16 as u16);
            }
        }
        *angle = short2angle(short as i16);
    }
    Vec3::from_array(out)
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
