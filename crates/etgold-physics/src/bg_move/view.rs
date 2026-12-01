//! `PM_UpdateLean` and `PM_UpdateViewAngles` (`bg_pmove.c`).

use glam::Vec3;

use super::{
    LEAN_MAX, LEAN_TIME_FR, LEAN_TIME_TO, MG42_YAWSPEED, STAT_DEAD_YAW, STAT_LEAN_LEFT,
    STAT_LEAN_RIGHT, STAT_PS_FLAGS, angle_norm_180, angle_norm_360, angle2short, ma, short2angle,
};
use crate::body::{
    PLAYER_HEAD_PRONE_MAXS, PLAYER_HEAD_PRONE_MINS, PLAYER_LEGS_PRONE_MAXS, PLAYER_LEGS_PRONE_MINS,
    head_collision_box_offset, legs_collision_box_offset, pm_trace_all,
};
use crate::clipmap::angle_vectors;
use crate::contents::{CONTENTS_BODY, CONTENTS_CORPSE, MASK_PLAYERSOLID};
use crate::pmove::{
    EntityFlags, PmFlags, PmType, PmoveInput, PmovePlayerState, PmoveWorld, WButtons,
};
use crate::weapon::{
    WEAPON_TYPE_MG, WEAPON_TYPE_MORTAR, WEAPON_TYPE_SET, WP_DYNAMITE, WeaponState,
    weapon_has_all_types,
};

/// `PM_UpdateLean`; `msec` is `pml.msec`. May clear `cmd.right_move`. `legacy` publishes the
/// lean direction in ET:Legacy's `stats[STAT_PS_FLAGS]` (vanilla `etmain` has no such stat).
pub(super) fn update_lean<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    cmd: &mut PmoveInput,
    msec: i32,
    world: &W,
    legacy: bool,
) {
    let mut leaning = 0;
    let mut leanofs = ps.leanf;

    if cmd
        .wbuttons
        .intersects(WButtons::LEANLEFT | WButtons::LEANRIGHT)
        && (ps.pm_type == PmType::Spectator
            || ((cmd.forward_move == 0 && cmd.up_move <= 0)
                && !ps.is_mounted()
                && !ps.eflags.contains(EntityFlags::FIRING)
                && !ps.eflags.contains(EntityFlags::DEAD)
                && !ps.eflags.contains(EntityFlags::PRONE)
                && !(ps.weaponstate == WeaponState::Firing as i32 && ps.weapon == WP_DYNAMITE)
                && !weapon_has_all_types(ps.weapon, WEAPON_TYPE_MORTAR | WEAPON_TYPE_SET)))
    {
        if cmd.wbuttons.contains(WButtons::LEANLEFT) {
            leaning -= 1;
        }
        if cmd.wbuttons.contains(WButtons::LEANRIGHT) {
            leaning += 1;
        }
    }

    if leaning == 0 {
        if leanofs > 0.0 {
            leanofs -= (msec as f32 / LEAN_TIME_FR) * LEAN_MAX;
            if leanofs < 0.0 {
                leanofs = 0.0;
            }
            ps.leanf = leanofs;
        } else if leanofs < 0.0 {
            leanofs += (msec as f32 / LEAN_TIME_FR) * LEAN_MAX;
            if leanofs > 0.0 {
                leanofs = 0.0;
            }
            ps.leanf = leanofs;
        }
        if legacy {
            ps.stats[STAT_PS_FLAGS] &= !(STAT_LEAN_LEFT | STAT_LEAN_RIGHT);
        }
        if leanofs == 0.0 {
            return;
        }
    } else if leaning > 0 {
        if leanofs < LEAN_MAX {
            leanofs += (msec as f32 / LEAN_TIME_TO) * LEAN_MAX;
        }
        if leanofs > LEAN_MAX {
            leanofs = LEAN_MAX;
        }
        if legacy {
            ps.stats[STAT_PS_FLAGS] |= STAT_LEAN_RIGHT;
        }
    } else {
        if leanofs > -LEAN_MAX {
            leanofs -= (msec as f32 / LEAN_TIME_TO) * LEAN_MAX;
        }
        if leanofs < -LEAN_MAX {
            leanofs = -LEAN_MAX;
        }
        if legacy {
            ps.stats[STAT_PS_FLAGS] |= STAT_LEAN_LEFT;
        }
    }

    let mut start = ps.origin;
    start.z += ps.view_height as f32;
    let mut viewangles = ps.view_angles;
    viewangles.z += leanofs / 2.0;
    let (_, right, _) = angle_vectors(viewangles);
    let end = ma(start, leanofs, right);
    let tmins = Vec3::new(-8.0, -8.0, -7.0);
    let tmaxs = Vec3::new(8.0, 8.0, 4.0);
    let trace = world.trace(start, end, tmins, tmaxs, MASK_PLAYERSOLID);
    ps.leanf = leanofs * trace.fraction;

    if ps.leanf != 0.0 && ps.pm_type != PmType::Spectator {
        cmd.right_move = 0;
    }
}

/// `PM_UpdateViewAngles`, operating on `usercmd_t` shorts like the reference.
#[allow(clippy::too_many_lines)]
pub fn update_view_angles<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    cmd: &PmoveInput,
    frametime: f32,
    world: &W,
    tracemask: u32,
) {
    let cmd_angles = [
        angle2short(cmd.angles.x),
        angle2short(cmd.angles.y),
        angle2short(cmd.angles.z),
    ];
    let mut delta = [
        angle2short(ps.delta_angles.x),
        angle2short(ps.delta_angles.y),
        angle2short(ps.delta_angles.z),
    ];
    let store = |ps: &mut PmovePlayerState, delta: &[i32; 3]| {
        let d = |v: i32| short2angle(i32::from(v as i16));
        ps.delta_angles = Vec3::new(d(delta[0]), d(delta[1]), d(delta[2]));
    };

    if ps.pm_type == PmType::Intermission || ps.pm_flags.contains(PmFlags::TIME_LOCKPLAYER) {
        let v = ps.view_angles.to_array();
        for i in 0..3 {
            delta[i] = angle2short(v[i]) - cmd_angles[i];
        }
        store(ps, &delta);
        return;
    }

    if ps.pm_type != PmType::Spectator && ps.health() <= 0 {
        let temp = (cmd_angles[1] + delta[1]) as i16;
        ps.stats[STAT_DEAD_YAW] = i32::from(temp);
        return;
    }

    let old = ps.view_angles;
    let mut view = ps.view_angles.to_array();
    for i in 0..3 {
        let mut temp = i32::from((cmd_angles[i] + delta[i]) as i16);
        if i == 0 {
            if temp > 16000 {
                delta[i] = 16000 - cmd_angles[i];
                temp = 16000;
            } else if temp < -16000 {
                delta[i] = -16000 - cmd_angles[i];
                temp = -16000;
            }
        }
        view[i] = short2angle(temp);
    }
    ps.view_angles = Vec3::from_array(view);

    let set_delta = |ps: &PmovePlayerState, delta: &mut [i32; 3], axis: usize| {
        delta[axis] = angle2short(ps.view_angles.to_array()[axis]) - cmd_angles[axis];
    };

    if ps.is_mounted() {
        let mut yaw = ps.view_angles.y;
        let old_yaw = old.y;
        if yaw - old_yaw > 180.0 {
            yaw -= 360.0;
        }
        if yaw - old_yaw < -180.0 {
            yaw += 360.0;
        }
        if yaw > old_yaw {
            if yaw - old_yaw > MG42_YAWSPEED * frametime {
                ps.view_angles.y = old_yaw + MG42_YAWSPEED * frametime;
                set_delta(ps, &mut delta, 1);
            }
        } else if old_yaw > yaw && old_yaw - yaw > MG42_YAWSPEED * frametime {
            ps.view_angles.y = old_yaw - MG42_YAWSPEED * frametime;
            set_delta(ps, &mut delta, 1);
        }

        let mut arc_max = ps.ext.varc;
        let arc_min;
        if ps.eflags.contains(EntityFlags::AAGUN_ACTIVE) {
            arc_min = 0.0;
        } else if ps.eflags.contains(EntityFlags::MOUNTEDTANK) {
            arc_min = 14.0;
            arc_max = 50.0;
            let a = angle_norm_180(ps.ext.centerangles.y - ps.view_angles.y);
            let angle = (f64::from(a) * f64::from(std::f32::consts::PI) / 180.0).cos() as f32;
            let angle = -angle_norm_360(angle * angle_norm_180(0.0 - ps.ext.centerangles.x));
            // The reference writes the slope-adjusted centre back into `pmext` (so further
            // slices of the same command compound it); the server re-seeds `centerangles` from
            // the tank before every command (`ClientThink_real`) and so does prediction.
            ps.ext.centerangles.x = angle;
        } else {
            arc_min = ps.ext.varc / 2.0;
        }
        let arc_diff = angle_norm_180(ps.view_angles.x - ps.ext.centerangles.x);
        if arc_diff > arc_min {
            ps.view_angles.x = angle_norm_180(ps.ext.centerangles.x + arc_min);
            set_delta(ps, &mut delta, 0);
        } else if arc_diff < -arc_max {
            ps.view_angles.x = angle_norm_180(ps.ext.centerangles.x - arc_max);
            set_delta(ps, &mut delta, 0);
        }
        if !ps.eflags.contains(EntityFlags::MOUNTEDTANK) {
            let arc = ps.ext.harc;
            let arc_diff = angle_norm_180(ps.view_angles.y - ps.ext.centerangles.y);
            if arc_diff > arc {
                ps.view_angles.y = angle_norm_180(ps.ext.centerangles.y + arc);
                set_delta(ps, &mut delta, 1);
            } else if arc_diff < -arc {
                ps.view_angles.y = angle_norm_180(ps.ext.centerangles.y - arc);
                set_delta(ps, &mut delta, 1);
            }
        }
    } else if weapon_has_all_types(ps.weapon, WEAPON_TYPE_MORTAR | WEAPON_TYPE_SET) {
        let degs_sec = 60.0_f32;
        let pitch_max = 30.0_f32;
        let mut yaw = ps.view_angles.y;
        let old_yaw = old.y;
        if yaw - old_yaw > 180.0 {
            yaw -= 360.0;
        }
        if yaw - old_yaw < -180.0 {
            yaw += 360.0;
        }
        if yaw > old_yaw {
            if yaw - old_yaw > degs_sec * frametime {
                ps.view_angles.y = old_yaw + degs_sec * frametime;
                set_delta(ps, &mut delta, 1);
            }
        } else if old_yaw > yaw && old_yaw - yaw > degs_sec * frametime {
            ps.view_angles.y = old_yaw - degs_sec * frametime;
            set_delta(ps, &mut delta, 1);
        }
        let mut pitch = ps.view_angles.x;
        let old_pitch = old.x;
        if pitch - old_pitch > 180.0 {
            pitch -= 360.0;
        }
        if pitch - old_pitch < -180.0 {
            pitch += 360.0;
        }
        if pitch > old_pitch {
            if pitch - old_pitch > degs_sec * frametime {
                ps.view_angles.x = old_pitch + degs_sec * frametime;
                set_delta(ps, &mut delta, 0);
            }
        } else if old_pitch > pitch && old_pitch - pitch > degs_sec * frametime {
            ps.view_angles.x = old_pitch - degs_sec * frametime;
            set_delta(ps, &mut delta, 0);
        }
        let mwa = ps.ext.mounted_weapon_angles;
        let mut yaw_diff = ps.view_angles.y - mwa.y;
        if yaw_diff > 180.0 {
            yaw_diff -= 360.0;
        } else if yaw_diff < -180.0 {
            yaw_diff += 360.0;
        }
        if yaw_diff > 30.0 {
            ps.view_angles.y = angle_norm_180(mwa.y + 30.0);
            set_delta(ps, &mut delta, 1);
        } else if yaw_diff < -30.0 {
            ps.view_angles.y = angle_norm_180(mwa.y - 30.0);
            set_delta(ps, &mut delta, 1);
        }
        let mut pitch_diff = ps.view_angles.x - mwa.x;
        if pitch_diff > 180.0 {
            pitch_diff -= 360.0;
        } else if pitch_diff < -180.0 {
            pitch_diff += 360.0;
        }
        if pitch_diff > pitch_max - 10.0 {
            ps.view_angles.x = angle_norm_180(mwa.x + (pitch_max - 10.0));
            set_delta(ps, &mut delta, 0);
        } else if pitch_diff < -pitch_max {
            ps.view_angles.x = angle_norm_180(mwa.x - pitch_max);
            set_delta(ps, &mut delta, 0);
        }
    } else if ps.eflags.contains(EntityFlags::PRONE) {
        let mut pitch_max = 40.0_f32;
        let old_yaw = old.y;
        let mwa = ps.ext.mounted_weapon_angles;

        if weapon_has_all_types(ps.weapon, WEAPON_TYPE_MG | WEAPON_TYPE_SET) {
            pitch_max = 20.0;
            let mut yaw_diff = ps.view_angles.y - mwa.y;
            if yaw_diff > 180.0 {
                yaw_diff -= 360.0;
            } else if yaw_diff < -180.0 {
                yaw_diff += 360.0;
            }
            if yaw_diff > 20.0 {
                ps.view_angles.y = angle_norm_180(mwa.y + 20.0);
                set_delta(ps, &mut delta, 1);
            } else if yaw_diff < -20.0 {
                ps.view_angles.y = angle_norm_180(mwa.y - 20.0);
                set_delta(ps, &mut delta, 1);
            }
        }

        let mut pitch_diff = ps.view_angles.x - mwa.x;
        if pitch_diff > 180.0 {
            pitch_diff -= 360.0;
        } else if pitch_diff < -180.0 {
            pitch_diff += 360.0;
        }
        if pitch_diff > pitch_max {
            ps.view_angles.x = angle_norm_180(mwa.x + pitch_max);
            set_delta(ps, &mut delta, 0);
        } else if pitch_diff < -pitch_max {
            ps.view_angles.x = angle_norm_180(mwa.x - pitch_max);
            set_delta(ps, &mut delta, 0);
        }

        // Check if we rotated into a wall with our legs or head; if so, nudge away or undo yaw.
        if ps.view_angles.y != old_yaw {
            let prone_wall_mask = tracemask & !(CONTENTS_BODY | CONTENTS_CORPSE);
            let legs_end = ps.origin + legs_collision_box_offset(ps.view_angles, ps.eflags);
            let legs_start = ps.origin + legs_collision_box_offset(old, ps.eflags);
            let tr = world.trace(
                legs_start,
                legs_end,
                PLAYER_LEGS_PRONE_MINS,
                PLAYER_LEGS_PRONE_MAXS,
                prone_wall_mask,
            );
            let probe = if tr.fraction != 1.0 || tr.start_solid || tr.all_solid {
                Some((legs_end - legs_start, tr.plane_normal))
            } else {
                let head_end = ps.origin + head_collision_box_offset(ps.view_angles, ps.eflags);
                let head_start = ps.origin + head_collision_box_offset(old, ps.eflags);
                let tr = world.trace(
                    head_start,
                    head_end,
                    PLAYER_HEAD_PRONE_MINS,
                    PLAYER_HEAD_PRONE_MAXS,
                    prone_wall_mask,
                );
                (tr.fraction != 1.0 || tr.start_solid || tr.all_solid)
                    .then_some((head_end - head_start, tr.plane_normal))
            };
            if let Some((d, n)) = probe {
                let bump = Vec3::new(d.x.abs() * n.x, d.y.abs() * n.y, d.z.abs() * n.z);
                let end = ps.origin + bump;
                let tr = pm_trace_all(ps, world, end, end, tracemask);
                if tr.fraction != 1.0 || tr.start_solid || tr.all_solid {
                    ps.view_angles.y = old_yaw;
                    set_delta(ps, &mut delta, 1);
                } else {
                    ps.origin = end;
                }
            }
        }
    }

    store(ps, &delta);
}
