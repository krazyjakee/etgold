//! Weapon bank tables, selection eligibility, zoom limits, and local [`WeaponSelection`] state.

use etgold_net::PlayerState;
use etgold_physics::contents::{ENTITYNUM_NONE, MASK_WATER};
use etgold_physics::weapon::{
    ANIM_TOGGLEBIT, ATTRIBUT_AKIMBO, ATTRIBUT_SILENCED, FIRING_MODE_ONE_SHOT,
    FIRING_MODE_THROWABLE, WEAP_ALTSWITCHFROM, WEAP_ALTSWITCHTO, WEAP_IDLE2, WEAPON_TYPE_MELEE,
    WEAPON_TYPE_MG, WEAPON_TYPE_PANZER, WEAPON_TYPE_PISTOL, WEAPON_TYPE_RIFLE,
    WEAPON_TYPE_RIFLENADE, WEAPON_TYPE_SCOPABLE, WEAPON_TYPE_SCOPED, WEAPON_TYPE_SET,
    WEAPON_TYPE_SETTABLE,
};
use etgold_physics::{
    CROUCH_VIEWHEIGHT, EntityFlags, HOLDBREATHTIME, PERS_TEAM, PRONEDELAY_JUMP, PmFlags,
    PmoveWorld, STAT_AIRLEFT, TEAM_SPECTATOR, owns_weapon, weapon_entry,
};
use glam::Vec3;
use serde::{Deserialize, Serialize};

use super::WeaponId;
use crate::entity_const::{PERS_SPAWN_COUNT, TEAM_ALLIES, TEAM_AXIS};

pub const MAX_WEAP_BANKS_MP: usize = 10;
pub const MAX_WEAPS_IN_BANK_MP: usize = 18;
/// `weapBankSwitchOrder`: rifle, pistol, grenade, knife.
pub const WEAP_BANK_SWITCH_ORDER: [usize; 4] = [3, 2, 4, 1];

const fn bank_row(list: &[WeaponId]) -> [WeaponId; MAX_WEAPS_IN_BANK_MP] {
    let mut out = [WeaponId::None; MAX_WEAPS_IN_BANK_MP];
    let mut i = 0;
    while i < list.len() {
        out[i] = list[i];
        i += 1;
    }
    out
}

/// `weapBanksMultiPlayer` (`cg_weapons.c`); `WeaponId::None` marks an empty slot.
pub const WEAPON_BANKS_MP: [[WeaponId; MAX_WEAPS_IN_BANK_MP]; MAX_WEAP_BANKS_MP] = {
    use WeaponId as W;
    [
        bank_row(&[]),
        bank_row(&[W::Knife, W::KnifeKabar]),
        bank_row(&[
            W::Luger,
            W::Colt,
            W::AkimboColt,
            W::AkimboLuger,
            W::SilencedLuger,
            W::SilencedColt,
            W::AkimboSilencedColt,
            W::AkimboSilencedLuger,
        ]),
        bank_row(&[
            W::Mp40,
            W::Thompson,
            W::Sten,
            W::Garand,
            W::Panzerfaust,
            W::Flamethrower,
            W::Kar98,
            W::Carbine,
            W::Fg42,
            W::K43,
            W::MobileMg42,
            W::MobileBrowning,
            W::Mortar,
            W::Mortar2,
            W::Bazooka,
            W::Gpg40,
            W::M7,
            W::Mp34,
        ]),
        bank_row(&[W::GrenadeLauncher, W::GrenadePineapple]),
        bank_row(&[W::MedicSyringe, W::Pliers, W::SmokeMarker, W::SmokeGrenade]),
        bank_row(&[
            W::Dynamite,
            W::Medpack,
            W::AmmoPack,
            W::Satchel,
            W::SatchelDet,
        ]),
        bank_row(&[W::Landmine, W::Adrenaline]),
        bank_row(&[W::Binoculars]),
        bank_row(&[]),
    ]
};

/// `weaponTable[w].weapEquiv`: the opposite team's equivalent weapon (`bg_misc.c`).
#[must_use]
pub const fn weapon_equiv(weapon: WeaponId) -> WeaponId {
    use WeaponId as W;
    match weapon {
        W::Knife => W::KnifeKabar,
        W::KnifeKabar => W::Knife,
        W::Luger => W::Colt,
        W::Colt => W::Luger,
        W::Mp40 => W::Thompson,
        W::Thompson => W::Mp40,
        W::GrenadeLauncher => W::GrenadePineapple,
        W::GrenadePineapple => W::GrenadeLauncher,
        W::Panzerfaust => W::Bazooka,
        W::Bazooka => W::Panzerfaust,
        W::Sten => W::Mp34,
        W::Mp34 => W::Sten,
        W::SilencedLuger => W::SilencedColt,
        W::SilencedColt => W::SilencedLuger,
        W::Kar98 => W::Carbine,
        W::Carbine => W::Kar98,
        W::Garand => W::K43,
        W::K43 => W::Garand,
        W::MobileMg42 => W::MobileBrowning,
        W::MobileBrowning => W::MobileMg42,
        W::MobileMg42Set => W::MobileBrowningSet,
        W::MobileBrowningSet => W::MobileMg42Set,
        W::Mortar => W::Mortar2,
        W::Mortar2 => W::Mortar,
        W::MortarSet => W::Mortar2Set,
        W::Mortar2Set => W::MortarSet,
        W::AkimboColt => W::AkimboLuger,
        W::AkimboLuger => W::AkimboColt,
        W::AkimboSilencedColt => W::AkimboSilencedLuger,
        W::AkimboSilencedLuger => W::AkimboSilencedColt,
        W::GarandScope => W::K43Scope,
        W::K43Scope => W::GarandScope,
        _ => W::None,
    }
}

/// `weaponTable[w].zoomOut` / `zoomIn` (`bg_misc.c`): widest and narrowest zoom FOV in degrees,
/// `(0, 0)` for weapons without optics.
#[must_use]
pub const fn zoom_limits(weapon: WeaponId) -> (f32, f32) {
    match weapon {
        WeaponId::Binoculars | WeaponId::GarandScope | WeaponId::K43Scope | WeaponId::Fg42Scope => {
            (32.0, 4.0)
        }
        WeaponId::MobileMg42Set | WeaponId::MobileBrowningSet => (55.0, 55.0),
        _ => (0.0, 0.0),
    }
}

const WEAPON_BANK_INDEX_LUT: [Option<(usize, usize)>; 64] = {
    let mut lut = [None; 64];
    let mut bank = 0;
    while bank < MAX_WEAP_BANKS_MP {
        let mut cycle = 0;
        while cycle < MAX_WEAPS_IN_BANK_MP {
            let id = WEAPON_BANKS_MP[bank][cycle] as usize;
            if id == 0 {
                break;
            }
            if id < lut.len() && lut[id].is_none() {
                lut[id] = Some((bank, cycle));
            }
            cycle += 1;
        }
        bank += 1;
    }
    lut
};

/// `CG_WeaponIndex`: `(bank, cycle)` of a weapon in [`WEAPON_BANKS_MP`] (`None` for alternates).
#[must_use]
pub const fn weapon_bank_index(weapon: i32) -> Option<(usize, usize)> {
    if weapon <= 0 || (weapon as usize) >= WeaponId::ALL.len() {
        return None;
    }
    WEAPON_BANK_INDEX_LUT[weapon as usize]
}

fn bank_slot(bank: usize, cycle: usize) -> i32 {
    WEAPON_BANKS_MP[bank % MAX_WEAP_BANKS_MP][cycle % MAX_WEAPS_IN_BANK_MP].as_i32()
}

fn bank_len(bank: usize) -> usize {
    WEAPON_BANKS_MP[bank % MAX_WEAP_BANKS_MP]
        .iter()
        .take_while(|w| **w != WeaponId::None)
        .count()
}

/// `getNextWeapInBank` over the populated slots of `bank`, wrapping cleanly without collapsing
/// trailing empty slots onto slot 0.
fn next_weap_in_bank(bank: usize, cycle: i32) -> i32 {
    let len = bank_len(bank);
    if len == 0 {
        return 0;
    }
    let next = (cycle + 1).rem_euclid(len as i32) as usize;
    bank_slot(bank, next)
}

fn next_weap_in_bank_bynum(weapon: i32) -> i32 {
    weapon_bank_index(weapon).map_or(weapon, |(b, c)| next_weap_in_bank(b, c as i32))
}

/// `getPrevWeapInBank` (empty banks yield `WP_NONE` instead of spinning forever).
fn prev_weap_in_bank(bank: usize, cycle: i32) -> i32 {
    if bank_slot(bank, 0) == 0 {
        return 0;
    }
    let max = MAX_WEAPS_IN_BANK_MP as i32;
    let mut cycle = cycle - 1;
    if cycle < 0 {
        cycle = max - 1;
    }
    while bank_slot(bank, cycle as usize) == 0 {
        cycle -= 1;
        if cycle < 0 {
            cycle = max - 1;
        }
    }
    bank_slot(bank, cycle as usize)
}

fn prev_weap_in_bank_bynum(weapon: i32) -> i32 {
    weapon_bank_index(weapon).map_or(weapon, |(b, c)| prev_weap_in_bank(b, c as i32))
}

fn next_bank_weap(bank: i32, cycle: usize, same_bank_position: bool) -> i32 {
    let bank = (bank + 1).rem_euclid(MAX_WEAP_BANKS_MP as i32) as usize;
    if same_bank_position && bank_slot(bank, cycle) != 0 {
        return bank_slot(bank, cycle);
    }
    bank_slot(bank, 0)
}

fn prev_bank_weap(bank: i32, cycle: usize, same_bank_position: bool) -> i32 {
    let mut bank = bank;
    for _ in 0..MAX_WEAP_BANKS_MP {
        bank = (bank - 1).rem_euclid(MAX_WEAP_BANKS_MP as i32);
        let b = bank as usize;
        if same_bank_position && bank_slot(b, cycle) != 0 {
            return bank_slot(b, cycle);
        }
        if let Some(w) = (0..MAX_WEAPS_IN_BANK_MP)
            .rev()
            .map(|i| bank_slot(b, i))
            .find(|w| *w != 0)
        {
            return w;
        }
    }
    0
}

#[must_use]
pub fn player_mounted(e_flags: i32) -> bool {
    EntityFlags::from_bits_truncate(e_flags as u32)
        .intersects(EntityFlags::MG42_ACTIVE | EntityFlags::MOUNTEDTANK | EntityFlags::AAGUN_ACTIVE)
}

fn ammo_at(values: &[i16], index: i32) -> i32 {
    i32::from(values[index.clamp(0, values.len() as i32 - 1) as usize])
}

/// `CG_WeaponHasAmmo`: melee weapons and pliers never run dry.
#[must_use]
pub fn weapon_has_ammo(ps: &PlayerState, weapon: i32) -> bool {
    let e = weapon_entry(weapon);
    if e.kind & WEAPON_TYPE_MELEE != 0 || weapon == WeaponId::Pliers.as_i32() {
        return true;
    }
    ammo_at(&ps.ammo, e.ammo_index) != 0 || ammo_at(&ps.ammoclip, e.clip_index) != 0
}

/// Default local dry-fire / unavailable-ammo sound (`cgs.media.noAmmoSound`).
pub const DEFAULT_NO_AMMO_SOUND: &str = "sound/weapons/misc/fire_dry.wav";

/// Classification of a `CG_WeaponSelectable` check, separating silent unavailability from
/// explicit unavailable-ammo failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeaponSelectCheck {
    /// Weapon can be selected.
    Selectable,
    /// Weapon cannot be selected and should not trigger a no-ammo cue (mounted, unowned
    /// non-grenade, or a weapon with `use_ammo == false`).
    UnavailableSilent,
    /// Weapon cannot be selected because it has no ammo (or is the player's team grenade whose
    /// ownership bit was cleared after the last throw).
    NoAmmo(i32),
}

/// `CG_WeaponSelectable` check classifying whether `weapon` is selectable, silently unavailable,
/// or unavailable due to exhausted ammo (matching ET:Legacy `CG_WeaponSelectable`).
#[must_use]
pub fn check_weapon_selectable(ps: &PlayerState, weapon: i32) -> WeaponSelectCheck {
    if player_mounted(ps.e_flags) {
        return WeaponSelectCheck::UnavailableSilent;
    }
    if !owns_weapon(ps.weapons, weapon) {
        // When a player throws their last grenade, the server clears its weapon bit; still report
        // an ammo failure when explicitly selecting the player's team grenade.
        let team = i32::from(ps.persistant[PERS_TEAM]);
        let spent_team_grenade = (team == TEAM_AXIS
            && weapon == WeaponId::GrenadeLauncher.as_i32())
            || (team == TEAM_ALLIES && weapon == WeaponId::GrenadePineapple.as_i32());
        return if spent_team_grenade {
            WeaponSelectCheck::NoAmmo(weapon)
        } else {
            WeaponSelectCheck::UnavailableSilent
        };
    }
    if !weapon_has_ammo(ps, weapon) {
        return if weapon_entry(weapon).use_ammo {
            WeaponSelectCheck::NoAmmo(weapon)
        } else {
            WeaponSelectCheck::UnavailableSilent
        };
    }
    WeaponSelectCheck::Selectable
}

/// `CG_WeaponSelectable(weapon, qfalse)`: silent eligibility probe without audio feedback.
#[must_use]
pub fn weapon_selectable(ps: &PlayerState, weapon: i32) -> bool {
    check_weapon_selectable(ps, weapon) == WeaponSelectCheck::Selectable
}

fn is_rifle(weapon: i32) -> bool {
    weapon_entry(weapon).kind & WEAPON_TYPE_RIFLE != 0
}

fn alt_of(weapon: i32) -> i32 {
    weapon_entry(weapon).weap_alts
}

pub use etgold_net::systeminfo::{
    AA_STATSDUMP, CGF_ACTIVATELEAN, CGF_AUTOACTIVATE, CGF_AUTORELOAD, CGF_PREDICTITEMS,
    CGF_STATSDUMP,
};

/// ET:Legacy weapon-switching cvars (`cg_cvars.c` defaults).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WeaponSelectConfig {
    /// `cg_cycleAllWeaps` (default `1`).
    pub cycle_all_weaps: bool,
    /// `cg_weapBankCollisions` (default `0`).
    pub weap_bank_collisions: bool,
    /// `cg_weapaltReloads` (default `0`).
    pub weapalt_reloads: bool,
    /// `cg_weapaltSwitches` (default `1`).
    pub weapalt_switches: bool,
    /// `cg_weapaltMgAutoProne` (default `1`).
    pub weapalt_mg_auto_prone: bool,
    /// `cg_noAmmoAutoSwitch` (default `1`).
    pub no_ammo_auto_switch: bool,
    /// `cg_weaponCycleDelay` in ms (default `150`).
    pub weapon_cycle_delay_ms: i32,
    /// `cg_weapSwitchNoAmmoSounds` (default `1`).
    pub weap_switch_no_ammo_sounds: bool,
    /// `cg_useWeapsForZoom` (default `1`): `1` weapnext zooms in, `2` reversed, `0` off.
    pub use_weaps_for_zoom: i32,
    /// `cg_autoReload` (default `1`).
    pub auto_reload: bool,
    /// `cg_autoAction` (default `4`).
    pub auto_action: i32,
    /// `cg_autoactivate` (default `1`).
    pub autoactivate: bool,
    /// `cg_predictItems` (default `1`).
    pub predict_items: bool,
    /// `cg_activateLean` (default `0`).
    pub activate_lean: bool,
}

impl Default for WeaponSelectConfig {
    fn default() -> Self {
        Self {
            cycle_all_weaps: true,
            weap_bank_collisions: false,
            weapalt_reloads: false,
            weapalt_switches: true,
            weapalt_mg_auto_prone: true,
            no_ammo_auto_switch: true,
            weapon_cycle_delay_ms: 150,
            weap_switch_no_ammo_sounds: true,
            use_weaps_for_zoom: 1,
            auto_reload: true,
            auto_action: 4,
            autoactivate: true,
            predict_items: true,
            activate_lean: false,
        }
    }
}

impl WeaponSelectConfig {
    /// Client flag bits sent in `cg_uinfo` (`CG_setClientFlags`).
    #[must_use]
    pub const fn client_flags(&self) -> i32 {
        (if self.auto_reload { CGF_AUTORELOAD } else { 0 })
            | (if self.auto_action & AA_STATSDUMP != 0 {
                CGF_STATSDUMP
            } else {
                0
            })
            | (if self.autoactivate {
                CGF_AUTOACTIVATE
            } else {
                0
            })
            | (if self.predict_items {
                CGF_PREDICTITEMS
            } else {
                0
            })
            | (if self.activate_lean {
                CGF_ACTIVATELEAN
            } else {
                0
            })
    }

    /// `cg_uinfo` value: `"<client flags> <cl_timenudge> <cl_maxpackets>"`.
    #[must_use]
    pub fn cg_uinfo(&self, timenudge: i32, maxpackets: i32) -> String {
        format!("{} {} {}", self.client_flags(), timenudge, maxpackets)
    }
}

/// Snapshot of the game state a weapon-selection decision reads.
#[derive(Debug, Clone, Copy)]
pub struct WeaponSelectContext<'a> {
    /// `cg.predictedPlayerState`.
    pub ps: &'a PlayerState,
    /// `cg.snap->ps`.
    pub snap_ps: &'a PlayerState,
    /// `cg.time`.
    pub time: i32,
    /// `cg.pmext.silencedSideArm` (bit 0 silenced pistol, bit 1 rifle grenade attached).
    pub silenced_side_arm: i32,
    /// `cg.zoomedBinoc`.
    pub zoomed_binoc: bool,
    /// `cg_pmove.waterlevel` (`0..=3`, `3` = fully submerged).
    pub water_level: i32,
    /// `cgs.pronedelay` (`PRONEDELAY_JUMP = 2` blocks MG auto-prone while airborne).
    pub pronedelay: i32,
    /// Whether `CG_PointContents(snap_ps.origin + crouchViewHeight, clientNum) & MASK_WATER != 0`.
    pub crouch_eye_in_water: bool,
}

/// Evaluates `CG_AltWeapon_f`'s mortar crouch-eye water check:
/// `(CG_PointContents(origin + (0, 0, crouchViewHeight), clientNum) & MASK_WATER) != 0`.
#[must_use]
pub fn mortar_crouch_eye_in_water<W: PmoveWorld + ?Sized>(
    snap_ps: &PlayerState,
    world: &W,
) -> bool {
    let unset_heights = snap_ps.crouch_max_z == 0.0
        && snap_ps.stand_view_height == 0.0
        && snap_ps.crouch_view_height == 0.0
        && snap_ps.dead_view_height == 0.0;
    let crouch_view_height = if unset_heights {
        CROUCH_VIEWHEIGHT as f32
    } else {
        snap_ps.crouch_view_height
    };
    let point = Vec3::new(
        snap_ps.origin.x,
        snap_ps.origin.y,
        snap_ps.origin.z + crouch_view_height,
    );
    (world.point_contents(point) & MASK_WATER) != 0
}

const PM_DEAD: i32 = 3;
const PM_FREEZE: i32 = 4;
const STATE_FIRING: i32 = 7;
const STATE_RELOADING: i32 = 9;

/// Local weapon selection state (`cg.weaponSelect`, `cg.switchbackWeapon`,
/// `cg.lastWeapSelInBank`, ...) driving `usercmd_t.weapon`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeaponSelection {
    /// `cg.weaponSelect`: weapon requested in every usercmd.
    pub weapon_select: i32,
    /// `cg.weaponSelectTime` (last change, for `cg_weaponCycleDelay` and the HUD flash).
    pub weapon_select_time: i32,
    /// `cg.weaponSelectDuringFiring`.
    pub weapon_select_during_firing: i32,
    /// `cg.switchbackWeapon` (`weaplastused`).
    pub switchback_weapon: i32,
    /// `cg.lastFiredWeapon`.
    pub last_fired_weapon: i32,
    /// `cg.lastWeapSelInBank`.
    pub last_weap_sel_in_bank: [i32; MAX_WEAP_BANKS_MP],
    /// `cg.binocZoomTime`: `> 0` pending `+zoom`, `< 0` unzoom cooldown.
    pub binoc_zoom_time: i32,
    /// Active binocular raise/lower viewmodel animation override (`CG_AddViewWeapon`:
    /// `WEAP_ALTSWITCHTO` -> `WEAP_IDLE2` -> `WEAP_ALTSWITCHFROM`).
    #[serde(default)]
    pub binoc_anim_override: Option<i32>,
    /// Switching cvars.
    pub config: WeaponSelectConfig,
    pub(crate) last_spawn_count: Option<i16>,
}

impl Default for WeaponSelection {
    fn default() -> Self {
        Self {
            weapon_select: 0,
            weapon_select_time: 0,
            weapon_select_during_firing: 0,
            switchback_weapon: 0,
            last_fired_weapon: 0,
            last_weap_sel_in_bank: [0; MAX_WEAP_BANKS_MP],
            binoc_zoom_time: 0,
            binoc_anim_override: None,
            config: WeaponSelectConfig::default(),
            last_spawn_count: None,
        }
    }
}

impl WeaponSelection {
    /// Selected weapon as a [`WeaponId`].
    #[must_use]
    pub fn selected(&self) -> WeaponId {
        WeaponId::from_i32(self.weapon_select).unwrap_or(WeaponId::None)
    }

    /// Forget level state, keeping the cvar configuration.
    pub fn reset(&mut self) {
        *self = Self {
            config: self.config,
            ..Self::default()
        };
    }

    /// Per-frame bookkeeping: adopt the server weapon on the first snapshot, on respawn
    /// (`CG_Respawn`) and with `PMF_RESPAWNED`, and fire the delayed binocular `+zoom` while
    /// driving its raise/lower viewmodel animation (`WEAP_ALTSWITCHTO` / `WEAP_IDLE2` /
    /// `WEAP_ALTSWITCHFROM`).
    pub fn update(&mut self, ctx: &WeaponSelectContext<'_>, console: &mut Vec<String>) {
        let snap = ctx.snap_ps;
        let spawn_count = snap.persistant[PERS_SPAWN_COUNT];
        if self.last_spawn_count.is_some_and(|c| c != spawn_count) {
            self.weapon_select = snap.weapon;
            self.weapon_select_time = ctx.time;
            self.binoc_zoom_time = 0;
            self.binoc_anim_override = None;
        }
        self.last_spawn_count = Some(spawn_count);

        let pm_flags = PmFlags::from_bits_truncate(ctx.ps.pm_flags as u32);
        if pm_flags.contains(PmFlags::RESPAWNED) && self.weapon_select != ctx.ps.weapon {
            self.weapon_select = ctx.ps.weapon;
            self.weapon_select_during_firing = if ctx.ps.weaponstate == STATE_FIRING {
                ctx.time
            } else {
                0
            };
        }
        if self.weapon_select == 0 && snap.weapon != 0 {
            self.weapon_select = snap.weapon;
            self.weapon_select_time = ctx.time;
        }

        if self.binoc_zoom_time < 0 {
            let start = -self.binoc_zoom_time;
            if start + 700 < ctx.time {
                self.binoc_zoom_time = 0;
                self.binoc_anim_override = None;
            } else if start + 200 < ctx.time {
                self.binoc_anim_override = Some(WEAP_ALTSWITCHFROM);
            } else {
                self.binoc_anim_override = Some(WEAP_IDLE2);
            }
        } else if self.binoc_zoom_time > 0 {
            if self.binoc_zoom_time + 500 < ctx.time {
                console.push("+zoom".to_owned());
                self.binoc_zoom_time = 0;
                self.binoc_anim_override = Some(WEAP_IDLE2);
            } else {
                self.binoc_anim_override = Some(WEAP_ALTSWITCHTO);
            }
        } else {
            self.binoc_anim_override = None;
        }
        if ctx.ps.weapon != WeaponId::Binoculars.as_i32() {
            self.binoc_anim_override = None;
        }
    }

    fn selectable(ctx: &WeaponSelectContext<'_>, weapon: i32) -> bool {
        weapon_selectable(ctx.ps, weapon)
    }

    /// `CG_WeaponSelectable(weapon, playSound)`: returns `(selectable, no_ammo_cue)`.
    ///
    /// Automatic eligibility probes pass `play_sound = false` and stay silent. Explicit selection
    /// checks pass `play_sound = true` and return `Some(weapon)` when `cg_weapSwitchNoAmmoSounds`
    /// is enabled and the weapon fails due to unavailable ammo.
    #[must_use]
    pub fn check_selectable(
        &self,
        ctx: &WeaponSelectContext<'_>,
        weapon: i32,
        play_sound: bool,
    ) -> (bool, Option<WeaponId>) {
        match check_weapon_selectable(ctx.ps, weapon) {
            WeaponSelectCheck::Selectable => (true, None),
            WeaponSelectCheck::UnavailableSilent => (false, None),
            WeaponSelectCheck::NoAmmo(failed) => {
                let cue = (play_sound && self.config.weap_switch_no_ammo_sounds)
                    .then(|| WeaponId::from_i32(failed))
                    .flatten();
                (false, cue)
            }
        }
    }

    #[must_use]
    pub fn can_switch(&self, ctx: &WeaponSelectContext<'_>) -> bool {
        let snap = ctx.snap_ps;
        let pm_flags = PmFlags::from_bits_truncate(snap.pm_flags as u32);
        if pm_flags.contains(PmFlags::RESPAWNED)
            || snap.pm_type == PM_FREEZE
            || snap.pm_type == PM_DEAD
            || pm_flags.contains(PmFlags::FOLLOW)
            || i32::from(snap.persistant[PERS_TEAM]) == TEAM_SPECTATOR
        {
            return false;
        }
        if ctx.zoomed_binoc && self.weapon_select != WeaponId::Binoculars.as_i32() {
            return false;
        }
        if player_mounted(snap.e_flags) {
            return false;
        }
        if ctx.time - self.weapon_select_time < self.config.weapon_cycle_delay_ms {
            return false;
        }
        if weapon_entry(snap.weapon).kind & WEAPON_TYPE_SET != 0 {
            return false;
        }
        snap.weaponstate != STATE_RELOADING
    }

    pub fn finish_weapon_change(
        &mut self,
        ctx: &WeaponSelectContext<'_>,
        last_weapon: i32,
        new_weapon: i32,
        console: &mut Vec<String>,
    ) {
        if self.binoc_zoom_time != 0 {
            return;
        }
        let mut new_weapon = new_weapon;
        let ne = weapon_entry(new_weapon);
        if last_weapon != ne.weap_alts && ne.weap_alts != 0 && Self::selectable(ctx, ne.weap_alts) {
            let ssa = ctx.silenced_side_arm;
            let single_pistol =
                ne.kind & WEAPON_TYPE_PISTOL != 0 && ne.attributes & ATTRIBUT_AKIMBO == 0;
            let silenced = ne.attributes & ATTRIBUT_SILENCED != 0;
            if (single_pistol && ((!silenced && ssa & 1 != 0) || (silenced && ssa & 1 == 0)))
                || (ne.kind & WEAPON_TYPE_RIFLE != 0 && ssa & 2 != 0)
                || (ne.kind & WEAPON_TYPE_RIFLENADE != 0 && ssa & 2 == 0)
            {
                new_weapon = ne.weap_alts;
                self.weapon_select = new_weapon;
            }
        }

        if last_weapon == WeaponId::Binoculars.as_i32()
            && EntityFlags::from_bits_truncate(ctx.snap_ps.e_flags as u32)
                .contains(EntityFlags::ZOOMING)
        {
            console.push("-zoom".to_owned());
        }

        self.weapon_select_time = ctx.time;
        if let Some((bank, _)) = weapon_bank_index(new_weapon) {
            self.last_weap_sel_in_bank[bank] = new_weapon;
        }
        if last_weapon == new_weapon {
            return;
        }

        let unscoped = |w: i32| {
            if weapon_entry(w).kind & WEAPON_TYPE_SCOPED == 0 {
                w
            } else {
                alt_of(w)
            }
        };
        if last_weapon == self.last_fired_weapon
            || self.switchback_weapon == new_weapon
            || (self.switchback_weapon == 0 && Self::selectable(ctx, last_weapon))
        {
            self.switchback_weapon = unscoped(last_weapon);
        }

        self.weapon_select = new_weapon;
        self.weapon_select_during_firing = if ctx.ps.weaponstate == STATE_FIRING {
            ctx.time
        } else {
            0
        };
    }

    fn next_weap(
        &mut self,
        ctx: &WeaponSelectContext<'_>,
        switch_banks: bool,
        console: &mut Vec<String>,
    ) {
        let curweap = self.weapon_select;
        let mut num = curweap;
        let ce = weapon_entry(curweap);
        if ce.kind & (WEAPON_TYPE_PISTOL | WEAPON_TYPE_RIFLE) != 0
            && ce.attributes & ATTRIBUT_AKIMBO == 0
        {
            num = ce.weap_alts;
        }
        let (bank, cycle) = weapon_bank_index(curweap).unwrap_or((0, 0));
        let mut nextbank = false;

        if self.config.cycle_all_weaps || !switch_banks {
            let mut newcycle = 0usize;
            for _ in 0..MAX_WEAPS_IN_BANK_MP {
                num = next_weap_in_bank_bynum(num);
                if let Some((_, c)) = weapon_bank_index(num) {
                    newcycle = c;
                }
                if switch_banks {
                    if newcycle <= cycle {
                        nextbank = true;
                        break;
                    }
                } else if num == curweap {
                    return;
                }
                if Self::selectable(ctx, num) {
                    break;
                }
                if is_rifle(num) && Self::selectable(ctx, alt_of(num)) {
                    num = alt_of(num);
                    break;
                }
            }
        } else {
            nextbank = true;
        }

        if nextbank {
            let (mut newbank, mut newcycle) = (0usize, 0usize);
            for i in 0..MAX_WEAP_BANKS_MP {
                let b = (bank + i) as i32;
                num = if self.config.cycle_all_weaps {
                    next_bank_weap(b, cycle, false)
                } else {
                    match self.last_weap_sel_in_bank.get(bank + i + 1).copied() {
                        Some(w) if w != 0 => w,
                        _ => next_bank_weap(b, cycle, true),
                    }
                };
                if num == 0 {
                    continue;
                }
                if Self::selectable(ctx, num) {
                    break;
                }
                if is_rifle(num) && Self::selectable(ctx, alt_of(num)) {
                    num = alt_of(num);
                    break;
                }
                if let Some((nb, nc)) = weapon_bank_index(num) {
                    (newbank, newcycle) = (nb, nc);
                }
                num = 0;
                let len = bank_len(newbank);
                for step in 0..len.saturating_sub(1) {
                    let candidate = next_weap_in_bank(newbank, (newcycle + step) as i32);
                    if Self::selectable(ctx, candidate) {
                        num = candidate;
                        break;
                    }
                    if is_rifle(candidate) && Self::selectable(ctx, alt_of(candidate)) {
                        num = alt_of(candidate);
                        break;
                    }
                }
                if num != 0 {
                    break;
                }
            }
        }

        self.finish_weapon_change(ctx, curweap, num, console);
    }

    fn prev_weap(
        &mut self,
        ctx: &WeaponSelectContext<'_>,
        switch_banks: bool,
        console: &mut Vec<String>,
    ) {
        let curweap = self.weapon_select;
        let mut num = curweap;
        let ce = weapon_entry(curweap);
        if (ce.kind & WEAPON_TYPE_PISTOL != 0
            && ce.attributes & ATTRIBUT_SILENCED != 0
            && ce.attributes & ATTRIBUT_AKIMBO == 0)
            || ce.kind & WEAPON_TYPE_RIFLENADE != 0
        {
            num = ce.weap_alts;
        }
        let (bank, cycle) = weapon_bank_index(curweap).unwrap_or((0, 0));
        let mut prevbank = false;

        if self.config.cycle_all_weaps || !switch_banks {
            let mut newcycle = 0usize;
            for _ in 0..=MAX_WEAPS_IN_BANK_MP {
                num = prev_weap_in_bank_bynum(num);
                if let Some((_, c)) = weapon_bank_index(num) {
                    newcycle = c;
                }
                if switch_banks {
                    if newcycle as i32 > cycle as i32 - 1 {
                        prevbank = true;
                        break;
                    }
                } else if num == curweap {
                    return;
                }
                if Self::selectable(ctx, num) {
                    break;
                }
                if is_rifle(num) && Self::selectable(ctx, alt_of(num)) {
                    num = alt_of(num);
                    break;
                }
            }
        } else {
            prevbank = true;
        }

        if prevbank {
            let mut newbank = 0usize;
            for i in 0..MAX_WEAP_BANKS_MP {
                num = prev_bank_weap(bank as i32 - i as i32, cycle, !self.config.cycle_all_weaps);
                if num == 0 {
                    continue;
                }
                if Self::selectable(ctx, num) {
                    break;
                }
                if is_rifle(num) && Self::selectable(ctx, alt_of(num)) {
                    num = alt_of(num);
                    break;
                }
                if let Some((nb, _)) = weapon_bank_index(num) {
                    newbank = nb;
                }
                for j in (1..=MAX_WEAPS_IN_BANK_MP as i32).rev() {
                    num = prev_weap_in_bank(newbank, j);
                    if Self::selectable(ctx, num) {
                        break;
                    }
                    if is_rifle(num) && Self::selectable(ctx, alt_of(num)) {
                        num = alt_of(num);
                        break;
                    }
                    num = 0;
                }
                if num != 0 {
                    break;
                }
            }
        }

        self.finish_weapon_change(ctx, curweap, num, console);
    }

    /// `weapnext` (`CG_NextWeapon_f`, after the zoom overload).
    pub fn next_weapon(&mut self, ctx: &WeaponSelectContext<'_>, console: &mut Vec<String>) {
        let follow =
            PmFlags::from_bits_truncate(ctx.snap_ps.pm_flags as u32).contains(PmFlags::FOLLOW);
        if follow || !self.can_switch(ctx) {
            return;
        }
        self.next_weap(ctx, true, console);
    }

    /// `weapprev` (`CG_PrevWeapon_f`, after the zoom overload).
    pub fn prev_weapon(&mut self, ctx: &WeaponSelectContext<'_>, console: &mut Vec<String>) {
        let follow =
            PmFlags::from_bits_truncate(ctx.snap_ps.pm_flags as u32).contains(PmFlags::FOLLOW);
        if follow || !self.can_switch(ctx) {
            return;
        }
        self.prev_weap(ctx, true, console);
    }

    /// `weapnextinbank` (`CG_NextWeaponInBank_f`).
    pub fn next_weapon_in_bank(
        &mut self,
        ctx: &WeaponSelectContext<'_>,
        console: &mut Vec<String>,
    ) {
        if self.can_switch(ctx) {
            self.next_weap(ctx, false, console);
        }
    }

    /// `weapprevinbank` (`CG_PrevWeaponInBank_f`).
    pub fn prev_weapon_in_bank(
        &mut self,
        ctx: &WeaponSelectContext<'_>,
        console: &mut Vec<String>,
    ) {
        if self.can_switch(ctx) {
            self.prev_weap(ctx, false, console);
        }
    }

    /// `weaplastused` (`CG_LastWeaponUsed_f`).
    pub fn last_weapon_used(&mut self, ctx: &WeaponSelectContext<'_>, console: &mut Vec<String>) {
        if !self.can_switch(ctx) {
            return;
        }
        if self.switchback_weapon == 0 {
            self.switchback_weapon = self.weapon_select;
            return;
        }
        if Self::selectable(ctx, self.switchback_weapon) {
            self.finish_weapon_change(ctx, self.weapon_select, self.switchback_weapon, console);
        } else {
            self.switchback_weapon = 0;
        }
    }

    /// `weaponbank <n>` (`CG_WeaponBank_f`).
    pub fn weapon_bank(
        &mut self,
        ctx: &WeaponSelectContext<'_>,
        bank: i32,
        console: &mut Vec<String>,
    ) {
        let _ = self.weapon_bank_with_feedback(ctx, bank, console);
    }

    /// `weaponbank <n>` (`CG_WeaponBank_f`), returning the failed weapon if the explicit bank
    /// request could not switch because ammo was unavailable while `cg_weapSwitchNoAmmoSounds` is
    /// enabled.
    pub fn weapon_bank_with_feedback(
        &mut self,
        ctx: &WeaponSelectContext<'_>,
        bank: i32,
        console: &mut Vec<String>,
    ) -> Option<WeaponId> {
        if !self.can_switch(ctx) || !(1..MAX_WEAP_BANKS_MP as i32).contains(&bank) {
            return None;
        }
        let snap = ctx.snap_ps;
        let ws = self.weapon_select;
        let (curbank, curcycle) = weapon_bank_index(ws).unwrap_or((0, 0));
        let bank = bank as usize;

        if bank == curbank {
            let anim = snap.weap_anim & !ANIM_TOGGLEBIT;
            if snap.weapon != ws
                || (snap.next_weapon != 0 && snap.weapon != snap.next_weapon)
                || anim == WEAP_ALTSWITCHFROM
                || anim == WEAP_ALTSWITCHTO
            {
                return None;
            }
        }

        // Disambiguate weapon bank collisions by unrolling the possibilities.
        let owns = |w: WeaponId| owns_weapon(snap.weapons, w.as_i32());
        if !self.config.weap_bank_collisions
            && (bank == 2 || bank == 3)
            && (owns(WeaponId::Mp40) || owns(WeaponId::Thompson))
        {
            use WeaponId as W;
            if owns(W::Mp40) && owns(W::Thompson) {
                let axis = i32::from(snap.persistant[PERS_TEAM]) == TEAM_AXIS;
                let own_smg = if axis { W::Mp40 } else { W::Thompson };
                let other_smg = if axis { W::Thompson } else { W::Mp40 };
                let pick = if bank == 2 { own_smg } else { other_smg };
                self.finish_weapon_change(ctx, ws, pick.as_i32(), console);
                return None;
            }
            let heavy = [
                W::MobileMg42,
                W::MobileBrowning,
                W::Flamethrower,
                W::Panzerfaust,
                W::Bazooka,
                W::Mortar2,
                W::Mortar,
            ];
            if heavy.iter().any(|w| owns(*w)) {
                let order: &[WeaponId] = if bank == 2 {
                    &[W::Mp40, W::Thompson]
                } else {
                    &heavy
                };
                if let Some(w) = order.iter().find(|w| Self::selectable(ctx, w.as_i32())) {
                    self.finish_weapon_change(ctx, ws, w.as_i32(), console);
                    return None;
                }
            }
        }

        let len = bank_len(bank);
        if len == 0 {
            return None;
        }
        // Pressing the active bank again starts at the slot immediately after the current weapon;
        // entering a different bank tries its last-used weapon first (or slot 0 if none), visiting
        // every populated slot once and wrapping cleanly.
        let cycle: i32 = if bank == curbank {
            curcycle as i32
        } else {
            let last = self.last_weap_sel_in_bank[bank];
            match (last != 0).then(|| weapon_bank_index(last)).flatten() {
                Some((b, c)) if b == bank => c as i32 - 1,
                _ => -1,
            }
        };

        let mut found = None;
        let mut failed_no_ammo = None;
        for i in 0..len as i32 {
            let mut new_weapon = next_weap_in_bank(bank, cycle + i);
            if !self.config.weapalt_switches && bank == curbank {
                let cur_alt = alt_of(ws);
                let new_alt = alt_of(new_weapon);
                if (cur_alt != 0 && new_weapon == cur_alt) || (new_alt != 0 && new_alt == ws) {
                    continue;
                }
            }
            match self.check_selectable(ctx, new_weapon, true) {
                (true, _) => {
                    found = Some(new_weapon);
                    break;
                }
                (false, no_ammo) => {
                    failed_no_ammo = failed_no_ammo.or(no_ammo);
                }
            }
            if is_rifle(new_weapon) && self.config.weapalt_switches {
                let alt = alt_of(new_weapon);
                match self.check_selectable(ctx, alt, true) {
                    (true, _) => {
                        new_weapon = alt;
                        found = Some(new_weapon);
                        break;
                    }
                    (false, no_ammo) => {
                        failed_no_ammo = failed_no_ammo.or(no_ammo);
                    }
                }
            }
        }
        if let Some(new_weapon) = found {
            self.finish_weapon_change(ctx, ws, new_weapon, console);
            if new_weapon == ws {
                failed_no_ammo
            } else {
                None
            }
        } else {
            failed_no_ammo
        }
    }

    /// `weapalt` (`CG_AltWeapon_f`; `cg_quickchat` voice chats are not modelled).
    pub fn alt_weapon(&mut self, ctx: &WeaponSelectContext<'_>, console: &mut Vec<String>) {
        let _ = self.alt_weapon_with_feedback(ctx, console);
    }

    /// `weapalt` (`CG_AltWeapon_f`), returning the failed alternate weapon when switching fails
    /// due to unavailable ammo while `cg_weapSwitchNoAmmoSounds` is enabled.
    pub fn alt_weapon_with_feedback(
        &mut self,
        ctx: &WeaponSelectContext<'_>,
        console: &mut Vec<String>,
    ) -> Option<WeaponId> {
        let snap = ctx.snap_ps;
        let snap_pm = PmFlags::from_bits_truncate(snap.pm_flags as u32);
        if snap_pm.contains(PmFlags::FOLLOW)
            || i32::from(snap.persistant[PERS_TEAM]) == TEAM_SPECTATOR
        {
            console.push("followprev".to_owned());
            return None;
        }
        if snap_pm.contains(PmFlags::RESPAWNED)
            || player_mounted(snap.e_flags)
            || snap.pm_type == PM_FREEZE
            || snap.pm_type == PM_DEAD
        {
            return None;
        }
        let eflags = EntityFlags::from_bits_truncate(ctx.ps.e_flags as u32);
        let ws = self.weapon_select;
        if eflags.contains(EntityFlags::ZOOMING) && ws != WeaponId::Binoculars.as_i32() {
            return None;
        }
        if ws == WeaponId::Binoculars.as_i32() {
            if eflags.contains(EntityFlags::PRONE_MOVING) {
                return None;
            }
            if eflags.contains(EntityFlags::ZOOMING) {
                console.push("-zoom".to_owned());
                self.binoc_zoom_time = -ctx.time;
            } else if self.binoc_zoom_time == 0 {
                self.binoc_zoom_time = ctx.time;
            }
            return None;
        }

        let we = weapon_entry(ws);
        if we.weap_alts == 0 {
            if self.config.weapalt_reloads && we.use_clip {
                console.push("+reload".to_owned());
                console.push("-reload".to_owned());
            }
            return None;
        }
        if ctx.time - self.weapon_select_time < self.config.weapon_cycle_delay_ms
            || snap.weaponstate == STATE_RELOADING
        {
            return None;
        }
        let anim = snap.weap_anim & !ANIM_TOGGLEBIT;
        if anim == WEAP_ALTSWITCHFROM || anim == WEAP_ALTSWITCHTO {
            return None;
        }
        if snap.weapon != ws || (snap.next_weapon != 0 && snap.weapon != snap.next_weapon) {
            return None;
        }

        if we.kind & WEAPON_TYPE_SETTABLE != 0 {
            if we.kind & WEAPON_TYPE_MG != 0 {
                if !eflags.contains(EntityFlags::PRONE) {
                    let pm = PmFlags::from_bits_truncate(ctx.ps.pm_flags as u32);
                    if self.config.weapalt_mg_auto_prone
                        && ((ctx.pronedelay & PRONEDELAY_JUMP) == 0
                            || ctx.ps.ground_entity_num != ENTITYNUM_NONE)
                        && !pm.contains(PmFlags::LADDER)
                        && i32::from(ctx.ps.stats[STAT_AIRLEFT]) >= HOLDBREATHTIME
                    {
                        console.push("+prone".to_owned());
                        console.push("-prone".to_owned());
                    } else {
                        return None;
                    }
                }
            } else if ctx.ps.ground_entity_num == ENTITYNUM_NONE
                || ammo_at(&ctx.ps.ammoclip, ws) == 0
                || eflags.contains(EntityFlags::PRONE)
                || ctx.water_level == 3
                || snap.velocity.length_squared() != 0.0
                || ctx.crouch_eye_in_water
            {
                return None;
            }
        } else if we.kind & WEAPON_TYPE_SCOPABLE != 0 && eflags.contains(EntityFlags::PRONE_MOVING)
        {
            return None;
        }

        let alt = we.weap_alts;
        if weapon_entry(alt).kind & WEAPON_TYPE_RIFLENADE == 0 && owns_weapon(ctx.ps.weapons, alt) {
            self.finish_weapon_change(ctx, ws, alt, console);
            return None;
        }
        let (selectable, failed_no_ammo) = self.check_selectable(ctx, alt, true);
        if selectable {
            self.finish_weapon_change(ctx, ws, alt, console);
            None
        } else {
            if self.config.weapalt_reloads {
                console.push("+reload".to_owned());
                console.push("-reload".to_owned());
            }
            failed_no_ammo
        }
    }

    /// `CG_OutOfAmmoChange`: the current weapon ran dry, switch to something useful.
    pub fn out_of_ammo_change(
        &mut self,
        ctx: &WeaponSelectContext<'_>,
        allow_force_switch: bool,
        console: &mut Vec<String>,
    ) {
        use WeaponId as W;
        let ws = self.weapon_select;
        let current = ctx.ps.weapon;
        if ws == W::Pliers.as_i32()
            || (ws == W::SatchelDet.as_i32() && ammo_at(&ctx.ps.ammoclip, ws) != 0)
        {
            return;
        }
        let we = weapon_entry(ws);

        if allow_force_switch {
            if (ws == W::Landmine.as_i32() || ws == W::Dynamite.as_i32())
                && Self::selectable(ctx, W::Pliers.as_i32())
            {
                self.finish_weapon_change(ctx, current, W::Pliers.as_i32(), console);
                return;
            }
            if ws == W::Satchel.as_i32() && Self::selectable(ctx, W::SatchelDet.as_i32()) {
                self.finish_weapon_change(ctx, current, W::SatchelDet.as_i32(), console);
                return;
            }
            if we.kind & (WEAPON_TYPE_SET | WEAPON_TYPE_RIFLENADE) != 0 {
                self.finish_weapon_change(ctx, current, we.weap_alts, console);
                return;
            }
            if we.kind & WEAPON_TYPE_PANZER != 0
                || ws == W::SmokeGrenade.as_i32()
                || ws == W::Adrenaline.as_i32()
            {
                for &bank in &WEAP_BANK_SWITCH_ORDER {
                    for w in WEAPON_BANKS_MP[bank].iter().take_while(|w| **w != W::None) {
                        let w = w.as_i32();
                        if !Self::selectable(ctx, w) {
                            continue;
                        }
                        if we.kind & WEAPON_TYPE_PANZER != 0
                            && weapon_entry(w).kind & WEAPON_TYPE_PANZER != 0
                        {
                            continue;
                        }
                        self.finish_weapon_change(ctx, current, w, console);
                        return;
                    }
                }
            }
            let equiv = WeaponId::from_i32(ws).map_or(0, |w| weapon_equiv(w).as_i32());
            if Self::selectable(ctx, equiv) {
                self.finish_weapon_change(ctx, current, equiv, console);
                return;
            }
        }

        for &bank in &WEAP_BANK_SWITCH_ORDER {
            for w in WEAPON_BANKS_MP[bank].iter().take_while(|w| **w != W::None) {
                let w = w.as_i32();
                if weapon_entry(w).kind & WEAPON_TYPE_RIFLENADE != 0 {
                    continue;
                }
                if Self::selectable(ctx, w) {
                    self.finish_weapon_change(ctx, current, w, console);
                    return;
                }
            }
        }
    }

    /// Local playerstate event hook (`CG_EntityEvent` for `es->number == cg.snap->ps.clientNum`):
    /// no-ammo auto-switch, scoped-reload revert and `cg.lastFiredWeapon`.
    pub fn on_player_event(
        &mut self,
        ctx: &WeaponSelectContext<'_>,
        event: crate::events::EntityEvent,
        weapon: i32,
        console: &mut Vec<String>,
    ) {
        use crate::events::EntityEvent as E;
        match event {
            E::NoAmmo | E::WeaponSwitched => {
                let firing_mode = weapon_entry(weapon).firing_mode;
                if (self.config.no_ammo_auto_switch && !Self::selectable(ctx, self.weapon_select))
                    || firing_mode & (FIRING_MODE_ONE_SHOT | FIRING_MODE_THROWABLE) != 0
                {
                    self.out_of_ammo_change(ctx, event == E::NoAmmo, console);
                }
            }
            E::ChangeWeapon2 => {
                if weapon_entry(weapon).kind & WEAPON_TYPE_SCOPED != 0 {
                    self.finish_weapon_change(ctx, weapon, alt_of(weapon), console);
                }
            }
            E::FireWeapon
            | E::FireWeaponB
            | E::FireWeaponLastShot
            | E::Mg42Fire
            | E::MountedMg42Fire => {
                self.last_fired_weapon = weapon;
            }
            _ => {}
        }
    }
}
