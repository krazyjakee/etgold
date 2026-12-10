//! Weapon changes and reloads (`PM_BeginWeaponChange`, `PM_FinishWeaponChange`,
//! `PM_BeginWeaponReload`, `PM_CheckForReload`, `PM_SwitchIfEmpty`) and the stance-forced
//! switches of `PmoveSingle`.

use super::{
    AIMSPREAD_MAXSPREAD, ANIM_TOGGLEBIT, ATTRIBUT_AKIMBO, ATTRIBUT_SILENCED, DROPPING,
    DROPPING_TORELOAD, FIRING, FIRING_MODE_AUTOMATIC, FIRING_MODE_ONE_SHOT,
    FIRING_MODE_SEMI_AUTOMATIC, FIRING_MODE_THROWABLE, RAISING, RAISING_TORELOAD, READY, RELOADING,
    WEAP_ALTSWITCHFROM, WEAP_ALTSWITCHTO, WEAP_DROP, WEAP_RAISE, WEAPON_TYPE_GRENADE,
    WEAPON_TYPE_MG, WEAPON_TYPE_MORTAR, WEAPON_TYPE_PISTOL, WEAPON_TYPE_RIFLE,
    WEAPON_TYPE_RIFLENADE, WEAPON_TYPE_SCOPED, WEAPON_TYPE_SET, WP_DYNAMITE, WP_GRENADE_LAUNCHER,
    WP_GRENADE_PINEAPPLE, WP_LANDMINE, WP_NONE, WP_PANZERFAUST, WP_SATCHEL, WP_SATCHEL_DET,
    WP_SMOKE_BOMB, WP_SMOKE_MARKER, ammo_slot, clear_weapon_bit, continue_weapon_anim, fast_reload,
    idle_anim_for_weapon, is_valid_weapon_for, owns_weapon, reload_anim_for_weapon,
    start_weapon_anim, weapon_entry, weapon_entry_for,
};
use crate::game_profile::GameProfile;
use crate::pm_events::{
    EV_CHANGE_WEAPON, EV_CHANGE_WEAPON_2, EV_FILL_CLIP, EV_NOAMMO, bg_add_predictable_event,
};
use crate::pmove::{
    Buttons, EntityFlags, ForcedWeaponSelect, PmFlags, PmoveConfig, PmoveInput, PmoveLocals,
    PmovePlayerState, WButtons,
};

/// `PM_BeginWeaponReload`.
pub(super) fn pm_begin_weapon_reload(
    ps: &mut PmovePlayerState,
    cmd: &PmoveInput,
    config: &PmoveConfig,
    weapon: i32,
) {
    // Only allow reload if the weapon isn't already occupied (firing is okay).
    if ps.weaponstate != READY && ps.weaponstate != FIRING {
        return;
    }
    if !is_valid_weapon_for(config.game, weapon) {
        return;
    }
    let wd = weapon_entry_for(config.game, weapon);
    if !wd.use_ammo {
        return;
    }
    // No reloading with a full clip.
    if ps.ammoclip[ammo_slot(wd.clip_index)] >= wd.max_clip {
        if wd.attributes & ATTRIBUT_AKIMBO != 0 {
            let side = weapon_entry_for(config.game, wd.akimbo_side_arm);
            // Reference quirk: the side arm's max clip is looked up through its clip index.
            if ps.ammoclip[ammo_slot(side.clip_index)]
                >= weapon_entry_for(config.game, side.clip_index).max_clip
            {
                return;
            }
        } else {
            return;
        }
    }
    // No reload when leaning (except throwables).
    if ps.leanf != 0.0 && wd.firing_mode & FIRING_MODE_THROWABLE == 0 {
        return;
    }
    if wd.kind & WEAPON_TYPE_MORTAR == 0 {
        let anim = reload_anim_for_weapon(config, ps.weapon);
        continue_weapon_anim(ps, cmd, anim);
    }

    // Okay to reload while overheating without tacking the reload time onto the end of the
    // current weaponTime.
    let mut reload_time = wd.reload_time;
    if fast_reload(config, weapon) {
        // `reloadTime *= .65f` (int * float, truncated).
        reload_time = (reload_time as f32 * 0.65) as i32;
    }
    if ps.weaponstate == READY {
        ps.weapon_time += reload_time;
    } else if ps.weapon_time < reload_time {
        ps.weapon_time += reload_time - ps.weapon_time;
    }

    ps.weaponstate = RELOADING;
    if wd.use_clip {
        bg_add_predictable_event(ps, EV_FILL_CLIP, 0);
    }
}

/// `PM_BeginWeaponChange`. `pml` supplies `pml.forward` / `pml.right`, which centre a set
/// weapon's arcs (`mountedWeaponAngles`).
pub(crate) fn pm_begin_weapon_change(
    ps: &mut PmovePlayerState,
    cmd: &PmoveInput,
    game: crate::GameProfile,
    pml: &PmoveLocals,
    old_weapon: i32,
    new_weapon: i32,
    reload: bool,
) {
    if ps.pm_flags.contains(PmFlags::RESPAWNED) {
        return;
    }
    if !is_valid_weapon_for(game, new_weapon) || !owns_weapon(ps.weapons, new_weapon) {
        return;
    }
    if matches!(ps.weaponstate, DROPPING | DROPPING_TORELOAD | RELOADING) {
        return;
    }
    let old = weapon_entry_for(game, old_weapon);
    // Don't allow another switch while still swapping the alt weapon.
    let anim = ps.weap_anim & !ANIM_TOGGLEBIT;
    if old.weap_alts != 0
        && ps.weaponstate == RAISING
        && (anim == WEAP_ALTSWITCHFROM || anim == WEAP_ALTSWITCHTO)
    {
        return;
    }
    // Don't allow change during spinup or while holding a hot potato.
    if ps.weapon_delay != 0 || ps.grenade_time_left > 0 {
        return;
    }

    let mut new_weapon = new_weapon;
    if new_weapon == old.weap_alts {
        // It's an alt mode, play a different anim.
        if old.kind & WEAPON_TYPE_RIFLENADE == 0 || ps.ammoclip[ammo_slot(old.ammo_index)] != 0 {
            bg_add_predictable_event(ps, EV_CHANGE_WEAPON_2, 0);
            if old.kind & WEAPON_TYPE_PISTOL != 0 && old.attributes & ATTRIBUT_SILENCED != 0 {
                start_weapon_anim(ps, cmd, WEAP_ALTSWITCHTO);
                ps.weapon_time += weapon_entry_for(game, new_weapon).alt_switch_time_to;
            }
            if weapon_entry_for(game, new_weapon).kind & WEAPON_TYPE_SET != 0 {
                // `AxisToAngles({ pml.forward, forward x right, pml.right })`: pitch and yaw come
                // from `pml.forward`, which `PM_WalkMove` projected onto the ground plane (and
                // `PM_AirMove` flattened), so a set mortar / bipod centres on the slope, not on
                // the view pitch. The roll is never read.
                ps.ext.mounted_weapon_angles = crate::bg_move::vectoangles(pml.forward);
            }
        }
    } else {
        // Ensure the side-arm / rifle-grenade variant matches the attachment state.
        let nw = weapon_entry_for(game, new_weapon);
        let ssa = ps.ext.silenced_side_arm;
        if (nw.kind & WEAPON_TYPE_PISTOL != 0
            && nw.attributes & ATTRIBUT_AKIMBO == 0
            && ((nw.attributes & ATTRIBUT_SILENCED != 0 && ssa & 1 == 0)
                || (nw.attributes & ATTRIBUT_SILENCED == 0 && ssa & 1 != 0)))
            || (nw.kind & WEAPON_TYPE_RIFLE != 0 && ssa & 2 != 0 && nw.weap_alts != 0)
            || (nw.kind & WEAPON_TYPE_RIFLENADE != 0 && ssa & 2 == 0 && nw.weap_alts != 0)
        {
            new_weapon = nw.weap_alts;
            ps.weapon_delay +=
                old.switch_time_begin + weapon_entry_for(game, new_weapon).switch_time_finish;
        }
        bg_add_predictable_event(ps, EV_CHANGE_WEAPON, 0);
        start_weapon_anim(ps, cmd, WEAP_DROP);
        ps.weapon_time += old.switch_time_begin;
    }

    ps.next_weapon = new_weapon;
    ps.weaponstate = if reload { DROPPING_TORELOAD } else { DROPPING };
}

/// `PM_FinishWeaponChange`.
pub(super) fn pm_finish_weapon_change(
    ps: &mut PmovePlayerState,
    cmd: &PmoveInput,
    game: crate::GameProfile,
) {
    let old_weapon = ps.weapon;
    let mut new_weapon = ps.next_weapon;
    if !is_valid_weapon_for(game, new_weapon) || !owns_weapon(ps.weapons, new_weapon) {
        new_weapon = WP_NONE;
    }

    ps.weapon = new_weapon;
    ps.weaponstate = if ps.weaponstate == DROPPING_TORELOAD {
        RAISING_TORELOAD
    } else {
        RAISING
    };

    let nw = weapon_entry_for(game, new_weapon);
    if nw.kind & WEAPON_TYPE_SCOPED != 0 {
        // Initially at lowest accuracy.
        ps.aim_spread_scale = AIMSPREAD_MAXSPREAD;
        ps.aim_spread_scale_float = AIMSPREAD_MAXSPREAD as f32;
    } else if nw.kind & WEAPON_TYPE_PISTOL != 0 && nw.attributes & ATTRIBUT_AKIMBO == 0 {
        if nw.attributes & ATTRIBUT_SILENCED != 0 {
            ps.ext.silenced_side_arm |= 1;
        } else {
            ps.ext.silenced_side_arm &= !1;
        }
    } else if nw.kind & WEAPON_TYPE_RIFLE != 0 {
        ps.ext.silenced_side_arm &= !2;
    } else if nw.kind & WEAPON_TYPE_RIFLENADE != 0 {
        ps.ext.silenced_side_arm |= 2;
    }

    if old_weapon == new_weapon {
        return;
    }

    let old = weapon_entry_for(game, old_weapon);
    if old.weap_alts == new_weapon {
        if (nw.kind & WEAPON_TYPE_RIFLE != 0 && ps.ammoclip[ammo_slot(old.ammo_index)] == 0)
            || (old.kind & WEAPON_TYPE_PISTOL != 0 && old.attributes & ATTRIBUT_SILENCED != 0)
        {
            return;
        }
        if old.kind & (WEAPON_TYPE_SET | WEAPON_TYPE_SCOPED | WEAPON_TYPE_RIFLENADE) != 0 {
            start_weapon_anim(ps, cmd, WEAP_ALTSWITCHTO);
            ps.weapon_time += nw.alt_switch_time_to;
        } else {
            start_weapon_anim(ps, cmd, WEAP_ALTSWITCHFROM);
            ps.weapon_time += old.alt_switch_time_from;
        }
    } else {
        start_weapon_anim(ps, cmd, WEAP_RAISE);
        ps.weapon_time += nw.switch_time_finish;
    }
}

/// `PM_ReloadClip`.
fn pm_reload_clip(ps: &mut PmovePlayerState, game: GameProfile, weapon: i32) {
    let wd = weapon_entry_for(game, weapon);
    let ammo = ammo_slot(wd.ammo_index);
    let clip = ammo_slot(wd.clip_index);
    let ammo_move = (wd.max_clip - ps.ammoclip[clip]).min(ps.ammo[ammo]);
    if ammo_move != 0 {
        ps.ammo[ammo] -= ammo_move;
        ps.ammoclip[clip] += ammo_move;
    }
    if wd.attributes & ATTRIBUT_AKIMBO != 0 {
        pm_reload_clip(ps, game, wd.akimbo_side_arm);
    }
}

/// `PM_FinishWeaponReload`.
pub(super) fn pm_finish_weapon_reload(
    ps: &mut PmovePlayerState,
    cmd: &PmoveInput,
    game: GameProfile,
) {
    let weapon = ps.weapon;
    pm_reload_clip(ps, game, weapon);
    ps.weaponstate = READY;
    start_weapon_anim(ps, cmd, idle_anim_for_weapon(game, weapon));
}

/// `PM_CheckForReload`.
pub(super) fn pm_check_for_reload(
    ps: &mut PmovePlayerState,
    cmd: &PmoveInput,
    config: &PmoveConfig,
    pml: &PmoveLocals,
    weapon: i32,
) {
    if config.no_weap_clips {
        return;
    }
    let wd = weapon_entry_for(config.game, weapon);
    if !wd.use_ammo
        || ps.eflags.contains(EntityFlags::ZOOMING)
        || (ps.weaponstate != READY && ps.weaponstate != FIRING)
        || ps.weapon_time > 0
    {
        return;
    }

    let clip = ps.ammoclip[ammo_slot(wd.clip_index)];
    let reserve = ps.ammo[ammo_slot(wd.ammo_index)];
    let side = weapon_entry_for(config.game, wd.akimbo_side_arm);
    let side_clip = ps.ammoclip[ammo_slot(side.clip_index)];
    let akimbo = wd.attributes & ATTRIBUT_AKIMBO != 0;

    let do_reload = if cmd.wbuttons.contains(WButtons::RELOAD) {
        // Manual reload.
        reserve != 0
            && (clip < wd.max_clip
                || (akimbo && side_clip < weapon_entry_for(config.game, side.clip_index).max_clip))
    } else if config.auto_reload
        || wd.firing_mode & (FIRING_MODE_AUTOMATIC | FIRING_MODE_SEMI_AUTOMATIC) == 0
    {
        // Auto reload.
        clip == 0 && reserve != 0 && (!akimbo || side_clip == 0)
    } else {
        false
    };

    if do_reload {
        if wd.kind & WEAPON_TYPE_SCOPED != 0 {
            pm_begin_weapon_change(ps, cmd, config.game, pml, weapon, wd.weap_alts, true);
        }
        pm_begin_weapon_reload(ps, cmd, config, weapon);
    }
}

/// Vanilla `etmain` `PM_Weapon`, just before the fire event: "in multiplayer, pfaust fires once
/// then switches to pistol since it's useless for a while" raises `EV_NOAMMO` for the one-shot
/// weapons (ET:Legacy folds this into its `PM_SwitchIfEmpty`), and the satchel switches to its
/// detonator. The weapon list is ET:Legacy's `WEAPON_FIRING_MODE_ONE_SHOT` explosives, which
/// kept the vanilla list.
pub(super) fn pm_etmain_one_shot_fired(
    ps: &mut PmovePlayerState,
    cmd: &PmoveInput,
    game: crate::GameProfile,
    pml: &PmoveLocals,
) {
    let weapon = ps.weapon;
    if !matches!(
        weapon,
        WP_PANZERFAUST | WP_SMOKE_MARKER | WP_DYNAMITE | WP_SMOKE_BOMB | WP_LANDMINE | WP_SATCHEL
    ) {
        return;
    }
    bg_add_predictable_event(ps, EV_NOAMMO, 0);
    if weapon == WP_SATCHEL {
        ps.ammoclip[WP_SATCHEL_DET as usize] = 1;
        ps.ammoclip[WP_SATCHEL as usize] = 0;
        pm_begin_weapon_change(ps, cmd, game, pml, WP_SATCHEL, WP_SATCHEL_DET, false);
    }
}

/// Vanilla `etmain` `PM_SwitchIfEmpty`: only the thrown explosives (grenades, dynamite, smoke
/// bomb, landmine), with the clip checked unconditionally; the last grenade removes the weapon.
pub(super) fn pm_etmain_switch_if_empty(ps: &mut PmovePlayerState) {
    let weapon = ps.weapon;
    if !matches!(
        weapon,
        WP_GRENADE_LAUNCHER | WP_GRENADE_PINEAPPLE | WP_DYNAMITE | WP_SMOKE_BOMB | WP_LANDMINE
    ) {
        return;
    }
    let wd = weapon_entry(weapon);
    if ps.ammoclip[ammo_slot(wd.clip_index)] != 0 || ps.ammo[ammo_slot(wd.ammo_index)] != 0 {
        return;
    }
    if matches!(weapon, WP_GRENADE_LAUNCHER | WP_GRENADE_PINEAPPLE) {
        clear_weapon_bit(&mut ps.weapons, weapon);
    }
    bg_add_predictable_event(ps, EV_NOAMMO, 0);
}

/// `PM_SwitchIfEmpty` (ET:Legacy).
pub(super) fn pm_switch_if_empty(
    ps: &mut PmovePlayerState,
    cmd: &PmoveInput,
    game: crate::GameProfile,
    pml: &PmoveLocals,
) {
    let weapon = ps.weapon;
    let wd = weapon_entry_for(game, weapon);
    if wd.firing_mode & (FIRING_MODE_ONE_SHOT | FIRING_MODE_THROWABLE) == 0
        || weapon == WP_SATCHEL_DET
    {
        return;
    }
    // In multiplayer one-shot weapons (panzerfaust/bazooka, rifle grenades, satchel, landmine,
    // adrenaline) always switch away after firing, exactly like the reference.
    if wd.firing_mode & FIRING_MODE_ONE_SHOT == 0 {
        if !wd.use_ammo {
            return;
        }
        // Still got rounds in the clip. W:ET 2.60b checks the clip unconditionally: throwables
        // (`useClip == qfalse`) keep their grenade count in `ammoclip` on etmain servers
        // (`ammoclip = 4, ammo = 0`), so gating this on `use_clip` stripped grenades on the
        // first throw. ET:Legacy keeps at most one grenade in the clip, so it is unaffected.
        if ps.ammoclip[ammo_slot(wd.clip_index)] != 0 {
            return;
        }
        if ps.ammo[ammo_slot(wd.ammo_index)] != 0 {
            return;
        }
    }

    if wd.kind & WEAPON_TYPE_GRENADE != 0 {
        clear_weapon_bit(&mut ps.weapons, weapon);
    } else if weapon == WP_SATCHEL {
        ps.ammoclip[WP_SATCHEL_DET as usize] = 1;
        ps.ammoclip[WP_SATCHEL as usize] = 0;
        pm_begin_weapon_change(ps, cmd, game, pml, WP_SATCHEL, WP_SATCHEL_DET, false);
    }
    if wd.kind & WEAPON_TYPE_RIFLENADE != 0 {
        pm_begin_weapon_change(ps, cmd, game, pml, weapon, wd.weap_alts, false);
    }
    bg_add_predictable_event(ps, EV_NOAMMO, 0);
}

/// Weapon switches forced by stance / state inside `PmoveSingle` (set MG without prone,
/// scoped rifle while running or airborne, empty satchel detonator).
///
/// Each forced switch also records the reference's `#ifdef CGAMEDLL` `cg.weaponSelect` update
/// in [`PmovePlayerState::forced_weapon_select`], so the cgame keeps requesting the weapon
/// pmove switched to instead of fighting it (`PM_Weapon` changes weapon whenever
/// `ps->weapon != cmd.weapon`). The scoped-rifle unscope is ET:Legacy-only; vanilla `etmain`
/// `PmoveSingle` has no such rule.
pub fn pm_forced_weapon_switches(
    ps: &mut PmovePlayerState,
    cmd: &PmoveInput,
    config: &PmoveConfig,
    pml: &PmoveLocals,
) {
    let weapon = ps.weapon;
    let wd = weapon_entry_for(config.game, weapon);
    if wd.kind & (WEAPON_TYPE_MG | WEAPON_TYPE_SET) == (WEAPON_TYPE_MG | WEAPON_TYPE_SET) {
        if !ps.eflags.contains(EntityFlags::PRONE) {
            pm_begin_weapon_change(ps, cmd, config.game, pml, weapon, wd.weap_alts, false);
            // Read after the (possibly refused) switch, like the reference.
            ps.forced_weapon_select = Some(ForcedWeaponSelect {
                weapon: wd.weap_alts,
                during_firing: Some(ps.weaponstate == FIRING),
            });
        }
    } else if wd.kind & WEAPON_TYPE_SCOPED != 0 {
        if !config.game.is_legacy() {
            return;
        }
        if ps.weap_anim & !ANIM_TOGGLEBIT == WEAP_ALTSWITCHFROM {
            ps.ext.switch_to_scope_time = cmd.server_time;
        } else if ((ps.ext.air_time == 0 || ps.pm_flags.contains(PmFlags::JUMP_HELD))
            && !cmd.buttons.contains(Buttons::WALKING)
            && ps.velocity.length() > 127.0
            && cmd.server_time > ps.ext.switch_to_scope_time + 200)
            || (ps.ext.air_time != 0 && cmd.server_time > ps.ext.air_time + 500)
        {
            pm_begin_weapon_change(ps, cmd, config.game, pml, weapon, wd.weap_alts, false);
            ps.forced_weapon_select = Some(ForcedWeaponSelect {
                weapon: wd.weap_alts,
                during_firing: None,
            });
        }
    } else if weapon == WP_SATCHEL_DET && ps.ammoclip[WP_SATCHEL_DET as usize] == 0 {
        pm_begin_weapon_change(ps, cmd, config.game, pml, WP_SATCHEL_DET, WP_SATCHEL, true);
        ps.forced_weapon_select = Some(ForcedWeaponSelect {
            weapon: WP_SATCHEL,
            during_firing: Some(ps.weaponstate == FIRING),
        });
    }
}
