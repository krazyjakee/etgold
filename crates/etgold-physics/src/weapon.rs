//! Client/server-shared weapon state machine from ET:Legacy `bg_pmove.c` (`PM_Weapon` and
//! helpers) plus the `bg` columns of `weaponTable[]` (`bg_misc.c`).
//!
//! Predicts `weaponTime`, `weaponDelay`, `weaponstate`, ammo / clip, reloads, switches,
//! heat / overheat, `aimSpreadScale`, grenade cooking and mounted-MG fire, raising the same
//! predictable events as the reference.
//!
//! Skill-dependent modifiers read [`PmoveConfig::skills`] (`pm->skill`). Not modelled:
//! animation-script events and libc `rand()`
//! (replaced by the deterministic [`crate::pmove::PmoveExt::rand`]; the reference's recoil and
//! SMG spread jitter differ between client and server anyway).

use glam::Vec3;

use crate::bg_move::{angle2short, short2angle};
use crate::contents::SURF_SLICK;
use crate::pm_events::{
    EV_FIRE_WEAPON, EV_FIRE_WEAPON_AAGUN, EV_FIRE_WEAPON_LASTSHOT, EV_FIRE_WEAPON_MG42,
    EV_FIRE_WEAPON_MOUNTEDMG42, EV_FIRE_WEAPONB, EV_NOAMMO, EV_NOFIRE_UNDERWATER, EV_SPINUP,
    EV_WEAP_OVERHEAT, bg_add_predictable_event,
};
use crate::pmove::{
    Buttons, EntityFlags, GroundState, PERS_TEAM, PmFlags, PmType, PmoveConfig, PmoveInput,
    PmoveLocals, PmovePlayerState, STAT_PLAYER_CLASS, TEAM_SPECTATOR,
};

mod switch;
mod table;

pub(crate) use switch::pm_begin_weapon_change;
pub use switch::pm_forced_weapon_switches;
use switch::{
    pm_begin_weapon_reload, pm_check_for_reload, pm_etmain_one_shot_fired,
    pm_etmain_switch_if_empty, pm_finish_weapon_change, pm_finish_weapon_reload,
    pm_switch_if_empty,
};

pub use table::{
    ETMAIN_WEAPON_TABLE, WEAPON_TABLE, WeaponTableEntry, weapon_entry, weapon_entry_for,
    weapon_has_all_types, weapon_has_type,
};

/// `WP_NONE`.
pub const WP_NONE: i32 = 0;
/// `WP_AMMO` (Field Ops ammo pack).
pub const WP_AMMO: i32 = 12;
/// `WP_DYNAMITE`.
pub const WP_DYNAMITE: i32 = 15;
/// `WP_MEDKIT`.
pub const WP_MEDKIT: i32 = 19;
/// `WP_BINOCULARS`.
pub const WP_BINOCULARS: i32 = 20;
/// `WP_SATCHEL`.
pub const WP_SATCHEL: i32 = 27;
/// `WP_SATCHEL_DET`.
pub const WP_SATCHEL_DET: i32 = 28;
/// `WP_GRENADE_LAUNCHER` (Axis grenade).
const WP_GRENADE_LAUNCHER: i32 = 4;
/// `WP_PANZERFAUST`.
const WP_PANZERFAUST: i32 = 5;
/// `WP_GRENADE_PINEAPPLE` (Allied grenade).
const WP_GRENADE_PINEAPPLE: i32 = 9;
/// `WP_SMOKE_MARKER` (airstrike canister).
const WP_SMOKE_MARKER: i32 = 22;
/// `WP_LANDMINE`.
const WP_LANDMINE: i32 = 26;
/// `WP_SMOKE_BOMB`.
const WP_SMOKE_BOMB: i32 = 29;
/// `WP_DUMMY_MG42`: heat storage for mounted MG42s.
pub const WP_DUMMY_MG42: i32 = 33;
/// `WP_FG42_SCOPE`.
pub const WP_FG42_SCOPE: i32 = 42;
/// `WP_NUM_WEAPONS`.
pub const WP_NUM_WEAPONS: usize = 56;

/// `WEAPON_TYPE_MELEE`.
pub const WEAPON_TYPE_MELEE: i32 = 1;
/// `WEAPON_TYPE_PISTOL`.
pub const WEAPON_TYPE_PISTOL: i32 = 1 << 1;
/// `WEAPON_TYPE_SMG`.
pub const WEAPON_TYPE_SMG: i32 = 1 << 2;
/// `WEAPON_TYPE_RIFLE`.
pub const WEAPON_TYPE_RIFLE: i32 = 1 << 3;
/// `WEAPON_TYPE_GRENADE`.
pub const WEAPON_TYPE_GRENADE: i32 = 1 << 4;
/// `WEAPON_TYPE_RIFLENADE`.
pub const WEAPON_TYPE_RIFLENADE: i32 = 1 << 5;
/// `WEAPON_TYPE_MORTAR`.
pub const WEAPON_TYPE_MORTAR: i32 = 1 << 6;
/// `WEAPON_TYPE_MG`.
pub const WEAPON_TYPE_MG: i32 = 1 << 7;
/// `WEAPON_TYPE_PANZER`.
pub const WEAPON_TYPE_PANZER: i32 = 1 << 8;
/// `WEAPON_TYPE_SYRINGUE`.
pub const WEAPON_TYPE_SYRINGUE: i32 = 1 << 9;
/// `WEAPON_TYPE_SCOPABLE`.
pub const WEAPON_TYPE_SCOPABLE: i32 = 1 << 10;
/// `WEAPON_TYPE_SCOPED`.
pub const WEAPON_TYPE_SCOPED: i32 = 1 << 11;
/// `WEAPON_TYPE_SETTABLE`.
pub const WEAPON_TYPE_SETTABLE: i32 = 1 << 12;
/// `WEAPON_TYPE_SET`.
pub const WEAPON_TYPE_SET: i32 = 1 << 13;
/// `WEAPON_TYPE_BEAM`.
pub const WEAPON_TYPE_BEAM: i32 = 1 << 14;

/// `WEAPON_FIRING_MODE_THROWABLE`.
pub const FIRING_MODE_THROWABLE: i32 = 1;
/// `WEAPON_FIRING_MODE_ONE_SHOT`.
pub const FIRING_MODE_ONE_SHOT: i32 = 1 << 1;
/// `WEAPON_FIRING_MODE_MANUAL`.
pub const FIRING_MODE_MANUAL: i32 = 1 << 2;
/// `WEAPON_FIRING_MODE_SEMI_AUTOMATIC`.
pub const FIRING_MODE_SEMI_AUTOMATIC: i32 = 1 << 3;
/// `WEAPON_FIRING_MODE_AUTOMATIC`.
pub const FIRING_MODE_AUTOMATIC: i32 = 1 << 4;

/// `WEAPON_ATTRIBUT_SILENCED`.
pub const ATTRIBUT_SILENCED: i32 = 1;
/// `WEAPON_ATTRIBUT_FAST_RELOAD`.
pub const ATTRIBUT_FAST_RELOAD: i32 = 1 << 1;
/// `WEAPON_ATTRIBUT_AKIMBO`.
pub const ATTRIBUT_AKIMBO: i32 = 1 << 2;
/// `WEAPON_ATTRIBUT_FIRE_UNDERWATER`.
pub const ATTRIBUT_FIRE_UNDERWATER: i32 = 1 << 3;
/// `WEAPON_ATTRIBUT_CHARGE_TIME`.
pub const ATTRIBUT_CHARGE_TIME: i32 = 1 << 7;

/// `AIMSPREAD_MAXSPREAD`.
pub const AIMSPREAD_MAXSPREAD: i32 = 255;
/// `MAX_AIMSPREAD_TIME`.
pub const MAX_AIMSPREAD_TIME: i32 = 1000;
const AIMSPREAD_DECREASE_RATE: f32 = 200.0;
const AIMSPREAD_INCREASE_RATE: f32 = 800.0;
const AIMSPREAD_VIEWRATE_MIN: f32 = 30.0;
const AIMSPREAD_VIEWRATE_RANGE: f32 = 120.0;
const AAGUN_RATE_OF_FIRE: i32 = 100;
const FPS_RECOIL_FACTOR: f32 = 83.0;

/// `VIEWLOCK_NONE`.
pub const VIEWLOCK_NONE: i32 = 0;
/// `VIEWLOCK_JITTER`.
pub const VIEWLOCK_JITTER: i32 = 2;

/// `ANIM_TOGGLEBIT` (`1 << (ANIM_BITS - 1)`, `ANIM_BITS = 10`).
pub const ANIM_TOGGLEBIT: i32 = 1 << 9;
/// `WEAP_IDLE1`.
pub const WEAP_IDLE1: i32 = 0;
/// `WEAP_IDLE2`.
pub const WEAP_IDLE2: i32 = 1;
/// `WEAP_ATTACK1`.
pub const WEAP_ATTACK1: i32 = 2;
/// `WEAP_ATTACK2`.
pub const WEAP_ATTACK2: i32 = 3;
/// `WEAP_ATTACK_LASTSHOT`.
pub const WEAP_ATTACK_LASTSHOT: i32 = 4;
/// `WEAP_DROP`.
pub const WEAP_DROP: i32 = 5;
/// `WEAP_RAISE`.
pub const WEAP_RAISE: i32 = 6;
/// `WEAP_RELOAD1`.
pub const WEAP_RELOAD1: i32 = 7;
/// `WEAP_RELOAD2`.
pub const WEAP_RELOAD2: i32 = 8;
/// `WEAP_ALTSWITCHFROM`.
pub const WEAP_ALTSWITCHFROM: i32 = 10;
/// `WEAP_ALTSWITCHTO`.
pub const WEAP_ALTSWITCHTO: i32 = 11;

/// `PC_SOLDIER`.
const PC_SOLDIER: i32 = 0;
/// `PC_FIELDOPS`.
const PC_FIELDOPS: i32 = 3;
/// `PC_COVERTOPS`.
const PC_COVERTOPS: i32 = 4;

/// `SK_LIGHT_WEAPONS`.
const SK_LIGHT_WEAPONS: i32 = 4;
/// `SK_HEAVY_WEAPONS`.
pub(crate) const SK_HEAVY_WEAPONS: i32 = 5;
/// `SK_MILITARY_INTELLIGENCE_AND_SCOPED_WEAPONS`.
const SK_MILITARY_INTELLIGENCE_AND_SCOPED_WEAPONS: i32 = 6;
/// `SK_LIGHT_WEAPONS_FASTER_RELOAD`.
const SK_LIGHT_WEAPONS_FASTER_RELOAD: i32 = 2;
/// `SK_LIGHT_WEAPONS_HANDLING`.
const SK_LIGHT_WEAPONS_HANDLING: i32 = 3;
/// `SK_SOLDIER_OVERHEATING_COOLDOWN`.
const SK_SOLDIER_OVERHEATING_COOLDOWN: i32 = 2;
/// `SK_COVERTOPS_BREATH_CONTROL`.
const SK_COVERTOPS_BREATH_CONTROL: i32 = 3;

/// `BG_IsSkillAvailable(pm->skill, skill, level)` (assumes the level is enabled in the server's
/// skill table). Out-of-range skill types (`SK_NUM_SKILLS`) are never available.
#[inline]
#[must_use]
pub fn bg_is_skill_available(config: &PmoveConfig, skill: i32, level: i32) -> bool {
    usize::try_from(skill)
        .ok()
        .and_then(|s| config.skills.get(s))
        .is_some_and(|&l| l >= level)
}

/// Light Weapons fast reload applies to this weapon (`SK_LIGHT_WEAPONS_FASTER_RELOAD` and
/// `WEAPON_ATTRIBUT_FAST_RELOAD`).
fn fast_reload(config: &PmoveConfig, weapon: i32) -> bool {
    bg_is_skill_available(config, SK_LIGHT_WEAPONS, SK_LIGHT_WEAPONS_FASTER_RELOAD)
        && weapon_entry(weapon).attributes & ATTRIBUT_FAST_RELOAD != 0
}

/// Weapon state machine (`weaponstate_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum WeaponState {
    /// `WEAPON_READY`.
    Ready = 0,
    /// `WEAPON_RAISING`.
    Raising = 1,
    /// `WEAPON_RAISING_TORELOAD`.
    RaisingToReload = 2,
    /// `WEAPON_DROPPING`.
    Dropping = 3,
    /// `WEAPON_DROPPING_TORELOAD`.
    DroppingToReload = 4,
    /// `WEAPON_READYING` (unused).
    Readying = 5,
    /// `WEAPON_RELAXING` (unused).
    Relaxing = 6,
    /// `WEAPON_FIRING`.
    Firing = 7,
    /// `WEAPON_FIRINGALT` (unused).
    FiringAlt = 8,
    /// `WEAPON_RELOADING`.
    Reloading = 9,
}

const READY: i32 = WeaponState::Ready as i32;
const RAISING: i32 = WeaponState::Raising as i32;
const RAISING_TORELOAD: i32 = WeaponState::RaisingToReload as i32;
const DROPPING: i32 = WeaponState::Dropping as i32;
const DROPPING_TORELOAD: i32 = WeaponState::DroppingToReload as i32;
const FIRING: i32 = WeaponState::Firing as i32;
const RELOADING: i32 = WeaponState::Reloading as i32;

/// `IS_VALID_WEAPON`.
#[must_use]
pub const fn is_valid_weapon(weapon: i32) -> bool {
    weapon > WP_NONE && weapon < WP_NUM_WEAPONS as i32
}

/// `COM_BitCheck(ps->weapons, weapon)`.
#[must_use]
pub fn owns_weapon(weapons: [i32; 2], weapon: i32) -> bool {
    (0..64).contains(&weapon) && weapons[(weapon >> 5) as usize] & (1 << (weapon & 31)) != 0
}

fn clear_weapon_bit(weapons: &mut [i32; 2], weapon: i32) {
    if (0..64).contains(&weapon) {
        weapons[(weapon >> 5) as usize] &= !(1 << (weapon & 31));
    }
}

#[inline]
fn ammo_slot(index: i32) -> usize {
    index.clamp(0, 63) as usize
}

/// `BG_AkimboFireSequence`: `true` when it is the left (akimbo) hand's turn.
#[must_use]
pub fn akimbo_fire_sequence(weapon: i32, akimbo_clip: i32, main_clip: i32) -> bool {
    if weapon_entry(weapon).attributes & ATTRIBUT_AKIMBO == 0 || akimbo_clip == 0 {
        return false;
    }
    if main_clip == 0 {
        return true;
    }
    (akimbo_clip + main_clip) & 1 == 0
}

fn akimbo_fire(ps: &PmovePlayerState, weapon: i32) -> bool {
    let wd = weapon_entry(weapon);
    akimbo_fire_sequence(
        weapon,
        ps.ammoclip[ammo_slot(wd.clip_index)],
        ps.ammoclip[ammo_slot(weapon_entry(wd.akimbo_side_arm).clip_index)],
    )
}

/// `PM_WeaponAmmoAvailable`.
#[must_use]
pub fn pm_weapon_ammo_available(ps: &PmovePlayerState, config: &PmoveConfig, weapon: i32) -> i32 {
    let wd = weapon_entry(weapon);
    if config.no_weap_clips {
        return ps.ammo[ammo_slot(wd.ammo_index)];
    }
    if wd.attributes & ATTRIBUT_AKIMBO != 0 && !akimbo_fire(ps, weapon) {
        return ps.ammoclip[ammo_slot(wd.akimbo_side_arm)];
    }
    ps.ammoclip[ammo_slot(wd.clip_index)]
}

/// `PM_WeaponClipEmpty`.
#[must_use]
pub fn pm_weapon_clip_empty(ps: &PmovePlayerState, config: &PmoveConfig, weapon: i32) -> bool {
    let wd = weapon_entry(weapon);
    if config.no_weap_clips {
        return ps.ammo[ammo_slot(wd.ammo_index)] == 0;
    }
    ps.ammoclip[ammo_slot(wd.clip_index)] == 0
}

/// `PM_WeaponUseAmmo`.
pub fn pm_weapon_use_ammo(
    ps: &mut PmovePlayerState,
    config: &PmoveConfig,
    weapon: i32,
    amount: i32,
) {
    let wd = weapon_entry(weapon);
    if config.no_weap_clips {
        ps.ammo[ammo_slot(wd.ammo_index)] -= amount;
    } else {
        let mut take = wd.clip_index;
        if wd.attributes & ATTRIBUT_AKIMBO != 0 && !akimbo_fire(ps, weapon) {
            take = wd.akimbo_side_arm;
        }
        ps.ammoclip[ammo_slot(take)] -= amount;
    }
}

fn idle_anim_for_weapon(weapon: i32) -> i32 {
    if weapon_has_type(weapon, WEAPON_TYPE_SET | WEAPON_TYPE_RIFLENADE) {
        WEAP_IDLE2
    } else {
        WEAP_IDLE1
    }
}

/// `PM_ReloadAnimForWeapon`.
fn reload_anim_for_weapon(config: &PmoveConfig, weapon: i32) -> i32 {
    if fast_reload(config, weapon)
        || weapon_has_type(weapon, WEAPON_TYPE_SET | WEAPON_TYPE_RIFLENADE)
    {
        WEAP_RELOAD2
    } else {
        WEAP_RELOAD1
    }
}

/// `PM_StartWeaponAnim`.
fn start_weapon_anim(ps: &mut PmovePlayerState, cmd: &PmoveInput, anim: i32) {
    if matches!(
        ps.pm_type,
        PmType::Dead | PmType::Freeze | PmType::Intermission
    ) || cmd.weapon == WP_NONE
    {
        return;
    }
    ps.weap_anim = ((ps.weap_anim & ANIM_TOGGLEBIT) ^ ANIM_TOGGLEBIT) | anim;
}

/// `PM_ContinueWeaponAnim`.
fn continue_weapon_anim(ps: &mut PmovePlayerState, cmd: &PmoveInput, anim: i32) {
    if ps.weap_anim & !ANIM_TOGGLEBIT == anim {
        return;
    }
    start_weapon_anim(ps, cmd, anim);
}

/// Cool every owned weapon and publish `curWeapHeat` (`PM_CoolWeapons`).
pub fn pm_cool_weapons(ps: &mut PmovePlayerState, config: &PmoveConfig, pml: &PmoveLocals) {
    let dummy = WP_DUMMY_MG42 as usize;
    // Soldiers with Heavy Weapons level 2 cool their weapons twice as fast.
    let fast_cooling = ps.stats[STAT_PLAYER_CLASS] == PC_SOLDIER
        && bg_is_skill_available(config, SK_HEAVY_WEAPONS, SK_SOLDIER_OVERHEATING_COOLDOWN);
    let cool_scale = if fast_cooling { 2.0 } else { 1.0 };
    ps.ext.weap_heat[dummy] = ps.ammo[dummy] as f32 + ps.ext.weap_heat[dummy] % 1.0;

    for wp in 1..WP_NUM_WEAPONS as i32 {
        let wd = weapon_entry_for(config.game, wp);
        if wd.max_heat != 0 && (owns_weapon(ps.weapons, wp) || wp == WP_DUMMY_MG42) {
            let heat = &mut ps.ext.weap_heat[wp as usize];
            if *heat != 0.0 {
                *heat -= wd.cool_rate as f32 * cool_scale * pml.frametime;
                if *heat < 0.0 {
                    *heat = 0.0;
                }
            }
        }
    }

    let heat_of = |w: i32| {
        let max = f64::from(weapon_entry_for(config.game, w).max_heat);
        ((f64::from(ps.ext.weap_heat[w as usize]) / max) * 255.0).floor() as i32
    };
    ps.cur_weap_heat = if ps.is_mounted() {
        heat_of(WP_DUMMY_MG42)
    } else if weapon_entry_for(config.game, ps.weapon).max_heat != 0 {
        heat_of(ps.weapon)
    } else {
        0
    }
    .clamp(0, 255);
}

/// Recover or grow `aimSpreadScale` from view rotation and movement (`PM_AdjustAimSpreadScale`).
///
/// Runs before every `PmoveSingle` slice against [`PmovePlayerState::old_cmd`].
pub fn pm_adjust_aim_spread_scale(
    ps: &mut PmovePlayerState,
    cmd: &PmoveInput,
    config: &PmoveConfig,
) {
    // All weapons are very inaccurate in zoomed mode.
    if ps.eflags.contains(EntityFlags::ZOOMING) {
        ps.aim_spread_scale = AIMSPREAD_MAXSPREAD;
        ps.aim_spread_scale_float = AIMSPREAD_MAXSPREAD as f32;
        return;
    }
    let Some((old_time, old_angles)) = ps.old_cmd else {
        return;
    };
    let cmd_time = (cmd.server_time - old_time) as f32 / 1000.0;
    if cmd_time <= 0.0 {
        return;
    }

    let wd = weapon_entry(ps.weapon);
    let mut wpn_scale = wd.spread_scale;
    let (increase, decrease) = if wpn_scale != 0.0 {
        if wd.kind & WEAPON_TYPE_SCOPED != 0
            && bg_is_skill_available(
                config,
                SK_MILITARY_INTELLIGENCE_AND_SCOPED_WEAPONS,
                SK_COVERTOPS_BREATH_CONTROL,
            )
        {
            wpn_scale *= 0.5;
        }
        // Crouched players recover faster (mostly useful for snipers).
        if ps
            .eflags
            .intersects(EntityFlags::CROUCHING | EntityFlags::PRONE)
        {
            wpn_scale *= 0.5;
        }
        let decrease = (cmd_time * AIMSPREAD_DECREASE_RATE) / wpn_scale;

        // Take player view rotation into account.
        let mut viewchange = 0.0_f32;
        for (now, then) in [(cmd.angles.x, old_angles.x), (cmd.angles.y, old_angles.y)] {
            viewchange += (short2angle(angle2short(now)) - short2angle(angle2short(then))).abs();
            if viewchange > 180.0 {
                viewchange = 360.0 - viewchange;
            }
        }
        // Take player movement into account for scoped weapons.
        if wd.kind & WEAPON_TYPE_SCOPED != 0 {
            viewchange += ps.velocity.x.abs() + ps.velocity.y.abs();
        }

        viewchange /= cmd_time;
        viewchange -= AIMSPREAD_VIEWRATE_MIN / wpn_scale;
        let range = AIMSPREAD_VIEWRATE_RANGE / wpn_scale;
        viewchange = viewchange.clamp(0.0, range) / range;

        (
            (cmd_time * viewchange * AIMSPREAD_INCREASE_RATE) as i32 as f32,
            decrease,
        )
    } else {
        (0.0, AIMSPREAD_DECREASE_RATE)
    };

    if config.pronedelay & crate::pmove::PRONEDELAY_TOGGLE != 0
        && ps.aim_spread_scale_float == AIMSPREAD_MAXSPREAD as f32
        && cmd.server_time - ps.ext.prone_time < MAX_AIMSPREAD_TIME
    {
        return;
    }

    ps.aim_spread_scale_float =
        (ps.aim_spread_scale_float + increase - decrease).clamp(0.0, AIMSPREAD_MAXSPREAD as f32);
    ps.aim_spread_scale = ps.aim_spread_scale_float as i32;
}

/// Mounted MG42 / tank MG / AA-gun fire (`PM_MountedFire`). Returns `true` while mounted.
fn pm_mounted_fire(
    ps: &mut PmovePlayerState,
    cmd: &PmoveInput,
    config: &PmoveConfig,
    pml: &PmoveLocals,
) -> bool {
    if !ps.is_mounted() {
        return false;
    }
    if ps.weapon_time > 0 {
        ps.weapon_time -= pml.msec;
        if ps.weapon_time <= 0 {
            if !cmd.buttons.contains(Buttons::ATTACK) {
                ps.weapon_time = 0;
                return true;
            }
        } else {
            return true;
        }
    }

    if cmd.buttons.contains(Buttons::ATTACK) {
        if ps.eflags.contains(EntityFlags::AAGUN_ACTIVE) {
            bg_add_predictable_event(ps, EV_FIRE_WEAPON_AAGUN, 0);
            ps.weapon_time += AAGUN_RATE_OF_FIRE;
        } else {
            let mg = weapon_entry_for(config.game, WP_DUMMY_MG42);
            ps.weapon_time += mg.next_shot_time;
            let event = if ps.eflags.contains(EntityFlags::MG42_ACTIVE) {
                EV_FIRE_WEAPON_MG42
            } else {
                EV_FIRE_WEAPON_MOUNTEDMG42
            };
            bg_add_predictable_event(ps, event, 0);
            ps.viewlocked = VIEWLOCK_JITTER;

            let heat = &mut ps.ext.weap_heat[WP_DUMMY_MG42 as usize];
            *heat += mg.next_shot_time as f32;
            if *heat >= mg.max_heat as f32 {
                *heat = mg.max_heat as f32;
                bg_add_predictable_event(ps, EV_WEAP_OVERHEAT, 0);
                ps.weapon_time = mg.heat_recovery_time;
            }
        }
        ps.aim_spread_scale_float = AIMSPREAD_MAXSPREAD as f32;
        ps.aim_spread_scale = AIMSPREAD_MAXSPREAD;
    }
    true
}

/// Cooking grenades / holding dynamite (`PM_CheckGrenade`). Returns `true` while holding.
fn pm_check_grenade(ps: &mut PmovePlayerState, cmd: &PmoveInput, pml: &PmoveLocals) -> bool {
    let attack = cmd.buttons.contains(Buttons::ATTACK);
    let prone_moving = ps.eflags.contains(EntityFlags::PRONE_MOVING);
    if ps.grenade_time_left > 0 {
        ps.grenade_time_left -= pml.msec;
        if ps.grenade_time_left <= 100 {
            // Give two frames advance notice so there's time to launch and detonate.
            ps.grenade_time_left = 100;
        } else if attack && !prone_moving {
            return true;
        }
    } else if ps.weapon == WP_DYNAMITE
        && attack
        && !prone_moving
        && ps.weaponstate == FIRING
        && ps.weapon_delay != 0
    {
        return true;
    }
    false
}

/// Apply weapon recoil kickback to the view (`PM_HandleRecoil`).
fn pm_handle_recoil(ps: &mut PmovePlayerState, cmd: &PmoveInput, pml: &PmoveLocals) {
    if ps.ext.weap_recoil_time == 0 {
        return;
    }
    let delta_time = cmd.server_time - ps.ext.weap_recoil_time;
    let duration = ps.ext.weap_recoil_duration;
    if delta_time > duration || duration <= 0 {
        ps.ext.weap_recoil_time = 0;
        ps.ext.last_recoil_delta_time = 0;
        return;
    }

    let mut muzzle = ps.view_angles;
    let step = pml.msec.max(1);
    let mut i = ps.ext.last_recoil_delta_time;
    while i < delta_time {
        let k = pml.frametime * FPS_RECOIL_FACTOR;
        // Integer divisions mirror the reference (`(i) / duration`).
        let fade = (1 - i / duration) as f32;
        if ps.ext.weap_recoil_pitch > 0.0 {
            muzzle.x -= k
                * 2.0
                * ps.ext.weap_recoil_pitch
                * (2.5 * f64::from(i) / f64::from(duration)).cos() as f32;
            muzzle.x -= k * 0.25 * ps.ext.random() * fade;
        }
        if ps.ext.weap_recoil_yaw > 0.0 {
            muzzle.y +=
                k * 0.5 * ps.ext.weap_recoil_yaw * (1.0 - f64::from(i * 3 / duration)).cos() as f32;
            muzzle.y += k * 0.5 * ps.ext.crandom() * fade;
        }
        i += step;
    }

    let muzzle_axes = muzzle.to_array();
    let cmd_axes = cmd.angles.to_array();
    ps.delta_angles = Vec3::from_array(std::array::from_fn(|axis| {
        let delta = (angle2short(muzzle_axes[axis]) - angle2short(cmd_axes[axis])) as i16;
        short2angle(i32::from(delta))
    }));
    ps.view_angles = muzzle;
    ps.ext.last_recoil_delta_time = delta_time;
}

/// Generates weapon events, fires and modifies the weapon state machine (`PM_Weapon`).
#[allow(clippy::too_many_lines)]
pub fn pm_weapon(
    ps: &mut PmovePlayerState,
    cmd: &PmoveInput,
    config: &PmoveConfig,
    pml: &PmoveLocals,
    ground: &GroundState,
) {
    let wd = *weapon_entry_for(config.game, ps.weapon);
    let mut add_time = wd.next_shot_time;
    let mut aim_spread_scale_add = wd.aim_spread_scale_add;
    let mut delayed_fire = false;
    let mut weapon_charge_time = ps.class_weapon_time;
    let attack = cmd.buttons.contains(Buttons::ATTACK);

    // Don't allow attack until all buttons are up.
    if ps.pm_flags.contains(PmFlags::RESPAWNED) {
        return;
    }
    // Ignore if spectator.
    if ps.persistant[PERS_TEAM] == TEAM_SPECTATOR {
        return;
    }
    // Check for dead player.
    if ps.health() <= 0 {
        if !ps.pm_flags.contains(PmFlags::LIMBO) {
            pm_cool_weapons(ps, config, pml);
        }
        return;
    }

    pm_cool_weapons(ps, config, pml);

    if pm_mounted_fire(ps, cmd, config, pml) {
        return;
    }

    pm_handle_recoil(ps, cmd, pml);

    if pm_check_grenade(ps, cmd, pml) {
        return;
    }

    if ps.weapon_delay > 0 {
        ps.weapon_delay -= pml.msec;
        if ps.weapon_delay <= 0 {
            ps.weapon_delay = 0;
            delayed_fire = true; // Weapon delay has expired. Fire this frame.
        }
    }

    // Make weapon function.
    if ps.weapon_time > 0 {
        ps.weapon_time -= pml.msec;
        if !attack && ps.weapon_time < 0 {
            ps.weapon_time = 0;
        }

        // Semi-automatic weapons can fire again sooner once the trigger was released.
        if wd.firing_mode & FIRING_MODE_SEMI_AUTOMATIC != 0 {
            if ps.ext.released_fire {
                if attack {
                    let window = if wd.attributes & ATTRIBUT_AKIMBO != 0 {
                        50
                    } else {
                        150
                    };
                    if ps.weapon_time <= window {
                        ps.weapon_time = 0;
                    }
                }
            } else if !attack {
                ps.ext.released_fire = true;
            }
        }
    }

    // Check for weapon change; can't change if weapon is firing, but can change again if
    // lowering or raising.
    if (ps.weapon_time <= 0 || (ps.weaponstate != FIRING && ps.weapon_delay <= 0)) && !delayed_fire
    {
        ps.viewlocked = VIEWLOCK_NONE;
        let current = ps.weapon;
        if current != cmd.weapon {
            pm_begin_weapon_change(ps, cmd, pml, current, cmd.weapon, false);
        }
    }

    if ps.weapon_delay > 0 {
        return;
    }

    // Check for clip change.
    let current = ps.weapon;
    pm_check_for_reload(ps, cmd, config, pml, current);

    if ps.weapon_time > 0 || ps.weapon_delay > 0 {
        return;
    }

    match ps.weaponstate {
        RELOADING => pm_finish_weapon_reload(ps, cmd, config.game),
        DROPPING | DROPPING_TORELOAD => {
            pm_finish_weapon_change(ps, cmd);
            return;
        }
        RAISING => {
            ps.weaponstate = READY;
            start_weapon_anim(ps, cmd, idle_anim_for_weapon(current));
            return;
        }
        RAISING_TORELOAD => {
            ps.weaponstate = READY;
            pm_begin_weapon_reload(ps, cmd, config, current);
            return;
        }
        _ => {}
    }

    if ps.eflags.contains(EntityFlags::PRONE_MOVING) && !delayed_fire {
        let idle = idle_anim_for_weapon(ps.weapon);
        continue_weapon_anim(ps, cmd, idle);
        return;
    }
    if ps.weapon == WP_NONE {
        return;
    }
    // In case the weapon changed above, re-read the table row.
    let wd = *weapon_entry_for(config.game, ps.weapon);
    if wd.kind & WEAPON_TYPE_PANZER != 0 && ps.eflags.contains(EntityFlags::PRONE) {
        return;
    }
    if weapon_has_all_types(ps.weapon, WEAPON_TYPE_MORTAR | WEAPON_TYPE_SETTABLE) {
        return;
    }

    // Check for fire.
    if (!attack && !delayed_fire) || (ps.leanf != 0.0 && wd.grenade_time == 0) {
        ps.weapon_time = 0;
        ps.weapon_delay = 0;
        if ps.weaponstate == FIRING {
            // You were just firing, time to relax.
            let idle = idle_anim_for_weapon(ps.weapon);
            continue_weapon_anim(ps, cmd, idle);
        }
        ps.weaponstate = READY;
        return;
    }

    // Binoculars / zooming: field ops call artillery spotting.
    if ps.eflags.contains(EntityFlags::ZOOMING) || ps.weapon == WP_BINOCULARS {
        if ps.stats[STAT_PLAYER_CLASS] == PC_FIELDOPS {
            ps.weapon_time += 500;
            bg_add_predictable_event(ps, EV_FIRE_WEAPON, 1);
        }
        return;
    }

    // Don't allow firing underwater.
    if ps.water_level == 3 && wd.attributes & ATTRIBUT_FIRE_UNDERWATER == 0 {
        bg_add_predictable_event(ps, EV_NOFIRE_UNDERWATER, 0);
        let idle = idle_anim_for_weapon(ps.weapon);
        continue_weapon_anim(ps, cmd, idle);
        ps.weapon_time = 500;
        ps.weapon_delay = 0; // Avoid insta-fire after water exit on delayed weapon attacks.
        return;
    }

    // Class charge bar.
    if wd.attributes & ATTRIBUT_CHARGE_TIME != 0 {
        let charge_time = match wd.skill_based {
            1 => config.charge_times.engineer,
            2 => config.charge_times.medic,
            3 => config.charge_times.fieldops,
            5 => config.charge_times.soldier,
            6 => config.charge_times.covertops,
            _ => -1,
        };
        if charge_time != -1 {
            let skilled = bg_is_skill_available(config, wd.skill_based, wd.charge_time_skill);
            let coeff = wd.charge_time_coeff[usize::from(skilled)];
            if ((cmd.server_time - ps.class_weapon_time) as f32) < charge_time as f32 * coeff {
                return;
            }
            if coeff != 1.0 {
                if cmd.server_time - weapon_charge_time > charge_time {
                    weapon_charge_time = cmd.server_time - charge_time;
                }
                weapon_charge_time =
                    (weapon_charge_time as f32 + coeff * charge_time as f32) as i32;
            } else {
                weapon_charge_time = cmd.server_time;
            }
        }
    }

    let akimbo_fire_now = wd.attributes & ATTRIBUT_AKIMBO != 0 && akimbo_fire(ps, ps.weapon);

    // Start the animation even if out of ammo.
    if wd.kind & WEAPON_TYPE_MELEE != 0 {
        // Melee only animates here.
    } else if wd.firing_mode & FIRING_MODE_THROWABLE != 0
        && ps.weapon != WP_AMMO
        && ps.weapon != WP_MEDKIT
    {
        if !delayed_fire {
            if pm_weapon_ammo_available(ps, config, ps.weapon) != 0 {
                ps.grenade_time_left = wd.grenade_time;
                start_weapon_anim(ps, cmd, WEAP_ATTACK1);
            }
            ps.weapon_delay = wd.fire_delay_time;
        }
    } else if ps.weaponstate != FIRING {
        if wd.kind & WEAPON_TYPE_PANZER != 0 {
            bg_add_predictable_event(ps, EV_SPINUP, 0);
        } else if weapon_has_all_types(ps.weapon, WEAPON_TYPE_MORTAR | WEAPON_TYPE_SET) {
            if wd.uses <= pm_weapon_ammo_available(ps, config, ps.weapon) {
                bg_add_predictable_event(ps, EV_SPINUP, 0);
                start_weapon_anim(ps, cmd, WEAP_ATTACK2);
            }
        } else if ps.weapon == WP_SATCHEL_DET {
            bg_add_predictable_event(ps, EV_SPINUP, 0);
            continue_weapon_anim(ps, cmd, WEAP_ATTACK1);
        }
        ps.weapon_delay = wd.fire_delay_time;
    }

    ps.weaponstate = FIRING;

    // Check for out of ammo.
    if wd.uses > pm_weapon_ammo_available(ps, config, ps.weapon) {
        bg_add_predictable_event(ps, EV_NOAMMO, 0);
        let idle = idle_anim_for_weapon(ps.weapon);
        continue_weapon_anim(ps, cmd, idle);
        ps.weapon_time += 500;
        ps.weapon_delay = 0; // Avoid unwanted 2nd click firing on delayed weapon attacks.
        return;
    }

    if ps.weapon_delay > 0 {
        // If it hits here, the 'fire' has just been hit and the weapon dictated a delay.
        return;
    }

    // Knockback on slick surfaces.
    if !ps.eflags.contains(EntityFlags::PRONE)
        && ground.trace.surface_flags & SURF_SLICK != 0
        && wd.knockback > 0.0
    {
        // Knocked backwards along `pml.forward`, which `PM_WalkMove` / `PM_AirMove` flattened,
        // clipped to the ground plane and normalized before `PM_Weapon` runs.
        ps.velocity -= pml.forward * (wd.knockback / 200.0);
        if ps.pm_time == 0 {
            ps.pm_time = 100;
            ps.pm_flags.insert(PmFlags::TIME_KNOCKBACK);
        }
    }

    // Take an ammo away if not infinite.
    let current = ps.weapon;
    if pm_weapon_ammo_available(ps, config, current) != -1 && !ps.is_mounted() {
        pm_weapon_use_ammo(ps, config, current, wd.uses);
    }

    if !config.game.is_legacy() {
        pm_etmain_one_shot_fired(ps, cmd, pml);
    }

    // Fire weapon.
    let weap_attack_anim = if wd.attributes & ATTRIBUT_AKIMBO != 0 {
        if akimbo_fire_now {
            bg_add_predictable_event(ps, EV_FIRE_WEAPON, 0);
            WEAP_ATTACK1
        } else {
            bg_add_predictable_event(ps, EV_FIRE_WEAPONB, 0);
            WEAP_ATTACK2
        }
    } else if wd.kind & (WEAPON_TYPE_SET | WEAPON_TYPE_RIFLENADE) != 0 {
        bg_add_predictable_event(ps, EV_FIRE_WEAPON, 0);
        WEAP_ATTACK2
    } else if pm_weapon_clip_empty(ps, config, ps.weapon) {
        bg_add_predictable_event(ps, EV_FIRE_WEAPON_LASTSHOT, 0);
        WEAP_ATTACK_LASTSHOT
    } else {
        bg_add_predictable_event(ps, EV_FIRE_WEAPON, 0);
        WEAP_ATTACK1
    };

    if wd.firing_mode & FIRING_MODE_AUTOMATIC != 0 {
        continue_weapon_anim(ps, cmd, weap_attack_anim);
    } else if !weapon_has_all_types(ps.weapon, WEAPON_TYPE_MORTAR | WEAPON_TYPE_SET) {
        start_weapon_anim(ps, cmd, weap_attack_anim);
    }

    ps.ext.released_fire = false;
    ps.last_fire_time = cmd.server_time;

    // Weapon recoil kickback.
    ps.ext.last_recoil_delta_time = 0;
    ps.ext.weap_recoil_time = if wd.weap_recoil_duration != 0 {
        cmd.server_time
    } else {
        0
    };
    ps.ext.weap_recoil_duration = wd.weap_recoil_duration;
    ps.ext.weap_recoil_yaw = wd.weap_recoil_yaw[0] * ps.ext.crandom() * wd.weap_recoil_yaw[1];
    ps.ext.weap_recoil_pitch = wd.weap_recoil_pitch[0] * ps.ext.random() * wd.weap_recoil_pitch[1];
    let breath_control = bg_is_skill_available(
        config,
        SK_MILITARY_INTELLIGENCE_AND_SCOPED_WEAPONS,
        SK_COVERTOPS_BREATH_CONTROL,
    );
    if wd.kind & WEAPON_TYPE_SCOPED != 0 {
        if ps.weapon == WP_FG42_SCOPE {
            if breath_control {
                ps.ext.weap_recoil_pitch *= 0.75;
            }
        } else if breath_control {
            ps.ext.weap_recoil_pitch = 0.25;
        } else {
            ps.ext.weap_recoil_pitch = 0.5;
        }
    } else if weapon_has_all_types(ps.weapon, WEAPON_TYPE_MG | WEAPON_TYPE_SETTABLE) {
        if ps.pm_flags.contains(PmFlags::DUCKED) || ps.eflags.contains(EntityFlags::PRONE) {
            ps.ext.weap_recoil_yaw = ps.ext.crandom() * 0.5;
            ps.ext.weap_recoil_pitch = 0.45 * ps.ext.random() * 0.15;
        }
    } else if wd.kind & WEAPON_TYPE_PISTOL != 0
        && bg_is_skill_available(config, SK_LIGHT_WEAPONS, SK_LIGHT_WEAPONS_HANDLING)
    {
        ps.ext.weap_recoil_duration = 70;
        ps.ext.weap_recoil_pitch = 0.25 * ps.ext.random() * 0.15;
    }

    // Add the recoil amount to the aimSpreadScale.
    if wd.kind & WEAPON_TYPE_SMG != 0 {
        aim_spread_scale_add += ps.ext.rand() % 10;
    }
    // Covert ops with Breath Control halve recoil jump and sway on scoped weapons only.
    if wd.kind & WEAPON_TYPE_SCOPED != 0
        && breath_control
        && ps.stats[STAT_PLAYER_CLASS] == PC_COVERTOPS
    {
        // `aimSpreadScaleAdd *= .5f` (int * float, truncated).
        aim_spread_scale_add = (aim_spread_scale_add as f32 * 0.5) as i32;
    }
    ps.aim_spread_scale_float = (ps.aim_spread_scale_float + 3.0 * aim_spread_scale_add as f32)
        .min(AIMSPREAD_MAXSPREAD as f32);
    ps.aim_spread_scale = ps.aim_spread_scale_float as i32;

    // Machineguns should continue the anim, rather than start each fire.
    if wd.kind & WEAPON_TYPE_MG != 0 {
        if weap_attack_anim == WEAP_ATTACK_LASTSHOT {
            add_time = 0;
        }
    } else if wd.attributes & ATTRIBUT_AKIMBO != 0 {
        // If you're firing an akimbo weapon and one gun is empty, the fire speed is halved.
        let side_clip =
            ps.ammoclip[ammo_slot(weapon_entry_for(config.game, wd.akimbo_side_arm).clip_index)];
        if ps.ammoclip[ammo_slot(wd.clip_index)] == 0 {
            if !akimbo_fire_now {
                add_time *= 2;
            }
        } else if side_clip == 0 && akimbo_fire_now {
            add_time *= 2;
        }
    }

    if wd.kind & WEAPON_TYPE_SET != 0 {
        ps.viewlocked = VIEWLOCK_JITTER;
    }

    // Check for overheat; the weapon heat on the client is predicted.
    if wd.max_heat != 0 {
        let w = ps.weapon as usize;
        ps.ext.weap_heat[w] += wd.next_shot_time as f32;
        if ps.ext.weap_heat[w] >= wd.max_heat as f32 {
            ps.ext.weap_heat[w] = wd.max_heat as f32;
            bg_add_predictable_event(ps, EV_WEAP_OVERHEAT, 0);
            add_time = wd.heat_recovery_time;
            ps.viewlocked = VIEWLOCK_NONE;
        }
        if wd.weap_alts != 0 {
            ps.ext.weap_heat[ammo_slot(wd.weap_alts)] = ps.ext.weap_heat[w];
        }
    }

    ps.class_weapon_time = weapon_charge_time;
    ps.weapon_time += add_time;

    // `#ifdef CGAMEDLL`: the client does not keep cooking a thrown grenade.
    if config.client_prediction && ps.grenade_time_left != 0 {
        ps.grenade_time_left = 0;
    }

    if config.game.is_legacy() {
        pm_switch_if_empty(ps, cmd, pml);
    } else {
        pm_etmain_switch_if_empty(ps);
    }
}
