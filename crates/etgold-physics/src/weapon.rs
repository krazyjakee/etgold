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

use crate::contents::SURF_SLICK;
use crate::game_profile::GameProfile;
use crate::pm_events::{
    EV_CHANGE_WEAPON, EV_CHANGE_WEAPON_2, EV_FILL_CLIP, EV_FIRE_WEAPON, EV_FIRE_WEAPON_AAGUN,
    EV_FIRE_WEAPON_LASTSHOT, EV_FIRE_WEAPON_MG42, EV_FIRE_WEAPON_MOUNTEDMG42, EV_FIRE_WEAPONB,
    EV_NOAMMO, EV_NOFIRE_UNDERWATER, EV_SPINUP, EV_WEAP_OVERHEAT, bg_add_predictable_event,
};
use crate::pmove::{
    Buttons, EntityFlags, ForcedWeaponSelect, GroundState, PERS_TEAM, PmFlags, PmType, PmoveConfig,
    PmoveInput, PmoveLocals, PmovePlayerState, STAT_PLAYER_CLASS, TEAM_SPECTATOR, WButtons,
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
const SK_HEAVY_WEAPONS: i32 = 5;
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

/// `bg`-relevant columns of one `weaponTable_t` row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeaponTableEntry {
    /// `skillBased` (`skillType_t`).
    pub skill_based: i32,
    /// `chargeTimeCoeff[2]`.
    pub charge_time_coeff: [f32; 2],
    /// `chargeTimeSkill`: skill level (of `skillBased`) that selects `chargeTimeCoeff[1]`.
    pub charge_time_skill: i32,
    /// `weapAlts`.
    pub weap_alts: i32,
    /// `akimboSideArm`.
    pub akimbo_side_arm: i32,
    /// `ammoIndex`.
    pub ammo_index: i32,
    /// `clipIndex`.
    pub clip_index: i32,
    /// `spreadScale`.
    pub spread_scale: f32,
    /// `type` (`WEAPON_TYPE_*`).
    pub kind: i32,
    /// `firingMode` (`WEAPON_FIRING_MODE_*`).
    pub firing_mode: i32,
    /// `attributes` (`WEAPON_ATTRIBUT_*`).
    pub attributes: i32,
    /// `useAmmo`.
    pub use_ammo: bool,
    /// `useClip`.
    pub use_clip: bool,
    /// `maxAmmo`.
    pub max_ammo: i32,
    /// `uses`.
    pub uses: i32,
    /// `maxClip`.
    pub max_clip: i32,
    /// `reloadTime`.
    pub reload_time: i32,
    /// `fireDelayTime`.
    pub fire_delay_time: i32,
    /// `nextShotTime`.
    pub next_shot_time: i32,
    /// `grenadeTime`.
    pub grenade_time: i32,
    /// `aimSpreadScaleAdd`.
    pub aim_spread_scale_add: i32,
    /// `maxHeat`.
    pub max_heat: i32,
    /// `coolRate`.
    pub cool_rate: i32,
    /// `heatRecoveryTime`.
    pub heat_recovery_time: i32,
    /// `switchTimeBegin`.
    pub switch_time_begin: i32,
    /// `switchTimeFinish`.
    pub switch_time_finish: i32,
    /// `altSwitchTimeFrom`.
    pub alt_switch_time_from: i32,
    /// `altSwitchTimeTo`.
    pub alt_switch_time_to: i32,
    /// `knockback`.
    pub knockback: f32,
    /// `weapRecoilDuration`.
    pub weap_recoil_duration: i32,
    /// `weapRecoilPitch[2]`.
    pub weap_recoil_pitch: [f32; 2],
    /// `weapRecoilYaw[2]`.
    pub weap_recoil_yaw: [f32; 2],
}

/// `GetWeaponTableData`: out-of-range ids map to `WP_NONE`.
#[must_use]
pub fn weapon_entry(weapon: i32) -> &'static WeaponTableEntry {
    usize::try_from(weapon)
        .ok()
        .and_then(|i| WEAPON_TABLE.get(i))
        .unwrap_or(&WEAPON_TABLE[0])
}

/// `type & mask != 0`.
#[must_use]
pub fn weapon_has_type(weapon: i32, mask: i32) -> bool {
    weapon_entry(weapon).kind & mask != 0
}

/// `CHECKBITWISE(type, mask)`: every bit of `mask` set.
#[must_use]
pub fn weapon_has_all_types(weapon: i32, mask: i32) -> bool {
    weapon_entry(weapon).kind & mask == mask
}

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

/// `PM_BeginWeaponReload`.
fn pm_begin_weapon_reload(
    ps: &mut PmovePlayerState,
    cmd: &PmoveInput,
    config: &PmoveConfig,
    weapon: i32,
) {
    // Only allow reload if the weapon isn't already occupied (firing is okay).
    if ps.weaponstate != READY && ps.weaponstate != FIRING {
        return;
    }
    if !is_valid_weapon(weapon) {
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
    pml: &PmoveLocals,
    old_weapon: i32,
    new_weapon: i32,
    reload: bool,
) {
    if ps.pm_flags.contains(PmFlags::RESPAWNED) {
        return;
    }
    if !is_valid_weapon(new_weapon) || !owns_weapon(ps.weapons, new_weapon) {
        return;
    }
    if matches!(ps.weaponstate, DROPPING | DROPPING_TORELOAD | RELOADING) {
        return;
    }
    let old = weapon_entry(old_weapon);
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
                ps.weapon_time += weapon_entry(new_weapon).alt_switch_time_to;
            }
            if weapon_has_type(new_weapon, WEAPON_TYPE_SET) {
                // `AxisToAngles({ pml.forward, forward x right, pml.right })`: pitch and yaw come
                // from `pml.forward`, which `PM_WalkMove` projected onto the ground plane (and
                // `PM_AirMove` flattened), so a set mortar / bipod centres on the slope, not on
                // the view pitch. The roll is never read.
                ps.ext.mounted_weapon_angles = crate::bg_move::vectoangles(pml.forward);
            }
        }
    } else {
        // Ensure the side-arm / rifle-grenade variant matches the attachment state.
        let nw = weapon_entry(new_weapon);
        let ssa = ps.ext.silenced_side_arm;
        if (nw.kind & WEAPON_TYPE_PISTOL != 0
            && nw.attributes & ATTRIBUT_AKIMBO == 0
            && ((nw.attributes & ATTRIBUT_SILENCED != 0 && ssa & 1 == 0)
                || (nw.attributes & ATTRIBUT_SILENCED == 0 && ssa & 1 != 0)))
            || (nw.kind & WEAPON_TYPE_RIFLE != 0 && ssa & 2 != 0)
            || (nw.kind & WEAPON_TYPE_RIFLENADE != 0 && ssa & 2 == 0)
        {
            new_weapon = nw.weap_alts;
            ps.weapon_delay += old.switch_time_begin + weapon_entry(new_weapon).switch_time_finish;
        }
        bg_add_predictable_event(ps, EV_CHANGE_WEAPON, 0);
        start_weapon_anim(ps, cmd, WEAP_DROP);
        ps.weapon_time += old.switch_time_begin;
    }

    ps.next_weapon = new_weapon;
    ps.weaponstate = if reload { DROPPING_TORELOAD } else { DROPPING };
}

/// `PM_FinishWeaponChange`.
fn pm_finish_weapon_change(ps: &mut PmovePlayerState, cmd: &PmoveInput) {
    let old_weapon = ps.weapon;
    let mut new_weapon = ps.next_weapon;
    if !is_valid_weapon(new_weapon) || !owns_weapon(ps.weapons, new_weapon) {
        new_weapon = WP_NONE;
    }

    ps.weapon = new_weapon;
    ps.weaponstate = if ps.weaponstate == DROPPING_TORELOAD {
        RAISING_TORELOAD
    } else {
        RAISING
    };

    let nw = weapon_entry(new_weapon);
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

    let old = weapon_entry(old_weapon);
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
fn pm_finish_weapon_reload(ps: &mut PmovePlayerState, cmd: &PmoveInput, game: GameProfile) {
    let weapon = ps.weapon;
    pm_reload_clip(ps, game, weapon);
    ps.weaponstate = READY;
    start_weapon_anim(ps, cmd, idle_anim_for_weapon(weapon));
}

/// `PM_CheckForReload`.
fn pm_check_for_reload(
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
            pm_begin_weapon_change(ps, cmd, pml, weapon, wd.weap_alts, true);
        }
        pm_begin_weapon_reload(ps, cmd, config, weapon);
    }
}

/// Vanilla `etmain` `PM_Weapon`, just before the fire event: "in multiplayer, pfaust fires once
/// then switches to pistol since it's useless for a while" raises `EV_NOAMMO` for the one-shot
/// weapons (ET:Legacy folds this into its `PM_SwitchIfEmpty`), and the satchel switches to its
/// detonator. The weapon list is ET:Legacy's `WEAPON_FIRING_MODE_ONE_SHOT` explosives, which
/// kept the vanilla list (#240).
fn pm_etmain_one_shot_fired(ps: &mut PmovePlayerState, cmd: &PmoveInput, pml: &PmoveLocals) {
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
        pm_begin_weapon_change(ps, cmd, pml, WP_SATCHEL, WP_SATCHEL_DET, false);
    }
}

/// Vanilla `etmain` `PM_SwitchIfEmpty`: only the thrown explosives (grenades, dynamite, smoke
/// bomb, landmine), with the clip checked unconditionally; the last grenade removes the weapon.
fn pm_etmain_switch_if_empty(ps: &mut PmovePlayerState) {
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
fn pm_switch_if_empty(ps: &mut PmovePlayerState, cmd: &PmoveInput, pml: &PmoveLocals) {
    let weapon = ps.weapon;
    let wd = weapon_entry(weapon);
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
        pm_begin_weapon_change(ps, cmd, pml, WP_SATCHEL, WP_SATCHEL_DET, false);
    }
    if wd.kind & WEAPON_TYPE_RIFLENADE != 0 {
        pm_begin_weapon_change(ps, cmd, pml, weapon, wd.weap_alts, false);
    }
    bg_add_predictable_event(ps, EV_NOAMMO, 0);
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

/// `ANGLE2SHORT`.
#[inline]
fn short_of(angle: f32) -> i32 {
    ((angle * 65536.0 / 360.0) as i32) & 65535
}

/// `SHORT2ANGLE`.
#[inline]
fn short2angle(x: i32) -> f32 {
    x as f32 * (360.0 / 65536.0)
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
            viewchange += (short2angle(short_of(now)) - short2angle(short_of(then))).abs();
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
        let delta = (short_of(muzzle_axes[axis]) - short_of(cmd_axes[axis])) as i16;
        short2angle(i32::from(delta))
    }));
    ps.view_angles = muzzle;
    ps.ext.last_recoil_delta_time = delta_time;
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
    let wd = weapon_entry(weapon);
    if weapon_has_all_types(weapon, WEAPON_TYPE_MG | WEAPON_TYPE_SET) {
        if !ps.eflags.contains(EntityFlags::PRONE) {
            pm_begin_weapon_change(ps, cmd, pml, weapon, wd.weap_alts, false);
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
            pm_begin_weapon_change(ps, cmd, pml, weapon, wd.weap_alts, false);
            ps.forced_weapon_select = Some(ForcedWeaponSelect {
                weapon: wd.weap_alts,
                during_firing: None,
            });
        }
    } else if weapon == WP_SATCHEL_DET && ps.ammoclip[WP_SATCHEL_DET as usize] == 0 {
        pm_begin_weapon_change(ps, cmd, pml, WP_SATCHEL_DET, WP_SATCHEL, true);
        ps.forced_weapon_select = Some(ForcedWeaponSelect {
            weapon: WP_SATCHEL,
            during_firing: Some(ps.weaponstate == FIRING),
        });
    }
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

/// ET:Legacy `weaponTable[]` (`bg_misc.c`) `bg` columns, indexed by ET:Legacy `weapon_t`.
pub static WEAPON_TABLE: [WeaponTableEntry; WP_NUM_WEAPONS] = LEGACY_WEAPON_TABLE;

/// The vanilla W:ET 2.60b `etmain` values of the same table (`ammoTableMP`), still indexed by
/// the internal ET:Legacy `weapon_t` ([`crate::GameProfile::weapon_from_wire`]).
///
/// ET:Legacy's `bg_misc.c` only carries its own values; the vanilla ones below are the ones the
/// compatibility audit (#239) cites from the 2.60b `bg_misc.c`:
/// - `DELAY_LOW` / `DELAY_HIGH` / `DELAY_PISTOL` (`fireDelayTime`) are `100` ms, not `0`, for
///   every row ET:Legacy builds from those macros;
/// - KAR98 and K43 (and the K43 scope, which reloads through its own row) reload in 2500 ms;
/// - the Carbine and Garand (and the Garand scope sharing its clip) hold 8 rounds;
/// - the STEN cools at 450, the mobile MG42 (unset and set) fires every 66 ms and cools at 300,
///   like the mounted MG42 heat row (`WP_DUMMY_MG42`).
pub static ETMAIN_WEAPON_TABLE: [WeaponTableEntry; WP_NUM_WEAPONS] = etmain_weapon_table();

/// `GetWeaponTableData` for `game`'s tables: out-of-range ids map to `WP_NONE`.
#[must_use]
pub fn weapon_entry_for(game: GameProfile, weapon: i32) -> &'static WeaponTableEntry {
    let table = match game {
        GameProfile::Legacy => &WEAPON_TABLE,
        GameProfile::Etmain => &ETMAIN_WEAPON_TABLE,
    };
    usize::try_from(weapon)
        .ok()
        .and_then(|i| table.get(i))
        .unwrap_or(&table[0])
}

/// Builds [`ETMAIN_WEAPON_TABLE`] from the ET:Legacy rows.
const fn etmain_weapon_table() -> [WeaponTableEntry; WP_NUM_WEAPONS] {
    /// Vanilla `DELAY_LOW` / `DELAY_HIGH` / `DELAY_PISTOL`.
    const VANILLA_DELAY: i32 = 100;
    // Rows ET:Legacy fills with `DELAY_LOW` / `DELAY_HIGH` / `DELAY_PISTOL` (all `0` there):
    // LUGER, MP40, FLAMETHROWER, COLT, THOMPSON, STEN, SILENCER, KAR98, CARBINE, GARAND,
    // MOBILE_MG42, K43, FG42, AKIMBO_COLT, AKIMBO_LUGER, GPG40, M7, SILENCED_COLT, FG42_SCOPE,
    // AKIMBO_SILENCEDCOLT, AKIMBO_SILENCEDLUGER, MOBILE_MG42_SET.
    const DELAYED: [usize; 22] = [
        2, 3, 6, 7, 8, 10, 14, 23, 24, 25, 30, 31, 32, 35, 36, 37, 38, 39, 42, 45, 46, 47,
    ];
    const WP_STEN: usize = 10;
    const WP_KAR98: usize = 23;
    const WP_CARBINE: usize = 24;
    const WP_GARAND: usize = 25;
    const WP_MOBILE_MG42: usize = 30;
    const WP_K43: usize = 31;
    const WP_GARAND_SCOPE: usize = 40;
    const WP_K43_SCOPE: usize = 41;
    const WP_MOBILE_MG42_SET: usize = 47;

    let mut table = LEGACY_WEAPON_TABLE;
    let mut i = 0;
    while i < DELAYED.len() {
        table[DELAYED[i]].fire_delay_time = VANILLA_DELAY;
        i += 1;
    }
    table[WP_KAR98].reload_time = 2500;
    table[WP_K43].reload_time = 2500;
    table[WP_K43_SCOPE].reload_time = 2500;
    table[WP_CARBINE].max_clip = 8;
    table[WP_GARAND].max_clip = 8;
    table[WP_GARAND_SCOPE].max_clip = 8;
    table[WP_STEN].cool_rate = 450;
    table[WP_MOBILE_MG42].next_shot_time = 66;
    table[WP_MOBILE_MG42].cool_rate = 300;
    table[WP_MOBILE_MG42_SET].next_shot_time = 66;
    table[WP_MOBILE_MG42_SET].cool_rate = 300;
    table[WP_DUMMY_MG42 as usize].cool_rate = 300;
    table
}

const LEGACY_WEAPON_TABLE: [WeaponTableEntry; WP_NUM_WEAPONS] = [
    // WP_NONE (0)
    WeaponTableEntry {
        skill_based: 7,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 0,
        clip_index: 0,
        spread_scale: 0.0,
        kind: 0x0,
        firing_mode: 0x0,
        attributes: 0x30,
        use_ammo: false,
        use_clip: false,
        max_ammo: 0,
        uses: 0,
        max_clip: 0,
        reload_time: 0,
        fire_delay_time: 50,
        next_shot_time: 0,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_KNIFE (1)
    WeaponTableEntry {
        skill_based: 4,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 1,
        clip_index: 1,
        spread_scale: 0.0,
        kind: 0x1,
        firing_mode: 0x4,
        attributes: 0x38,
        use_ammo: false,
        use_clip: false,
        max_ammo: 999,
        uses: 0,
        max_clip: 999,
        reload_time: 0,
        fire_delay_time: 50,
        next_shot_time: 200,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_LUGER (2)
    WeaponTableEntry {
        skill_based: 4,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 14,
        akimbo_side_arm: 0,
        ammo_index: 2,
        clip_index: 2,
        spread_scale: 0.4,
        kind: 0x2,
        firing_mode: 0x8,
        attributes: 0x102,
        use_ammo: true,
        use_clip: true,
        max_ammo: 24,
        uses: 1,
        max_clip: 8,
        reload_time: 1500,
        fire_delay_time: 0,
        next_shot_time: 400,
        grenade_time: 0,
        aim_spread_scale_add: 20,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 1000,
        alt_switch_time_to: 1190,
        knockback: 0.0,
        weap_recoil_duration: 100,
        weap_recoil_pitch: [0.61, 0.31],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_MP40 (3)
    WeaponTableEntry {
        skill_based: 4,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 3,
        clip_index: 3,
        spread_scale: 0.6,
        kind: 0x4,
        firing_mode: 0x10,
        attributes: 0x102,
        use_ammo: true,
        use_clip: true,
        max_ammo: 90,
        uses: 1,
        max_clip: 30,
        reload_time: 2400,
        fire_delay_time: 0,
        next_shot_time: 150,
        grenade_time: 0,
        aim_spread_scale_add: 15,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_GRENADE_LAUNCHER (4)
    WeaponTableEntry {
        skill_based: 1,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 4,
        clip_index: 4,
        spread_scale: 0.0,
        kind: 0x10,
        firing_mode: 0x1,
        attributes: 0x68,
        use_ammo: true,
        use_clip: false,
        max_ammo: 4,
        uses: 1,
        max_clip: 1,
        reload_time: 0,
        fire_delay_time: 250,
        next_shot_time: 1600,
        grenade_time: 4000,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_PANZERFAUST (5)
    WeaponTableEntry {
        skill_based: 5,
        charge_time_coeff: [1.0, 0.66],
        charge_time_skill: 1,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 5,
        clip_index: 5,
        spread_scale: 0.0,
        kind: 0x100,
        firing_mode: 0x2,
        attributes: 0xc0,
        use_ammo: true,
        use_clip: false,
        max_ammo: 4,
        uses: 1,
        max_clip: 1,
        reload_time: 0,
        fire_delay_time: 750,
        next_shot_time: 2000,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 32000.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_FLAMETHROWER (6)
    WeaponTableEntry {
        skill_based: 5,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 6,
        clip_index: 6,
        spread_scale: 0.0,
        kind: 0x4000,
        firing_mode: 0x0,
        attributes: 0x0,
        use_ammo: true,
        use_clip: false,
        max_ammo: 200,
        uses: 1,
        max_clip: 200,
        reload_time: 0,
        fire_delay_time: 0,
        next_shot_time: 50,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 2000.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_COLT (7)
    WeaponTableEntry {
        skill_based: 4,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 39,
        akimbo_side_arm: 0,
        ammo_index: 7,
        clip_index: 7,
        spread_scale: 0.4,
        kind: 0x2,
        firing_mode: 0x8,
        attributes: 0x102,
        use_ammo: true,
        use_clip: true,
        max_ammo: 24,
        uses: 1,
        max_clip: 8,
        reload_time: 1500,
        fire_delay_time: 0,
        next_shot_time: 400,
        grenade_time: 0,
        aim_spread_scale_add: 20,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 1000,
        alt_switch_time_to: 1190,
        knockback: 0.0,
        weap_recoil_duration: 100,
        weap_recoil_pitch: [0.61, 0.31],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_THOMPSON (8)
    WeaponTableEntry {
        skill_based: 4,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 8,
        clip_index: 8,
        spread_scale: 0.6,
        kind: 0x4,
        firing_mode: 0x10,
        attributes: 0x102,
        use_ammo: true,
        use_clip: true,
        max_ammo: 90,
        uses: 1,
        max_clip: 30,
        reload_time: 2400,
        fire_delay_time: 0,
        next_shot_time: 150,
        grenade_time: 0,
        aim_spread_scale_add: 15,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_GRENADE_PINEAPPLE (9)
    WeaponTableEntry {
        skill_based: 1,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 9,
        clip_index: 9,
        spread_scale: 0.0,
        kind: 0x10,
        firing_mode: 0x1,
        attributes: 0x68,
        use_ammo: true,
        use_clip: false,
        max_ammo: 4,
        uses: 1,
        max_clip: 1,
        reload_time: 0,
        fire_delay_time: 250,
        next_shot_time: 1600,
        grenade_time: 4000,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_STEN (10)
    WeaponTableEntry {
        skill_based: 4,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 10,
        clip_index: 10,
        spread_scale: 0.6,
        kind: 0x4,
        firing_mode: 0x10,
        attributes: 0x123,
        use_ammo: true,
        use_clip: true,
        max_ammo: 96,
        uses: 1,
        max_clip: 32,
        reload_time: 3100,
        fire_delay_time: 0,
        next_shot_time: 150,
        grenade_time: 0,
        aim_spread_scale_add: 15,
        max_heat: 1200,
        cool_rate: 540,
        heat_recovery_time: 2000,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_MEDIC_SYRINGE (11)
    WeaponTableEntry {
        skill_based: 2,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 11,
        clip_index: 11,
        spread_scale: 0.0,
        kind: 0x200,
        firing_mode: 0x4,
        attributes: 0x8,
        use_ammo: true,
        use_clip: false,
        max_ammo: 10,
        uses: 1,
        max_clip: 1,
        reload_time: 0,
        fire_delay_time: 50,
        next_shot_time: 1000,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_AMMO (12)
    WeaponTableEntry {
        skill_based: 3,
        charge_time_coeff: [0.25, 0.15],
        charge_time_skill: 1,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 12,
        clip_index: 12,
        spread_scale: 0.0,
        kind: 0x0,
        firing_mode: 0x1,
        attributes: 0x80,
        use_ammo: false,
        use_clip: false,
        max_ammo: 1,
        uses: 0,
        max_clip: 1,
        reload_time: 3000,
        fire_delay_time: 50,
        next_shot_time: 1000,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_ARTY (13)
    WeaponTableEntry {
        skill_based: 3,
        charge_time_coeff: [1.0, 0.66],
        charge_time_skill: 2,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 13,
        clip_index: 13,
        spread_scale: 0.0,
        kind: 0x0,
        firing_mode: 0x0,
        attributes: 0xc0,
        use_ammo: false,
        use_clip: false,
        max_ammo: 1,
        uses: 0,
        max_clip: 1,
        reload_time: 3000,
        fire_delay_time: 50,
        next_shot_time: 1000,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_SILENCER (14)
    WeaponTableEntry {
        skill_based: 4,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 2,
        akimbo_side_arm: 0,
        ammo_index: 2,
        clip_index: 2,
        spread_scale: 0.4,
        kind: 0x2,
        firing_mode: 0x8,
        attributes: 0x103,
        use_ammo: true,
        use_clip: true,
        max_ammo: 24,
        uses: 1,
        max_clip: 8,
        reload_time: 1500,
        fire_delay_time: 0,
        next_shot_time: 400,
        grenade_time: 0,
        aim_spread_scale_add: 20,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 100,
        weap_recoil_pitch: [0.61, 0.31],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_DYNAMITE (15)
    WeaponTableEntry {
        skill_based: 1,
        charge_time_coeff: [1.0, 0.66],
        charge_time_skill: 3,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 15,
        clip_index: 15,
        spread_scale: 0.0,
        kind: 0x0,
        firing_mode: 0x3,
        attributes: 0xc8,
        use_ammo: false,
        use_clip: false,
        max_ammo: 1,
        uses: 0,
        max_clip: 1,
        reload_time: 1000,
        fire_delay_time: 250,
        next_shot_time: 1600,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_SMOKETRAIL (16)
    WeaponTableEntry {
        skill_based: 3,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 16,
        clip_index: 16,
        spread_scale: 0.0,
        kind: 0x0,
        firing_mode: 0x0,
        attributes: 0x0,
        use_ammo: false,
        use_clip: false,
        max_ammo: 999,
        uses: 0,
        max_clip: 999,
        reload_time: 0,
        fire_delay_time: 50,
        next_shot_time: 0,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_MAPMORTAR (17)
    WeaponTableEntry {
        skill_based: 5,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 17,
        clip_index: 17,
        spread_scale: 0.0,
        kind: 0x0,
        firing_mode: 0x0,
        attributes: 0x40,
        use_ammo: true,
        use_clip: false,
        max_ammo: 999,
        uses: 0,
        max_clip: 999,
        reload_time: 0,
        fire_delay_time: 50,
        next_shot_time: 0,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // VERYBIGEXPLOSION (18)
    WeaponTableEntry {
        skill_based: 7,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 0,
        clip_index: 0,
        spread_scale: 0.0,
        kind: 0x0,
        firing_mode: 0x0,
        attributes: 0x0,
        use_ammo: false,
        use_clip: false,
        max_ammo: 999,
        uses: 0,
        max_clip: 999,
        reload_time: 0,
        fire_delay_time: 50,
        next_shot_time: 0,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_MEDKIT (19)
    WeaponTableEntry {
        skill_based: 2,
        charge_time_coeff: [0.25, 0.15],
        charge_time_skill: 2,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 19,
        clip_index: 19,
        spread_scale: 0.0,
        kind: 0x0,
        firing_mode: 0x1,
        attributes: 0x80,
        use_ammo: false,
        use_clip: false,
        max_ammo: 999,
        uses: 0,
        max_clip: 999,
        reload_time: 0,
        fire_delay_time: 50,
        next_shot_time: 1000,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_BINOCULARS (20)
    WeaponTableEntry {
        skill_based: 7,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 20,
        clip_index: 20,
        spread_scale: 0.0,
        kind: 0x0,
        firing_mode: 0x4,
        attributes: 0x38,
        use_ammo: false,
        use_clip: false,
        max_ammo: 999,
        uses: 0,
        max_clip: 999,
        reload_time: 0,
        fire_delay_time: 50,
        next_shot_time: 0,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_PLIERS (21)
    WeaponTableEntry {
        skill_based: 1,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 21,
        clip_index: 21,
        spread_scale: 0.0,
        kind: 0x0,
        firing_mode: 0x10,
        attributes: 0x8,
        use_ammo: false,
        use_clip: false,
        max_ammo: 999,
        uses: 0,
        max_clip: 999,
        reload_time: 0,
        fire_delay_time: 50,
        next_shot_time: 50,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_SMOKE_MARKER (22)
    WeaponTableEntry {
        skill_based: 3,
        charge_time_coeff: [1.0, 0.66],
        charge_time_skill: 2,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 22,
        clip_index: 22,
        spread_scale: 0.0,
        kind: 0x0,
        firing_mode: 0x3,
        attributes: 0xc0,
        use_ammo: false,
        use_clip: false,
        max_ammo: 999,
        uses: 0,
        max_clip: 999,
        reload_time: 0,
        fire_delay_time: 50,
        next_shot_time: 1000,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_KAR98 (23)
    WeaponTableEntry {
        skill_based: 4,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 37,
        akimbo_side_arm: 0,
        ammo_index: 23,
        clip_index: 23,
        spread_scale: 0.5,
        kind: 0x8,
        firing_mode: 0x8,
        attributes: 0x0,
        use_ammo: true,
        use_clip: true,
        max_ammo: 30,
        uses: 1,
        max_clip: 10,
        reload_time: 1500,
        fire_delay_time: 0,
        next_shot_time: 400,
        grenade_time: 0,
        aim_spread_scale_add: 50,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 2350,
        alt_switch_time_to: 1347,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_CARBINE (24)
    WeaponTableEntry {
        skill_based: 4,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 38,
        akimbo_side_arm: 0,
        ammo_index: 24,
        clip_index: 24,
        spread_scale: 0.5,
        kind: 0x8,
        firing_mode: 0x8,
        attributes: 0x0,
        use_ammo: true,
        use_clip: true,
        max_ammo: 30,
        uses: 1,
        max_clip: 10,
        reload_time: 1500,
        fire_delay_time: 0,
        next_shot_time: 400,
        grenade_time: 0,
        aim_spread_scale_add: 50,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 2350,
        alt_switch_time_to: 1347,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_GARAND (25)
    WeaponTableEntry {
        skill_based: 4,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 40,
        akimbo_side_arm: 0,
        ammo_index: 25,
        clip_index: 25,
        spread_scale: 0.5,
        kind: 0x408,
        firing_mode: 0x8,
        attributes: 0x21,
        use_ammo: true,
        use_clip: true,
        max_ammo: 30,
        uses: 1,
        max_clip: 10,
        reload_time: 1500,
        fire_delay_time: 0,
        next_shot_time: 400,
        grenade_time: 0,
        aim_spread_scale_add: 50,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 250,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_LANDMINE (26)
    WeaponTableEntry {
        skill_based: 1,
        charge_time_coeff: [0.5, 0.33],
        charge_time_skill: 3,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 26,
        clip_index: 26,
        spread_scale: 0.0,
        kind: 0x0,
        firing_mode: 0x3,
        attributes: 0xf8,
        use_ammo: true,
        use_clip: false,
        max_ammo: 1,
        uses: 0,
        max_clip: 1,
        reload_time: 100,
        fire_delay_time: 100,
        next_shot_time: 100,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_SATCHEL (27)
    WeaponTableEntry {
        skill_based: 6,
        charge_time_coeff: [1.0, 0.66],
        charge_time_skill: 2,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 27,
        clip_index: 27,
        spread_scale: 0.0,
        kind: 0x0,
        firing_mode: 0x3,
        attributes: 0xb0,
        use_ammo: false,
        use_clip: false,
        max_ammo: 1,
        uses: 0,
        max_clip: 1,
        reload_time: 3000,
        fire_delay_time: 100,
        next_shot_time: 0,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_SATCHEL_DET (28)
    WeaponTableEntry {
        skill_based: 7,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 28,
        clip_index: 28,
        spread_scale: 0.0,
        kind: 0x0,
        firing_mode: 0x2,
        attributes: 0x20,
        use_ammo: false,
        use_clip: false,
        max_ammo: 1,
        uses: 0,
        max_clip: 1,
        reload_time: 3000,
        fire_delay_time: 722,
        next_shot_time: 0,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_SMOKE_BOMB (29)
    WeaponTableEntry {
        skill_based: 6,
        charge_time_coeff: [1.0, 0.66],
        charge_time_skill: 2,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 29,
        clip_index: 29,
        spread_scale: 0.0,
        kind: 0x0,
        firing_mode: 0x3,
        attributes: 0xf8,
        use_ammo: false,
        use_clip: false,
        max_ammo: 1,
        uses: 0,
        max_clip: 10,
        reload_time: 1000,
        fire_delay_time: 250,
        next_shot_time: 1600,
        grenade_time: 4000,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_MOBILE_MG42 (30)
    WeaponTableEntry {
        skill_based: 5,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 47,
        akimbo_side_arm: 0,
        ammo_index: 30,
        clip_index: 30,
        spread_scale: 0.9,
        kind: 0x1080,
        firing_mode: 0x10,
        attributes: 0x0,
        use_ammo: true,
        use_clip: true,
        max_ammo: 450,
        uses: 1,
        max_clip: 150,
        reload_time: 3000,
        fire_delay_time: 0,
        next_shot_time: 50,
        grenade_time: 0,
        aim_spread_scale_add: 20,
        max_heat: 1500,
        cool_rate: 330,
        heat_recovery_time: 2000,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 1250,
        alt_switch_time_to: 1722,
        knockback: 4000.0,
        weap_recoil_duration: 200,
        weap_recoil_pitch: [0.75, 0.2],
        weap_recoil_yaw: [1.0, 0.25],
    },
    // WP_K43 (31)
    WeaponTableEntry {
        skill_based: 4,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 41,
        akimbo_side_arm: 0,
        ammo_index: 31,
        clip_index: 31,
        spread_scale: 0.5,
        kind: 0x408,
        firing_mode: 0x8,
        attributes: 0x21,
        use_ammo: true,
        use_clip: true,
        max_ammo: 30,
        uses: 1,
        max_clip: 10,
        reload_time: 1500,
        fire_delay_time: 0,
        next_shot_time: 400,
        grenade_time: 0,
        aim_spread_scale_add: 50,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 250,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_FG42 (32)
    WeaponTableEntry {
        skill_based: 4,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 42,
        akimbo_side_arm: 0,
        ammo_index: 32,
        clip_index: 32,
        spread_scale: 0.6,
        kind: 0x404,
        firing_mode: 0x10,
        attributes: 0x102,
        use_ammo: true,
        use_clip: true,
        max_ammo: 60,
        uses: 1,
        max_clip: 20,
        reload_time: 2000,
        fire_delay_time: 0,
        next_shot_time: 100,
        grenade_time: 0,
        aim_spread_scale_add: 100,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 50,
        alt_switch_time_to: 50,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_DUMMY_MG42 (33)
    WeaponTableEntry {
        skill_based: 7,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 33,
        clip_index: 33,
        spread_scale: 0.9,
        kind: 0x80,
        firing_mode: 0x0,
        attributes: 0x0,
        use_ammo: false,
        use_clip: false,
        max_ammo: 0,
        uses: 0,
        max_clip: 0,
        reload_time: 0,
        fire_delay_time: 0,
        next_shot_time: 66,
        grenade_time: 0,
        aim_spread_scale_add: 20,
        max_heat: 1500,
        cool_rate: 330,
        heat_recovery_time: 2000,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_MORTAR (34)
    WeaponTableEntry {
        skill_based: 5,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 43,
        akimbo_side_arm: 0,
        ammo_index: 34,
        clip_index: 34,
        spread_scale: 0.0,
        kind: 0x1040,
        firing_mode: 0x4,
        attributes: 0x0,
        use_ammo: true,
        use_clip: false,
        max_ammo: 15,
        uses: 1,
        max_clip: 1,
        reload_time: 0,
        fire_delay_time: 750,
        next_shot_time: 1600,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 1667,
        alt_switch_time_to: 1000,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_AKIMBO_COLT (35)
    WeaponTableEntry {
        skill_based: 4,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 7,
        ammo_index: 7,
        clip_index: 35,
        spread_scale: 0.4,
        kind: 0x2,
        firing_mode: 0x8,
        attributes: 0x104,
        use_ammo: true,
        use_clip: true,
        max_ammo: 48,
        uses: 1,
        max_clip: 8,
        reload_time: 2700,
        fire_delay_time: 0,
        next_shot_time: 200,
        grenade_time: 0,
        aim_spread_scale_add: 20,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 100,
        weap_recoil_pitch: [0.61, 0.31],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_AKIMBO_LUGER (36)
    WeaponTableEntry {
        skill_based: 4,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 2,
        ammo_index: 2,
        clip_index: 36,
        spread_scale: 0.4,
        kind: 0x2,
        firing_mode: 0x8,
        attributes: 0x104,
        use_ammo: true,
        use_clip: true,
        max_ammo: 48,
        uses: 1,
        max_clip: 8,
        reload_time: 2700,
        fire_delay_time: 0,
        next_shot_time: 200,
        grenade_time: 0,
        aim_spread_scale_add: 20,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 100,
        weap_recoil_pitch: [0.61, 0.31],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_GPG40 (37)
    WeaponTableEntry {
        skill_based: 1,
        charge_time_coeff: [0.5, 0.5],
        charge_time_skill: 0,
        weap_alts: 23,
        akimbo_side_arm: 0,
        ammo_index: 37,
        clip_index: 37,
        spread_scale: 0.0,
        kind: 0x20,
        firing_mode: 0x2,
        attributes: 0xc0,
        use_ammo: true,
        use_clip: false,
        max_ammo: 5,
        uses: 1,
        max_clip: 1,
        reload_time: 0,
        fire_delay_time: 0,
        next_shot_time: 400,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_M7 (38)
    WeaponTableEntry {
        skill_based: 1,
        charge_time_coeff: [0.5, 0.5],
        charge_time_skill: 0,
        weap_alts: 24,
        akimbo_side_arm: 0,
        ammo_index: 38,
        clip_index: 38,
        spread_scale: 0.0,
        kind: 0x20,
        firing_mode: 0x2,
        attributes: 0xc0,
        use_ammo: true,
        use_clip: false,
        max_ammo: 5,
        uses: 1,
        max_clip: 1,
        reload_time: 0,
        fire_delay_time: 0,
        next_shot_time: 400,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_SILENCED_COLT (39)
    WeaponTableEntry {
        skill_based: 4,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 7,
        akimbo_side_arm: 0,
        ammo_index: 7,
        clip_index: 7,
        spread_scale: 0.4,
        kind: 0x2,
        firing_mode: 0x8,
        attributes: 0x123,
        use_ammo: true,
        use_clip: true,
        max_ammo: 24,
        uses: 1,
        max_clip: 8,
        reload_time: 1500,
        fire_delay_time: 0,
        next_shot_time: 400,
        grenade_time: 0,
        aim_spread_scale_add: 20,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 1000,
        alt_switch_time_to: 1190,
        knockback: 0.0,
        weap_recoil_duration: 100,
        weap_recoil_pitch: [0.61, 0.31],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_GARAND_SCOPE (40)
    WeaponTableEntry {
        skill_based: 6,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 25,
        akimbo_side_arm: 0,
        ammo_index: 25,
        clip_index: 25,
        spread_scale: 10.0,
        kind: 0x808,
        firing_mode: 0x8,
        attributes: 0x21,
        use_ammo: true,
        use_clip: true,
        max_ammo: 30,
        uses: 1,
        max_clip: 10,
        reload_time: 1500,
        fire_delay_time: 0,
        next_shot_time: 400,
        grenade_time: 0,
        aim_spread_scale_add: 200,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 250,
        knockback: 0.0,
        weap_recoil_duration: 300,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [1.0, 0.5],
    },
    // WP_K43_SCOPE (41)
    WeaponTableEntry {
        skill_based: 6,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 31,
        akimbo_side_arm: 0,
        ammo_index: 31,
        clip_index: 31,
        spread_scale: 10.0,
        kind: 0x808,
        firing_mode: 0x8,
        attributes: 0x21,
        use_ammo: true,
        use_clip: true,
        max_ammo: 30,
        uses: 1,
        max_clip: 10,
        reload_time: 1500,
        fire_delay_time: 0,
        next_shot_time: 400,
        grenade_time: 0,
        aim_spread_scale_add: 200,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 250,
        knockback: 0.0,
        weap_recoil_duration: 300,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [1.0, 0.5],
    },
    // WP_FG42_SCOPE (42)
    WeaponTableEntry {
        skill_based: 6,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 32,
        akimbo_side_arm: 0,
        ammo_index: 32,
        clip_index: 32,
        spread_scale: 10.0,
        kind: 0x804,
        firing_mode: 0x10,
        attributes: 0x0,
        use_ammo: true,
        use_clip: true,
        max_ammo: 60,
        uses: 1,
        max_clip: 20,
        reload_time: 2000,
        fire_delay_time: 0,
        next_shot_time: 300,
        grenade_time: 0,
        aim_spread_scale_add: 100,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 50,
        alt_switch_time_to: 50,
        knockback: 0.0,
        weap_recoil_duration: 100,
        weap_recoil_pitch: [0.9, 0.3],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_MORTAR_SET (43)
    WeaponTableEntry {
        skill_based: 5,
        charge_time_coeff: [0.5, 0.33],
        charge_time_skill: 1,
        weap_alts: 34,
        akimbo_side_arm: 0,
        ammo_index: 34,
        clip_index: 34,
        spread_scale: 0.0,
        kind: 0x2040,
        firing_mode: 0x4,
        attributes: 0xc0,
        use_ammo: true,
        use_clip: false,
        max_ammo: 16,
        uses: 1,
        max_clip: 1,
        reload_time: 0,
        fire_delay_time: 750,
        next_shot_time: 1400,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_MEDIC_ADRENALINE (44)
    WeaponTableEntry {
        skill_based: 2,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 11,
        clip_index: 11,
        spread_scale: 0.0,
        kind: 0x200,
        firing_mode: 0x6,
        attributes: 0xa8,
        use_ammo: true,
        use_clip: false,
        max_ammo: 10,
        uses: 1,
        max_clip: 1,
        reload_time: 0,
        fire_delay_time: 50,
        next_shot_time: 1000,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_AKIMBO_SILENCEDCOLT (45)
    WeaponTableEntry {
        skill_based: 4,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 7,
        ammo_index: 7,
        clip_index: 35,
        spread_scale: 0.4,
        kind: 0x2,
        firing_mode: 0x8,
        attributes: 0x125,
        use_ammo: true,
        use_clip: true,
        max_ammo: 48,
        uses: 1,
        max_clip: 8,
        reload_time: 2700,
        fire_delay_time: 0,
        next_shot_time: 200,
        grenade_time: 0,
        aim_spread_scale_add: 20,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 100,
        weap_recoil_pitch: [0.61, 0.31],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_AKIMBO_SILENCEDLUGER (46)
    WeaponTableEntry {
        skill_based: 4,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 2,
        ammo_index: 2,
        clip_index: 36,
        spread_scale: 0.4,
        kind: 0x2,
        firing_mode: 0x8,
        attributes: 0x125,
        use_ammo: true,
        use_clip: true,
        max_ammo: 48,
        uses: 1,
        max_clip: 8,
        reload_time: 2700,
        fire_delay_time: 0,
        next_shot_time: 200,
        grenade_time: 0,
        aim_spread_scale_add: 20,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 100,
        weap_recoil_pitch: [0.61, 0.31],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_MOBILE_MG42_SET (47)
    WeaponTableEntry {
        skill_based: 5,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 30,
        akimbo_side_arm: 0,
        ammo_index: 30,
        clip_index: 30,
        spread_scale: 0.9,
        kind: 0x2080,
        firing_mode: 0x10,
        attributes: 0x0,
        use_ammo: true,
        use_clip: true,
        max_ammo: 450,
        uses: 1,
        max_clip: 150,
        reload_time: 3000,
        fire_delay_time: 0,
        next_shot_time: 50,
        grenade_time: 0,
        aim_spread_scale_add: 20,
        max_heat: 1500,
        cool_rate: 330,
        heat_recovery_time: 2000,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_KNIFE_KABAR (48)
    WeaponTableEntry {
        skill_based: 4,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 48,
        clip_index: 48,
        spread_scale: 0.0,
        kind: 0x1,
        firing_mode: 0x4,
        attributes: 0x38,
        use_ammo: false,
        use_clip: false,
        max_ammo: 999,
        uses: 0,
        max_clip: 999,
        reload_time: 0,
        fire_delay_time: 50,
        next_shot_time: 200,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_MOBILE_BROWNING (49)
    WeaponTableEntry {
        skill_based: 5,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 50,
        akimbo_side_arm: 0,
        ammo_index: 49,
        clip_index: 49,
        spread_scale: 0.9,
        kind: 0x1080,
        firing_mode: 0x10,
        attributes: 0x0,
        use_ammo: true,
        use_clip: true,
        max_ammo: 450,
        uses: 1,
        max_clip: 150,
        reload_time: 3000,
        fire_delay_time: 0,
        next_shot_time: 50,
        grenade_time: 0,
        aim_spread_scale_add: 20,
        max_heat: 1500,
        cool_rate: 330,
        heat_recovery_time: 2000,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 1250,
        alt_switch_time_to: 1722,
        knockback: 4000.0,
        weap_recoil_duration: 200,
        weap_recoil_pitch: [0.75, 0.2],
        weap_recoil_yaw: [1.0, 0.25],
    },
    // WP_MOBILE_BROWNING_SET (50)
    WeaponTableEntry {
        skill_based: 5,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 49,
        akimbo_side_arm: 0,
        ammo_index: 49,
        clip_index: 49,
        spread_scale: 0.9,
        kind: 0x2080,
        firing_mode: 0x10,
        attributes: 0x0,
        use_ammo: true,
        use_clip: true,
        max_ammo: 450,
        uses: 1,
        max_clip: 150,
        reload_time: 3000,
        fire_delay_time: 0,
        next_shot_time: 50,
        grenade_time: 0,
        aim_spread_scale_add: 20,
        max_heat: 1500,
        cool_rate: 330,
        heat_recovery_time: 2000,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_MORTAR2 (51)
    WeaponTableEntry {
        skill_based: 5,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 52,
        akimbo_side_arm: 0,
        ammo_index: 51,
        clip_index: 51,
        spread_scale: 0.0,
        kind: 0x1040,
        firing_mode: 0x4,
        attributes: 0x0,
        use_ammo: true,
        use_clip: false,
        max_ammo: 15,
        uses: 1,
        max_clip: 1,
        reload_time: 0,
        fire_delay_time: 750,
        next_shot_time: 1600,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 1667,
        alt_switch_time_to: 1000,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_MORTAR2_SET (52)
    WeaponTableEntry {
        skill_based: 5,
        charge_time_coeff: [0.5, 0.33],
        charge_time_skill: 1,
        weap_alts: 51,
        akimbo_side_arm: 0,
        ammo_index: 51,
        clip_index: 51,
        spread_scale: 0.0,
        kind: 0x2040,
        firing_mode: 0x4,
        attributes: 0xc0,
        use_ammo: true,
        use_clip: false,
        max_ammo: 16,
        uses: 1,
        max_clip: 1,
        reload_time: 0,
        fire_delay_time: 750,
        next_shot_time: 1400,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_BAZOOKA (53)
    WeaponTableEntry {
        skill_based: 5,
        charge_time_coeff: [1.0, 0.66],
        charge_time_skill: 1,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 53,
        clip_index: 53,
        spread_scale: 0.0,
        kind: 0x100,
        firing_mode: 0x2,
        attributes: 0xc0,
        use_ammo: true,
        use_clip: false,
        max_ammo: 4,
        uses: 1,
        max_clip: 1,
        reload_time: 0,
        fire_delay_time: 750,
        next_shot_time: 2000,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 32000.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_MP34 (54)
    WeaponTableEntry {
        skill_based: 4,
        charge_time_coeff: [1.0, 1.0],
        charge_time_skill: 0,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 54,
        clip_index: 54,
        spread_scale: 0.6,
        kind: 0x4,
        firing_mode: 0x10,
        attributes: 0x123,
        use_ammo: true,
        use_clip: true,
        max_ammo: 96,
        uses: 1,
        max_clip: 32,
        reload_time: 3100,
        fire_delay_time: 0,
        next_shot_time: 150,
        grenade_time: 0,
        aim_spread_scale_add: 15,
        max_heat: 1200,
        cool_rate: 540,
        heat_recovery_time: 2000,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
    // WP_AIRSTRIKE (55)
    WeaponTableEntry {
        skill_based: 3,
        charge_time_coeff: [1.0, 0.66],
        charge_time_skill: 2,
        weap_alts: 0,
        akimbo_side_arm: 0,
        ammo_index: 55,
        clip_index: 55,
        spread_scale: 0.0,
        kind: 0x0,
        firing_mode: 0x0,
        attributes: 0xc0,
        use_ammo: false,
        use_clip: false,
        max_ammo: 1,
        uses: 0,
        max_clip: 1,
        reload_time: 0,
        fire_delay_time: 50,
        next_shot_time: 1000,
        grenade_time: 0,
        aim_spread_scale_add: 0,
        max_heat: 0,
        cool_rate: 0,
        heat_recovery_time: 0,
        switch_time_begin: 250,
        switch_time_finish: 250,
        alt_switch_time_from: 0,
        alt_switch_time_to: 0,
        knockback: 0.0,
        weap_recoil_duration: 0,
        weap_recoil_pitch: [0.0, 0.0],
        weap_recoil_yaw: [0.0, 0.0],
    },
];
