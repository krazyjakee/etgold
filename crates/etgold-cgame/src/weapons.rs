//! Complete Wolfenstein: Enemy Territory weapon catalog (`WeaponId`, `WeaponDef`) and
//! first-person viewmodel animation/recoil/spread state (`ViewModelState`).

use std::collections::BTreeMap;

pub use etgold_models::{MAX_WEAPON_SOUNDS, SoundSurface, W_MAX_SND_SURF};
use etgold_models::{WeaponFile, WeaponParseDiagnostic};
use etgold_net::PlayerState;
use etgold_net::systeminfo::{
    AA_STATSDUMP, CGF_ACTIVATELEAN, CGF_AUTOACTIVATE, CGF_AUTORELOAD, CGF_PREDICTITEMS,
    CGF_STATSDUMP,
};
use etgold_physics::contents::{ENTITYNUM_NONE, MASK_WATER};
use etgold_physics::weapon::{
    ANIM_TOGGLEBIT, ATTRIBUT_AKIMBO, ATTRIBUT_SILENCED, FIRING_MODE_ONE_SHOT,
    FIRING_MODE_THROWABLE, WEAP_ALTSWITCHFROM, WEAP_ALTSWITCHTO, WEAP_IDLE2, WEAPON_TYPE_MELEE,
    WEAPON_TYPE_PANZER, WEAPON_TYPE_PISTOL, WEAPON_TYPE_RIFLE,
    WEAPON_TYPE_RIFLENADE, WEAPON_TYPE_SCOPABLE, WEAPON_TYPE_SCOPED, WEAPON_TYPE_SET,
    WEAPON_TYPE_SETTABLE,
};
use etgold_physics::{
    CROUCH_VIEWHEIGHT, EntityFlags, HOLDBREATHTIME, PERS_TEAM, PRONEDELAY_JUMP, PmFlags,
    PmoveWorld, STAT_AIRLEFT, STAT_HEALTH, TEAM_SPECTATOR, owns_weapon, weapon_entry,
};
use glam::{Vec2, Vec3};
use serde::{Deserialize, Serialize};

use crate::bg_public::{PERS_SPAWN_COUNT, PM_DEAD, PM_FREEZE, WEAPON_FIRING, WEAPON_RELOADING};
use crate::classes::Team;
use crate::interp::shortest_angle_delta;

mod assets;
mod banks;
mod selection;
mod viewmodel;

pub use assets::{
    ModWeaponMeta, WeaponAssetOverride, WeaponAssetTable, mod_weapon_metadata,
    mod_weapon_metadata_for, weap_file_name, weap_file_path, weap_file_paths_for,
    weapon_id_or_mod_fallback, weapon_id_or_mod_fallback_for,
};
pub use banks::{
    DEFAULT_NO_AMMO_SOUND, MAX_WEAP_BANKS_MP, MAX_WEAPS_IN_BANK_MP, WEAPON_BANKS_MP,
    player_mounted, weapon_bank_index, weapon_bank_index_for, weapon_equiv, weapon_selectable,
    zoom_limits,
};
use banks::{
    WEAP_BANK_SWITCH_ORDER, WeaponSelectCheck, alt_of_for, ammo_at, bank_len_for, bank_slot_for,
    check_weapon_selectable, is_rifle_for, next_bank_weap_for, next_weap_in_bank_bynum_for,
    next_weap_in_bank_for, prev_bank_weap_for, prev_weap_in_bank_bynum_for, prev_weap_in_bank_for,
};
pub use selection::{
    WeaponSelectConfig, WeaponSelectContext, WeaponSelection, mortar_crouch_eye_in_water,
};
pub use viewmodel::{ViewModelState, WeaponAnimState};

/// Exact ET:Legacy `weapon_t` enumeration (`bg_public.h`), every value in `0..WP_NUM_WEAPONS`.
///
/// Pinned against the reference by `tests/weapon_table.rs`.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[repr(u8)]
pub enum WeaponId {
    /// No weapon (`WP_NONE = 0`).
    #[default]
    None = 0,
    /// Combat knife (`WP_KNIFE = 1`).
    Knife = 1,
    /// Axis Luger 9mm pistol (`WP_LUGER = 2`).
    Luger = 2,
    /// Axis MP40 submachine gun (`WP_MP40 = 3`).
    Mp40 = 3,
    /// Axis stick hand grenade (`WP_GRENADE_LAUNCHER = 4`).
    GrenadeLauncher = 4,
    /// Axis Panzerfaust anti-tank rocket launcher (`WP_PANZERFAUST = 5`).
    Panzerfaust = 5,
    /// Flamethrower (`WP_FLAMETHROWER = 6`).
    Flamethrower = 6,
    /// Allied Colt .45 pistol (`WP_COLT = 7`).
    Colt = 7,
    /// Allied Thompson submachine gun (`WP_THOMPSON = 8`).
    Thompson = 8,
    /// Allied Mk2 pineapple grenade (`WP_GRENADE_PINEAPPLE = 9`).
    GrenadePineapple = 9,
    /// Silenced Sten Mk II SMG (`WP_STEN = 10`).
    Sten = 10,
    /// Medic revive syringe (`WP_MEDIC_SYRINGE = 11`).
    MedicSyringe = 11,
    /// Field Ops ammo pack (`WP_AMMO = 12`).
    AmmoPack = 12,
    /// Field Ops artillery strike (`WP_ARTY = 13`).
    Artillery = 13,
    /// Covert Ops silenced Luger (`WP_SILENCER = 14`).
    SilencedLuger = 14,
    /// Engineer dynamite (`WP_DYNAMITE = 15`).
    Dynamite = 15,
    /// Smoke trail effect (not a player weapon) (`WP_SMOKETRAIL = 16`).
    SmokeTrail = 16,
    /// Map-placed mortar (not a player weapon) (`WP_MAPMORTAR = 17`).
    MapMortar = 17,
    /// Airplane explosion effect (not a player weapon) (`VERYBIGEXPLOSION = 18`).
    VeryBigExplosion = 18,
    /// Medic health pack (`WP_MEDKIT = 19`).
    Medpack = 19,
    /// Binoculars (`WP_BINOCULARS = 20`).
    Binoculars = 20,
    /// Engineer pliers (`WP_PLIERS = 21`).
    Pliers = 21,
    /// Field Ops airstrike smoke marker (`WP_SMOKE_MARKER = 22`).
    SmokeMarker = 22,
    /// Axis Engineer Kar98k rifle (`WP_KAR98 = 23`).
    Kar98 = 23,
    /// Allied Engineer M1 Garand rifle (`WP_CARBINE = 24`).
    Carbine = 24,
    /// Allied Covert Ops M1 Garand (unscoped) (`WP_GARAND = 25`).
    Garand = 25,
    /// Engineer landmine (`WP_LANDMINE = 26`).
    Landmine = 26,
    /// Covert Ops satchel charge (`WP_SATCHEL = 27`).
    Satchel = 27,
    /// Covert Ops satchel radio detonator (`WP_SATCHEL_DET = 28`).
    SatchelDet = 28,
    /// Covert Ops smoke grenade (`WP_SMOKE_BOMB = 29`).
    SmokeGrenade = 29,
    /// Axis Soldier mobile MG42 (`WP_MOBILE_MG42 = 30`).
    MobileMg42 = 30,
    /// Axis Covert Ops K43 rifle (unscoped) (`WP_K43 = 31`).
    K43 = 31,
    /// Covert Ops FG42 paratroop rifle (`WP_FG42 = 32`).
    Fg42 = 32,
    /// Heat storage for mounted MG42s (not a player weapon) (`WP_DUMMY_MG42 = 33`).
    DummyMg42 = 33,
    /// Allied Soldier mortar (undeployed) (`WP_MORTAR = 34`).
    Mortar = 34,
    /// Dual Akimbo Colt pistols (`WP_AKIMBO_COLT = 35`).
    AkimboColt = 35,
    /// Dual Akimbo Luger pistols (`WP_AKIMBO_LUGER = 36`).
    AkimboLuger = 36,
    /// Axis Kar98k GPG40 rifle grenade (`WP_GPG40 = 37`).
    Gpg40 = 37,
    /// Allied M1 Garand M7 rifle grenade (`WP_M7 = 38`).
    M7 = 38,
    /// Covert Ops silenced Colt (`WP_SILENCED_COLT = 39`).
    SilencedColt = 39,
    /// Allied Covert Ops scoped Garand (`WP_GARAND_SCOPE = 40`).
    GarandScope = 40,
    /// Axis Covert Ops scoped K43 (`WP_K43_SCOPE = 41`).
    K43Scope = 41,
    /// Covert Ops scoped FG42 (`WP_FG42_SCOPE = 42`).
    Fg42Scope = 42,
    /// Allied mortar deployed firing mode (`WP_MORTAR_SET = 43`).
    MortarSet = 43,
    /// Medic self-adrenaline needle (`WP_MEDIC_ADRENALINE = 44`).
    Adrenaline = 44,
    /// Dual Akimbo silenced Colts (`WP_AKIMBO_SILENCEDCOLT = 45`).
    AkimboSilencedColt = 45,
    /// Dual Akimbo silenced Lugers (`WP_AKIMBO_SILENCEDLUGER = 46`).
    AkimboSilencedLuger = 46,
    /// Axis Soldier MG42 bipod deployed (`WP_MOBILE_MG42_SET = 47`).
    MobileMg42Set = 47,
    /// Allied Ka-Bar knife (ET:Legacy) (`WP_KNIFE_KABAR = 48`).
    KnifeKabar = 48,
    /// Allied Soldier mobile Browning (ET:Legacy) (`WP_MOBILE_BROWNING = 49`).
    MobileBrowning = 49,
    /// Allied Soldier Browning bipod deployed (ET:Legacy) (`WP_MOBILE_BROWNING_SET = 50`).
    MobileBrowningSet = 50,
    /// Axis Soldier mortar (ET:Legacy) (`WP_MORTAR2 = 51`).
    Mortar2 = 51,
    /// Axis mortar deployed firing mode (ET:Legacy) (`WP_MORTAR2_SET = 52`).
    Mortar2Set = 52,
    /// Allied bazooka (ET:Legacy) (`WP_BAZOOKA = 53`).
    Bazooka = 53,
    /// Axis MP34 SMG, Sten alternative (ET:Legacy) (`WP_MP34 = 54`).
    Mp34 = 54,
    /// Airstrike bomb (ET:Legacy, not a player weapon) (`WP_AIRSTRIKE = 55`).
    Airstrike = 55,
}

impl WeaponId {
    /// Every `weapon_t` value, indexed by its wire number.
    pub const ALL: &'static [Self] = &[
        Self::None,
        Self::Knife,
        Self::Luger,
        Self::Mp40,
        Self::GrenadeLauncher,
        Self::Panzerfaust,
        Self::Flamethrower,
        Self::Colt,
        Self::Thompson,
        Self::GrenadePineapple,
        Self::Sten,
        Self::MedicSyringe,
        Self::AmmoPack,
        Self::Artillery,
        Self::SilencedLuger,
        Self::Dynamite,
        Self::SmokeTrail,
        Self::MapMortar,
        Self::VeryBigExplosion,
        Self::Medpack,
        Self::Binoculars,
        Self::Pliers,
        Self::SmokeMarker,
        Self::Kar98,
        Self::Carbine,
        Self::Garand,
        Self::Landmine,
        Self::Satchel,
        Self::SatchelDet,
        Self::SmokeGrenade,
        Self::MobileMg42,
        Self::K43,
        Self::Fg42,
        Self::DummyMg42,
        Self::Mortar,
        Self::AkimboColt,
        Self::AkimboLuger,
        Self::Gpg40,
        Self::M7,
        Self::SilencedColt,
        Self::GarandScope,
        Self::K43Scope,
        Self::Fg42Scope,
        Self::MortarSet,
        Self::Adrenaline,
        Self::AkimboSilencedColt,
        Self::AkimboSilencedLuger,
        Self::MobileMg42Set,
        Self::KnifeKabar,
        Self::MobileBrowning,
        Self::MobileBrowningSet,
        Self::Mortar2,
        Self::Mortar2Set,
        Self::Bazooka,
        Self::Mp34,
        Self::Airstrike,
    ];

    /// Reference `weapon_t` symbol name (`WP_*` / `VERYBIGEXPLOSION`).
    #[must_use]
    pub const fn reference_name(self) -> &'static str {
        match self {
            Self::None => "WP_NONE",
            Self::Knife => "WP_KNIFE",
            Self::Luger => "WP_LUGER",
            Self::Mp40 => "WP_MP40",
            Self::GrenadeLauncher => "WP_GRENADE_LAUNCHER",
            Self::Panzerfaust => "WP_PANZERFAUST",
            Self::Flamethrower => "WP_FLAMETHROWER",
            Self::Colt => "WP_COLT",
            Self::Thompson => "WP_THOMPSON",
            Self::GrenadePineapple => "WP_GRENADE_PINEAPPLE",
            Self::Sten => "WP_STEN",
            Self::MedicSyringe => "WP_MEDIC_SYRINGE",
            Self::AmmoPack => "WP_AMMO",
            Self::Artillery => "WP_ARTY",
            Self::SilencedLuger => "WP_SILENCER",
            Self::Dynamite => "WP_DYNAMITE",
            Self::SmokeTrail => "WP_SMOKETRAIL",
            Self::MapMortar => "WP_MAPMORTAR",
            Self::VeryBigExplosion => "VERYBIGEXPLOSION",
            Self::Medpack => "WP_MEDKIT",
            Self::Binoculars => "WP_BINOCULARS",
            Self::Pliers => "WP_PLIERS",
            Self::SmokeMarker => "WP_SMOKE_MARKER",
            Self::Kar98 => "WP_KAR98",
            Self::Carbine => "WP_CARBINE",
            Self::Garand => "WP_GARAND",
            Self::Landmine => "WP_LANDMINE",
            Self::Satchel => "WP_SATCHEL",
            Self::SatchelDet => "WP_SATCHEL_DET",
            Self::SmokeGrenade => "WP_SMOKE_BOMB",
            Self::MobileMg42 => "WP_MOBILE_MG42",
            Self::K43 => "WP_K43",
            Self::Fg42 => "WP_FG42",
            Self::DummyMg42 => "WP_DUMMY_MG42",
            Self::Mortar => "WP_MORTAR",
            Self::AkimboColt => "WP_AKIMBO_COLT",
            Self::AkimboLuger => "WP_AKIMBO_LUGER",
            Self::Gpg40 => "WP_GPG40",
            Self::M7 => "WP_M7",
            Self::SilencedColt => "WP_SILENCED_COLT",
            Self::GarandScope => "WP_GARAND_SCOPE",
            Self::K43Scope => "WP_K43_SCOPE",
            Self::Fg42Scope => "WP_FG42_SCOPE",
            Self::MortarSet => "WP_MORTAR_SET",
            Self::Adrenaline => "WP_MEDIC_ADRENALINE",
            Self::AkimboSilencedColt => "WP_AKIMBO_SILENCEDCOLT",
            Self::AkimboSilencedLuger => "WP_AKIMBO_SILENCEDLUGER",
            Self::MobileMg42Set => "WP_MOBILE_MG42_SET",
            Self::KnifeKabar => "WP_KNIFE_KABAR",
            Self::MobileBrowning => "WP_MOBILE_BROWNING",
            Self::MobileBrowningSet => "WP_MOBILE_BROWNING_SET",
            Self::Mortar2 => "WP_MORTAR2",
            Self::Mortar2Set => "WP_MORTAR2_SET",
            Self::Bazooka => "WP_BAZOOKA",
            Self::Mp34 => "WP_MP34",
            Self::Airstrike => "WP_AIRSTRIKE",
        }
    }

    /// Decode a wire weapon integer into [`WeaponId`] (`None` outside `0..WP_NUM_WEAPONS`).
    #[must_use]
    pub const fn from_i32(v: i32) -> Option<Self> {
        if v >= 0 && (v as usize) < Self::ALL.len() {
            Some(Self::ALL[v as usize])
        } else {
            None
        }
    }

    /// Return the Protocol 84 wire integer ID (`weapon_t`).
    #[must_use]
    pub const fn as_i32(self) -> i32 {
        self as i32
    }

    /// Check whether this weapon bit is set inside `playerState_t.weapons[2]`.
    #[must_use]
    pub const fn is_owned_in_mask(self, weapons: [i32; 2]) -> bool {
        let id = self as u32;
        if id >= 64 {
            return false;
        }
        let word = (id / 32) as usize;
        let bit = id % 32;
        ((weapons[word] as u32) & (1u32 << bit)) != 0
    }

    /// Look up the static [`WeaponDef`] specification for this weapon.
    #[must_use]
    pub const fn def(self) -> &'static WeaponDef {
        weapon_def(self)
    }

    /// Returns `true` if this weapon uses an optical scope or binoculars zoom view.
    #[must_use]
    pub const fn is_scoped(self) -> bool {
        self.def().scoped_fov_deg.is_some()
    }
}

/// High-level functional weapon category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WeaponCategory {
    /// Unarmed / placeholder.
    None,
    /// Melee weapon.
    Melee,
    /// Pistol / dual akimbo sidearm.
    Pistol,
    /// Submachine gun.
    Smg,
    /// Semi-auto or assault rifle.
    Rifle,
    /// Scoped sniper / marksman mode.
    ScopedRifle,
    /// Heavy Soldier weapon (Panzerfaust, Flamethrower, MG42, Mortar).
    Heavy,
    /// Thrown or planted explosive (grenades, dynamite, landmine, satchel).
    Explosive,
    /// Class tool (pliers, syringe, detonator, adrenaline).
    Tool,
    /// Deployable supply / marker (medpack, ammo pack, smoke marker, smoke grenade).
    Supply,
    /// Binoculars / spotting optics.
    Optics,
}

/// Complete static gameplay & asset specification for a Wolfenstein: Enemy Territory weapon.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeaponDef {
    /// Weapon identifier.
    pub id: WeaponId,
    /// Human-readable display name.
    pub name: &'static str,
    /// Weapon category.
    pub category: WeaponCategory,
    /// Magazine / clip capacity (`0` for melee/charge-based items).
    pub clip_size: u16,
    /// Maximum reserve ammo capacity.
    pub max_ammo: u16,
    /// Minimum interval between shots in milliseconds.
    pub fire_interval_ms: u32,
    /// Reload animation duration in milliseconds (`0` if non-reloadable).
    pub reload_time_ms: u32,
    /// Equip / draw duration in milliseconds.
    pub draw_time_ms: u32,
    /// Heat threshold where weapon overheats (`0` = weapon cannot overheat).
    pub overheat_threshold: u16,
    /// Heat added per fired shot.
    pub heat_per_shot: u16,
    /// Heat dissipated per second when not firing.
    pub cool_rate_per_sec: f32,
    /// Base bullet spread in W:ET aim spread units.
    pub base_spread: f32,
    /// Upward pitch recoil kick per shot in degrees.
    pub recoil_pitch_deg: f32,
    /// Horizontal yaw recoil kick amplitude per shot in degrees.
    pub recoil_yaw_deg: f32,
    /// Nominal base damage per hit/projectile.
    pub damage: u16,
    /// Scoped FOV in degrees (`Some(fov)` for scoped rifles/binoculars).
    pub scoped_fov_deg: Option<f32>,
    /// First-person viewmodel MD3 path.
    pub viewmodel_path: &'static str,
    /// Third-person worldmodel MD3 path.
    pub worldmodel_path: &'static str,
    /// Primary fire sound path.
    pub fire_sound_path: &'static str,
    /// Reload sound path.
    pub reload_sound_path: &'static str,
    /// Overheat hiss sound path, if applicable.
    pub overheat_sound_path: Option<&'static str>,
    /// Whether using this weapon consumes the class power/charge bar.
    pub uses_charge_bar: bool,
}

impl WeaponDef {
    /// Returns `true` if this weapon tracks barrel heat and can overheat.
    #[must_use]
    pub const fn can_overheat(&self) -> bool {
        self.overheat_threshold > 0
    }
}

macro_rules! def_weapon {
    (
        $const_name:ident,
        id: $id:expr,
        name: $name:expr,
        cat: $cat:expr,
        clip: $clip:expr,
        max_ammo: $max_ammo:expr,
        fire_ms: $fire_ms:expr,
        reload_ms: $reload_ms:expr,
        draw_ms: $draw_ms:expr,
        overheat: ($oh_thresh:expr, $oh_shot:expr, $oh_cool:expr),
        spread: $spread:expr,
        recoil: ($r_pitch:expr, $r_yaw:expr),
        dmg: $dmg:expr,
        scope: $scope:expr,
        vmodel: $vmodel:expr,
        wmodel: $wmodel:expr,
        fire_snd: $fire_snd:expr,
        reload_snd: $reload_snd:expr,
        overheat_snd: $oh_snd:expr,
        charge: $charge:expr $(,)?
    ) => {
        const $const_name: WeaponDef = WeaponDef {
            id: $id,
            name: $name,
            category: $cat,
            clip_size: $clip,
            max_ammo: $max_ammo,
            fire_interval_ms: $fire_ms,
            reload_time_ms: $reload_ms,
            draw_time_ms: $draw_ms,
            overheat_threshold: $oh_thresh,
            heat_per_shot: $oh_shot,
            cool_rate_per_sec: $oh_cool,
            base_spread: $spread,
            recoil_pitch_deg: $r_pitch,
            recoil_yaw_deg: $r_yaw,
            damage: $dmg,
            scoped_fov_deg: $scope,
            viewmodel_path: $vmodel,
            worldmodel_path: $wmodel,
            fire_sound_path: $fire_snd,
            reload_sound_path: $reload_snd,
            overheat_sound_path: $oh_snd,
            uses_charge_bar: $charge,
        };
    };
}

def_weapon!(DEF_SMOKETRAIL, id: WeaponId::SmokeTrail, name: "Smoke Trail", cat: WeaponCategory::None, clip: 0, max_ammo: 0, fire_ms: 0, reload_ms: 0, draw_ms: 0, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.0, 0.0), dmg: 0, scope: None, vmodel: "", wmodel: "", fire_snd: "", reload_snd: "", overheat_snd: None, charge: false);
def_weapon!(DEF_MAPMORTAR, id: WeaponId::MapMortar, name: "Map Mortar", cat: WeaponCategory::None, clip: 0, max_ammo: 0, fire_ms: 0, reload_ms: 0, draw_ms: 0, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.0, 0.0), dmg: 0, scope: None, vmodel: "", wmodel: "", fire_snd: "sound/weapons/mortar/mortar_fire.wav", reload_snd: "", overheat_snd: None, charge: false);
def_weapon!(DEF_VERYBIGEXPLOSION, id: WeaponId::VeryBigExplosion, name: "Very Big Explosion", cat: WeaponCategory::None, clip: 0, max_ammo: 0, fire_ms: 0, reload_ms: 0, draw_ms: 0, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.0, 0.0), dmg: 0, scope: None, vmodel: "", wmodel: "", fire_snd: "", reload_snd: "", overheat_snd: None, charge: false);
def_weapon!(DEF_DUMMY_MG42, id: WeaponId::DummyMg42, name: "Mounted MG42 Heat", cat: WeaponCategory::None, clip: 0, max_ammo: 0, fire_ms: 0, reload_ms: 0, draw_ms: 0, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.0, 0.0), dmg: 0, scope: None, vmodel: "", wmodel: "", fire_snd: "", reload_snd: "", overheat_snd: None, charge: false);
def_weapon!(DEF_AIRSTRIKE, id: WeaponId::Airstrike, name: "Airstrike", cat: WeaponCategory::Explosive, clip: 0, max_ammo: 0, fire_ms: 0, reload_ms: 0, draw_ms: 0, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.0, 0.0), dmg: 400, scope: None, vmodel: "", wmodel: "", fire_snd: "", reload_snd: "", overheat_snd: None, charge: false);
def_weapon!(DEF_KNIFE_KABAR, id: WeaponId::KnifeKabar, name: "Ka-Bar Knife", cat: WeaponCategory::Melee, clip: 0, max_ammo: 0, fire_ms: 400, reload_ms: 0, draw_ms: 250, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.4, 0.2), dmg: 10, scope: None, vmodel: "models/multiplayer/knife/v_knife.md3", wmodel: "models/weapons2/knife_kbar/knife.md3", fire_snd: "sound/weapons/knife/knife_slash1.wav", reload_snd: "", overheat_snd: None, charge: false);
def_weapon!(DEF_MOBILE_BROWNING, id: WeaponId::MobileBrowning, name: "Mobile Browning", cat: WeaponCategory::Heavy, clip: 150, max_ammo: 300, fire_ms: 60, reload_ms: 3500, draw_ms: 800, overheat: (1500, 60, 400.0), spread: 2500.0, recoil: (2.2, 1.4), dmg: 18, scope: None, vmodel: "models/weapons2/browning/v_brown30cal.md3", wmodel: "models/weapons2/browning/brown30cal_3rd.md3", fire_snd: "sound/weapons/browning/browning_fire.wav", reload_snd: "sound/weapons/mg42/mg42_reload.wav", overheat_snd: Some("sound/weapons/browning/browning_heat.wav"), charge: false);
def_weapon!(DEF_MOBILE_BROWNING_SET, id: WeaponId::MobileBrowningSet, name: "Mobile Browning (Bipod)", cat: WeaponCategory::Heavy, clip: 150, max_ammo: 300, fire_ms: 60, reload_ms: 3500, draw_ms: 400, overheat: (1500, 60, 400.0), spread: 400.0, recoil: (0.45, 0.25), dmg: 18, scope: None, vmodel: "models/weapons2/browning/v_brown30cal.md3", wmodel: "models/weapons2/browning/brown30cal_3rd.md3", fire_snd: "sound/weapons/browning/browning_fire.wav", reload_snd: "sound/weapons/mg42/mg42_reload.wav", overheat_snd: Some("sound/weapons/browning/browning_heat.wav"), charge: false);
def_weapon!(DEF_MORTAR2, id: WeaponId::Mortar2, name: "Granatwerfer", cat: WeaponCategory::Heavy, clip: 1, max_ammo: 12, fire_ms: 2500, reload_ms: 0, draw_ms: 800, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.0, 0.0), dmg: 250, scope: None, vmodel: "models/multiplayer/mortar/v_mortar_ax.md3", wmodel: "models/multiplayer/mortar/mortar_3rda_ax.md3", fire_snd: "", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_MORTAR2_SET, id: WeaponId::Mortar2Set, name: "Granatwerfer (Deployed)", cat: WeaponCategory::Heavy, clip: 1, max_ammo: 12, fire_ms: 2500, reload_ms: 0, draw_ms: 400, overheat: (0, 0, 0.0), spread: 50.0, recoil: (3.0, 0.2), dmg: 250, scope: None, vmodel: "models/multiplayer/mortar/v_mortar_ax.md3", wmodel: "models/multiplayer/mortar/mortar_3rd_ax.md3", fire_snd: "", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_BAZOOKA, id: WeaponId::Bazooka, name: "Bazooka", cat: WeaponCategory::Heavy, clip: 1, max_ammo: 4, fire_ms: 2000, reload_ms: 2000, draw_ms: 750, overheat: (0, 0, 0.0), spread: 0.0, recoil: (4.5, 0.6), dmg: 400, scope: None, vmodel: "models/weapons2/bazooka/v_bazooka.md3", wmodel: "models/weapons2/bazooka/bazooka_3rd.md3", fire_snd: "sound/weapons/rocket/rocket_fire.wav", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_MP34, id: WeaponId::Mp34, name: "MP 34", cat: WeaponCategory::Smg, clip: 30, max_ammo: 90, fire_ms: 112, reload_ms: 2600, draw_ms: 450, overheat: (0, 0, 0.0), spread: 400.0, recoil: (0.85, 0.35), dmg: 14, scope: None, vmodel: "models/weapons2/mp34/v_mp34.md3", wmodel: "models/weapons2/mp34/mp34_3rd.md3", fire_snd: "sound/weapons/mp34/mp34_fire.wav", reload_snd: "sound/weapons/sten/sten_reload.wav", overheat_snd: Some("sound/weapons/sten/sten_heat.wav"), charge: false);
def_weapon!(DEF_NONE, id: WeaponId::None, name: "None", cat: WeaponCategory::None, clip: 0, max_ammo: 0, fire_ms: 0, reload_ms: 0, draw_ms: 0, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.0, 0.0), dmg: 0, scope: None, vmodel: "", wmodel: "", fire_snd: "", reload_snd: "", overheat_snd: None, charge: false);
def_weapon!(DEF_KNIFE, id: WeaponId::Knife, name: "Knife", cat: WeaponCategory::Melee, clip: 0, max_ammo: 0, fire_ms: 400, reload_ms: 0, draw_ms: 250, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.4, 0.2), dmg: 10, scope: None, vmodel: "models/multiplayer/knife/v_knife.md3", wmodel: "models/multiplayer/knife/knife.md3", fire_snd: "sound/weapons/knife/knife_slash1.wav", reload_snd: "", overheat_snd: None, charge: false);
def_weapon!(DEF_LUGER, id: WeaponId::Luger, name: "Luger 9mm", cat: WeaponCategory::Pistol, clip: 8, max_ammo: 24, fire_ms: 175, reload_ms: 1500, draw_ms: 350, overheat: (0, 0, 0.0), spread: 600.0, recoil: (1.2, 0.3), dmg: 18, scope: None, vmodel: "models/weapons2/luger/v_luger.mdc", wmodel: "models/weapons2/luger/ss_luger.mdc", fire_snd: "sound/weapons/luger/luger_fire.wav", reload_snd: "sound/weapons/luger/luger_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_SILENCED_LUGER, id: WeaponId::SilencedLuger, name: "Silenced Luger", cat: WeaponCategory::Pistol, clip: 8, max_ammo: 24, fire_ms: 175, reload_ms: 1500, draw_ms: 350, overheat: (0, 0, 0.0), spread: 600.0, recoil: (1.0, 0.25), dmg: 18, scope: None, vmodel: "models/weapons2/silencer/v_silencer.md3", wmodel: "models/weapons2/silencer/silencer.md3", fire_snd: "sound/weapons/luger/luger_silence.wav", reload_snd: "sound/weapons/luger/luger_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_COLT, id: WeaponId::Colt, name: "Colt .45", cat: WeaponCategory::Pistol, clip: 8, max_ammo: 24, fire_ms: 175, reload_ms: 1500, draw_ms: 350, overheat: (0, 0, 0.0), spread: 600.0, recoil: (1.2, 0.3), dmg: 18, scope: None, vmodel: "models/weapons2/colt/v_colt.mdc", wmodel: "models/weapons2/colt/ss_colt.mdc", fire_snd: "sound/weapons/colt/colt_fire.wav", reload_snd: "sound/weapons/colt/colt_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_SILENCED_COLT, id: WeaponId::SilencedColt, name: "Silenced Colt", cat: WeaponCategory::Pistol, clip: 8, max_ammo: 24, fire_ms: 175, reload_ms: 1500, draw_ms: 350, overheat: (0, 0, 0.0), spread: 600.0, recoil: (1.0, 0.25), dmg: 18, scope: None, vmodel: "models/multiplayer/silencedcolt/v_silencedcolt.md3", wmodel: "models/weapons2/colt/silenced.md3", fire_snd: "sound/weapons/colt/colt_silence.wav", reload_snd: "sound/weapons/colt/colt_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_AKIMBO_COLT, id: WeaponId::AkimboColt, name: "Akimbo Colts", cat: WeaponCategory::Pistol, clip: 16, max_ammo: 48, fire_ms: 120, reload_ms: 2100, draw_ms: 400, overheat: (0, 0, 0.0), spread: 650.0, recoil: (1.1, 0.35), dmg: 18, scope: None, vmodel: "models/weapons2/akimbo_colt/v_akimbo_colt.md3", wmodel: "models/weapons2/colt/ss_colt.mdc", fire_snd: "sound/weapons/colt/colt_fire.wav", reload_snd: "sound/weapons/colt/colt_reload_akimbo.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_AKIMBO_LUGER, id: WeaponId::AkimboLuger, name: "Akimbo Lugers", cat: WeaponCategory::Pistol, clip: 16, max_ammo: 48, fire_ms: 120, reload_ms: 2100, draw_ms: 400, overheat: (0, 0, 0.0), spread: 650.0, recoil: (1.1, 0.35), dmg: 18, scope: None, vmodel: "models/weapons2/akimbo_luger/v_akimbo_luger.md3", wmodel: "models/weapons2/luger/ss_luger.mdc", fire_snd: "sound/weapons/luger/luger_fire.wav", reload_snd: "sound/weapons/luger/luger_reload_akimbo.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_AKIMBO_SILENCED_COLT, id: WeaponId::AkimboSilencedColt, name: "Akimbo Silenced Colts", cat: WeaponCategory::Pistol, clip: 16, max_ammo: 48, fire_ms: 120, reload_ms: 2100, draw_ms: 400, overheat: (0, 0, 0.0), spread: 650.0, recoil: (1.0, 0.3), dmg: 18, scope: None, vmodel: "models/weapons2/akimbo_colt/v_akimbo_colt.md3", wmodel: "models/weapons2/colt/silenced.md3", fire_snd: "sound/weapons/colt/colt_silence.wav", reload_snd: "sound/weapons/colt/colt_reload_akimbo.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_AKIMBO_SILENCED_LUGER, id: WeaponId::AkimboSilencedLuger, name: "Akimbo Silenced Lugers", cat: WeaponCategory::Pistol, clip: 16, max_ammo: 48, fire_ms: 120, reload_ms: 2100, draw_ms: 400, overheat: (0, 0, 0.0), spread: 650.0, recoil: (1.0, 0.3), dmg: 18, scope: None, vmodel: "models/weapons2/akimbo_luger/v_akimbo_luger.md3", wmodel: "models/weapons2/silencer/silencer.md3", fire_snd: "sound/weapons/luger/luger_silence.wav", reload_snd: "sound/weapons/luger/luger_reload_akimbo.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_MP40, id: WeaponId::Mp40, name: "MP 40", cat: WeaponCategory::Smg, clip: 32, max_ammo: 96, fire_ms: 112, reload_ms: 2400, draw_ms: 450, overheat: (0, 0, 0.0), spread: 400.0, recoil: (0.85, 0.35), dmg: 18, scope: None, vmodel: "models/weapons2/mp40/v_mp40.md3", wmodel: "models/weapons2/mp40/ss_mp40.md3", fire_snd: "sound/weapons/mp40/mp40_fire.wav", reload_snd: "sound/weapons/mp40/mp40_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_THOMPSON, id: WeaponId::Thompson, name: "Thompson", cat: WeaponCategory::Smg, clip: 30, max_ammo: 90, fire_ms: 112, reload_ms: 2400, draw_ms: 450, overheat: (0, 0, 0.0), spread: 400.0, recoil: (0.85, 0.35), dmg: 18, scope: None, vmodel: "models/weapons2/thompson/v_thompson.md3", wmodel: "models/weapons2/thompson/thompson.mdc", fire_snd: "sound/weapons/thompson/thompson_fire.wav", reload_snd: "sound/weapons/thompson/thompson_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_STEN, id: WeaponId::Sten, name: "Sten Mk II", cat: WeaponCategory::Smg, clip: 32, max_ammo: 96, fire_ms: 112, reload_ms: 2600, draw_ms: 450, overheat: (700, 50, 200.0), spread: 200.0, recoil: (0.65, 0.25), dmg: 14, scope: None, vmodel: "models/weapons2/sten/v_sten.md3", wmodel: "models/weapons2/sten/ss_sten.mdc", fire_snd: "sound/weapons/sten/sten_fire.wav", reload_snd: "sound/weapons/sten/sten_reload.wav", overheat_snd: Some("sound/weapons/sten/sten_heat.wav"), charge: false);
def_weapon!(DEF_FG42, id: WeaponId::Fg42, name: "FG 42 Paratroop Rifle", cat: WeaponCategory::Rifle, clip: 20, max_ammo: 40, fire_ms: 100, reload_ms: 2100, draw_ms: 500, overheat: (0, 0, 0.0), spread: 500.0, recoil: (1.0, 0.4), dmg: 15, scope: None, vmodel: "models/weapons2/fg42/v_fg42.mdc", wmodel: "models/weapons2/fg42/fg42.md3", fire_snd: "sound/weapons/fg42/fg42_fire.wav", reload_snd: "sound/weapons/fg42/fg42_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_FG42_SCOPE, id: WeaponId::Fg42Scope, name: "FG 42 Scoped", cat: WeaponCategory::ScopedRifle, clip: 20, max_ammo: 40, fire_ms: 400, reload_ms: 2100, draw_ms: 300, overheat: (0, 0, 0.0), spread: 200.0, recoil: (1.8, 0.45), dmg: 30, scope: Some(25.0), vmodel: "models/weapons2/fg42/v_fg42.mdc", wmodel: "models/weapons2/fg42/fg42.md3", fire_snd: "sound/weapons/fg42/fg42_fire.wav", reload_snd: "sound/weapons/fg42/fg42_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_GARAND, id: WeaponId::Garand, name: "M1 Garand", cat: WeaponCategory::Rifle, clip: 10, max_ammo: 20, fire_ms: 250, reload_ms: 2000, draw_ms: 450, overheat: (0, 0, 0.0), spread: 250.0, recoil: (1.5, 0.35), dmg: 34, scope: None, vmodel: "models/multiplayer/m1_garand/v_m1_garand.md3", wmodel: "models/multiplayer/m1_garand/m1_garand_3rd.md3", fire_snd: "sound/weapons/garand/m1_fire_silence.wav", reload_snd: "sound/weapons/garand/m1_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_GARAND_SCOPE, id: WeaponId::GarandScope, name: "M1 Garand Scoped", cat: WeaponCategory::ScopedRifle, clip: 10, max_ammo: 20, fire_ms: 700, reload_ms: 2000, draw_ms: 300, overheat: (0, 0, 0.0), spread: 100.0, recoil: (2.4, 0.4), dmg: 50, scope: Some(16.0), vmodel: "models/multiplayer/m1_garand/v_m1_garand.md3", wmodel: "models/multiplayer/m1_garand/m1_garand_3rd.md3", fire_snd: "sound/weapons/garand/m1_fire_silence.wav", reload_snd: "sound/weapons/garand/m1_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_CARBINE, id: WeaponId::Carbine, name: "M1 Garand (Eng)", cat: WeaponCategory::Rifle, clip: 10, max_ammo: 20, fire_ms: 250, reload_ms: 2000, draw_ms: 450, overheat: (0, 0, 0.0), spread: 250.0, recoil: (1.5, 0.35), dmg: 34, scope: None, vmodel: "models/multiplayer/m1_garand/v_m1_garand.md3", wmodel: "models/multiplayer/m1_garand/m1_garand_gren_pickup.md3", fire_snd: "sound/weapons/garand/m1_fire.wav", reload_snd: "sound/weapons/garand/m1_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_K43, id: WeaponId::K43, name: "K43", cat: WeaponCategory::Rifle, clip: 10, max_ammo: 20, fire_ms: 250, reload_ms: 2000, draw_ms: 450, overheat: (0, 0, 0.0), spread: 250.0, recoil: (1.5, 0.35), dmg: 34, scope: None, vmodel: "models/multiplayer/kar98/v_kar98.md3", wmodel: "models/multiplayer/kar98/kar98_3rd.md3", fire_snd: "sound/weapons/k43/k43_fire_silence.wav", reload_snd: "sound/weapons/k43/k43_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_K43_SCOPE, id: WeaponId::K43Scope, name: "K43 Scoped", cat: WeaponCategory::ScopedRifle, clip: 10, max_ammo: 20, fire_ms: 700, reload_ms: 2000, draw_ms: 300, overheat: (0, 0, 0.0), spread: 100.0, recoil: (2.4, 0.4), dmg: 50, scope: Some(16.0), vmodel: "models/multiplayer/kar98/v_kar98.md3", wmodel: "models/multiplayer/kar98/kar98_3rd.md3", fire_snd: "sound/weapons/k43/k43_fire_silence.wav", reload_snd: "sound/weapons/k43/k43_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_KAR98, id: WeaponId::Kar98, name: "Kar98k", cat: WeaponCategory::Rifle, clip: 10, max_ammo: 20, fire_ms: 250, reload_ms: 2000, draw_ms: 450, overheat: (0, 0, 0.0), spread: 250.0, recoil: (1.5, 0.35), dmg: 34, scope: None, vmodel: "models/multiplayer/kar98/v_kar98.md3", wmodel: "models/multiplayer/kar98/kar98_gren_pickup.md3", fire_snd: "sound/weapons/k43/k43_fire.wav", reload_snd: "sound/weapons/k43/k43_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_GPG40, id: WeaponId::Gpg40, name: "GPG40 Rifle Grenade", cat: WeaponCategory::Explosive, clip: 1, max_ammo: 4, fire_ms: 1000, reload_ms: 2200, draw_ms: 500, overheat: (0, 0, 0.0), spread: 100.0, recoil: (3.2, 0.5), dmg: 250, scope: None, vmodel: "models/multiplayer/kar98/v_kar98.md3", wmodel: "models/multiplayer/kar98/kar98_3rd.md3", fire_snd: "sound/weapons/k43/k43_fire_grenade.wav", reload_snd: "sound/weapons/k43/k43_reload_grenade.wav", overheat_snd: None, charge: true);
def_weapon!(DEF_M7, id: WeaponId::M7, name: "M7 Rifle Grenade", cat: WeaponCategory::Explosive, clip: 1, max_ammo: 4, fire_ms: 1000, reload_ms: 2200, draw_ms: 500, overheat: (0, 0, 0.0), spread: 100.0, recoil: (3.2, 0.5), dmg: 250, scope: None, vmodel: "models/multiplayer/m1_garand/v_m1_garand.md3", wmodel: "models/multiplayer/m1_garand/m1_garand_3rd.md3", fire_snd: "sound/weapons/garand/m1_fire_grenade.wav", reload_snd: "sound/weapons/garand/m1_reload_grenade.wav", overheat_snd: None, charge: true);
def_weapon!(DEF_PANZERFAUST, id: WeaponId::Panzerfaust, name: "Panzerfaust", cat: WeaponCategory::Heavy, clip: 1, max_ammo: 4, fire_ms: 2000, reload_ms: 2000, draw_ms: 750, overheat: (0, 0, 0.0), spread: 0.0, recoil: (4.5, 0.6), dmg: 400, scope: None, vmodel: "models/weapons2/panzerfaust/v_pf.md3", wmodel: "models/multiplayer/panzerfaust/multi_pf.md3", fire_snd: "sound/weapons/rocket/rocket_fire.wav", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_FLAMETHROWER, id: WeaponId::Flamethrower, name: "Flamethrower", cat: WeaponCategory::Heavy, clip: 200, max_ammo: 200, fire_ms: 50, reload_ms: 0, draw_ms: 700, overheat: (0, 0, 0.0), spread: 300.0, recoil: (0.2, 0.15), dmg: 5, scope: None, vmodel: "models/weapons2/flamethrower/v_flamethrower.md3", wmodel: "models/weapons2/flamethrower/ss_flamethrower.mdc", fire_snd: "", reload_snd: "", overheat_snd: None, charge: false);
def_weapon!(DEF_MOBILE_MG42, id: WeaponId::MobileMg42, name: "Mobile MG42", cat: WeaponCategory::Heavy, clip: 150, max_ammo: 300, fire_ms: 60, reload_ms: 3500, draw_ms: 800, overheat: (1500, 60, 400.0), spread: 2500.0, recoil: (2.2, 1.4), dmg: 18, scope: None, vmodel: "models/multiplayer/mg42/v_mg42.md3", wmodel: "models/multiplayer/mg42/mg42_3rd.md3", fire_snd: "sound/weapons/mg42/mg42_fire.wav", reload_snd: "sound/weapons/mg42/mg42_reload.wav", overheat_snd: Some("sound/weapons/mg42/mg42_heat.wav"), charge: false);
def_weapon!(DEF_MOBILE_MG42_SET, id: WeaponId::MobileMg42Set, name: "Mobile MG42 (Bipod)", cat: WeaponCategory::Heavy, clip: 150, max_ammo: 300, fire_ms: 60, reload_ms: 3500, draw_ms: 400, overheat: (1500, 60, 400.0), spread: 400.0, recoil: (0.45, 0.25), dmg: 18, scope: None, vmodel: "models/multiplayer/mg42/v_mg42.md3", wmodel: "models/multiplayer/mg42/mg42_3rd.md3", fire_snd: "sound/weapons/mg42/mg42_fire.wav", reload_snd: "sound/weapons/mg42/mg42_reload.wav", overheat_snd: Some("sound/weapons/mg42/mg42_heat.wav"), charge: false);
def_weapon!(DEF_MORTAR, id: WeaponId::Mortar, name: "Mortar", cat: WeaponCategory::Heavy, clip: 1, max_ammo: 12, fire_ms: 2500, reload_ms: 0, draw_ms: 800, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.0, 0.0), dmg: 250, scope: None, vmodel: "models/multiplayer/mortar/v_mortar.md3", wmodel: "models/multiplayer/mortar/mortar_3rda.md3", fire_snd: "", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_MORTAR_SET, id: WeaponId::MortarSet, name: "Mortar (Deployed)", cat: WeaponCategory::Heavy, clip: 1, max_ammo: 12, fire_ms: 2500, reload_ms: 0, draw_ms: 400, overheat: (0, 0, 0.0), spread: 50.0, recoil: (3.0, 0.2), dmg: 250, scope: None, vmodel: "models/multiplayer/mortar/v_mortar.md3", wmodel: "models/multiplayer/mortar/mortar_3rd.md3", fire_snd: "", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_SYRINGE, id: WeaponId::MedicSyringe, name: "Syringe", cat: WeaponCategory::Tool, clip: 1, max_ammo: 10, fire_ms: 900, reload_ms: 0, draw_ms: 300, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.3, 0.0), dmg: 0, scope: None, vmodel: "models/multiplayer/syringe/v_syringe.md3", wmodel: "models/multiplayer/syringe/syringe.md3", fire_snd: "", reload_snd: "", overheat_snd: None, charge: false);
def_weapon!(DEF_MEDPACK, id: WeaponId::Medpack, name: "Medpack", cat: WeaponCategory::Supply, clip: 0, max_ammo: 0, fire_ms: 500, reload_ms: 0, draw_ms: 250, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.2, 0.0), dmg: 0, scope: None, vmodel: "models/multiplayer/medpack/v_medpack.md3", wmodel: "models/multiplayer/medpack/medpack.md3", fire_snd: "sound/misc/bag_toss.wav", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_AMMO_PACK, id: WeaponId::AmmoPack, name: "Ammo Pack", cat: WeaponCategory::Supply, clip: 0, max_ammo: 0, fire_ms: 500, reload_ms: 0, draw_ms: 250, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.2, 0.0), dmg: 0, scope: None, vmodel: "models/multiplayer/ammopack/v_ammopack.md3", wmodel: "models/multiplayer/ammopack/ammopack.md3", fire_snd: "sound/misc/bag_toss.wav", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_PLIERS, id: WeaponId::Pliers, name: "Pliers", cat: WeaponCategory::Tool, clip: 0, max_ammo: 0, fire_ms: 200, reload_ms: 0, draw_ms: 250, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.15, 0.0), dmg: 0, scope: None, vmodel: "models/multiplayer/pliers/v_pliers.md3", wmodel: "models/multiplayer/pliers/pliers.md3", fire_snd: "", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_DYNAMITE, id: WeaponId::Dynamite, name: "Dynamite", cat: WeaponCategory::Explosive, clip: 0, max_ammo: 0, fire_ms: 800, reload_ms: 0, draw_ms: 350, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.3, 0.0), dmg: 400, scope: None, vmodel: "models/weapons2/dynamite/v_dynamite.md3", wmodel: "models/multiplayer/dynamite/dynamite_3rd.md3", fire_snd: "", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_LANDMINE, id: WeaponId::Landmine, name: "Landmine", cat: WeaponCategory::Explosive, clip: 0, max_ammo: 0, fire_ms: 800, reload_ms: 0, draw_ms: 350, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.2, 0.0), dmg: 250, scope: None, vmodel: "models/multiplayer/landmine/v_landmine.md3", wmodel: "models/multiplayer/landmine/landmine.md3", fire_snd: "", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_SATCHEL, id: WeaponId::Satchel, name: "Satchel Charge", cat: WeaponCategory::Explosive, clip: 1, max_ammo: 1, fire_ms: 600, reload_ms: 0, draw_ms: 350, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.3, 0.0), dmg: 250, scope: None, vmodel: "models/multiplayer/satchel/v_satchel.md3", wmodel: "models/multiplayer/satchel/satchel.md3", fire_snd: "", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_SATCHEL_DET, id: WeaponId::SatchelDet, name: "Satchel Detonator", cat: WeaponCategory::Tool, clip: 0, max_ammo: 0, fire_ms: 500, reload_ms: 0, draw_ms: 250, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.1, 0.0), dmg: 0, scope: None, vmodel: "models/multiplayer/satchel/v_satchel.md3", wmodel: "models/multiplayer/satchel/radio.md3", fire_snd: "", reload_snd: "", overheat_snd: None, charge: false);
def_weapon!(DEF_SMOKE_MARKER, id: WeaponId::SmokeMarker, name: "Airstrike Marker", cat: WeaponCategory::Supply, clip: 0, max_ammo: 0, fire_ms: 800, reload_ms: 0, draw_ms: 300, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.3, 0.0), dmg: 0, scope: None, vmodel: "models/multiplayer/smokegrenade/v_smokegrenade.md3", wmodel: "models/multiplayer/smokegrenade/smokegrenade.md3", fire_snd: "", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_SMOKE_GRENADE, id: WeaponId::SmokeGrenade, name: "Smoke Grenade", cat: WeaponCategory::Supply, clip: 0, max_ammo: 0, fire_ms: 800, reload_ms: 0, draw_ms: 300, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.3, 0.0), dmg: 0, scope: None, vmodel: "models/multiplayer/smokebomb/v_smokebomb.md3", wmodel: "models/multiplayer/smokebomb/smokebomb.md3", fire_snd: "", reload_snd: "", overheat_snd: Some("sound/weapons/grenade/gren_smoke.wav"), charge: true);
def_weapon!(DEF_BINOCULARS, id: WeaponId::Binoculars, name: "Binoculars", cat: WeaponCategory::Optics, clip: 0, max_ammo: 0, fire_ms: 500, reload_ms: 0, draw_ms: 250, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.0, 0.0), dmg: 0, scope: Some(20.0), vmodel: "models/multiplayer/binocs/v_binocs.md3", wmodel: "models/multiplayer/binocs/binocs.md3", fire_snd: "", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_ARTILLERY, id: WeaponId::Artillery, name: "Artillery", cat: WeaponCategory::Explosive, clip: 0, max_ammo: 0, fire_ms: 1000, reload_ms: 0, draw_ms: 0, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.0, 0.0), dmg: 300, scope: None, vmodel: "", wmodel: "", fire_snd: "", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_GRENADE_AXIS, id: WeaponId::GrenadeLauncher, name: "Axis Grenade", cat: WeaponCategory::Explosive, clip: 1, max_ammo: 4, fire_ms: 800, reload_ms: 0, draw_ms: 300, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.4, 0.0), dmg: 250, scope: None, vmodel: "models/weapons2/grenade/v_grenade.md3", wmodel: "models/weapons2/grenade/ss_grenade.md3", fire_snd: "sound/weapons/grenade/gren_throw.wav", reload_snd: "", overheat_snd: None, charge: false);
def_weapon!(DEF_GRENADE_ALLIES, id: WeaponId::GrenadePineapple, name: "Allied Grenade", cat: WeaponCategory::Explosive, clip: 1, max_ammo: 4, fire_ms: 800, reload_ms: 0, draw_ms: 300, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.4, 0.0), dmg: 250, scope: None, vmodel: "models/weapons2/grenade/v_pineapple.md3", wmodel: "models/weapons2/grenade/ss_pineapple.md3", fire_snd: "sound/weapons/grenade/gren_throw.wav", reload_snd: "", overheat_snd: None, charge: false);
def_weapon!(DEF_ADRENALINE, id: WeaponId::Adrenaline, name: "Adrenaline", cat: WeaponCategory::Tool, clip: 1, max_ammo: 1, fire_ms: 1000, reload_ms: 0, draw_ms: 250, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.2, 0.0), dmg: 0, scope: None, vmodel: "models/multiplayer/adrenaline/v_adrenaline.md3", wmodel: "models/multiplayer/adrenaline/adrenaline.md3", fire_snd: "", reload_snd: "", overheat_snd: None, charge: true);

/// Look up the static [`WeaponDef`] for any [`WeaponId`].
#[must_use]
pub const fn weapon_def(id: WeaponId) -> &'static WeaponDef {
    match id {
        WeaponId::None => &DEF_NONE,
        WeaponId::Knife => &DEF_KNIFE,
        WeaponId::Luger => &DEF_LUGER,
        WeaponId::Mp40 => &DEF_MP40,
        WeaponId::GrenadeLauncher => &DEF_GRENADE_AXIS,
        WeaponId::Panzerfaust => &DEF_PANZERFAUST,
        WeaponId::Flamethrower => &DEF_FLAMETHROWER,
        WeaponId::Colt => &DEF_COLT,
        WeaponId::Thompson => &DEF_THOMPSON,
        WeaponId::GrenadePineapple => &DEF_GRENADE_ALLIES,
        WeaponId::Sten => &DEF_STEN,
        WeaponId::MedicSyringe => &DEF_SYRINGE,
        WeaponId::AmmoPack => &DEF_AMMO_PACK,
        WeaponId::Artillery => &DEF_ARTILLERY,
        WeaponId::SilencedLuger => &DEF_SILENCED_LUGER,
        WeaponId::Dynamite => &DEF_DYNAMITE,
        WeaponId::Medpack => &DEF_MEDPACK,
        WeaponId::Binoculars => &DEF_BINOCULARS,
        WeaponId::Pliers => &DEF_PLIERS,
        WeaponId::SmokeMarker => &DEF_SMOKE_MARKER,
        WeaponId::Kar98 => &DEF_KAR98,
        WeaponId::Carbine => &DEF_CARBINE,
        WeaponId::Garand => &DEF_GARAND,
        WeaponId::Landmine => &DEF_LANDMINE,
        WeaponId::Satchel => &DEF_SATCHEL,
        WeaponId::SatchelDet => &DEF_SATCHEL_DET,
        WeaponId::SmokeGrenade => &DEF_SMOKE_GRENADE,
        WeaponId::MobileMg42 => &DEF_MOBILE_MG42,
        WeaponId::K43 => &DEF_K43,
        WeaponId::Fg42 => &DEF_FG42,
        WeaponId::Mortar => &DEF_MORTAR,
        WeaponId::AkimboColt => &DEF_AKIMBO_COLT,
        WeaponId::AkimboLuger => &DEF_AKIMBO_LUGER,
        WeaponId::Gpg40 => &DEF_GPG40,
        WeaponId::M7 => &DEF_M7,
        WeaponId::SilencedColt => &DEF_SILENCED_COLT,
        WeaponId::GarandScope => &DEF_GARAND_SCOPE,
        WeaponId::K43Scope => &DEF_K43_SCOPE,
        WeaponId::Fg42Scope => &DEF_FG42_SCOPE,
        WeaponId::MortarSet => &DEF_MORTAR_SET,
        WeaponId::Adrenaline => &DEF_ADRENALINE,
        WeaponId::AkimboSilencedColt => &DEF_AKIMBO_SILENCED_COLT,
        WeaponId::AkimboSilencedLuger => &DEF_AKIMBO_SILENCED_LUGER,
        WeaponId::MobileMg42Set => &DEF_MOBILE_MG42_SET,
        WeaponId::SmokeTrail => &DEF_SMOKETRAIL,
        WeaponId::MapMortar => &DEF_MAPMORTAR,
        WeaponId::VeryBigExplosion => &DEF_VERYBIGEXPLOSION,
        WeaponId::DummyMg42 => &DEF_DUMMY_MG42,
        WeaponId::KnifeKabar => &DEF_KNIFE_KABAR,
        WeaponId::MobileBrowning => &DEF_MOBILE_BROWNING,
        WeaponId::MobileBrowningSet => &DEF_MOBILE_BROWNING_SET,
        WeaponId::Mortar2 => &DEF_MORTAR2,
        WeaponId::Mortar2Set => &DEF_MORTAR2_SET,
        WeaponId::Bazooka => &DEF_BAZOOKA,
        WeaponId::Mp34 => &DEF_MP34,
        WeaponId::Airstrike => &DEF_AIRSTRIKE,
    }
}

/// Whether the optics of `weapon` are in use: scoped rifles always, binoculars only while the
/// server reports `EF_ZOOMING` (`+zoom` held).
#[must_use]
pub fn optics_active(weapon: WeaponId, e_flags: i32) -> bool {
    if weapon == WeaponId::Binoculars {
        return EntityFlags::from_bits_truncate(e_flags as u32).contains(EntityFlags::ZOOMING);
    }
    weapon.is_scoped()
}

#[cfg(test)]
mod tests;
