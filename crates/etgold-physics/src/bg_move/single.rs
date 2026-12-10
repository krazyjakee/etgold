//! `PmoveSingle` (`bg_pmove.c`): one movement slice dispatching to the movement functions.

use glam::Vec3;

use super::view::update_lean;
use super::{
    DEFAULT_VIEWHEIGHT, PRONE_BODYHEIGHT_BBOX, PRONE_VIEWHEIGHT, Pm, Pml, set_water_level,
    update_view_angles,
};
use crate::body::pm_check_prone;
use crate::clipmap::angle_vectors;
use crate::contents::{CONTENTS_BODY, MASK_PLAYERSOLID};
use crate::pm_debug::print as dbg;
use crate::pm_events::{pm_footsteps, pm_water_events};
use crate::pmove::{
    Buttons, EXTENDEDPRONE_TIME, EntityFlags, INV_BINOCS, PERS_HWEAPON_USE, PERS_TEAM, PmFlags,
    PmType, PmoveConfig, PmoveInput, PmovePlayerState, PmoveWorld, STAT_HEALTH, STAT_KEYS,
    TEAM_SPECTATOR, WButtons, pm_drop_timers,
};
use crate::weapon::{
    WEAPON_TYPE_MORTAR, WEAPON_TYPE_SCOPED, WEAPON_TYPE_SET, WP_DUMMY_MG42, WeaponState,
    pm_forced_weapon_switches, pm_weapon, pm_weapon_ammo_available, weapon_has_all_types,
    weapon_has_type,
};
use crate::wet_move::STAT_SPRINTTIME;

/// `PmoveSingle` on `pmove->cmd`: like the reference, modifications of the command (talk /
/// heavy-weapon / lean / jump-held clearing) are written back so the next `Pmove` slice of
/// the same usercmd sees them.
pub fn pmove_single_cmd<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    input: &mut PmoveInput,
    world: &W,
    config: &PmoveConfig,
) {
    *input = pmove_single_core(ps, input, world, config);
}

#[allow(clippy::too_many_lines)]
fn pmove_single_core<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    input: &PmoveInput,
    world: &W,
    config: &PmoveConfig,
) -> PmoveInput {
    // `BG_AnimUpdatePlayerStateConditions`, first thing in `PmoveSingle`.
    if ps.view_height as f32 == ps.crouch_view_height {
        ps.eflags.insert(EntityFlags::CROUCHING);
    } else {
        ps.eflags.remove(EntityFlags::CROUCHING);
    }

    // `cg_pmove.tracemask` (`CG_PredictPlayerState`): corpses and spectators fly through bodies.
    let mut tracemask = if matches!(ps.pm_type, PmType::Dead | PmType::Spectator)
        || ps.persistant[PERS_TEAM] == TEAM_SPECTATOR
        || ps.pm_flags.contains(PmFlags::LIMBO)
    {
        MASK_PLAYERSOLID & !CONTENTS_BODY
    } else {
        MASK_PLAYERSOLID
    };
    if ps.pm_type == PmType::Dead {
        ps.eflags.insert(EntityFlags::DEAD);
    }

    ps.water_type = 0;
    ps.water_level = 0;

    // ET:Legacy & No Quarter: server is authoritative over stamina (`STAT_SPRINTTIME`).
    // Vanilla `etmain` and other etmain-derived mods never network it, so continue from `pmext`.
    let sprint_time = if config.dialect().networks_stamina() {
        ps.stats[STAT_SPRINTTIME] as f32
    } else {
        ps.ext.sprint_time
    };

    if ps.health() <= 0 {
        tracemask &= !CONTENTS_BODY;
        ps.eflags.remove(EntityFlags::ZOOMING);
    }

    let mut cmd = *input;
    // ET:Legacy-only: +activate with a lean key strafes unless `cg_activateLean` is set.
    if config.game.is_legacy() && !config.activate_lean && cmd.buttons.contains(Buttons::ACTIVATE) {
        if cmd.wbuttons.contains(WButtons::LEANLEFT) {
            cmd.right_move = -127;
            cmd.wbuttons.toggle(WButtons::LEANLEFT);
        } else if cmd.wbuttons.contains(WButtons::LEANRIGHT) {
            cmd.right_move = 127;
            cmd.wbuttons.toggle(WButtons::LEANRIGHT);
        }
    }

    if i32::from(cmd.forward_move).abs() > 64 || i32::from(cmd.right_move).abs() > 64 {
        cmd.buttons.remove(Buttons::WALKING);
    }

    ps.eflags
        .set(EntityFlags::TALK, cmd.buttons.contains(Buttons::TALK));

    ps.eflags.remove(EntityFlags::FIRING | EntityFlags::ZOOMING);
    if cmd.wbuttons.contains(WButtons::ZOOM)
        && ps.stats[STAT_HEALTH] >= 0
        && ps.weapon_delay == 0
        && ps.weaponstate == WeaponState::Ready as i32
        && ps.stats[STAT_KEYS] & (1 << INV_BINOCS) != 0
        && !weapon_has_type(ps.weapon, WEAPON_TYPE_SCOPED | WEAPON_TYPE_SET)
        && !ps.is_mounted()
        && !ps.eflags.contains(EntityFlags::PRONE_MOVING)
        && ps.grenade_time_left == 0
    {
        ps.eflags.insert(EntityFlags::ZOOMING);
    }

    if !ps.pm_flags.contains(PmFlags::RESPAWNED)
        && ps.pm_type != PmType::Intermission
        && ps.pm_type != PmType::Noclip
        && pm_weapon_ammo_available(ps, config, ps.weapon) != 0
        && !ps.eflags.contains(EntityFlags::ZOOMING)
        && ps.leanf == 0.0
        && (ps.weaponstate == WeaponState::Ready as i32
            || ps.weaponstate == WeaponState::Firing as i32)
        && cmd.buttons.contains(Buttons::ATTACK)
        && !cmd.buttons.contains(Buttons::TALK)
    {
        ps.eflags.insert(EntityFlags::FIRING);
    }

    if ps.pm_flags.contains(PmFlags::RESPAWNED) {
        if ps.health() > 0
            && !cmd.wbuttons.contains(WButtons::RELOAD)
            && !cmd.buttons.contains(Buttons::ATTACK)
            && ps.weapon == cmd.weapon
        {
            ps.pm_flags.remove(PmFlags::RESPAWNED);
        }
        ps.ext.extend_prone_time = EXTENDEDPRONE_TIME;
    }

    if cmd.buttons.contains(Buttons::TALK) {
        cmd.buttons = Buttons::TALK;
        cmd.wbuttons = WButtons::empty();
        cmd.forward_move = 0;
        cmd.right_move = 0;
        cmd.up_move = 0;
        cmd.double_tap = 0;
    }
    if ps.persistant[PERS_HWEAPON_USE] != 0 {
        cmd.forward_move = 0;
        cmd.right_move = 0;
        cmd.up_move = 0;
    }

    let mut pml = Pml::new();
    pml.msec = (cmd.server_time - ps.command_time).clamp(1, 200);
    dbg(1, || {
        format!(
            "# slice t={} msec={} origin=({:.6} {:.6} {:.6}) vel=({:.6} {:.6} {:.6}) flags={:#x} ground={}",
            cmd.server_time,
            pml.msec,
            ps.origin.x,
            ps.origin.y,
            ps.origin.z,
            ps.velocity.x,
            ps.velocity.y,
            ps.velocity.z,
            ps.pm_flags.bits(),
            ps.ground_entity_num
        )
    });
    ps.command_time = cmd.server_time;
    pml.previous_origin = ps.origin;
    pml.previous_velocity = ps.velocity;
    pml.frametime = pml.msec as f32 * 0.001;

    let mut pm = Pm {
        ps,
        world,
        config,
        cmd,
        tracemask,
        pml,
        sprint_time,
        ladder_forward: false,
        ladder_vec: Vec3::ZERO,
    };

    if pm.ps.pm_type != PmType::Freeze && !pm.ps.pm_flags.contains(PmFlags::LIMBO) {
        let ft = pm.pml.frametime;
        let tm = pm.tracemask;
        update_view_angles(pm.ps, &pm.cmd, ft, pm.world, tm);
        let legacy = pm.config.game.is_legacy();
        update_lean(pm.ps, &mut pm.cmd, pm.pml.msec, pm.world, legacy);
    }
    let (f, r, _) = angle_vectors(pm.ps.view_angles);
    pm.pml.forward = f;
    pm.pml.right = r;

    if pm.cmd.up_move < 10 {
        pm.ps.pm_flags.remove(PmFlags::JUMP_HELD);
    }

    if pm.cmd.forward_move < 0 {
        pm.ps.pm_flags.insert(PmFlags::BACKWARDS_RUN);
    } else if pm.cmd.forward_move > 0 || pm.cmd.right_move != 0 {
        pm.ps.pm_flags.remove(PmFlags::BACKWARDS_RUN);
    }

    if matches!(
        pm.ps.pm_type,
        PmType::Dead | PmType::Freeze | PmType::Intermission
    ) || pm
        .ps
        .pm_flags
        .intersects(PmFlags::LIMBO | PmFlags::TIME_LOCKPLAYER)
    {
        pm.cmd.forward_move = 0;
        pm.cmd.right_move = 0;
        pm.cmd.up_move = 0;
    }

    match pm.ps.pm_type {
        PmType::Spectator => {
            pm.check_duck();
            pm.fly_move();
            pm_drop_timers(pm.ps, pm.pml.msec);
            finish(pm.ps, &pm.cmd);
            return pm.cmd;
        }
        PmType::Noclip => {
            pm.noclip_move();
            pm_drop_timers(pm.ps, pm.pml.msec);
            finish(pm.ps, &pm.cmd);
            return pm.cmd;
        }
        PmType::Freeze | PmType::Intermission => {
            finish(pm.ps, &pm.cmd);
            return pm.cmd;
        }
        PmType::Normal => {
            if weapon_has_all_types(pm.ps.weapon, WEAPON_TYPE_MORTAR | WEAPON_TYPE_SET) {
                pm.cmd.forward_move = 0;
                pm.cmd.right_move = 0;
                pm.cmd.up_move = 0;
            }
        }
        PmType::Dead => {}
    }

    set_water_level(pm.ps, pm.world);
    pm.pml.previous_waterlevel = pm.ps.water_level;

    let locals = pm.pml.locals();
    if !pm_check_prone(pm.ps, &pm.cmd, pm.world, pm.config, &locals, pm.tracemask) {
        pm.check_duck();
    } else {
        // `PM_CheckProne` set the prone box in `ps.mins` / `ps.maxs`.
        pm.ps.maxs.z = PRONE_BODYHEIGHT_BBOX;
        pm.ps.view_height = PRONE_VIEWHEIGHT;
    }

    pm.ground_trace();

    if pm.ps.pm_type == PmType::Dead {
        pm.dead_move();
    } else {
        let locals = pm.pml.locals();
        pm_forced_weapon_switches(pm.ps, &pm.cmd, pm.config, &locals);
    }

    pm.check_ladder_move();
    pm_drop_timers(pm.ps, pm.pml.msec);

    if pm.pml.ladder {
        pm.ladder_move();
    } else if pm.ps.pm_flags.contains(PmFlags::TIME_WATERJUMP) {
        pm.water_jump_move();
    } else if pm.ps.water_level > 1 {
        pm.water_move();
    } else if !pm.ps.eflags.contains(EntityFlags::MOUNTEDTANK) {
        if pm.pml.walking {
            pm.walk_move();
        } else {
            pm.air_move();
        }
    } else {
        pm.ps.velocity = Vec3::ZERO;
        pm.ps.view_height = DEFAULT_VIEWHEIGHT;
    }

    pm.sprint();

    pm.ground_trace();
    set_water_level(pm.ps, pm.world);

    let locals = pm.pml.locals();
    let ground = pm.pml.ground();
    if pm.config.game.is_legacy() {
        pm_footsteps(pm.ps, &pm.cmd, &locals, &ground, pm.config);
        pm_weapon(pm.ps, &pm.cmd, pm.config, &locals, &ground);
    } else {
        // Vanilla `PmoveSingle` runs `PM_Weapon()` before `PM_Footsteps()`, which fixes the
        // order of their events in the `ps.events` ring.
        pm_weapon(pm.ps, &pm.cmd, pm.config, &locals, &ground);
        pm_footsteps(pm.ps, &pm.cmd, &locals, &ground, pm.config);
    }
    pm_water_events(pm.ps, &locals, pm.config.dialect());

    pm.finish_velocity();

    pm.store_sprint();
    dbg(1, || {
        let p = &pm.ps;
        format!(
            "# end origin=({:.6} {:.6} {:.6}) vel=({:.6} {:.6} {:.6}) flags={:#x} ground={}",
            p.origin.x,
            p.origin.y,
            p.origin.z,
            p.velocity.x,
            p.velocity.y,
            p.velocity.z,
            p.pm_flags.bits(),
            p.ground_entity_num
        )
    });
    let dummy = WP_DUMMY_MG42 as usize;
    pm.ps.ammo[dummy] = pm.ps.ext.weap_heat[dummy] as i32;
    finish(pm.ps, &pm.cmd);
    pm.cmd
}

fn finish(ps: &mut PmovePlayerState, cmd: &PmoveInput) {
    ps.old_buttons = cmd.buttons;
    ps.old_wbuttons = cmd.wbuttons;
}
