//! HUD components driven straight from the live snapshot (Issue #299; ET:Legacy
//! `cg_draw_hud.c` `CG_DrawWeapRecharge` / `CG_CalcPowerState`, `CG_DrawSkills` /
//! `CG_DrawSkillBar` / `CG_ClassSkillForPosition`, `CG_DrawRank`, `CG_DrawPlayerSprint`,
//! `CG_DrawPlayerBreath`, `CG_DrawWeaponCharge`, `CG_DrawClipBar`; `cg_newDraw.c`
//! `CG_DrawCursorHintText`; `cg_draw.c` `CG_DrawBannerPrint`; `cg_event.c` `CG_MortarImpact` /
//! `CG_MortarMiss`; `cg_ents.c` artillery requests):
//!
//! * the class charge bar follows `cg.snap->ps` (the followed player while spectating), the
//!   per-team `CS_CHARGETIMES`, and turns red while the charge is below the current ability's
//!   cost (`chargeTimeCoeff`), with the cost needle,
//! * `statsdisplay` draws the three class skill columns (class skill, Battle Sense, Light /
//!   Heavy Weapons) with stars, greying out levels the server disabled in `CS_UPGRADERANGE`,
//! * the `banner` component shows `bp` bannerprints top-centre (`cg_bannerTime`) instead of the
//!   chat log,
//! * `ranktext`, `cursorhintstext`, `sprinttext`, `breathtext`, `weaponchargetext` and
//!   `clipbar` render when enabled in the HUD layout,
//! * [`MortarTracker`] records `EV_MORTAR_IMPACT` / `EV_MORTAR_MISS` of the followed Soldier,
//!   the last mortar fire angles and team artillery requests for the mortar reticle
//!   ([`crate::ui::overlays`]) and the compass / automap ([`crate::ui::compass`]).

use std::fmt::Write as _;
use std::sync::Arc;

use bevy::prelude::*;
use etgold_cgame::events::{EntityEvent, et_events_base};
use etgold_cgame::{
    CGameState, ClassChargeConfig, GT_WOLF_LMS, PlayerClass as CgClass, SkillLevelTable,
    Team as CgTeam, TeamLandmineSupply, WeaponId,
};
use etgold_net::{PlayerState, ProtocolProfile, Snapshot};
use etgold_physics::weapon::{ATTRIBUT_CHARGE_TIME, WEAPON_TYPE_MORTAR, WEAPON_TYPE_SET};
use etgold_physics::{
    EntityFlags, GameProfile, HOLDBREATHTIME, PW_ADRENALINE, PmFlags, owns_weapon, weapon_entry,
    weapon_has_all_types,
};
use glam::Vec3;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::viewmodels::{player_ammo_value, player_ammo_value_for};
use crate::input::{InputKey, KeyBindTable};
use crate::render::MapVfsResource;
use crate::ui::hud::{HudAnchor, HudVitalsGroup, spawn_quake_text};
use crate::ui::hud_layout::{HudComponentTag, HudLayout};
use crate::ui::overlays::ResolvedCursorHint;
use crate::ui::state::{CvarStore, HudViewModel, UiScreen};
use crate::ui::vfs_assets::{UiVfsImages, VfsImageSlot, ensure_ui_image, vfs_image_bundle};
use crate::ui::virtual_screen::{VRect, et_textscale_to_virtual_px};

/// `STAT_HEALTH`.
const STAT_HEALTH: usize = 0;
/// `STAT_PLAYER_CLASS`.
const STAT_PLAYER_CLASS: usize = 4;
/// `STAT_AIRLEFT`.
const STAT_AIRLEFT: usize = 7;
/// `STAT_SPRINTTIME`.
const STAT_SPRINTTIME: usize = 8;
/// `PERS_TEAM`.
const PERS_TEAM: usize = 3;
/// `SPRINTTIME`.
const SPRINTTIME: f32 = 20_000.0;
/// `ET_MISSILE`.
const ET_MISSILE: i32 = 3;

/// `SK_EXPLOSIVES_AND_CONSTRUCTION`.
const SK_ENGINEER: usize = 1;
/// `SK_FIRST_AID`.
const SK_MEDIC: usize = 2;
/// `SK_SIGNALS`.
const SK_FIELDOPS: usize = 3;
/// `SK_LIGHT_WEAPONS`.
const SK_LIGHT_WEAPONS: usize = 4;
/// `SK_HEAVY_WEAPONS`.
const SK_HEAVY_WEAPONS: usize = 5;
/// `SK_MILITARY_INTELLIGENCE_AND_SCOPED_WEAPONS`.
const SK_COVERTOPS: usize = 6;
/// `SK_BATTLE_SENSE`.
const SK_BATTLE_SENSE: usize = 0;
/// `NUM_SKILL_LEVELS - 1`.
const SKILL_BLOCKS: usize = 4;

/// `cgs.media.skillPics[SK_*]`.
pub const SKILL_PICS: [&str; 7] = [
    "gfx/limbo/ic_battlesense",
    "gfx/limbo/ic_engineer",
    "gfx/limbo/ic_medic",
    "gfx/limbo/ic_fieldops",
    "gfx/limbo/ic_lightweap",
    "gfx/limbo/ic_soldier",
    "gfx/limbo/ic_covertops",
];
/// `cgs.media.limboStar_roll` (the top half is the lit star).
pub const SKILL_STAR: &str = "gfx/limbo/skill_roll";
/// `cgs.media.mortarTarget`.
pub const MORTAR_TARGET: &str = "gfx/limbo/mort_target";
/// `cgs.media.mortarTargetArrow`.
pub const MORTAR_TARGET_ARROW: &str = "gfx/limbo/mort_targetarrow";

/// `rankTable[team][rank].miniNames` (`bg_misc.c`), `[Axis, Allies]`.
pub const RANK_MINI_NAMES: [[&str; 11]; 2] = [
    [
        "Stz", "Otz", "Gfr", "Fwb", "Ltn", "Hpt", "Mjr", "Obs", "GMj", "GLt", "Gen",
    ],
    [
        "Pvt", "PFC", "Cpl", "Sgt", "Lt", "Cpt", "Maj", "Cnl", "BGn", "LtG", "Gen",
    ],
];

// -------------------------------------------------------------------------------------------
// Skills
// -------------------------------------------------------------------------------------------

/// `BG_IsSkillAvailable(skills, skill, level)`: the level is enabled in `CS_UPGRADERANGE`
/// (`skillLevels[level] > -1`, level `0` always) and reached.
#[must_use]
pub fn skill_available(
    skills: &[u8; 7],
    table: Option<&SkillLevelTable>,
    skill: i32,
    level: i32,
) -> bool {
    let Ok(s) = usize::try_from(skill) else {
        return false;
    };
    if s >= skills.len() {
        return false;
    }
    let enabled = level <= 0
        || table.is_none_or(|t| {
            usize::try_from(level - 1)
                .ok()
                .and_then(|i| t[s].get(i))
                .is_none_or(|&xp| xp >= 0)
        });
    enabled && i32::from(skills[s]) >= level
}

/// `BG_ClassSkillForClass`.
#[must_use]
pub const fn class_skill(class: CgClass) -> usize {
    match class {
        CgClass::Soldier => SK_HEAVY_WEAPONS,
        CgClass::Medic => SK_MEDIC,
        CgClass::Engineer => SK_ENGINEER,
        CgClass::FieldOps => SK_FIELDOPS,
        CgClass::CovertOps => SK_COVERTOPS,
    }
}

/// `BG_PlayerMounted`.
#[must_use]
pub const fn player_mounted(e_flags: i32) -> bool {
    let mask = EntityFlags::MG42_ACTIVE.bits()
        | EntityFlags::MOUNTEDTANK.bits()
        | EntityFlags::AAGUN_ACTIVE.bits();
    (e_flags as u32) & mask != 0
}

/// `CG_ClassSkillForPosition` for the three `statsdisplay` columns: class skill, Battle Sense,
/// then Light Weapons (Heavy Weapons for non-Soldiers using a heavy / mounted weapon).
#[must_use]
pub fn skill_columns(class: CgClass, weapon: i32, e_flags: i32) -> [usize; 3] {
    let heavy = player_mounted(e_flags)
        || usize::try_from(weapon_entry(weapon).skill_based) == Ok(SK_HEAVY_WEAPONS);
    let third = if heavy && class != CgClass::Soldier {
        SK_HEAVY_WEAPONS
    } else {
        SK_LIGHT_WEAPONS
    };
    [class_skill(class), SK_BATTLE_SENSE, third]
}

/// One `CG_DrawSkillBar` block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SkillBlock {
    /// Level disabled by the server (`skillLevels[i] < 0`): faint red.
    Disabled,
    /// Level reached: dark block with a star.
    Earned,
    /// Level not reached yet.
    #[default]
    Empty,
}

impl SkillBlock {
    /// `CG_DrawSkillBar` fill colour.
    #[must_use]
    pub const fn color(self) -> [f32; 4] {
        match self {
            Self::Disabled => [1.0, 0.0, 0.0, 0.15],
            Self::Earned => [0.0, 0.0, 0.0, 0.4],
            Self::Empty => [1.0, 1.0, 1.0, 0.15],
        }
    }
}

/// `CG_DrawSkillBar` blocks for levels `1..=4` (bottom to top) of `skill` at `level`.
#[must_use]
pub fn skill_blocks(level: u8, skill: usize, table: Option<&SkillLevelTable>) -> [SkillBlock; 4] {
    std::array::from_fn(|i| {
        let disabled = table.is_some_and(|t| t.get(skill).is_some_and(|row| row[i] < 0));
        if disabled {
            SkillBlock::Disabled
        } else if usize::from(level) > i {
            SkillBlock::Earned
        } else {
            SkillBlock::Empty
        }
    })
}

/// One drawn `statsdisplay` column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SkillColumn {
    /// `skillType_t`.
    pub skill: usize,
    /// Blocks for levels `1..=4`.
    pub blocks: [SkillBlock; 4],
}

// -------------------------------------------------------------------------------------------
// Charge bar
// -------------------------------------------------------------------------------------------

/// Base class charge time for `class` (`cg.<class>ChargeTime[team - 1]`).
#[must_use]
pub const fn class_charge_time(class: CgClass, times: &ClassChargeConfig) -> i32 {
    match class {
        CgClass::Engineer => times.engineer_ms,
        CgClass::Medic => times.medic_ms,
        CgClass::FieldOps => times.fieldops_ms,
        CgClass::CovertOps => times.covertops_ms,
        CgClass::Soldier => times.soldier_ms,
    }
}

/// Inputs of [`charge_bar`] (`cg.snap->ps`, `cg.predictedPlayerState` and the followed
/// player's `clientInfo_t`).
#[derive(Debug, Clone, Copy)]
pub struct ChargeInputs<'a> {
    /// `ps.stats[STAT_PLAYER_CLASS]`.
    pub ps_class: CgClass,
    /// `cgs.clientinfo[ps.clientNum].cls`.
    pub info_class: CgClass,
    /// `ps.classWeaponTime`.
    pub class_weapon_time: i32,
    /// `cg.time`.
    pub now_ms: i32,
    /// `cg.predictedPlayerState.weapon`.
    pub weapon: i32,
    /// `cg.predictedPlayerState.eFlags`.
    pub e_flags: i32,
    /// `ps.weapons`.
    pub weapons: [i32; 2],
    /// Skill levels of the followed player.
    pub skills: [u8; 7],
    /// `CS_UPGRADERANGE`.
    pub skill_table: Option<&'a SkillLevelTable>,
    /// Charge times of the player's team (`CS_CHARGETIMES`).
    pub charge_times: ClassChargeConfig,
}

/// `CG_DrawWeapRecharge` state.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ChargeBar {
    /// Filled fraction (`(cg.time - classWeaponTime) / chargeTime`, clamped).
    pub fraction: f32,
    /// Cost of the current ability as a bar fraction (`BAR_NEEDLE`, `0` = none).
    pub needle: f32,
    /// Enough charge for the current ability (`charge`); red bar otherwise.
    pub ready: bool,
}

/// `CG_CalcPowerState`: `(needle, ready)` for using `weapon` with `charge_time`.
fn power_state(i: &ChargeInputs<'_>, weapon: WeaponId, charge_time: f32) -> (f32, bool) {
    let wd = weapon_entry(weapon.as_i32());
    let skilled = skill_available(
        &i.skills,
        i.skill_table,
        wd.skill_based,
        wd.charge_time_skill,
    );
    let coeff = wd.charge_time_coeff[usize::from(skilled)];
    let ready = ((i.now_ms - i.class_weapon_time) as f32) >= charge_time * coeff;
    (coeff, ready)
}

/// Resolves which class ability weapon's charge cost needle governs `i`.
#[must_use]
pub fn charge_ability_weapon(i: &ChargeInputs<'_>) -> Option<WeaponId> {
    use WeaponId as W;
    let owns = |w: W| owns_weapon(i.weapons, w.as_i32());
    let zooming = i.e_flags as u32 & EntityFlags::ZOOMING.bits() != 0;
    if weapon_entry(i.weapon).attributes & ATTRIBUT_CHARGE_TIME != 0 {
        W::from_i32(i.weapon)
    } else if (zooming || i.weapon == W::Binoculars.as_i32()) && i.info_class == CgClass::FieldOps {
        Some(W::Artillery)
    } else {
        match i.info_class {
            CgClass::Soldier => {
                if owns(W::Panzerfaust) {
                    Some(W::Panzerfaust)
                } else if owns(W::Bazooka) {
                    Some(W::Bazooka)
                } else if owns(W::Mortar) {
                    Some(W::MortarSet)
                } else if owns(W::Mortar2) {
                    Some(W::Mortar2Set)
                } else {
                    None
                }
            }
            CgClass::Medic => Some(W::Medpack),
            CgClass::FieldOps => Some(W::Artillery),
            CgClass::CovertOps => Some(W::Satchel),
            CgClass::Engineer => match W::from_i32(i.weapon) {
                Some(W::Carbine | W::Kar98) => Some(W::Gpg40),
                Some(
                    W::AkimboColt
                    | W::AkimboLuger
                    | W::Colt
                    | W::GrenadeLauncher
                    | W::GrenadePineapple
                    | W::Luger
                    | W::Pliers,
                ) if owns(W::Gpg40) || owns(W::M7) => Some(W::Gpg40),
                _ => None,
            },
        }
    }
}

/// `CG_DrawWeapRecharge` fraction, ability-cost needle and readiness.
#[must_use]
pub fn charge_bar(i: &ChargeInputs<'_>) -> ChargeBar {
    let charge_time = class_charge_time(i.ps_class, &i.charge_times) as f32;
    let fraction = if charge_time > 0.0 {
        ((i.now_ms - i.class_weapon_time) as f32 / charge_time).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let ability = charge_ability_weapon(i);
    let (needle, ready) = ability.map_or((0.0, true), |w| power_state(i, w, charge_time));
    ChargeBar {
        fraction,
        needle,
        ready,
    }
}

/// `CG_DrawWeapRecharge` colour: red while not charged enough, else the `BAR_LERP_COLOR`
/// blend from `colorSecondary` (`1 1 .1 .25`) to `colorMain` (`1 1 1 .75`).
#[must_use]
pub fn charge_bar_color(bar: &ChargeBar) -> [f32; 4] {
    if !bar.ready {
        return [1.0, 0.1, 0.1, 0.5];
    }
    let from = [1.0, 1.0, 0.1, 0.25];
    let to = [1.0, 1.0, 1.0, 0.75];
    let t = bar.fraction.clamp(0.0, 1.0);
    std::array::from_fn(|k| from[k] + (to[k] - from[k]) * t)
}

// -------------------------------------------------------------------------------------------
// Banner
// -------------------------------------------------------------------------------------------

/// `FADE_TIME`.
const FADE_TIME_MS: f64 = 200.0;

/// `CG_FadeColor_Ext(start, total, 1)` alpha, `None` once expired.
#[must_use]
pub fn fade_alpha(now_ms: f64, start_ms: f64, total_ms: f64) -> Option<f32> {
    let t = now_ms - start_ms;
    if total_ms <= 0.0 || t >= total_ms || t < 0.0 {
        return None;
    }
    let left = total_ms - t;
    Some(if left < FADE_TIME_MS {
        (left / FADE_TIME_MS) as f32
    } else {
        1.0
    })
}

/// Latest `bp` bannerprint (`cg.bannerPrint`, `cg.bannerPrintTime`).
#[derive(Resource, Debug, Clone, Default, PartialEq)]
pub struct BannerPrint {
    /// Text (Quake colour codes, `\n` line breaks).
    pub text: String,
    /// Real time (ms) the banner arrived, `None` when cleared.
    pub start_ms: Option<f64>,
}

/// Removes the banner `ChatEntry` rows the view-model bridge appends for `bp` (they render in
/// the `banner` component instead of the chat log).
pub fn strip_banner_chat(hud: &mut HudViewModel, banner: &str) -> bool {
    let before = hud.chat_log.len();
    hud.chat_log
        .retain(|c| !(c.sender.is_empty() && c.message == banner));
    hud.chat_log.len() != before
}

// -------------------------------------------------------------------------------------------
// Mortar
// -------------------------------------------------------------------------------------------

/// `MAX_CLIENTS`.
const MAX_CLIENTS: usize = 64;

/// Mortar impact / fire / artillery request memory (`cg.mortarImpactPos`, `mortarImpactTime`,
/// `mortarImpactOutOfMap`, `mortarFireAngles`, `lastFiredWeapon`, `predictedPlayerEntity.
/// firedTime`, `artilleryRequestPos` / `Time`). Times are `cg.time`.
#[derive(Resource, Debug, Clone)]
pub struct MortarTracker {
    /// Last `cg.time` seen.
    pub now_ms: i32,
    /// `cg.mortarImpactPos`.
    pub impact_pos: Vec3,
    /// `cg.mortarImpactTime`: `-2` none (weapon changed), `-1` fired, `>= 0` impact time.
    pub impact_time: i32,
    /// `cg.mortarImpactOutOfMap`.
    pub impact_out_of_map: bool,
    /// `cg.mortarFireAngles` `(pitch, yaw)`.
    pub fire_angles: (f32, f32),
    /// `cg.predictedPlayerEntity.firedTime`.
    pub fired_time: i32,
    /// `cg.lastFiredWeapon`.
    pub last_fired_weapon: i32,
    /// Current `cg.snap->ps.weapon`.
    pub weapon: i32,
    /// `pmext.mountedWeaponAngles` `(pitch, yaw)` while the mortar is set.
    pub mounted_angles: Option<(f32, f32)>,
    /// Predicted origin (`predictedPlayerEntity.lerpOrigin`).
    pub origin: Vec3,
    /// Team artillery requests `(position, time)` by client (`time <= 0` = none).
    pub requests: Vec<(Vec3, i32)>,
    last_snap: Option<(i32, i32)>,
    last_event_sequence: Option<(i32, i32)>,
    prev_impacts: Vec<i32>,
    /// Spectated mortar `mountedWeaponAngles` initialized once from `snap.viewangles` upon
    /// entering a set mortar (`cg_weapons.c:1725-1744`, #400).
    spectated_mounted: Option<(i32, (f32, f32))>,
}

impl Default for MortarTracker {
    fn default() -> Self {
        Self {
            now_ms: 0,
            impact_pos: Vec3::ZERO,
            impact_time: -2,
            impact_out_of_map: false,
            fire_angles: (0.0, 0.0),
            fired_time: 0,
            last_fired_weapon: 0,
            weapon: 0,
            mounted_angles: None,
            origin: Vec3::ZERO,
            requests: vec![(Vec3::ZERO, -99_999); MAX_CLIENTS],
            last_snap: None,
            last_event_sequence: None,
            prev_impacts: Vec::new(),
            spectated_mounted: None,
        }
    }
}

/// `CHECKBITWISE(type, WEAPON_TYPE_MORTAR | WEAPON_TYPE_SET)`.
#[must_use]
pub fn is_set_mortar(weapon: i32) -> bool {
    weapon_has_all_types(weapon, WEAPON_TYPE_MORTAR | WEAPON_TYPE_SET)
}

/// Mortar markers drawn by `CG_DrawMortarReticle` beyond the scales.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MortarReticleMarkers {
    /// `pmext.mountedWeaponAngles` `(pitch, yaw)`: traverse extremes.
    pub mounted_angles: Option<(f32, f32)>,
    /// Last fire `(pitch, yaw, alpha)`.
    pub last_fire: Option<(f32, f32, f32)>,
    /// Fire requests: `(world yaw to the target in degrees, alpha)`.
    pub requests: Vec<(f32, f32)>,
}

/// Command map / compass mortar impact marker.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MortarImpactMarker {
    /// World position.
    pub pos: Vec3,
    /// Fire yaw (icon rotation).
    pub fire_yaw: f32,
    /// Shell left the map (drawn at half alpha).
    pub out_of_map: bool,
}

impl MortarTracker {
    /// Clears per-map state (keeps the allocation).
    pub fn reset(&mut self) {
        let mut requests = std::mem::take(&mut self.requests);
        requests.fill((Vec3::ZERO, -99_999));
        let mut prev = std::mem::take(&mut self.prev_impacts);
        prev.clear();
        *self = Self {
            requests,
            prev_impacts: prev,
            ..Self::default()
        };
    }

    /// Weapon change (`CG_FinishWeaponChange`: `mortarImpactTime = -2`).
    pub fn weapon_changed(&mut self, weapon: i32) {
        if weapon != self.weapon {
            self.weapon = weapon;
            self.impact_time = -2;
        }
    }

    /// Resolves `mountedWeaponAngles` (`(pitch, yaw)`) for the local or spectated mortar
    /// (`cg_weapons.c:1725-1744`, #400): local play reads predicted `pmext.mountedWeaponAngles`,
    /// while spectating initializes once from `snap.viewangles` upon entering a set mortar and
    /// clears upon leaving or changing followed client.
    pub fn resolve_mounted_angles(
        &mut self,
        spectating: bool,
        client_num: i32,
        set_mortar: bool,
        local_mounted: Vec3,
        snap_viewangles: Vec3,
    ) -> Option<(f32, f32)> {
        if !set_mortar {
            self.spectated_mounted = None;
            return None;
        }
        if spectating {
            if let Some((c, angles)) = self.spectated_mounted
                && c == client_num
            {
                return Some(angles);
            }
            let pitch = (360.0 + snap_viewangles.x).rem_euclid(360.0);
            let yaw = (360.0 + snap_viewangles.y).rem_euclid(360.0);
            let angles = (pitch, yaw);
            self.spectated_mounted = Some((client_num, angles));
            Some(angles)
        } else {
            self.spectated_mounted = None;
            Some((local_mounted.x, local_mounted.y))
        }
    }

    /// `EV_FIRE_WEAPON` of the followed player (`CG_FireWeapon`).
    pub fn fired(&mut self, weapon: i32, pitch: f32, yaw: f32, now_ms: i32) {
        self.last_fired_weapon = weapon;
        self.fired_time = now_ms;
        if is_set_mortar(weapon) {
            self.impact_time = -1;
            self.fire_angles = (pitch, yaw);
        }
    }

    /// `CG_MortarImpact` / `CG_MortarMiss` of the followed player.
    pub fn impact(&mut self, pos: Vec3, out_of_map: bool, now_ms: i32) {
        if self.impact_time != -2 {
            self.impact_pos = pos;
            self.impact_time = now_ms;
            self.impact_out_of_map = out_of_map;
        }
    }

    /// Scans `snap` for new mortar impacts of `client` and team artillery requests.
    pub fn scan_snapshot(
        &mut self,
        snap: &Snapshot,
        profile: ProtocolProfile,
        client: i32,
        team: i32,
    ) {
        let _ = self.scan_snapshot_inner(snap, profile, client, team);
    }

    fn scan_snapshot_inner(
        &mut self,
        snap: &Snapshot,
        profile: ProtocolProfile,
        client: i32,
        team: i32,
    ) -> bool {
        let key = (snap.server_time, snap.message_num);
        if self.last_snap == Some(key) {
            return false;
        }
        self.last_snap = Some(key);
        let events_base = et_events_base(profile);
        let profile_event = |e_type: i32| {
            let raw = e_type - events_base;
            (raw > 0).then(|| EntityEvent::from_raw_for_profile(raw, profile))
        };
        let mut changed = false;
        let mut seen = Vec::new();
        for e in &snap.entities {
            match profile_event(e.e_type) {
                Some(ev @ (EntityEvent::MortarImpact | EntityEvent::MortarMiss))
                    if e.client_num == client =>
                {
                    seen.push(e.number);
                    if !self.prev_impacts.contains(&e.number) {
                        let out = ev == EntityEvent::MortarMiss && e.density != 0;
                        // `EV_MORTAR_IMPACT` puts the shooter in `pos.tr_base` for PVS delivery
                        // and the shell's landing point in `origin2` (`cg_event.c`).
                        let pos = match ev {
                            EntityEvent::MortarImpact => e.origin2,
                            _ => e.pos.tr_base,
                        };
                        let prev_time = self.impact_time;
                        self.impact(pos, out, self.now_ms);
                        changed |= self.impact_time != prev_time || self.impact_time >= 0;
                    }
                }
                _ => {}
            }
            if e.e_type == ET_MISSILE
                && e.weapon == WeaponId::Artillery.as_i32()
                && e.other_entity_num2 != 0
                && e.team_num == team
                && let Some(slot) = usize::try_from(e.client_num)
                    .ok()
                    .and_then(|c| self.requests.get_mut(c))
            {
                let next = (e.pos.tr_base, self.now_ms);
                if *slot != next {
                    *slot = next;
                    changed = true;
                }
            }
        }
        self.prev_impacts = seen;
        changed
    }

    /// Checks the playerstate event ring for a new fire event of the followed player.
    pub fn scan_player_events(
        &mut self,
        ps: &PlayerState,
        profile: ProtocolProfile,
        aim: (f32, f32),
    ) {
        let key = (ps.client_num, ps.event_sequence);
        let Some((client, last)) = self.last_event_sequence else {
            self.last_event_sequence = Some(key);
            return;
        };
        self.last_event_sequence = Some(key);
        if client != ps.client_num || ps.event_sequence <= last {
            return;
        }
        let max = etgold_net::MAX_PS_EVENTS as i32;
        for seq in last.max(ps.event_sequence - max)..ps.event_sequence {
            let raw = ps.events[(seq & (max - 1)) as usize] & etgold_cgame::events::EV_EVENT_MASK;
            if matches!(
                EntityEvent::from_raw_for_profile(raw, profile),
                EntityEvent::FireWeapon | EntityEvent::FireWeaponLastShot
            ) {
                self.fired(ps.weapon, aim.0, aim.1, self.now_ms);
            }
        }
    }

    /// Marker set for the mortar reticle (`CG_DrawMortarReticle`).
    #[must_use]
    pub fn reticle_markers(&self) -> MortarReticleMarkers {
        let mut out = MortarReticleMarkers {
            mounted_angles: self.mounted_angles,
            ..MortarReticleMarkers::default()
        };
        if is_set_mortar(self.last_fired_weapon) && self.impact_time >= -1 {
            let fade = self.now_ms - (self.fired_time + 5000);
            if fade < 3000 {
                let alpha = if fade > 0 {
                    1.0 - fade as f32 / 3000.0
                } else {
                    1.0
                };
                out.last_fire = Some((self.fire_angles.0, self.fire_angles.1, alpha));
            }
        }
        for &(pos, time) in &self.requests {
            if time <= 0 {
                continue;
            }
            let fade = self.now_ms - (time + 25_000);
            if fade >= 5000 {
                continue;
            }
            let alpha = if fade > 0 {
                1.0 - fade as f32 / 5000.0
            } else {
                1.0
            };
            let dir = pos - self.origin;
            let yaw = if dir.x == 0.0 && dir.y == 0.0 {
                0.0
            } else {
                dir.y.atan2(dir.x).to_degrees().rem_euclid(360.0)
            };
            out.requests.push((yaw, alpha));
        }
        out
    }

    /// `CG_DrawMortarMarker`: impact marker while the mortar is still set.
    #[must_use]
    pub fn impact_marker(&self) -> Option<MortarImpactMarker> {
        (is_set_mortar(self.last_fired_weapon)
            && self.impact_time >= 0
            && is_set_mortar(self.weapon))
        .then_some(MortarImpactMarker {
            pos: self.impact_pos,
            fire_yaw: self.fire_angles.1,
            out_of_map: self.impact_out_of_map,
        })
    }
}

// -------------------------------------------------------------------------------------------
// Live state
// -------------------------------------------------------------------------------------------

/// Snapshot-derived values of the components in this module.
#[derive(Resource, Debug, Clone, Default, PartialEq)]
pub struct HudExtrasState {
    /// The player HUD is drawn (`cg.snap->ps` on a team, alive, not a shoutcaster).
    pub player_hud: bool,
    /// Charge bar.
    pub charge: ChargeBar,
    /// `statsdisplay` columns (`None` hides them: LMS, spectator, dead).
    pub skills: Option<[SkillColumn; 3]>,
    /// `ranktext`.
    pub rank_text: String,
    /// `sprinttext`.
    pub sprint_text: String,
    /// `breathtext`.
    pub breath_text: String,
    /// `weaponchargetext`.
    pub charge_text: String,
    /// `cursorhintstext`.
    pub hint_text: String,
    /// `clipbar` fill fraction.
    pub clip_fraction: Option<f32>,
    /// Field Ops looking through binoculars: the "fire for effect" prompt.
    pub artillery_hint: Option<ArtilleryHint>,
}

/// On-screen prompt while a Field Ops looks through binoculars (ETGold addition): whether
/// pressing fire now calls an artillery strike on the crosshair, or how far the charge is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtilleryHint {
    /// Enough charge: `+attack` fires for effect.
    Ready,
    /// Still recharging (whole percent of the artillery cost).
    Charging(u8),
}

/// [`ArtilleryHint`] for a player whose charge bar is `bar` (`None` unless a Field Ops has the
/// binoculars up).
#[must_use]
pub fn artillery_hint(class: CgClass, e_flags: i32, bar: ChargeBar) -> Option<ArtilleryHint> {
    let zooming = e_flags as u32 & EntityFlags::ZOOMING.bits() != 0;
    if class != CgClass::FieldOps || !zooming {
        return None;
    }
    if bar.ready {
        return Some(ArtilleryHint::Ready);
    }
    let pct = if bar.needle > 0.0 {
        (bar.fraction / bar.needle * 100.0).clamp(0.0, 99.0)
    } else {
        bar.fraction.clamp(0.0, 0.99) * 100.0
    };
    Some(ArtilleryHint::Charging(pct.floor() as u8))
}

/// Text of `hint` with the key bound to `+attack` (Quake colour codes).
#[must_use]
pub fn artillery_hint_text(hint: ArtilleryHint, binds: Option<&KeyBindTable>) -> String {
    match hint {
        ArtilleryHint::Ready => {
            let key = binds
                .and_then(|b| b.key_for_command("+attack"))
                .map_or("FIRE", InputKey::to_quake_name);
            format!("^3FIRE FOR EFFECT\n^7Press ^3{key}^7 to call artillery on your aim")
        }
        ArtilleryHint::Charging(pct) => {
            format!("^1ARTILLERY NOT READY\n^7Fire support recharging: {pct}%")
        }
    }
}

impl HudExtrasState {
    fn reset_in_place(&mut self, player_hud: bool) {
        self.player_hud = player_hud;
        self.charge = ChargeBar::default();
        self.skills = None;
        self.rank_text.clear();
        self.sprint_text.clear();
        self.breath_text.clear();
        self.charge_text.clear();
        self.hint_text.clear();
        self.clip_fraction = None;
        self.artillery_hint = None;
    }

    fn copy_from(&mut self, src: &Self) {
        self.player_hud = src.player_hud;
        self.charge = src.charge;
        self.skills = src.skills;
        self.rank_text.clone_from(&src.rank_text);
        self.sprint_text.clone_from(&src.sprint_text);
        self.breath_text.clone_from(&src.breath_text);
        self.charge_text.clone_from(&src.charge_text);
        self.hint_text.clone_from(&src.hint_text);
        self.clip_fraction = src.clip_fraction;
        self.artillery_hint = src.artillery_hint;
    }
}

/// Team index into `CS_CHARGETIMES` (`[Axis, Allies]`).
fn team_slot(team: i32) -> Option<usize> {
    match team {
        1 => Some(0),
        2 => Some(1),
        _ => None,
    }
}

/// `CG_PlayerAmmoValue` clip fraction for `ps`'s weapon (`None` = not drawn), using default
/// skills and no game-manager landmine supply.
#[must_use]
pub fn clip_fraction(ps: &PlayerState) -> Option<f32> {
    let team = CgTeam::from_i32(ps.persistant.get(PERS_TEAM).copied().map_or(0, i32::from));
    let class = CgClass::from_i32(
        ps.stats
            .get(STAT_PLAYER_CLASS)
            .copied()
            .map_or(0, i32::from),
    )
    .unwrap_or_default();
    player_ammo_value_for(
        ps,
        GameProfile::Legacy,
        team,
        class,
        &[0; 7],
        None,
        None,
        -1,
    )
    .clip_fraction(ps.weapon)
}

/// Skill- and game-manager-aware `CG_DrawClipBar` fraction derived from the shared
/// [`player_ammo_value`] helper (#383, #392).
#[must_use]
pub fn clip_fraction_for(
    ps: &PlayerState,
    state: &CGameState,
    landmines: Option<TeamLandmineSupply>,
) -> Option<f32> {
    player_ammo_value(ps, state, landmines).clip_fraction(ps.weapon)
}

/// Writes `sprinttext`: remaining adrenaline seconds while `powerups[PW_ADRENALINE] > now_ms`,
/// otherwise sprint stamina percentage (#413).
pub fn write_sprint_text(out: &mut String, ps: &PlayerState, now_ms: i32) {
    let adrenaline = ps.powerups.get(PW_ADRENALINE).copied().unwrap_or(0);
    if adrenaline > now_ms {
        let _ = write!(out, "{}", (adrenaline - now_ms) / 1000);
    } else {
        let sprint = ps.stats.get(STAT_SPRINTTIME).copied().map_or(0, i32::from);
        let _ = write!(out, "{:.0}", sprint as f32 / SPRINTTIME * 100.0);
    }
}

/// Recomputes [`HudExtrasState`], the mortar memory and the bannerprint every frame.
#[allow(clippy::too_many_arguments)]
pub(crate) fn update_hud_extras_state_system(
    time: Res<Time>,
    screen: Option<Res<State<UiScreen>>>,
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<ClientGameSession>>,
    cursor_hint: Option<Res<ResolvedCursorHint>>,
    mut hud: ResMut<HudViewModel>,
    mut state: ResMut<HudExtrasState>,
    mut mortar: ResMut<MortarTracker>,
    mut banner: ResMut<BannerPrint>,
    mut was_live: Local<bool>,
    mut next: Local<HudExtrasState>,
) {
    let now_real = time.elapsed_secs_f64() * 1000.0;
    let (Some(frame), Some(session)) = (frame, session) else {
        return;
    };
    if !frame.active {
        if *was_live {
            *was_live = false;
            mortar.reset();
            banner.start_ms = None;
            if *state != HudExtrasState::default() {
                *state = HudExtrasState::default();
            }
        }
        return;
    }
    *was_live = true;
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }

    // `bp`: the bridge also appends the line to the chat log; it belongs to the banner.
    for alert in &frame.output.alerts {
        if alert.channel == etgold_cgame::HudAlertChannel::Banner {
            let text = alert.message.trim_end();
            if text.is_empty() {
                continue;
            }
            text.clone_into(&mut banner.text);
            banner.start_ms = Some(now_real);
        }
    }
    if banner.start_ms.is_some()
        && !banner.text.is_empty()
        && hud
            .chat_log
            .iter()
            .any(|c| c.sender.is_empty() && c.message == banner.text)
    {
        let text = banner.text.clone();
        if strip_banner_chat(hud.bypass_change_detection(), &text) {
            hud.set_changed();
        }
    }

    let cg = &session.cgame;
    let Some(snap) = cg.interpolator.snap() else {
        return;
    };
    let ps = &snap.player_state;
    let pred = cg.prediction.predicted_player_state();
    let gs = &cg.state;
    let now = frame.cg_time_ms;
    let stat = |i: usize| ps.stats.get(i).copied().map_or(0, i32::from);
    let team = ps.persistant.get(PERS_TEAM).copied().map_or(0, i32::from);
    let info = gs.players.get(&ps.client_num);
    let shoutcaster = gs.cast.is_shoutcaster(gs.local_client_num);
    let player_hud = team_slot(team).is_some() && stat(STAT_HEALTH) > 0 && !shoutcaster;

    // Mortar memory: update `now_ms` via `bypass_change_detection()` and skip `scan_snapshot`
    // while the followed/local player does not own or have a mortar deployed.
    let spectating = ps.client_num != gs.local_client_num
        || PmFlags::from_bits_truncate(ps.pm_flags as u32).contains(PmFlags::FOLLOW);
    let set_mortar = is_set_mortar(if spectating { ps.weapon } else { pred.weapon });
    let has_mortar = set_mortar
        || is_set_mortar(ps.weapon)
        || owns_weapon(ps.weapons, WeaponId::Mortar.as_i32())
        || owns_weapon(ps.weapons, WeaponId::Mortar2.as_i32())
        || owns_weapon(ps.weapons, WeaponId::MortarSet.as_i32())
        || owns_weapon(ps.weapons, WeaponId::Mortar2Set.as_i32());
    let mortar_active =
        has_mortar || mortar.mounted_angles.is_some() || is_set_mortar(mortar.weapon);
    let mut mortar_changed = false;
    {
        let m = mortar.bypass_change_detection();
        m.now_ms = now;
        if mortar_active {
            let prev_impact_time = m.impact_time;
            let prev_impact_pos = m.impact_pos;
            let prev_impact_oom = m.impact_out_of_map;
            let prev_fire_angles = m.fire_angles;
            let prev_fired_time = m.fired_time;
            let prev_last_fired = m.last_fired_weapon;
            let prev_weapon = m.weapon;
            let prev_mounted = m.mounted_angles;
            let prev_origin = m.origin;

            if m.origin != pred.origin {
                m.origin = pred.origin;
            }
            m.weapon_changed(ps.weapon);
            let profile = cg.events.profile();
            m.scan_player_events(ps, profile, (pred.viewangles.x, pred.viewangles.y));
            let snap_updated = m.scan_snapshot_inner(snap, profile, ps.client_num, team);
            let local_mounted = cg
                .prediction
                .predicted_pmove_state()
                .ext
                .mounted_weapon_angles;
            let next_mounted = m.resolve_mounted_angles(
                spectating,
                ps.client_num,
                set_mortar,
                local_mounted,
                ps.viewangles,
            );
            if m.mounted_angles != next_mounted {
                m.mounted_angles = next_mounted;
            }
            mortar_changed = snap_updated
                || m.impact_time != prev_impact_time
                || m.impact_pos != prev_impact_pos
                || m.impact_out_of_map != prev_impact_oom
                || m.fire_angles != prev_fire_angles
                || m.fired_time != prev_fired_time
                || m.last_fired_weapon != prev_last_fired
                || m.weapon != prev_weapon
                || m.mounted_angles != prev_mounted
                || (set_mortar && m.origin != prev_origin);
        } else {
            m.last_event_sequence = Some((ps.client_num, ps.event_sequence));
        }
    }
    if mortar_changed {
        mortar.set_changed();
    }

    let next = &mut *next;
    next.reset_in_place(player_hud);
    if player_hud {
        let ps_class = CgClass::from_i32(stat(STAT_PLAYER_CLASS)).unwrap_or_default();
        let info_class = info.map_or(ps_class, |p| p.class);
        let skills = info.map_or([0; 7], |p| p.skill_levels);
        let table = gs.skill_levels.as_ref();
        let charge_times = gs
            .team_charge_times
            .and_then(|t| team_slot(team).map(|s| t[s]))
            .unwrap_or(gs.match_info.charge_config);
        next.charge = charge_bar(&ChargeInputs {
            ps_class,
            info_class,
            class_weapon_time: ps.class_weapon_time,
            now_ms: now,
            weapon: pred.weapon,
            e_flags: pred.e_flags,
            weapons: ps.weapons,
            skills,
            skill_table: table,
            charge_times,
        });
        // Quantize continuous charge fraction to 0.5% steps (sub-pixel on the 72 px bar) so
        // `HudExtrasState` doesn't fire `Changed` on every single frame during 30-45 s recharges.
        next.charge.fraction = (next.charge.fraction * 200.0).round() / 200.0;
        next.artillery_hint = artillery_hint(info_class, pred.e_flags, next.charge);
        if gs.match_info.gametype != GT_WOLF_LMS {
            let cols = skill_columns(info_class, ps.weapon, ps.e_flags);
            next.skills = Some(cols.map(|skill| SkillColumn {
                skill,
                blocks: skill_blocks(skills[skill], skill, table),
            }));
            if let Some(p) = info {
                let t = usize::from(p.team == CgTeam::Allies);
                let r = usize::from(p.rank).min(10);
                RANK_MINI_NAMES[t][r].clone_into(&mut next.rank_text);
            }
        }
        let air = stat(STAT_AIRLEFT);
        let underwater = air < HOLDBREATHTIME;
        if underwater {
            let _ = write!(
                next.breath_text,
                "{:.0}",
                air as f32 / HOLDBREATHTIME as f32 * 100.0
            );
        } else {
            write_sprint_text(&mut next.sprint_text, ps, now);
        }
        let _ = write!(
            next.charge_text,
            "{:.0}",
            (next.charge.fraction * 100.0).min(100.0)
        );
        if let Some(hint) = cursor_hint.as_deref()
            && hint.visible
            && !hint.text.is_empty()
        {
            next.hint_text.clone_from(&hint.text);
        }
        let landmines = TeamLandmineSupply::from_entities(&snap.entities);
        next.clip_fraction = clip_fraction_for(ps, gs, landmines);
    }
    if *state != *next {
        state.copy_from(next);
    }
}

// -------------------------------------------------------------------------------------------
// Nodes
// -------------------------------------------------------------------------------------------

/// Stock `statsdisplay` rectangle.
pub const STATSDISPLAY_RECT: VRect = VRect::new(110.0, 388.0, 44.0, 72.0);
/// Stock `weaponchargebar` rectangle.
const CHARGE_BAR_RECT: VRect = VRect::new(624.0, 388.0, 12.0, 72.0);
/// Stock `clipbar` rectangle.
const CLIP_BAR_RECT: VRect = VRect::new(610.0, 388.0, 12.0, 72.0);

/// Text components of this module.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtraText {
    /// `banner`.
    Banner,
    /// `ranktext`.
    Rank,
    /// `cursorhintstext`.
    CursorHint,
    /// `sprinttext`.
    Sprint,
    /// `breathtext`.
    Breath,
    /// `weaponchargetext`.
    WeaponCharge,
    /// `artilleryhint` (ETGold): Field Ops binocular "fire for effect" prompt.
    ArtilleryHint,
}

impl ExtraText {
    const ALL: [Self; 7] = [
        Self::Banner,
        Self::Rank,
        Self::CursorHint,
        Self::Sprint,
        Self::Breath,
        Self::WeaponCharge,
        Self::ArtilleryHint,
    ];

    /// HUD component name.
    #[must_use]
    pub const fn component(self) -> &'static str {
        match self {
            Self::Banner => "banner",
            Self::Rank => "ranktext",
            Self::CursorHint => "cursorhintstext",
            Self::Sprint => "sprinttext",
            Self::Breath => "breathtext",
            Self::WeaponCharge => "weaponchargetext",
            Self::ArtilleryHint => "artilleryhint",
        }
    }

    /// Stock rectangle (`CG_setDefaultHudValues`).
    #[must_use]
    pub const fn rect(self) -> VRect {
        match self {
            Self::Banner => VRect::new(109.0, 20.0, 422.0, 24.0),
            Self::Rank => VRect::new(167.0, 465.0, 57.0, 14.0),
            Self::CursorHint => VRect::new(344.0, 294.0, 57.0, 14.0),
            Self::Sprint | Self::Breath => VRect::new(20.0, 384.0, 57.0, 14.0),
            Self::WeaponCharge => VRect::new(624.0, 384.0, 57.0, 14.0),
            // Below the binocular lenses, above the weapon / ammo row.
            Self::ArtilleryHint => VRect::new(170.0, 352.0, 300.0, 30.0),
        }
    }

    const fn textscale(self) -> f32 {
        match self {
            Self::Banner => 0.23,
            Self::CursorHint | Self::ArtilleryHint => 0.25,
            _ => 0.19,
        }
    }
}

#[derive(Component, Default)]
struct ExtraTextCache(String, u8);

#[derive(Component)]
struct SkillsRoot;
#[derive(Component, Clone, Copy)]
struct SkillBlockNode {
    column: usize,
    level: usize,
}
#[derive(Component, Clone, Copy)]
struct SkillStarNode {
    column: usize,
    level: usize,
}
#[derive(Component, Clone, Copy)]
struct SkillIconNode(usize);
#[derive(Component)]
struct ChargeNeedle;
#[derive(Component)]
struct ClipBarRoot;
#[derive(Component)]
struct ClipBarFill;

fn rgba(c: [f32; 4]) -> Color {
    Color::srgba(c[0], c[1], c[2], c[3])
}

fn pct(v: f32) -> Val {
    Val::Percent(v * 100.0)
}

fn spawn_hud_extras_system(
    mut commands: Commands,
    vitals: Query<Entity, With<HudVitalsGroup>>,
    root: Query<Entity, With<crate::ui::hud::HudRoot>>,
) {
    let Ok(root) = root.single() else {
        return;
    };
    let vitals = vitals.single().unwrap_or(root);
    commands.entity(root).with_children(|hud| {
        for kind in ExtraText::ALL {
            hud.spawn((
                kind,
                ExtraTextCache::default(),
                HudComponentTag::placement_only(kind.component(), kind.rect()),
                HudAnchor::auto(kind.rect()),
                Node {
                    position_type: PositionType::Absolute,
                    flex_direction: FlexDirection::Column,
                    justify_content: JustifyContent::Center,
                    align_items: if kind == ExtraText::CursorHint {
                        AlignItems::Start
                    } else {
                        AlignItems::Center
                    },
                    display: Display::None,
                    ..default()
                },
            ));
        }
    });
    commands.entity(vitals).with_children(|v| {
        // `statsdisplay`: three `CG_DrawSkillBar` columns + skill icons.
        let r = STATSDISPLAY_RECT;
        let col_w = ((r.w - 3.0) / 3.0).floor();
        let bars_h = r.h - col_w;
        let block_h = (bars_h - 4.0) / SKILL_BLOCKS as f32;
        v.spawn((
            SkillsRoot,
            HudComponentTag::placement_only("statsdisplay", r),
            HudAnchor::auto(r),
            Node {
                position_type: PositionType::Absolute,
                display: Display::None,
                ..default()
            },
        ))
        .with_children(|cols| {
            for column in 0..3 {
                let x = column as f32 * (col_w + 1.0);
                for level in 0..SKILL_BLOCKS {
                    let y = bars_h - (level as f32 + 1.0) * block_h - level as f32;
                    cols.spawn((
                        SkillBlockNode { column, level },
                        Node {
                            position_type: PositionType::Absolute,
                            left: pct(x / r.w),
                            top: pct(y / r.h),
                            width: pct(col_w / r.w),
                            height: pct(block_h / r.h),
                            border: UiRect::all(Val::Px(1.0)),
                            ..default()
                        },
                        BackgroundColor(rgba(SkillBlock::Empty.color())),
                        BorderColor::all(Color::BLACK),
                    ))
                    .with_children(|b| {
                        b.spawn((
                            SkillStarNode { column, level },
                            Node {
                                position_type: PositionType::Absolute,
                                width: Val::Percent(100.0),
                                height: Val::Percent(100.0),
                                ..default()
                            },
                            ImageNode {
                                color: Color::WHITE,
                                image_mode: NodeImageMode::Stretch,
                                ..default()
                            },
                            Visibility::Hidden,
                        ));
                    });
                }
                cols.spawn((
                    SkillIconNode(column),
                    Node {
                        position_type: PositionType::Absolute,
                        left: pct(x / r.w),
                        top: pct(bars_h / r.h),
                        width: pct(col_w / r.w),
                        height: pct(col_w / r.h),
                        ..default()
                    },
                    vfs_image_bundle(""),
                ));
            }
        });
        // `BAR_NEEDLE` of the charge bar: the current ability's cost.
        v.spawn((
            HudComponentTag::new("weaponchargebar", CHARGE_BAR_RECT),
            HudAnchor::auto(CHARGE_BAR_RECT),
            Node {
                position_type: PositionType::Absolute,
                ..default()
            },
        ))
        .with_children(|bar| {
            bar.spawn((
                ChargeNeedle,
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Px(0.0),
                    width: Val::Percent(100.0),
                    height: Val::Px(1.0),
                    bottom: Val::Percent(0.0),
                    ..default()
                },
                BackgroundColor(Color::srgba(1.0, 1.0, 1.0, 0.75)),
                Visibility::Hidden,
            ));
        });
        // `clipbar` (hidden in the stock HUD).
        v.spawn((
            ClipBarRoot,
            HudComponentTag::placement_only("clipbar", CLIP_BAR_RECT),
            HudAnchor::auto(CLIP_BAR_RECT),
            Node {
                position_type: PositionType::Absolute,
                display: Display::None,
                ..default()
            },
            BackgroundColor(Color::srgba(0.16, 0.2, 0.17, 0.5)),
        ))
        .with_children(|bar| {
            bar.spawn((
                ClipBarFill,
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Px(0.0),
                    bottom: Val::Px(0.0),
                    width: Val::Percent(100.0),
                    height: Val::Percent(0.0),
                    ..default()
                },
                BackgroundColor(Color::srgba(1.0, 1.0, 1.0, 0.75)),
            ));
        });
    });
}

/// Loads the skill / mortar art not in the stock UI image list.
fn load_hud_extras_images_system(
    vfs: Option<Res<MapVfsResource>>,
    mut images: ResMut<Assets<Image>>,
    mut ui_images: ResMut<UiVfsImages>,
    mut loaded_from: Local<Option<usize>>,
) {
    let source = vfs.as_ref().map(|v| Arc::as_ptr(&v.vfs) as usize);
    if source == *loaded_from {
        return;
    }
    *loaded_from = source;
    let Some(vfs) = vfs else {
        return;
    };
    for path in SKILL_PICS
        .iter()
        .copied()
        .chain([SKILL_STAR, MORTAR_TARGET, MORTAR_TARGET_ARROW])
    {
        let _ = ensure_ui_image(&vfs, path, &mut images, &mut ui_images);
    }
}

fn display(on: bool) -> Display {
    if on { Display::Flex } else { Display::None }
}

/// Skill columns, charge needle and clip bar.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
fn update_hud_extras_nodes_system(
    screen: Option<Res<State<UiScreen>>>,
    state: Res<HudExtrasState>,
    layout: Res<HudLayout>,
    ui_images: Res<UiVfsImages>,
    mut root: Query<&mut Node, (With<SkillsRoot>, Without<ClipBarRoot>)>,
    mut blocks: Query<(&SkillBlockNode, &mut BackgroundColor), Without<ClipBarFill>>,
    mut stars: Query<(&SkillStarNode, &mut ImageNode, &mut Visibility), Without<ChargeNeedle>>,
    mut icons: Query<(&SkillIconNode, &mut VfsImageSlot)>,
    mut needle: Query<
        (&mut Node, &mut Visibility),
        (
            With<ChargeNeedle>,
            Without<SkillsRoot>,
            Without<ClipBarRoot>,
            Without<ClipBarFill>,
        ),
    >,
    mut clip_root: Query<
        &mut Node,
        (
            With<ClipBarRoot>,
            Without<SkillsRoot>,
            Without<ClipBarFill>,
            Without<ChargeNeedle>,
        ),
    >,
    mut clip_fill: Query<
        (&mut Node, &mut BackgroundColor),
        (
            With<ClipBarFill>,
            Without<SkillsRoot>,
            Without<ClipBarRoot>,
            Without<ChargeNeedle>,
            Without<SkillBlockNode>,
        ),
    >,
) {
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }
    if !state.is_changed() && !layout.is_changed() && !ui_images.is_changed() {
        return;
    }
    let skills = state.skills.filter(|_| state.player_hud);
    let show_skills = skills.is_some() && layout.draws("statsdisplay");
    for mut node in &mut root {
        let d = display(show_skills);
        if node.display != d {
            node.display = d;
        }
    }
    if let Some(cols) = skills {
        for (b, mut bg) in &mut blocks {
            let c = rgba(cols[b.column].blocks[b.level].color());
            if bg.0 != c {
                bg.0 = c;
            }
        }
        let star = ui_images.get(SKILL_STAR);
        for (s, mut img, mut vis) in &mut stars {
            let earned = cols[s.column].blocks[s.level] == SkillBlock::Earned;
            match star.filter(|_| earned) {
                Some(art) => {
                    if img.image != art.handle {
                        img.image = art.handle.clone();
                    }
                    // `trap_R_DrawStretchPic(..., 0, 0, 1, 0.5, limboStar_roll)`.
                    let rect = Some(Rect::new(
                        0.0,
                        0.0,
                        art.size.x as f32,
                        art.size.y as f32 * 0.5,
                    ));
                    if img.rect != rect {
                        img.rect = rect;
                    }
                    vis.set_if_neq(Visibility::Inherited);
                }
                None => {
                    vis.set_if_neq(Visibility::Hidden);
                }
            }
        }
        for (i, mut slot) in &mut icons {
            let path = SKILL_PICS[cols[i.0].skill];
            if slot.path != path {
                path.clone_into(&mut slot.path);
            }
        }
    }

    let bar = state.charge;
    for (mut node, mut vis) in &mut needle {
        let on = state.player_hud && bar.needle > 0.0 && bar.needle < 1.0;
        vis.set_if_neq(if on {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
        let b = pct(bar.needle.clamp(0.0, 1.0));
        if node.bottom != b {
            node.bottom = b;
        }
    }

    let clip = state.clip_fraction.filter(|_| state.player_hud);
    let show_clip = clip.is_some() && layout.draws("clipbar");
    for mut node in &mut clip_root {
        let d = display(show_clip);
        if node.display != d {
            node.display = d;
        }
    }
    if let Some(frac) = clip {
        for (mut node, mut bg) in &mut clip_fill {
            let h = pct(frac);
            if node.height != h {
                node.height = h;
            }
            // `BAR_LERP_COLOR` from `colorSecondary` (`1 0 0 .25`) to `colorMain`.
            let c = Color::srgba(1.0, frac, frac, 0.25 + 0.5 * frac);
            if bg.0 != c {
                bg.0 = c;
            }
        }
    }
}

/// Text components (`banner`, `ranktext`, `cursorhintstext`, `sprinttext`, `breathtext`,
/// `weaponchargetext`).
#[allow(clippy::too_many_arguments)]
fn update_extra_texts_system(
    mut commands: Commands,
    time: Res<Time>,
    screen: Option<Res<State<UiScreen>>>,
    state: Res<HudExtrasState>,
    layout: Res<HudLayout>,
    cvars: Res<CvarStore>,
    binds: Option<Res<KeyBindTable>>,
    mut banner: ResMut<BannerPrint>,
    mut texts: Query<(Entity, &ExtraText, &mut ExtraTextCache, &mut Node)>,
    children_q: Query<&Children>,
) {
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }
    let binds_changed = binds.as_ref().is_some_and(Res::is_changed);
    if banner.start_ms.is_none() && !state.is_changed() && !layout.is_changed() && !binds_changed {
        return;
    }
    let artillery_text = state
        .artillery_hint
        .map(|h| artillery_hint_text(h, binds.as_deref()))
        .unwrap_or_default();
    let now = time.elapsed_secs_f64() * 1000.0;
    let banner_ms = f64::from(cvars.0.get_i32("cg_bannerTime").unwrap_or(10_000));
    let banner_alpha = banner
        .start_ms
        .and_then(|start| fade_alpha(now, start, banner_ms));
    if banner.start_ms.is_some() && banner_alpha.is_none() {
        banner.start_ms = None;
    }
    for (entity, kind, mut cache, mut node) in &mut texts {
        let (text, alpha): (&str, f32) = match kind {
            ExtraText::Banner => match banner_alpha {
                Some(a) => (banner.text.as_str(), a),
                None => ("", 1.0),
            },
            _ if !state.player_hud => ("", 1.0),
            ExtraText::Rank => (state.rank_text.as_str(), 1.0),
            ExtraText::CursorHint => (state.hint_text.as_str(), 1.0),
            ExtraText::Sprint => (state.sprint_text.as_str(), 1.0),
            ExtraText::Breath => (state.breath_text.as_str(), 1.0),
            ExtraText::WeaponCharge => (state.charge_text.as_str(), 1.0),
            ExtraText::ArtilleryHint => (artillery_text.as_str(), 1.0),
        };
        let shown = !text.is_empty() && layout.draws(kind.component());
        let d = display(shown);
        if node.display != d {
            node.display = d;
        }
        let text = if shown { text } else { "" };
        // Alpha quantized to 16 steps: the fade respawns the line a handful of times only.
        let alpha_step = (alpha.clamp(0.0, 1.0) * 15.0).round() as u8;
        if cache.0 == text && cache.1 == alpha_step {
            continue;
        }
        text.clone_into(&mut cache.0);
        cache.1 = alpha_step;
        if children_q.get(entity).is_ok() {
            commands.entity(entity).despawn_related::<Children>();
        }
        if text.is_empty() {
            continue;
        }
        let px = et_textscale_to_virtual_px(kind.textscale());
        let a = f32::from(alpha_step) / 15.0;
        commands.entity(entity).with_children(|p| {
            for line in text.split('\n') {
                spawn_quake_text(p, line, px, a);
            }
        });
    }
}

/// Registers the cvars read here.
pub fn register_hud_extras_cvars(reg: &mut etgold_cvar::CvarRegistry) {
    let _ = reg.register_i32("cg_bannerTime", 10_000, etgold_cvar::CvarFlags::ARCHIVE);
}

/// Plugin for the snapshot-driven HUD extras (#299).
pub struct HudExtrasPlugin;

impl Plugin for HudExtrasPlugin {
    fn build(&self, app: &mut App) {
        if let Some(mut cvars) = app.world_mut().get_resource_mut::<CvarStore>() {
            register_hud_extras_cvars(&mut cvars.0);
        }
        app.init_resource::<HudExtrasState>()
            .init_resource::<MortarTracker>()
            .init_resource::<BannerPrint>()
            .add_systems(
                Startup,
                spawn_hud_extras_system.after(crate::ui::hud::spawn_hud_system),
            )
            .add_systems(
                Update,
                (
                    load_hud_extras_images_system
                        .after(crate::ui::vfs_assets::load_ui_vfs_assets_system)
                        .before(crate::ui::vfs_assets::apply_vfs_image_slots_system),
                    update_hud_extras_state_system
                        .before(crate::ui::hud::update_hud_feeds_system)
                        .before(crate::ui::hud::update_hud_metrics_system),
                    update_hud_extras_nodes_system
                        .after(update_hud_extras_state_system)
                        .before(crate::ui::vfs_assets::apply_vfs_image_slots_system),
                    update_extra_texts_system
                        .after(update_hud_extras_state_system)
                        .before(crate::ui::hud::layout_hud_system),
                ),
            );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_net::EntityState;

    fn inputs(class: CgClass, weapon: WeaponId, elapsed_ms: i32) -> ChargeInputs<'static> {
        ChargeInputs {
            ps_class: class,
            info_class: class,
            class_weapon_time: 10_000,
            now_ms: 10_000 + elapsed_ms,
            weapon: weapon.as_i32(),
            e_flags: 0,
            weapons: [0; 2],
            skills: [0; 7],
            skill_table: None,
            charge_times: ClassChargeConfig::default(),
        }
    }

    #[test]
    fn charge_bar_turns_red_below_ability_cost() {
        // Field Ops with artillery: full charge (`chargeTimeCoeff` 1) needed until Signals 2.
        let i = inputs(CgClass::FieldOps, WeaponId::Thompson, 20_000);
        let bar = charge_bar(&i);
        assert!((bar.fraction - 0.5).abs() < 1e-6);
        assert!(!bar.ready);
        assert_eq!(charge_bar_color(&bar), [1.0, 0.1, 0.1, 0.5]);
        // Signals 2 (`SK_FIELDOPS_FIRE_SUPPORT_STAMINA`): 66% suffices.
        let mut i = inputs(CgClass::FieldOps, WeaponId::Thompson, 27_000);
        i.skills[SK_FIELDOPS] = 2;
        let bar = charge_bar(&i);
        assert!(bar.ready && (bar.needle - 0.66).abs() < 1e-6);
        // Ammo packs (`WEAPON_ATTRIBUT_CHARGE_TIME`) only need 25%.
        let bar = charge_bar(&inputs(CgClass::FieldOps, WeaponId::AmmoPack, 10_001));
        assert!(bar.ready && (bar.needle - 0.25).abs() < 1e-6);
        // Medic medpacks: 25% cost.
        let bar = charge_bar(&inputs(CgClass::Medic, WeaponId::Mp40, 45_000 / 5));
        assert!(!bar.ready);
        let bar = charge_bar(&inputs(CgClass::Medic, WeaponId::Mp40, 45_000 / 4));
        assert!(bar.ready);
    }

    #[test]
    fn charge_bar_soldier_and_binoculars() {
        // Soldier with a Panzerfaust: full bar until Heavy Weapons 1.
        let mut i = inputs(CgClass::Soldier, WeaponId::Mp40, 15_000);
        i.weapons[0] = 1 << WeaponId::Panzerfaust.as_i32();
        assert!(!charge_bar(&i).ready);
        i.skills[SK_HEAVY_WEAPONS] = 1;
        assert!(charge_bar(&i).ready);
        // Soldier without a charge weapon: always ready, no needle.
        let bar = charge_bar(&inputs(CgClass::Soldier, WeaponId::Mp40, 1));
        assert!(bar.ready && bar.needle == 0.0);
        // Field Ops looking through binoculars: artillery cost.
        let mut i = inputs(CgClass::FieldOps, WeaponId::Binoculars, 39_000);
        assert!(!charge_bar(&i).ready);
        i.now_ms = i.class_weapon_time + 40_000;
        assert!(charge_bar(&i).ready);
    }

    #[test]
    fn artillery_hint_only_for_field_ops_with_binoculars_up() {
        let zoom = EntityFlags::ZOOMING.bits() as i32;
        let ready = ChargeBar {
            fraction: 1.0,
            needle: 1.0,
            ready: true,
        };
        let half = ChargeBar {
            fraction: 0.25,
            needle: 0.5,
            ready: false,
        };
        assert_eq!(artillery_hint(CgClass::FieldOps, 0, ready), None);
        assert_eq!(artillery_hint(CgClass::CovertOps, zoom, ready), None);
        assert_eq!(
            artillery_hint(CgClass::FieldOps, zoom, ready),
            Some(ArtilleryHint::Ready)
        );
        assert_eq!(
            artillery_hint(CgClass::FieldOps, zoom, half),
            Some(ArtilleryHint::Charging(50))
        );
        let text = artillery_hint_text(ArtilleryHint::Ready, None);
        assert!(text.contains("FIRE FOR EFFECT") && text.contains("FIRE"));
        assert!(artillery_hint_text(ArtilleryHint::Charging(50), None).contains("50%"));
    }

    #[test]
    fn charge_bar_uses_team_charge_times_and_disabled_skills() {
        let mut i = inputs(CgClass::FieldOps, WeaponId::Thompson, 27_000);
        i.skills[SK_FIELDOPS] = 2;
        i.charge_times.fieldops_ms = 30_000;
        let bar = charge_bar(&i);
        assert!((bar.fraction - 0.9).abs() < 1e-6 && bar.ready);
        // The server disabled Signals 2: the coefficient falls back to 1.
        let mut table: SkillLevelTable = [[20, 50, 90, 140]; 7];
        table[SK_FIELDOPS][1] = -1;
        i.skill_table = Some(&table);
        assert!(!charge_bar(&i).ready);
    }

    #[test]
    fn skill_columns_follow_class_and_weapon() {
        assert_eq!(
            skill_columns(CgClass::Medic, WeaponId::Mp40.as_i32(), 0),
            [SK_MEDIC, SK_BATTLE_SENSE, SK_LIGHT_WEAPONS]
        );
        // Non-soldier on a mounted MG shows Heavy Weapons.
        assert_eq!(
            skill_columns(
                CgClass::Engineer,
                WeaponId::Thompson.as_i32(),
                EntityFlags::MG42_ACTIVE.bits() as i32
            ),
            [SK_ENGINEER, SK_BATTLE_SENSE, SK_HEAVY_WEAPONS]
        );
        assert_eq!(
            skill_columns(CgClass::Soldier, WeaponId::Panzerfaust.as_i32(), 0),
            [SK_HEAVY_WEAPONS, SK_BATTLE_SENSE, SK_LIGHT_WEAPONS]
        );
    }

    #[test]
    fn skill_blocks_honor_upgrade_range() {
        use SkillBlock::{Disabled, Earned, Empty};
        assert_eq!(skill_blocks(2, 0, None), [Earned, Earned, Empty, Empty]);
        let mut table: SkillLevelTable = [[20, 50, 90, 140]; 7];
        table[4][3] = -1;
        assert_eq!(
            skill_blocks(4, 4, Some(&table)),
            [Earned, Earned, Earned, Disabled]
        );
        assert!(!skill_available(&[0, 0, 0, 0, 4, 0, 0], Some(&table), 4, 4));
        assert!(skill_available(&[0, 0, 0, 0, 4, 0, 0], Some(&table), 4, 3));
        assert!(skill_available(&[0; 7], Some(&table), 4, 0));
        assert!(!skill_available(&[4; 7], None, 7, 1));
    }

    #[test]
    fn banner_fades_out_and_leaves_chat() {
        assert_eq!(fade_alpha(1000.0, 1000.0, 10_000.0), Some(1.0));
        assert!((fade_alpha(10_900.0, 1000.0, 10_000.0).unwrap() - 0.5).abs() < 1e-6);
        assert_eq!(fade_alpha(11_000.0, 1000.0, 10_000.0), None);
        let mut hud = HudViewModel::default();
        hud.chat_log.push(crate::ui::state::ChatEntry {
            channel: crate::ui::ChatChannel::Global,
            sender: String::new(),
            message: "^3Axis have taken the flag!".into(),
            ttl_secs: 5.0,
        });
        hud.chat_log.push(crate::ui::state::ChatEntry {
            channel: crate::ui::ChatChannel::Global,
            sender: "Hans".into(),
            message: "^3Axis have taken the flag!".into(),
            ttl_secs: 5.0,
        });
        assert!(strip_banner_chat(&mut hud, "^3Axis have taken the flag!"));
        assert_eq!(hud.chat_log.len(), 1);
        assert_eq!(hud.chat_log[0].sender, "Hans");
    }

    fn snapshot(entities: Vec<EntityState>, time: i32) -> Snapshot {
        Snapshot {
            server_time: time,
            message_num: time,
            entities,
            ..Snapshot::default()
        }
    }

    #[test]
    fn mortar_impact_recorded_for_followed_soldier_only() {
        let base = 62;
        let profile = ProtocolProfile::EtLegacy;
        let mut t = MortarTracker::default();
        let set = WeaponId::MortarSet.as_i32();
        t.weapon_changed(set);
        t.now_ms = 1000;
        t.fired(set, -30.0, 45.0, 1000);
        assert_eq!(t.impact_time, -1);
        let impact = |client: i32, number: i32, ev: EntityEvent, density: i32| {
            let mut e = EntityState {
                number,
                e_type: base + ev.as_raw(),
                client_num: client,
                density,
                ..EntityState::default()
            };
            e.pos.tr_base = Vec3::new(100.0, 200.0, 0.0);
            e
        };
        // Another soldier's shell is ignored.
        t.now_ms = 3000;
        t.scan_snapshot(
            &snapshot(vec![impact(5, 100, EntityEvent::MortarImpact, 0)], 3000),
            profile,
            2,
            1,
        );
        assert_eq!(t.impact_time, -1);
        t.scan_snapshot(
            &snapshot(vec![impact(2, 101, EntityEvent::MortarMiss, 1)], 3050),
            profile,
            2,
            1,
        );
        assert_eq!(t.impact_time, 3000);
        assert!(t.impact_out_of_map);
        let m = t.impact_marker().expect("marker while set");
        assert_eq!(m.pos, Vec3::new(100.0, 200.0, 0.0));
        assert!((m.fire_yaw - 45.0).abs() < 1e-6);
        // Lifting the mortar hides the marker; switching resets the impact memory.
        t.weapon_changed(WeaponId::Mortar.as_i32());
        assert!(t.impact_marker().is_none());
        assert_eq!(t.impact_time, -2);
        t.scan_snapshot(
            &snapshot(vec![impact(2, 102, EntityEvent::MortarImpact, 0)], 3100),
            profile,
            2,
            1,
        );
        assert_eq!(t.impact_time, -2);
    }

    #[test]
    fn mortar_reticle_markers_fade() {
        let mut t = MortarTracker::default();
        let set = WeaponId::MortarSet.as_i32();
        t.weapon_changed(set);
        t.fired(set, -20.0, 90.0, 1000);
        t.now_ms = 2000;
        let m = t.reticle_markers();
        assert_eq!(m.last_fire, Some((-20.0, 90.0, 1.0)));
        t.now_ms = 1000 + 5000 + 1500;
        assert!((t.reticle_markers().last_fire.unwrap().2 - 0.5).abs() < 1e-6);
        t.now_ms = 1000 + 8000;
        assert!(t.reticle_markers().last_fire.is_none());

        // Team artillery request north of the player.
        let mut e = EntityState {
            number: 300,
            e_type: ET_MISSILE,
            weapon: WeaponId::Artillery.as_i32(),
            other_entity_num2: 1,
            team_num: 2,
            client_num: 7,
            ..EntityState::default()
        };
        e.pos.tr_base = Vec3::new(0.0, 500.0, 0.0);
        t.now_ms = 10_000;
        t.scan_snapshot(&snapshot(vec![e], 10_000), ProtocolProfile::EtLegacy, 2, 2);
        let reqs = t.reticle_markers().requests;
        assert_eq!(reqs.len(), 1);
        assert!((reqs[0].0 - 90.0).abs() < 1e-3 && reqs[0].1 == 1.0);
        // Enemy-team markers are not requests.
        e.team_num = 1;
        e.client_num = 8;
        t.scan_snapshot(&snapshot(vec![e], 10_050), ProtocolProfile::EtLegacy, 2, 2);
        assert_eq!(t.reticle_markers().requests.len(), 1);
        t.now_ms = 10_000 + 30_000;
        assert!(t.reticle_markers().requests.is_empty());
    }

    #[test]
    fn fire_event_detected_from_playerstate_ring() {
        let mut t = MortarTracker::default();
        let set = WeaponId::MortarSet.as_i32();
        t.weapon_changed(set);
        let mut ps = PlayerState {
            client_num: 2,
            weapon: set,
            event_sequence: 4,
            ..PlayerState::default()
        };
        t.scan_player_events(&ps, ProtocolProfile::EtLegacy, (-10.0, 30.0));
        assert_eq!(t.impact_time, -2);
        ps.events[4 & 3] = EntityEvent::FireWeapon.as_raw();
        ps.event_sequence = 5;
        t.now_ms = 777;
        t.scan_player_events(&ps, ProtocolProfile::EtLegacy, (-10.0, 30.0));
        assert_eq!(t.impact_time, -1);
        assert_eq!(t.fired_time, 777);
        assert_eq!(t.fire_angles, (-10.0, 30.0));
    }

    #[test]
    fn clip_fraction_counts_akimbo_and_skips_non_clip_weapons() {
        let mut ps = PlayerState {
            weapon: WeaponId::Mp40.as_i32(),
            ..PlayerState::default()
        };
        let idx = weapon_entry(ps.weapon).clip_index as usize;
        ps.ammoclip[idx] = 15;
        assert!((clip_fraction(&ps).unwrap() - 0.5).abs() < 1e-6);
        ps.weapon = WeaponId::Knife.as_i32();
        assert!(clip_fraction(&ps).is_none());
        ps.weapon = WeaponId::AkimboColt.as_i32();
        let wd = weapon_entry(ps.weapon);
        ps.ammoclip[wd.clip_index as usize] = 8;
        ps.ammoclip[weapon_entry(wd.akimbo_side_arm).clip_index as usize] = 8;
        assert!((clip_fraction(&ps).unwrap() - 16.0 / (2.0 * wd.max_clip as f32)).abs() < 1e-6);
    }

    #[test]
    fn plugin_routes_banner_and_draws_skill_columns() {
        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<Time>()
            .init_resource::<CvarStore>()
            .init_resource::<HudViewModel>()
            .init_resource::<HudLayout>()
            .init_resource::<UiVfsImages>()
            .init_resource::<Assets<Image>>()
            .init_resource::<ClientGameSession>()
            .init_resource::<LiveFrame>()
            .add_plugins(HudExtrasPlugin);
        app.world_mut()
            .spawn((crate::ui::hud::HudRoot, Node::default()))
            .with_children(|r| {
                r.spawn((HudVitalsGroup, Node::default()));
            });
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::InGame);
        app.update();

        // A live medic with First Aid 2 receives a `bp` banner.
        {
            let world = app.world_mut();
            let mut session = world.resource_mut::<ClientGameSession>();
            let mut snap = Snapshot {
                server_time: 1000,
                message_num: 1,
                valid: true,
                ..Snapshot::default()
            };
            snap.player_state.client_num = 0;
            snap.player_state.stats[STAT_HEALTH] = 100;
            snap.player_state.stats[STAT_PLAYER_CLASS] = 1;
            snap.player_state.persistant[PERS_TEAM] = 2;
            session.cgame.interpolator.push_snapshot(snap);
            session.cgame.interpolator.advance_time(1000);
            let mut info =
                etgold_cgame::PlayerInfo::parse_configstring(0, "\\n\\Medic\\t\\2\\c\\1")
                    .expect("player info");
            info.skill_levels[SK_MEDIC] = 2;
            session.cgame.state.players.insert(0, info);
            let mut frame = world.resource_mut::<LiveFrame>();
            frame.active = true;
            frame.cg_time_ms = 1000;
            frame.output.alerts.push(etgold_cgame::CGameHudAlert {
                channel: etgold_cgame::HudAlertChannel::Banner,
                message: "^3Banner!".into(),
                team: None,
                duration_ms: 10_000,
                icon: None,
            });
            world
                .resource_mut::<HudViewModel>()
                .chat_log
                .push(crate::ui::state::ChatEntry {
                    channel: crate::ui::ChatChannel::Global,
                    sender: String::new(),
                    message: "^3Banner!".into(),
                    ttl_secs: 5.0,
                });
        }
        app.update();
        let world = app.world_mut();
        assert_eq!(world.resource::<BannerPrint>().text, "^3Banner!");
        assert!(world.resource::<HudViewModel>().chat_log.is_empty());
        let state = world.resource::<HudExtrasState>().clone();
        assert!(state.player_hud);
        let cols = state.skills.expect("skill columns");
        assert_eq!(cols[0].skill, SK_MEDIC);
        assert_eq!(
            cols[0].blocks,
            [
                SkillBlock::Earned,
                SkillBlock::Earned,
                SkillBlock::Empty,
                SkillBlock::Empty
            ]
        );
        let mut q = world.query::<(&ExtraText, &Node)>();
        let banner = q
            .iter(world)
            .find(|(k, _)| **k == ExtraText::Banner)
            .map(|(_, n)| n.display);
        assert_eq!(banner, Some(Display::Flex));
        let mut roots = world.query_filtered::<&Node, With<SkillsRoot>>();
        assert!(roots.iter(world).all(|n| n.display == Display::Flex));
    }

    #[test]
    fn rank_mini_names_match_bg_misc() {
        assert_eq!(RANK_MINI_NAMES[0][0], "Stz");
        assert_eq!(RANK_MINI_NAMES[1][10], "Gen");
        assert_eq!(RANK_MINI_NAMES[1][7], "Cnl");
    }

    #[test]
    fn mortar_impact_uses_origin2_and_mortar_miss_uses_tr_base() {
        // #406: EV_MORTAR_IMPACT puts shooter origin in `pos.tr_base` and landing point in
        // `origin2`; EV_MORTAR_MISS keeps the miss position in `pos.tr_base`.
        let base = 62;
        let profile = ProtocolProfile::EtLegacy;
        let mut t = MortarTracker::default();
        let set = WeaponId::MortarSet.as_i32();
        t.weapon_changed(set);
        t.fired(set, -25.0, 90.0, 1000);
        t.now_ms = 2500;

        let mut hit = EntityState {
            number: 201,
            e_type: base + EntityEvent::MortarImpact.as_raw(),
            client_num: 3,
            origin2: Vec3::new(1500.0, -400.0, 64.0),
            ..EntityState::default()
        };
        hit.pos.tr_base = Vec3::new(10.0, 20.0, 30.0);
        t.scan_snapshot(&snapshot(vec![hit], 2500), profile, 3, 2);
        assert_eq!(t.impact_pos, Vec3::new(1500.0, -400.0, 64.0));
        assert!(!t.impact_out_of_map);

        let mut miss = EntityState {
            number: 202,
            e_type: base + EntityEvent::MortarMiss.as_raw(),
            client_num: 3,
            density: 1,
            origin2: Vec3::new(9999.0, 9999.0, 9999.0),
            ..EntityState::default()
        };
        miss.pos.tr_base = Vec3::new(-300.0, 600.0, 128.0);
        t.now_ms = 4000;
        t.scan_snapshot(&snapshot(vec![miss], 4000), profile, 3, 2);
        assert_eq!(t.impact_pos, Vec3::new(-300.0, 600.0, 128.0));
        assert!(t.impact_out_of_map);
    }

    #[test]
    fn adrenaline_uses_slot_11_and_mortar_alt_weapons_map_correctly() {
        // #413: `etgold_physics::PW_ADRENALINE` is slot 11 (not stale 12).
        assert_eq!(PW_ADRENALINE, 11);
        let mut ps = PlayerState::default();
        ps.stats[STAT_SPRINTTIME] = 10_000; // 50% sprint
        // Stale slot 12 must not trigger adrenaline countdown.
        ps.powerups[12] = 25_000;
        let mut text = String::new();
        write_sprint_text(&mut text, &ps, 10_000);
        assert_eq!(text, "50");

        // Slot 11 > server_time shows remaining adrenaline seconds.
        ps.powerups[12] = 0;
        ps.powerups[PW_ADRENALINE] = 18_500;
        text.clear();
        write_sprint_text(&mut text, &ps, 10_000);
        assert_eq!(text, "8");

        // Expired adrenaline falls back to sprint percentage.
        text.clear();
        write_sprint_text(&mut text, &ps, 18_500);
        assert_eq!(text, "50");

        // #413: Mortar -> MortarSet and Mortar2 -> Mortar2Set (not swapped).
        let mut mortar1 = inputs(CgClass::Soldier, WeaponId::Mp40, 10_000);
        mortar1.weapons[(WeaponId::Mortar.as_i32() >> 5) as usize] =
            1 << (WeaponId::Mortar.as_i32() & 31);
        assert_eq!(charge_ability_weapon(&mortar1), Some(WeaponId::MortarSet));

        let mut mortar2 = inputs(CgClass::Soldier, WeaponId::Mp40, 10_000);
        mortar2.weapons[(WeaponId::Mortar2.as_i32() >> 5) as usize] =
            1 << (WeaponId::Mortar2.as_i32() & 31);
        assert_eq!(charge_ability_weapon(&mortar2), Some(WeaponId::Mortar2Set));
    }

    #[test]
    fn clip_fraction_for_scales_riflenade_by_engineer_skill_and_handles_akimbo() {
        // #383: rifle grenade capacity scales from 5 (Eng lv 0) to 9 (Eng lv >= 1).
        let mut gs = CGameState::new();
        let mut eng = etgold_cgame::PlayerInfo::parse_configstring(0, r"\n\Eng\t\2\c\2")
            .expect("engineer info");
        gs.players.insert(0, eng.clone());
        let mut ps = PlayerState {
            client_num: 0,
            weapon: WeaponId::Gpg40.as_i32(),
            ..PlayerState::default()
        };
        ps.ammo[WeaponId::Gpg40.as_i32() as usize] = 3;
        assert!((clip_fraction_for(&ps, &gs, None).unwrap() - 3.0 / 5.0).abs() < 1e-6);

        eng.skill_levels[SK_ENGINEER] = 1;
        gs.players.insert(0, eng);
        assert!((clip_fraction_for(&ps, &gs, None).unwrap() - 3.0 / 9.0).abs() < 1e-6);

        // Unequal akimbo magazines sum both slots (`35` + `7`).
        ps.weapon = WeaponId::AkimboColt.as_i32();
        ps.ammoclip[35] = 4;
        ps.ammoclip[7] = 6;
        assert!((clip_fraction_for(&ps, &gs, None).unwrap() - 10.0 / 16.0).abs() < 1e-6);
    }

    #[test]
    fn spectated_mortar_initializes_mounted_angles_from_snap_viewangles() {
        // #400: while spectating a deployed mortar (`cg.clientNum != cg.snap->ps.clientNum`),
        // `mountedWeaponAngles` initializes once from `snap.viewangles` (mod 360) and stays
        // anchored for traverse bounds until leaving the set mortar or switching target.
        let mut tracker = MortarTracker::default();
        let first =
            tracker.resolve_mounted_angles(true, 4, true, Vec3::ZERO, Vec3::new(-45.0, 120.0, 0.0));
        assert_eq!(first, Some((315.0, 120.0)));

        // Subsequent aim sweeps keep the anchored mounted angles.
        let second =
            tracker.resolve_mounted_angles(true, 4, true, Vec3::ZERO, Vec3::new(-60.0, 145.0, 0.0));
        assert_eq!(second, Some((315.0, 120.0)));

        // Switching to another spectated mortar player re-anchors from their viewangles.
        let other =
            tracker.resolve_mounted_angles(true, 7, true, Vec3::ZERO, Vec3::new(-30.0, -20.0, 0.0));
        assert_eq!(other, Some((330.0, 340.0)));

        // Leaving set mortar clears the anchor.
        assert_eq!(
            tracker.resolve_mounted_angles(true, 7, false, Vec3::ZERO, Vec3::ZERO),
            None
        );

        // Local player reads predicted `pmext.mounted_weapon_angles` directly.
        let local = tracker.resolve_mounted_angles(
            false,
            0,
            true,
            Vec3::new(320.0, 90.0, 0.0),
            Vec3::new(-50.0, 100.0, 0.0),
        );
        assert_eq!(local, Some((320.0, 90.0)));
    }
}
