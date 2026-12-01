//! Complete Wolfenstein: Enemy Territory weapon catalog (`WeaponId`, `WeaponDef`) and
//! first-person viewmodel animation/recoil/spread state (`ViewModelState`) for Issue #26.

use std::collections::BTreeMap;

pub use etgold_models::{MAX_WEAPON_SOUNDS, SoundSurface, W_MAX_SND_SURF};
use etgold_models::{WeaponFile, WeaponParseDiagnostic};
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
    PmoveWorld, STAT_AIRLEFT, STAT_HEALTH, TEAM_SPECTATOR, owns_weapon, weapon_entry,
};
use glam::{Vec2, Vec3};
use serde::{Deserialize, Serialize};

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

/// First-person viewmodel animation state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WeaponAnimState {
    /// Weapon ready at hip/aim pose.
    #[default]
    Idle,
    /// Weapon being drawn after switch.
    Raising,
    /// Weapon being lowered before switch.
    Dropping,
    /// Active firing cycle.
    Firing,
}

/// Wraps an angle difference to the shortest signed turn in `[-180, 180)` degrees.
#[must_use]
fn shortest_angle_delta(delta_deg: f32) -> f32 {
    if !delta_deg.is_finite() {
        return 0.0;
    }
    (delta_deg + 180.0).rem_euclid(360.0) - 180.0
}

/// Client-side first-person weapon viewmodel dynamics: bob, sway, recoil kick spring, draw dip,
/// scoped FOV, and crosshair spread radius.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewModelState {
    /// Currently equipped weapon (`WeaponId::None` when unarmed).
    pub active_weapon: WeaponId,
    /// Current viewmodel animation FSM state.
    pub anim_state: WeaponAnimState,
    /// Walk bob phase in radians.
    pub bob_phase: f32,
    /// View-space positional bob offset.
    pub bob_offset: Vec3,
    /// View-space angular sway `[pitch, yaw, roll]` in degrees.
    pub sway_angles: Vec3,
    /// Spring-simulated recoil positional kickback in view space.
    pub recoil_offset: Vec3,
    /// Velocity of the recoil positional spring.
    pub recoil_velocity: Vec3,
    /// Spring-simulated recoil pitch/yaw kick in degrees.
    pub recoil_angles: Vec3,
    /// Remaining draw/raise timer in milliseconds (`0` when ready).
    pub draw_timer_ms: i32,
    /// Total draw duration in milliseconds.
    pub draw_duration_ms: i32,
    /// Remaining fire cooldown in milliseconds.
    pub fire_cooldown_ms: i32,
    /// `true` when scoped rifle or binoculars zoom is active.
    pub is_scoped: bool,
    /// Effective camera horizontal FOV in degrees.
    pub current_fov_deg: f32,
    /// Computed crosshair spread radius in virtual HUD pixels.
    pub crosshair_spread_radius: f32,
    /// Alternating sign for horizontal yaw recoil kick.
    recoil_side_sign: f32,
}

impl Default for ViewModelState {
    fn default() -> Self {
        Self::new(WeaponId::None, 90.0)
    }
}

impl ViewModelState {
    /// Construct a new [`ViewModelState`] for `weapon` at `base_fov_deg`.
    #[must_use]
    pub fn new(weapon: WeaponId, base_fov_deg: f32) -> Self {
        let def = weapon.def();
        Self {
            active_weapon: weapon,
            anim_state: WeaponAnimState::Idle,
            bob_phase: 0.0,
            bob_offset: Vec3::ZERO,
            sway_angles: Vec3::ZERO,
            recoil_offset: Vec3::ZERO,
            recoil_velocity: Vec3::ZERO,
            recoil_angles: Vec3::ZERO,
            draw_timer_ms: 0,
            draw_duration_ms: def.draw_time_ms as i32,
            fire_cooldown_ms: 0,
            is_scoped: optics_active(weapon, 0),
            current_fov_deg: if optics_active(weapon, 0) {
                def.scoped_fov_deg.unwrap_or(base_fov_deg)
            } else {
                base_fov_deg
            },
            crosshair_spread_radius: 4.0,
            recoil_side_sign: 1.0,
        }
    }

    /// Trigger a weapon switch to `new_weapon` (including clearing to [`WeaponId::None`]).
    pub fn on_weapon_switch(&mut self, new_weapon: WeaponId) {
        if new_weapon == self.active_weapon {
            return;
        }
        self.active_weapon = new_weapon;
        self.fire_cooldown_ms = 0;
        if new_weapon == WeaponId::None {
            self.draw_duration_ms = 0;
            self.draw_timer_ms = 0;
            self.bob_offset = Vec3::ZERO;
            self.sway_angles = Vec3::ZERO;
            self.recoil_offset = Vec3::ZERO;
            self.recoil_velocity = Vec3::ZERO;
            self.recoil_angles = Vec3::ZERO;
            self.is_scoped = false;
            self.anim_state = WeaponAnimState::Idle;
            return;
        }
        let def = new_weapon.def();
        self.draw_duration_ms = def.draw_time_ms as i32;
        self.draw_timer_ms = self.draw_duration_ms;
        self.is_scoped = optics_active(new_weapon, 0);
        self.anim_state = if self.draw_timer_ms > 0 {
            WeaponAnimState::Raising
        } else {
            WeaponAnimState::Idle
        };
    }

    /// Apply a firing impulse (recoil kick spring and fire cooldown).
    pub fn on_fire(&mut self) {
        if self.active_weapon == WeaponId::None {
            return;
        }
        let def = self.active_weapon.def();
        self.fire_cooldown_ms = def.fire_interval_ms as i32;
        self.anim_state = WeaponAnimState::Firing;

        // Impulse back along -X (view forward is +X in id Tech 3) and slightly up on +Z.
        self.recoil_velocity.x -= 18.0 + def.recoil_pitch_deg * 4.5;
        self.recoil_velocity.z += def.recoil_pitch_deg * 1.4;
        self.recoil_angles.x = (self.recoil_angles.x - def.recoil_pitch_deg).clamp(-15.0, 15.0);
        self.recoil_angles.y =
            (self.recoil_angles.y + def.recoil_yaw_deg * self.recoil_side_sign).clamp(-10.0, 10.0);
        self.recoil_side_sign = -self.recoil_side_sign;
    }

    /// Combined view-space translational offset (`bob_offset + recoil_offset + draw_dip`).
    #[must_use]
    pub fn total_offset(&self) -> Vec3 {
        let draw_dip = if self.draw_timer_ms > 0 && self.draw_duration_ms > 0 {
            let frac = self.draw_timer_ms as f32 / self.draw_duration_ms as f32;
            Vec3::new(0.0, 0.0, -6.0 * frac)
        } else {
            Vec3::ZERO
        };
        self.bob_offset + self.recoil_offset + draw_dip
    }

    /// Combined view-space angular offset (`sway_angles + recoil_angles`).
    #[must_use]
    pub fn total_angles_deg(&self) -> Vec3 {
        self.sway_angles + self.recoil_angles
    }

    /// Advance timers, spring physics, bob, sway, FOV, and crosshair spread.
    pub fn update(
        &mut self,
        ps: &PlayerState,
        dt_sec: f32,
        look_delta_deg: Vec2,
        base_fov_deg: f32,
    ) {
        let dt = clamp_viewmodel_dt(dt_sec);
        let dt_ms = (dt * 1000.0).round() as i32;

        let ps_weapon = WeaponId::from_i32(ps.weapon).unwrap_or(WeaponId::None);
        if ps_weapon != self.active_weapon {
            self.on_weapon_switch(ps_weapon);
        }

        let def = self.active_weapon.def();

        if self.active_weapon == WeaponId::None {
            self.draw_timer_ms = 0;
            self.fire_cooldown_ms = 0;
            self.anim_state = WeaponAnimState::Idle;
            self.bob_offset = Vec3::ZERO;
            self.sway_angles = Vec3::ZERO;
            self.recoil_offset = Vec3::ZERO;
            self.recoil_velocity = Vec3::ZERO;
            self.recoil_angles = Vec3::ZERO;
        } else {
            // Advance draw / fire timers.
            self.draw_timer_ms = (self.draw_timer_ms - dt_ms).max(0);
            self.fire_cooldown_ms = (self.fire_cooldown_ms - dt_ms).max(0);

            // Update animation FSM state.
            self.anim_state = if self.draw_timer_ms > 0 {
                WeaponAnimState::Raising
            } else if self.fire_cooldown_ms > 0 {
                WeaponAnimState::Firing
            } else {
                WeaponAnimState::Idle
            };

            // Weapon walk bob (driven by horizontal speed).
            let horiz_speed = ps.velocity.x.hypot(ps.velocity.y);
            let bob_scale = (horiz_speed / 320.0).clamp(0.0, 1.2);
            if bob_scale > 0.05 {
                self.bob_phase =
                    (self.bob_phase + dt * (8.0 + bob_scale * 4.0)) % std::f32::consts::TAU;
                let bob_x = self.bob_phase.cos() * 0.45 * bob_scale;
                let bob_y = (self.bob_phase * 0.5).sin() * 0.65 * bob_scale;
                let bob_z = (self.bob_phase.sin().abs() - 0.5) * 0.8 * bob_scale;
                self.bob_offset = Vec3::new(bob_x, bob_y, bob_z);
            } else {
                let decay = (-dt * 12.0).exp();
                self.bob_offset *= decay;
            }

            // Look sway (lagged spring damping toward 0). The yaw delta takes the shortest way
            // round so turning across the `±180°` seam never reads as a `±358°` swing.
            let look_delta_deg = if look_delta_deg.is_finite() {
                Vec2::new(look_delta_deg.x, shortest_angle_delta(look_delta_deg.y))
            } else {
                Vec2::ZERO
            };
            let target_sway = Vec3::new(
                (look_delta_deg.x * 0.15).clamp(-4.0, 4.0),
                (-look_delta_deg.y * 0.15).clamp(-4.0, 4.0),
                (-look_delta_deg.y * 0.1).clamp(-3.0, 3.0),
            );
            let sway_blend = 1.0 - (-dt * 14.0).exp();
            self.sway_angles = self.sway_angles.lerp(target_sway, sway_blend);

            // Exact closed-form damped recoil kick spring (`F = -k*x - c*v`) so recoil trajectory
            // and convergence are mathematically invariant across 60 / 125 / 144 / 240 / 360+ FPS.
            let (next_offset, next_velocity) =
                step_damped_spring(self.recoil_offset, self.recoil_velocity, 180.0, 22.0, dt);
            self.recoil_offset = next_offset;
            self.recoil_velocity = next_velocity;
            let angle_decay = (-dt * 14.0).exp();
            self.recoil_angles *= angle_decay;
        }

        // Scoped FOV: binoculars only zoom while `EF_ZOOMING` (`+zoom` held).
        self.is_scoped = optics_active(self.active_weapon, ps.e_flags);
        let safe_base_fov = if base_fov_deg.is_finite() {
            base_fov_deg.clamp(60.0, 120.0)
        } else {
            90.0
        };
        let target_fov = if self.is_scoped {
            def.scoped_fov_deg.unwrap_or(safe_base_fov)
        } else {
            safe_base_fov
        };
        let fov_blend = 1.0 - (-dt * 20.0).exp();
        self.current_fov_deg += (target_fov - self.current_fov_deg) * fov_blend;

        // Crosshair spread radius (accounts for weapon base spread, stance, speed, and server
        // `aim_spread_scale`).
        let horiz_speed = ps.velocity.x.hypot(ps.velocity.y);
        let pm_flags = PmFlags::from_bits_truncate(ps.pm_flags as u32);
        let eflags = EntityFlags::from_bits_truncate(ps.e_flags as u32);
        let stance_mult = if eflags.contains(EntityFlags::PRONE) {
            0.55
        } else if pm_flags.contains(PmFlags::DUCKED) {
            0.75
        } else {
            1.0
        };
        let move_spread = (horiz_speed / 320.0).clamp(0.0, 1.5) * 10.0;
        let server_spread = (ps.aim_spread_scale.clamp(0, 255) as f32 / 255.0) * 18.0;
        let base_px = (def.base_spread * 0.015).clamp(2.0, 28.0);
        let recoil_px = self.recoil_angles.x.abs() * 1.5;
        self.crosshair_spread_radius =
            ((base_px + move_spread + server_spread + recoil_px) * stance_mult).clamp(2.0, 64.0);
    }
}

/// Clamps a raw viewmodel frame delta into `[0.0, 0.1]` seconds, rejecting `NaN`, infinite, and
/// negative values so viewmodel springs remain bounded and frame-rate-independent (#376).
#[inline]
#[must_use]
fn clamp_viewmodel_dt(dt_sec: f32) -> f32 {
    if dt_sec.is_finite() {
        dt_sec.clamp(0.0, 0.1)
    } else {
        0.0
    }
}

/// Exact analytical step of the linear spring ODE `x'' + damping * x' + stiffness * x = 0`,
/// giving identical position and velocity trajectories regardless of frame rate (#376).
#[must_use]
fn step_damped_spring(pos: Vec3, vel: Vec3, stiffness: f32, damping: f32, dt: f32) -> (Vec3, Vec3) {
    if dt <= 0.0 || !dt.is_finite() || !pos.is_finite() || !vel.is_finite() {
        return (
            if pos.is_finite() { pos } else { Vec3::ZERO },
            if vel.is_finite() { vel } else { Vec3::ZERO },
        );
    }
    let alpha = 0.5 * damping;
    let disc = stiffness - alpha * alpha;
    let decay = (-alpha * dt).exp();
    if disc > 1e-6 {
        let omega = disc.sqrt();
        let (sin_w, cos_w) = (omega * dt).sin_cos();
        let inv_omega = 1.0 / omega;
        let next_pos = decay * (pos * cos_w + (vel + alpha * pos) * (sin_w * inv_omega));
        let next_vel =
            decay * (vel * cos_w - (alpha * vel + stiffness * pos) * (sin_w * inv_omega));
        (next_pos, next_vel)
    } else if disc < -1e-6 {
        let beta = (-disc).sqrt();
        let e1 = ((-alpha + beta) * dt).exp();
        let e2 = ((-alpha - beta) * dt).exp();
        let inv_2b = 0.5 / beta;
        let c1 = (vel + (alpha + beta) * pos) * inv_2b;
        let c2 = (-vel - (alpha - beta) * pos) * inv_2b;
        let next_pos = c1 * e1 + c2 * e2;
        let next_vel = c1 * (-alpha + beta) * e1 + c2 * (-alpha - beta) * e2;
        (next_pos, next_vel)
    } else {
        let b = vel + alpha * pos;
        let next_pos = decay * (pos + b * dt);
        let next_vel = decay * (vel - alpha * b * dt);
        (next_pos, next_vel)
    }
}

// ---------------------------------------------------------------------------------------------
// Weapon selection (`cg_weapons.c` WEAPON SELECTION, Issue #73)
// ---------------------------------------------------------------------------------------------

/// `MAX_WEAP_BANKS_MP`.
pub const MAX_WEAP_BANKS_MP: usize = 10;
/// `MAX_WEAPS_IN_BANK_MP`.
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
/// trailing empty slots onto slot 0 (#384).
fn next_weap_in_bank(bank: usize, cycle: i32) -> i32 {
    let len = bank_len(bank);
    if len == 0 {
        return 0;
    }
    let next = (cycle + 1).rem_euclid(len as i32) as usize;
    bank_slot(bank, next)
}

/// `getNextWeapInBankBynum`.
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

/// `getPrevWeapInBankBynum`.
fn prev_weap_in_bank_bynum(weapon: i32) -> i32 {
    weapon_bank_index(weapon).map_or(weapon, |(b, c)| prev_weap_in_bank(b, c as i32))
}

/// `getNextBankWeap`.
fn next_bank_weap(bank: i32, cycle: usize, same_bank_position: bool) -> i32 {
    let bank = (bank + 1).rem_euclid(MAX_WEAP_BANKS_MP as i32) as usize;
    if same_bank_position && bank_slot(bank, cycle) != 0 {
        return bank_slot(bank, cycle);
    }
    bank_slot(bank, 0)
}

/// `getPrevBankWeap`.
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

/// `BG_PlayerMounted`.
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
/// explicit unavailable-ammo failures (#385).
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
/// or unavailable due to exhausted ammo (matching ET:Legacy `CG_WeaponSelectable`, #385).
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

/// `CGF_AUTORELOAD`.
pub const CGF_AUTORELOAD: i32 = 0x01;
/// `CGF_STATSDUMP`.
pub const CGF_STATSDUMP: i32 = 0x02;
/// `CGF_AUTOACTIVATE`.
pub const CGF_AUTOACTIVATE: i32 = 0x04;
/// `CGF_PREDICTITEMS`.
pub const CGF_PREDICTITEMS: i32 = 0x08;
/// `CGF_ACTIVATELEAN`.
pub const CGF_ACTIVATELEAN: i32 = 0x10;
/// `AA_STATSDUMP` bit of `cg_autoAction`.
pub const AA_STATSDUMP: i32 = 0x04;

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

const TEAM_AXIS: i32 = 1;
const TEAM_ALLIES: i32 = 2;
const PM_DEAD: i32 = 3;
const PM_FREEZE: i32 = 4;
const PERS_SPAWN_COUNT: usize = 4;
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
    /// `WEAP_ALTSWITCHTO` -> `WEAP_IDLE2` -> `WEAP_ALTSWITCHFROM`, #403).
    #[serde(default)]
    pub binoc_anim_override: Option<i32>,
    /// Whether the binocular weapon's alt-fire latched a key-less console `+zoom` that still
    /// needs its `-zoom`. Released on death / respawn / follow so the binocular view cannot
    /// outlive the life that raised it.
    #[serde(default)]
    pub binoc_zoom_latched: bool,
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
            binoc_zoom_latched: false,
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
    /// `WEAP_ALTSWITCHFROM`, #403).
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

        // The binocular alt-fire's console `+zoom` has no key behind it, so nothing else ever
        // sends its `-zoom` once the player dies: release it (and cancel a pending raise) while
        // dead, in limbo or following, or the next life spawns stuck in the binocular view.
        let snap_pm = PmFlags::from_bits_truncate(snap.pm_flags as u32);
        if ctx.ps.stats[STAT_HEALTH] <= 0
            || snap.pm_type == PM_DEAD
            || snap_pm.intersects(PmFlags::FOLLOW | PmFlags::LIMBO)
        {
            if self.binoc_zoom_latched {
                console.push("-zoom".to_owned());
                self.binoc_zoom_latched = false;
            }
            self.binoc_zoom_time = 0;
            self.binoc_anim_override = None;
        }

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
                self.binoc_zoom_latched = true;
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
    /// is enabled and the weapon fails due to unavailable ammo (#385).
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

    /// `CG_CheckCanSwitch`.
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

    /// `CG_FinishWeaponChange`.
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
            && (self.binoc_zoom_latched
                || EntityFlags::from_bits_truncate(ctx.snap_ps.e_flags as u32)
                    .contains(EntityFlags::ZOOMING))
        {
            console.push("-zoom".to_owned());
            self.binoc_zoom_latched = false;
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

    /// `CG_NextWeap`.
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

    /// `CG_PrevWeap`.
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
    /// enabled (#384, #385).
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
        // every populated slot once and wrapping cleanly (#384).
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
    /// due to unavailable ammo while `cg_weapSwitchNoAmmoSounds` is enabled (#385).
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
                self.binoc_zoom_latched = false;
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

/// Stock `bg_weapontable[].weapFile` stem (`weapons/<name>.weap`) for `id`.
#[must_use]
pub const fn weap_file_name(id: WeaponId) -> Option<&'static str> {
    Some(match id {
        WeaponId::Knife => "knife",
        WeaponId::Luger => "luger",
        WeaponId::Mp40 => "mp40",
        WeaponId::GrenadeLauncher => "grenade",
        WeaponId::Panzerfaust => "panzerfaust",
        WeaponId::Flamethrower => "flamethrower",
        WeaponId::Colt => "colt",
        WeaponId::Thompson => "thompson",
        WeaponId::GrenadePineapple => "pineapple",
        WeaponId::Sten => "sten",
        WeaponId::MedicSyringe => "syringe",
        WeaponId::AmmoPack => "ammopack",
        WeaponId::Artillery => "arty",
        WeaponId::SilencedLuger => "silenced_luger",
        WeaponId::Dynamite => "dynamite",
        WeaponId::SmokeTrail => "smoketrail",
        WeaponId::MapMortar => "mapmortar",
        WeaponId::Medpack => "medpack",
        WeaponId::Binoculars => "binocs",
        WeaponId::Pliers => "pliers",
        WeaponId::SmokeMarker => "smokemarker",
        WeaponId::Kar98 => "kar98",
        WeaponId::Carbine => "m1_garand",
        WeaponId::Garand | WeaponId::GarandScope => "m1_garand_s",
        WeaponId::Landmine => "landmine",
        WeaponId::Satchel => "satchel",
        WeaponId::SatchelDet => "satchel_det",
        WeaponId::SmokeGrenade => "smokegrenade",
        WeaponId::MobileMg42 | WeaponId::MobileMg42Set => "mg42",
        WeaponId::K43 | WeaponId::K43Scope => "k43",
        WeaponId::Fg42 | WeaponId::Fg42Scope => "fg42",
        WeaponId::Mortar => "mortar",
        WeaponId::AkimboColt => "akimbo_colt",
        WeaponId::AkimboLuger => "akimbo_luger",
        WeaponId::Gpg40 => "gpg40",
        WeaponId::M7 => "m7",
        WeaponId::SilencedColt => "silenced_colt",
        WeaponId::MortarSet => "mortar_set",
        WeaponId::Adrenaline => "adrenaline",
        WeaponId::AkimboSilencedColt => "akimbo_silenced_colt",
        WeaponId::AkimboSilencedLuger => "akimbo_silenced_luger",
        WeaponId::KnifeKabar => "knife_kbar",
        WeaponId::MobileBrowning | WeaponId::MobileBrowningSet => "browning",
        WeaponId::Mortar2 => "axis_mortar",
        WeaponId::Mortar2Set => "axis_mortar_set",
        WeaponId::Bazooka => "bazooka",
        WeaponId::Mp34 => "mp34",
        WeaponId::Airstrike => "airstrike",
        WeaponId::None | WeaponId::VeryBigExplosion | WeaponId::DummyMg42 => return None,
    })
}

/// VFS path (`weapons/<name>.weap`) for `id`, if it has a `.weap` script.
#[must_use]
pub fn weap_file_path(id: WeaponId) -> Option<String> {
    weap_file_name(id).map(|name| format!("weapons/{name}.weap"))
}

/// Stock fallback `weaponIcon` shader path for `id` when no `.weap` override is present.
#[must_use]
pub const fn stock_weapon_icon(id: WeaponId) -> Option<&'static str> {
    Some(match id {
        WeaponId::Knife => "icons/iconw_knife",
        WeaponId::KnifeKabar => "icons/iconw_knife_kbar",
        WeaponId::Luger | WeaponId::AkimboLuger => "icons/iconw_luger",
        WeaponId::Colt | WeaponId::AkimboColt => "icons/iconw_colt",
        WeaponId::SilencedLuger
        | WeaponId::SilencedColt
        | WeaponId::AkimboSilencedLuger
        | WeaponId::AkimboSilencedColt => "icons/iconw_silencer",
        WeaponId::Mp40 => "icons/iconw_mp40",
        WeaponId::Thompson => "icons/iconw_thompson",
        WeaponId::Sten => "icons/iconw_sten",
        WeaponId::Mp34 => "icons/iconw_mp34",
        WeaponId::GrenadeLauncher => "icons/iconw_grenade",
        WeaponId::GrenadePineapple => "icons/iconw_pineapple",
        WeaponId::Panzerfaust => "icons/iconw_panzerfaust",
        WeaponId::Bazooka => "icons/iconw_bazooka",
        WeaponId::Flamethrower => "icons/iconw_flamethrower",
        WeaponId::MobileMg42 | WeaponId::MobileMg42Set => "icons/iconw_mg42",
        WeaponId::MobileBrowning | WeaponId::MobileBrowningSet => "icons/iconw_browning",
        WeaponId::Mortar | WeaponId::MortarSet => "icons/iconw_mortar",
        WeaponId::Mortar2 | WeaponId::Mortar2Set => "icons/iconw_mortar_ax",
        WeaponId::Kar98 => "icons/iconw_kar98",
        WeaponId::Carbine => "icons/iconw_m1_garand",
        WeaponId::Garand | WeaponId::GarandScope | WeaponId::K43 | WeaponId::K43Scope => {
            "icons/iconw_mauser"
        }
        WeaponId::Fg42 | WeaponId::Fg42Scope => "icons/iconw_fg42",
        WeaponId::Gpg40 => "icons/iconw_kar98_gren",
        WeaponId::M7 => "icons/iconw_m1_garand_gren",
        WeaponId::MedicSyringe => "icons/iconw_syringe",
        WeaponId::Adrenaline => "icons/iconw_syringe2",
        WeaponId::Medpack => "icons/iconw_medheal",
        WeaponId::AmmoPack => "icons/iconw_ammopack",
        WeaponId::Pliers => "icons/iconw_pliers",
        WeaponId::Dynamite => "icons/iconw_dynamite",
        WeaponId::Landmine => "icons/iconw_landmine",
        WeaponId::Satchel => "icons/iconw_satchel",
        WeaponId::SatchelDet => "icons/iconw_radio",
        WeaponId::SmokeMarker | WeaponId::SmokeGrenade => "icons/iconw_smokegrenade",
        WeaponId::Binoculars => "icons/iconw_binoculars",
        WeaponId::None
        | WeaponId::Artillery
        | WeaponId::SmokeTrail
        | WeaponId::MapMortar
        | WeaponId::VeryBigExplosion
        | WeaponId::DummyMg42
        | WeaponId::Airstrike => return None,
    })
}

/// Stock fallback `weaponSelectedIcon` shader path for `id` when no `.weap` override is present.
#[must_use]
pub const fn stock_weapon_selected_icon(id: WeaponId) -> Option<&'static str> {
    Some(match id {
        WeaponId::Knife => "icons/iconw_knife_1_select",
        WeaponId::KnifeKabar => "icons/iconw_knife_kbar_1_select",
        WeaponId::Luger | WeaponId::AkimboLuger => "icons/iconw_luger_1_select",
        WeaponId::Colt | WeaponId::AkimboColt => "icons/iconw_colt_1_select",
        WeaponId::SilencedLuger
        | WeaponId::SilencedColt
        | WeaponId::AkimboSilencedLuger
        | WeaponId::AkimboSilencedColt => "icons/iconw_silencer_1_select",
        WeaponId::Mp40 => "icons/iconw_mp40_1_select",
        WeaponId::Thompson => "icons/iconw_thompson_1_select",
        WeaponId::Sten => "icons/iconw_sten_1_select",
        WeaponId::Mp34 => "icons/iconw_mp34_1_select",
        WeaponId::GrenadeLauncher => "icons/iconw_grenade_1_select",
        WeaponId::GrenadePineapple => "icons/iconw_pineapple_1_select",
        WeaponId::Panzerfaust => "icons/iconw_panzerfaust_1_select",
        WeaponId::Bazooka => "icons/iconw_bazooka_1_select",
        WeaponId::Flamethrower => "icons/iconw_flamethrower_1_select",
        WeaponId::MobileMg42 | WeaponId::MobileMg42Set => "icons/iconw_mg42_1_select",
        WeaponId::MobileBrowning | WeaponId::MobileBrowningSet => "icons/iconw_browning_1_select",
        WeaponId::Mortar | WeaponId::MortarSet => "icons/iconw_mortar_1_select",
        WeaponId::Mortar2 | WeaponId::Mortar2Set => "icons/iconw_mortar_ax_1_select",
        WeaponId::Kar98 => "icons/iconw_kar98_1_select",
        WeaponId::Carbine => "icons/iconw_m1_garand_1_select",
        WeaponId::Garand | WeaponId::GarandScope | WeaponId::K43 | WeaponId::K43Scope => {
            "icons/iconw_mauser_1_select"
        }
        WeaponId::Fg42 | WeaponId::Fg42Scope => "icons/iconw_fg42_1_select",
        WeaponId::Gpg40 => "icons/iconw_kar98_gren_1_select",
        WeaponId::M7 => "icons/iconw_m1_garand_gren_1_select",
        WeaponId::MedicSyringe => "icons/iconw_syringe_1_select",
        WeaponId::Adrenaline => "icons/iconw_syringe2_1_select",
        WeaponId::Medpack => "icons/iconw_medheal_1_select",
        WeaponId::AmmoPack => "icons/iconw_ammopack_1_select",
        WeaponId::Pliers => "icons/iconw_pliers_1_select",
        WeaponId::Dynamite => "icons/iconw_dynamite_1_select",
        WeaponId::Landmine => "icons/iconw_landmine_1_select",
        WeaponId::Satchel => "icons/iconw_satchel_1_select",
        WeaponId::SatchelDet => "icons/iconw_radio_1_select",
        WeaponId::SmokeMarker | WeaponId::SmokeGrenade => "icons/iconw_smokegrenade_1_select",
        WeaponId::Binoculars => "icons/iconw_binoculars_1_select.tga",
        WeaponId::None
        | WeaponId::Artillery
        | WeaponId::SmokeTrail
        | WeaponId::MapMortar
        | WeaponId::VeryBigExplosion
        | WeaponId::DummyMg42
        | WeaponId::Airstrike => return None,
    })
}

/// Stock fallback `weaponIconScale` (`2.0` for wide two-handed weapons, `1.0` for compact items).
#[must_use]
pub const fn stock_weapon_icon_scale(id: WeaponId) -> f32 {
    match id.def().category {
        WeaponCategory::Smg
        | WeaponCategory::Rifle
        | WeaponCategory::ScopedRifle
        | WeaponCategory::Heavy => 2.0,
        _ => 1.0,
    }
}

/// Per-weapon sound and icon overrides parsed from a `weapons/<name>.weap` `client { ... }` block.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WeaponAssetOverride {
    /// `pickupSound`.
    pub pickup_sound: Option<String>,
    /// `flashSound` entries (primary fire; ET supports up to 4 variants).
    pub fire_sounds: Vec<String>,
    /// `flashEchoSound` entries (distant echo; ET supports up to 4 variants).
    pub flash_echo_sounds: Vec<String>,
    /// `lastShotSound` entries (last round in clip; ET supports up to 4 variants).
    pub last_shot_sounds: Vec<String>,
    /// `readySound`.
    pub ready_sound: Option<String>,
    /// `firingSound`.
    pub firing_sound: Option<String>,
    /// `overheatSound`.
    pub overheat_sound: Option<String>,
    /// `reloadSound`.
    pub reload_sound: Option<String>,
    /// `reloadFastSound`.
    pub reload_fast_sound: Option<String>,
    /// `spinupSound`.
    pub spinup_sound: Option<String>,
    /// `spindownSound`.
    pub spindown_sound: Option<String>,
    /// `switchSound`.
    pub switch_sound: Option<String>,
    /// `noAmmoSound`.
    pub no_ammo_sound: Option<String>,
    /// `missileSound`.
    pub missile_sound: Option<String>,
    /// `missileFallSound`.
    pub missile_fall_sound: Option<String>,
    /// `missileBouncingSound { <surface> ... }` per-[`SoundSurface`] bounce clips.
    pub missile_bouncing_sounds: [Vec<String>; W_MAX_SND_SURF],
    /// `impactSound { <surface> ... }` per-[`SoundSurface`] impact / explosion clips.
    pub impact_sounds: [Vec<String>; W_MAX_SND_SURF],
    /// `impactSoundRange`.
    pub impact_sound_range: Option<i32>,
    /// `impactSoundVolume`.
    pub impact_sound_volume: Option<i32>,
    /// `weaponIcon`.
    pub weapon_icon: Option<String>,
    /// `weaponIconScale`.
    pub weapon_icon_scale: Option<f32>,
    /// `weaponSelectedIcon`.
    pub weapon_selected_icon: Option<String>,
    /// `weaponSimpleIcon`.
    pub weapon_simple_icon: Option<String>,
    /// `weaponSimpleIconScale`.
    pub weapon_simple_icon_scale: Option<[f32; 2]>,
    /// `weaponCardIcon`.
    pub weapon_card_icon: Option<String>,
    /// `weaponCardScale`.
    pub weapon_card_scale: Option<[f32; 2]>,
    /// `weaponCardPointS`.
    pub weapon_card_point_s: Option<[f32; 2]>,
    /// `weaponCardPointT`.
    pub weapon_card_point_t: Option<[f32; 2]>,
}

impl From<WeaponFile> for WeaponAssetOverride {
    fn from(file: WeaponFile) -> Self {
        Self {
            pickup_sound: file.sounds.pickup,
            fire_sounds: file.sounds.flash,
            flash_echo_sounds: file.sounds.flash_echo,
            last_shot_sounds: file.sounds.last_shot,
            ready_sound: file.sounds.ready,
            firing_sound: file.sounds.firing,
            overheat_sound: file.sounds.overheat,
            reload_sound: file.sounds.reload,
            reload_fast_sound: file.sounds.reload_fast,
            spinup_sound: file.sounds.spinup,
            spindown_sound: file.sounds.spindown,
            switch_sound: file.sounds.switch,
            no_ammo_sound: file.sounds.no_ammo,
            missile_sound: file.sounds.missile,
            missile_fall_sound: file.sounds.missile_fall,
            missile_bouncing_sounds: file.sounds.missile_bouncing,
            impact_sounds: file.sounds.impact,
            impact_sound_range: file.sounds.impact_range,
            impact_sound_volume: file.sounds.impact_volume,
            weapon_icon: file.icons.icon,
            weapon_icon_scale: file.icons.icon_scale,
            weapon_selected_icon: file.icons.selected_icon,
            weapon_simple_icon: file.icons.simple_icon,
            weapon_simple_icon_scale: file.icons.simple_icon_scale,
            weapon_card_icon: file.icons.card_icon,
            weapon_card_scale: file.icons.card_scale,
            weapon_card_point_s: file.icons.card_point_s,
            weapon_card_point_t: file.icons.card_point_t,
        }
    }
}

impl From<&WeaponFile> for WeaponAssetOverride {
    fn from(file: &WeaponFile) -> Self {
        Self::from(file.clone())
    }
}

impl WeaponAssetOverride {
    /// Parse sound and icon keys from a `.weap` script via the shared [`WeaponFile`] parser (#388).
    pub fn parse_weap(text: &str) -> Result<Self, String> {
        WeaponFile::parse(text)
            .map(Self::from)
            .map_err(|err| err.to_string())
    }

    /// Parse sound and icon keys from a `.weap` script via [`WeaponFile::parse_with_diagnostics`],
    /// preserving non-fatal parser diagnostics for malformed optional fields (#388).
    pub fn parse_weap_with_diagnostics(
        text: &str,
    ) -> Result<(Self, Vec<WeaponParseDiagnostic>), String> {
        WeaponFile::parse_with_diagnostics(text)
            .map(|parsed| (Self::from(parsed.file), parsed.diagnostics))
            .map_err(|err| err.to_string())
    }
}

/// Pure-Rust lookup table resolving `.weap` sound and icon overrides with fallback to the stock
/// [`WeaponDef`] and stock icon tables.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WeaponAssetTable {
    overrides: BTreeMap<WeaponId, WeaponAssetOverride>,
}

impl WeaponAssetTable {
    /// Create an empty override table (all lookups resolve to stock defaults).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            overrides: BTreeMap::new(),
        }
    }

    /// Register or replace the parsed `.weap` override for `id`.
    pub fn set_override(&mut self, id: WeaponId, asset_override: WeaponAssetOverride) {
        self.overrides.insert(id, asset_override);
    }

    /// Project a shared [`WeaponFile`] into this table for `id` without re-parsing (#388).
    pub fn set_from_weapon_file(&mut self, id: WeaponId, file: &WeaponFile) {
        self.set_override(id, WeaponAssetOverride::from(file));
    }

    /// Parse raw `.weap` script text through the shared [`WeaponFile`] parser and register its
    /// sound/icon overrides for `id`, logging any non-fatal diagnostics (#388).
    pub fn load_weap_text(&mut self, id: WeaponId, text: &str) -> Result<(), String> {
        let (parsed, diagnostics) = WeaponAssetOverride::parse_weap_with_diagnostics(text)?;
        for diag in diagnostics {
            tracing::debug!(
                weapon = ?id,
                line = diag.line,
                message = %diag.message,
                "weapon script diagnostic"
            );
        }
        self.set_override(id, parsed);
        Ok(())
    }

    /// Inspect the registered override for `id`, if any.
    #[must_use]
    pub fn get_override(&self, id: WeaponId) -> Option<&WeaponAssetOverride> {
        self.overrides.get(&id)
    }

    /// Remove all registered overrides (restoring pure stock defaults).
    pub fn clear(&mut self) {
        self.overrides.clear();
    }

    /// Number of weapons with registered `.weap` overrides.
    #[must_use]
    pub fn len(&self) -> usize {
        self.overrides.len()
    }

    /// Returns `true` when no `.weap` overrides are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.overrides.is_empty()
    }

    /// Primary fire sound path (`flashSound[0]`, falling back to [`WeaponDef::fire_sound_path`]).
    #[must_use]
    pub fn fire_sound(&self, id: WeaponId) -> Option<&str> {
        self.fire_sound_variant(id, 0)
    }

    /// Indexed fire sound variant (`flashSound[index % len]`, falling back to stock fire sound).
    #[must_use]
    pub fn fire_sound_variant(&self, id: WeaponId, index: usize) -> Option<&str> {
        if let Some(ov) = self.overrides.get(&id)
            && !ov.fire_sounds.is_empty()
        {
            return Some(ov.fire_sounds[index % ov.fire_sounds.len()].as_str());
        }
        let stock = id.def().fire_sound_path;
        (!stock.is_empty()).then_some(stock)
    }

    /// Last-shot fire sound (`lastShotSound[0]`, falling back to [`Self::fire_sound`]).
    #[must_use]
    pub fn last_shot_sound(&self, id: WeaponId) -> Option<&str> {
        self.overrides
            .get(&id)
            .and_then(|ov| ov.last_shot_sounds.first().map(String::as_str))
            .or_else(|| self.fire_sound(id))
    }

    /// Distant fire echo sound (`flashEchoSound[0]`).
    #[must_use]
    pub fn flash_echo_sound(&self, id: WeaponId) -> Option<&str> {
        self.overrides
            .get(&id)
            .and_then(|ov| ov.flash_echo_sounds.first().map(String::as_str))
    }

    /// Reload sound path (`reloadSound`, falling back to [`WeaponDef::reload_sound_path`]).
    #[must_use]
    pub fn reload_sound(&self, id: WeaponId) -> Option<&str> {
        if let Some(snd) = self
            .overrides
            .get(&id)
            .and_then(|ov| ov.reload_sound.as_deref())
        {
            return Some(snd);
        }
        let stock = id.def().reload_sound_path;
        (!stock.is_empty()).then_some(stock)
    }

    /// Skill-accelerated fast reload sound (`reloadFastSound`, falling back to
    /// [`Self::reload_sound`]).
    #[must_use]
    pub fn reload_fast_sound(&self, id: WeaponId) -> Option<&str> {
        self.overrides
            .get(&id)
            .and_then(|ov| ov.reload_fast_sound.as_deref())
            .or_else(|| self.reload_sound(id))
    }

    /// Barrel overheat sound (`overheatSound`, falling back to [`WeaponDef::overheat_sound_path`]).
    #[must_use]
    pub fn overheat_sound(&self, id: WeaponId) -> Option<&str> {
        self.overrides
            .get(&id)
            .and_then(|ov| ov.overheat_sound.as_deref())
            .or(id.def().overheat_sound_path)
    }

    /// Pickup sound (`pickupSound`).
    #[must_use]
    pub fn pickup_sound(&self, id: WeaponId) -> Option<&str> {
        self.overrides
            .get(&id)
            .and_then(|ov| ov.pickup_sound.as_deref())
    }

    /// Idle ready hum (`readySound`).
    #[must_use]
    pub fn ready_sound(&self, id: WeaponId) -> Option<&str> {
        self.overrides
            .get(&id)
            .and_then(|ov| ov.ready_sound.as_deref())
    }

    /// Continuous firing hum (`firingSound`).
    #[must_use]
    pub fn firing_sound(&self, id: WeaponId) -> Option<&str> {
        self.overrides
            .get(&id)
            .and_then(|ov| ov.firing_sound.as_deref())
    }

    /// Spinup / charge sound (`spinupSound`).
    #[must_use]
    pub fn spinup_sound(&self, id: WeaponId) -> Option<&str> {
        self.overrides
            .get(&id)
            .and_then(|ov| ov.spinup_sound.as_deref())
    }

    /// Spindown sound (`spindownSound`).
    #[must_use]
    pub fn spindown_sound(&self, id: WeaponId) -> Option<&str> {
        self.overrides
            .get(&id)
            .and_then(|ov| ov.spindown_sound.as_deref())
    }

    /// Weapon switch / silencer toggle sound (`switchSound`).
    #[must_use]
    pub fn switch_sound(&self, id: WeaponId) -> Option<&str> {
        self.overrides
            .get(&id)
            .and_then(|ov| ov.switch_sound.as_deref())
    }

    /// Dry-fire sound (`noAmmoSound`).
    #[must_use]
    pub fn no_ammo_sound(&self, id: WeaponId) -> Option<&str> {
        self.overrides
            .get(&id)
            .and_then(|ov| ov.no_ammo_sound.as_deref())
    }

    /// Projectile flight sound (`missileSound`).
    #[must_use]
    pub fn missile_sound(&self, id: WeaponId) -> Option<&str> {
        self.overrides
            .get(&id)
            .and_then(|ov| ov.missile_sound.as_deref())
    }

    /// Falling mortar / shell whistle (`missileFallSound`).
    #[must_use]
    pub fn missile_fall_sound(&self, id: WeaponId) -> Option<&str> {
        self.overrides
            .get(&id)
            .and_then(|ov| ov.missile_fall_sound.as_deref())
    }

    /// Surface-indexed `missileBouncingSound` (`CG_GetRandomSoundSurface(..., qtrue)`): checks
    /// `surface` first, then `SoundSurface::Default` if `surface` has no override clips.
    #[must_use]
    pub fn missile_bouncing_sound(
        &self,
        id: WeaponId,
        surface: SoundSurface,
        variant: usize,
    ) -> Option<&str> {
        let ov = self.overrides.get(&id)?;
        pick_surface_sound(&ov.missile_bouncing_sounds, surface, variant, true)
    }

    /// Surface-indexed `impactSound` (`CG_GetRandomSoundSurface(impactSound, surface, forceDefault)`).
    #[must_use]
    pub fn impact_sound(
        &self,
        id: WeaponId,
        surface: SoundSurface,
        variant: usize,
        force_default: bool,
    ) -> Option<&str> {
        let ov = self.overrides.get(&id)?;
        pick_surface_sound(&ov.impact_sounds, surface, variant, force_default)
    }

    /// Returns `true` when `id` has at least one `.weap` `impactSound` entry registered.
    #[must_use]
    pub fn has_impact_sound_override(&self, id: WeaponId) -> bool {
        self.overrides
            .get(&id)
            .is_some_and(|ov| ov.impact_sounds.iter().any(|clips| !clips.is_empty()))
    }

    /// Distant impact stick range (`impactSoundRange`).
    #[must_use]
    pub fn impact_sound_range(&self, id: WeaponId) -> Option<i32> {
        self.overrides.get(&id).and_then(|ov| ov.impact_sound_range)
    }

    /// Impact sound volume (`impactSoundVolume`, `0..=255`).
    #[must_use]
    pub fn impact_sound_volume(&self, id: WeaponId) -> Option<i32> {
        self.overrides
            .get(&id)
            .and_then(|ov| ov.impact_sound_volume)
    }

    /// HUD weapon icon (`weaponIcon`, falling back to [`stock_weapon_icon`]).
    #[must_use]
    pub fn weapon_icon(&self, id: WeaponId) -> Option<&str> {
        self.overrides
            .get(&id)
            .and_then(|ov| ov.weapon_icon.as_deref())
            .or_else(|| stock_weapon_icon(id))
    }

    /// Selected HUD weapon icon (`weaponSelectedIcon`, falling back to
    /// [`stock_weapon_selected_icon`] and then [`Self::weapon_icon`]).
    #[must_use]
    pub fn weapon_selected_icon(&self, id: WeaponId) -> Option<&str> {
        self.overrides
            .get(&id)
            .and_then(|ov| ov.weapon_selected_icon.as_deref())
            .or_else(|| stock_weapon_selected_icon(id))
            .or_else(|| self.weapon_icon(id))
    }

    /// HUD weapon icon aspect scale (`weaponIconScale`, falling back to
    /// [`stock_weapon_icon_scale`]).
    #[must_use]
    pub fn weapon_icon_scale(&self, id: WeaponId) -> f32 {
        self.overrides
            .get(&id)
            .and_then(|ov| ov.weapon_icon_scale)
            .unwrap_or_else(|| stock_weapon_icon_scale(id))
    }

    /// Simple HUD icon shader (`weaponSimpleIcon`).
    #[must_use]
    pub fn weapon_simple_icon(&self, id: WeaponId) -> Option<&str> {
        self.overrides
            .get(&id)
            .and_then(|ov| ov.weapon_simple_icon.as_deref())
    }

    /// Simple HUD icon scale (`weaponSimpleIconScale`).
    #[must_use]
    pub fn weapon_simple_icon_scale(&self, id: WeaponId) -> Option<[f32; 2]> {
        self.overrides
            .get(&id)
            .and_then(|ov| ov.weapon_simple_icon_scale)
    }

    /// Limbo weapon card atlas shader (`weaponCardIcon`).
    #[must_use]
    pub fn weapon_card_icon(&self, id: WeaponId) -> Option<&str> {
        self.overrides
            .get(&id)
            .and_then(|ov| ov.weapon_card_icon.as_deref())
    }

    /// Limbo weapon card scale (`weaponCardScale`).
    #[must_use]
    pub fn weapon_card_scale(&self, id: WeaponId) -> Option<[f32; 2]> {
        self.overrides.get(&id).and_then(|ov| ov.weapon_card_scale)
    }

    /// Limbo weapon card horizontal UV range (`weaponCardPointS`).
    #[must_use]
    pub fn weapon_card_point_s(&self, id: WeaponId) -> Option<[f32; 2]> {
        self.overrides
            .get(&id)
            .and_then(|ov| ov.weapon_card_point_s)
    }

    /// Limbo weapon card vertical UV range (`weaponCardPointT`).
    #[must_use]
    pub fn weapon_card_point_t(&self, id: WeaponId) -> Option<[f32; 2]> {
        self.overrides
            .get(&id)
            .and_then(|ov| ov.weapon_card_point_t)
    }
}

fn pick_surface_sound(
    table: &[Vec<String>; W_MAX_SND_SURF],
    surface: SoundSurface,
    variant: usize,
    force_default: bool,
) -> Option<&str> {
    let clips = &table[surface.as_index()];
    if !clips.is_empty() {
        return Some(clips[variant % clips.len()].as_str());
    }
    if force_default {
        let defaults = &table[SoundSurface::Default.as_index()];
        if !defaults.is_empty() {
            return Some(defaults[variant % defaults.len()].as_str());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_weapons_have_valid_definitions_and_roundtrip_ids() {
        for &id in WeaponId::ALL {
            assert_eq!(WeaponId::from_i32(id.as_i32()), Some(id));
            let def = id.def();
            assert_eq!(def.id, id);
            assert!(!def.name.is_empty());
        }
        assert!(WeaponId::Sten.def().can_overheat());
        assert!(WeaponId::MobileMg42.def().can_overheat());
        assert!(WeaponId::GarandScope.is_scoped());
        assert!(WeaponId::K43Scope.is_scoped());
        assert!(WeaponId::Fg42Scope.is_scoped());
        assert!(WeaponId::Binoculars.is_scoped());
        assert_eq!(WeaponId::Mp40.def().clip_size, 32);
        assert_eq!(WeaponId::Thompson.def().clip_size, 30);
    }

    #[test]
    fn viewmodel_recoil_scoped_fov_and_unarmed_clearing_behave_accurately() {
        let ps = PlayerState {
            weapon: WeaponId::Sten.as_i32(),
            ..PlayerState::default()
        };
        let mut vm = ViewModelState::new(WeaponId::Sten, 90.0);

        for _ in 0..4 {
            vm.on_fire();
        }
        assert!(vm.recoil_angles.x < 0.0);
        assert_eq!(vm.anim_state, WeaponAnimState::Firing);

        // Spring settles back toward rest over time.
        for _ in 0..80 {
            vm.update(&ps, 0.05, Vec2::ZERO, 90.0);
        }
        assert!(vm.recoil_offset.length() < 0.05);
        assert!(vm.recoil_angles.length() < 0.05);
        assert_eq!(vm.anim_state, WeaponAnimState::Idle);

        // Switch to scoped Garand -> FOV narrows toward 16°.
        vm.on_weapon_switch(WeaponId::GarandScope);
        let scoped_ps = PlayerState {
            weapon: WeaponId::GarandScope.as_i32(),
            ..PlayerState::default()
        };
        for _ in 0..30 {
            vm.update(&scoped_ps, 0.05, Vec2::ZERO, 90.0);
        }
        assert!(vm.is_scoped);
        assert!((vm.current_fov_deg - 16.0).abs() < 0.5);

        // #391: becoming unarmed clears `active_weapon` to `WeaponId::None` and zeroes motion,
        // then switching to a different weapon raises cleanly.
        let unarmed_ps = PlayerState {
            weapon: WeaponId::None.as_i32(),
            velocity: Vec3::new(250.0, 0.0, 0.0),
            ..PlayerState::default()
        };
        vm.update(&unarmed_ps, 0.016, Vec2::new(5.0, 5.0), 90.0);
        assert_eq!(vm.active_weapon, WeaponId::None);
        assert_eq!(vm.total_offset(), Vec3::ZERO);
        assert_eq!(vm.total_angles_deg(), Vec3::ZERO);
        assert!(!vm.is_scoped);

        let mp40_ps = PlayerState {
            weapon: WeaponId::Mp40.as_i32(),
            ..PlayerState::default()
        };
        vm.update(&mp40_ps, 0.016, Vec2::ZERO, 90.0);
        assert_eq!(vm.active_weapon, WeaponId::Mp40);
        assert_eq!(vm.anim_state, WeaponAnimState::Raising);
    }

    #[test]
    fn binocular_zoom_time_drives_altswitch_and_idle2_animations() {
        let mut ps = PlayerState {
            weapon: WeaponId::Binoculars.as_i32(),
            ..PlayerState::default()
        };
        ps.stats[STAT_HEALTH] = 100;
        let mut sel = WeaponSelection {
            weapon_select: WeaponId::Binoculars.as_i32(),
            ..WeaponSelection::default()
        };
        let mut console = Vec::new();
        fn make_ctx(ps: &PlayerState, time: i32) -> WeaponSelectContext<'_> {
            WeaponSelectContext {
                ps,
                snap_ps: ps,
                time,
                silenced_side_arm: 0,
                zoomed_binoc: false,
                water_level: 0,
                pronedelay: 0,
                crouch_eye_in_water: false,
            }
        }

        // Raising binoculars: WEAP_ALTSWITCHTO for 500 ms, then `+zoom` + WEAP_IDLE2.
        sel.alt_weapon_with_feedback(&make_ctx(&ps, 1000), &mut console);
        assert_eq!(sel.binoc_zoom_time, 1000);
        sel.update(&make_ctx(&ps, 1200), &mut console);
        assert_eq!(sel.binoc_anim_override, Some(WEAP_ALTSWITCHTO));
        assert!(console.is_empty());

        sel.update(&make_ctx(&ps, 1501), &mut console);
        assert_eq!(console, vec!["+zoom".to_owned()]);
        assert_eq!(sel.binoc_zoom_time, 0);
        assert_eq!(sel.binoc_anim_override, Some(WEAP_IDLE2));

        // Unzooming binoculars: WEAP_IDLE2 for 200 ms, WEAP_ALTSWITCHFROM 200..700 ms, then None.
        console.clear();
        ps.e_flags |= EntityFlags::ZOOMING.bits() as i32;
        sel.alt_weapon_with_feedback(&make_ctx(&ps, 2000), &mut console);
        assert_eq!(console, vec!["-zoom".to_owned()]);
        assert_eq!(sel.binoc_zoom_time, -2000);

        sel.update(&make_ctx(&ps, 2100), &mut console);
        assert_eq!(sel.binoc_anim_override, Some(WEAP_IDLE2));

        sel.update(&make_ctx(&ps, 2350), &mut console);
        assert_eq!(sel.binoc_anim_override, Some(WEAP_ALTSWITCHFROM));

        sel.update(&make_ctx(&ps, 2701), &mut console);
        assert_eq!(sel.binoc_zoom_time, 0);
        assert_eq!(sel.binoc_anim_override, None);
    }

    #[test]
    fn binocular_zoom_released_on_death_so_respawn_is_not_stuck_zoomed() {
        fn ctx(ps: &PlayerState, time: i32) -> WeaponSelectContext<'_> {
            WeaponSelectContext {
                ps,
                snap_ps: ps,
                time,
                silenced_side_arm: 0,
                zoomed_binoc: false,
                water_level: 0,
                pronedelay: 0,
                crouch_eye_in_water: false,
            }
        }
        let mut ps = PlayerState::default();
        ps.weapon = WeaponId::Binoculars.as_i32();
        ps.stats[STAT_HEALTH] = 100;
        let mut sel = WeaponSelection {
            weapon_select: WeaponId::Binoculars.as_i32(),
            ..WeaponSelection::default()
        };
        let mut console = Vec::new();

        // Raise binoculars: the alt-fire latches a key-less console `+zoom`.
        sel.alt_weapon_with_feedback(&ctx(&ps, 1000), &mut console);
        sel.update(&ctx(&ps, 1501), &mut console);
        assert_eq!(console, vec!["+zoom".to_owned()]);
        assert!(sel.binoc_zoom_latched);

        // Killed while looking through them: the latched `+zoom` is released exactly once.
        console.clear();
        ps.stats[STAT_HEALTH] = 0;
        ps.pm_type = PM_DEAD;
        sel.update(&ctx(&ps, 2000), &mut console);
        sel.update(&ctx(&ps, 2100), &mut console);
        assert_eq!(console, vec!["-zoom".to_owned()]);
        assert!(!sel.binoc_zoom_latched);

        // Dying mid-raise cancels the pending `+zoom` instead of firing it while dead.
        console.clear();
        ps.stats[STAT_HEALTH] = 100;
        ps.pm_type = 0;
        sel.alt_weapon_with_feedback(&ctx(&ps, 3000), &mut console);
        assert_eq!(sel.binoc_zoom_time, 3000);
        ps.stats[STAT_HEALTH] = -10;
        ps.pm_type = PM_DEAD;
        sel.update(&ctx(&ps, 3600), &mut console);
        assert!(console.is_empty());
        assert_eq!(sel.binoc_zoom_time, 0);
        assert!(!sel.binoc_zoom_latched);
    }

    #[test]
    fn look_sway_takes_shortest_turn_across_yaw_seam() {
        assert!((shortest_angle_delta(-358.0) - 2.0).abs() < 1e-4);
        assert!((shortest_angle_delta(358.0) + 2.0).abs() < 1e-4);
        assert!((shortest_angle_delta(3.0) - 3.0).abs() < 1e-4);
        assert_eq!(shortest_angle_delta(f32::NAN), 0.0);

        let ps = PlayerState {
            weapon: WeaponId::Mp40.as_i32(),
            ..PlayerState::default()
        };
        // Turning left 2 degrees from yaw 179 to -179 reports a raw delta of -358.
        let mut seam = ViewModelState::new(WeaponId::Mp40, 90.0);
        seam.update(&ps, 0.016, Vec2::new(0.0, -358.0), 90.0);
        let mut plain = ViewModelState::new(WeaponId::Mp40, 90.0);
        plain.update(&ps, 0.016, Vec2::new(0.0, 2.0), 90.0);
        assert!((seam.sway_angles - plain.sway_angles).length() < 1e-5);
        assert!(seam.sway_angles.y < 0.0, "sway follows the small left turn");
    }

    #[test]
    fn weapon_asset_table_falls_back_to_stock_defaults_and_honors_weap_overrides() {
        let mut table = WeaponAssetTable::new();
        assert!(table.is_empty());

        // Stock fallbacks without any .weap loaded.
        assert_eq!(
            table.fire_sound(WeaponId::Mp40),
            Some("sound/weapons/mp40/mp40_fire.wav")
        );
        assert_eq!(
            table.reload_sound(WeaponId::Mp40),
            Some("sound/weapons/mp40/mp40_reload.wav")
        );
        assert_eq!(
            table.reload_fast_sound(WeaponId::Mp40),
            Some("sound/weapons/mp40/mp40_reload.wav")
        );
        assert_eq!(
            table.overheat_sound(WeaponId::Sten),
            Some("sound/weapons/sten/sten_heat.wav")
        );
        assert_eq!(table.overheat_sound(WeaponId::Mp40), None);
        assert_eq!(table.weapon_icon(WeaponId::Mp40), Some("icons/iconw_mp40"));
        assert_eq!(
            table.weapon_selected_icon(WeaponId::Mp40),
            Some("icons/iconw_mp40_1_select")
        );
        assert_eq!(table.weapon_icon_scale(WeaponId::Mp40), 2.0);
        assert_eq!(table.weapon_icon_scale(WeaponId::Knife), 1.0);
        assert_eq!(
            weap_file_path(WeaponId::Mp40).as_deref(),
            Some("weapons/mp40.weap")
        );
        assert_eq!(weap_file_path(WeaponId::None), None);

        // Mod .weap script overriding MP40 fire/reload/icon fields (partial override keeps stock
        // fallback for omitted keys, and empty strings do not clobber defaults).
        let mod_mp40 = r#"weaponDef {
            client {
                standModel          "models/weapons2/mp40/mp40_stand.mdc"
                flashSound          "sound/custom/mp40_a.wav"
                flashSound          "sound/custom/mp40_b.wav"
                flashEchoSound      "sound/custom/mp40_far.wav"
                lastShotSound       "sound/custom/mp40_last.wav"
                reloadSound         ""
                reloadFastSound     "sound/custom/mp40_fast.wav"
                noAmmoSound         "sound/custom/dry.wav"
                weaponIcon          "icons/custom_mp40"
                weaponIconScale     1.5
                weaponSelectedIcon  "icons/custom_mp40_sel"
                weaponSimpleIcon    "simpleicons/custom_mp40"
                weaponSimpleIconScale 2 1
                weaponCardIcon      "gfx/limbo/custom_card"
                weaponCardScale     1 1
                weaponCardPointS    0 1
                weaponCardPointT    0.5 0.75
                impactSound {
                    default 5 "sound/weapons/impact/stone"
                }
                firstPerson {
                    model "models/weapons2/mp40/v_mp40.md3"
                }
            }
        }"#;
        table.load_weap_text(WeaponId::Mp40, mod_mp40).unwrap();
        assert_eq!(table.len(), 1);
        assert_eq!(
            table.fire_sound(WeaponId::Mp40),
            Some("sound/custom/mp40_a.wav")
        );
        assert_eq!(
            table.fire_sound_variant(WeaponId::Mp40, 1),
            Some("sound/custom/mp40_b.wav")
        );
        assert_eq!(
            table.fire_sound_variant(WeaponId::Mp40, 2),
            Some("sound/custom/mp40_a.wav")
        );
        assert_eq!(
            table.flash_echo_sound(WeaponId::Mp40),
            Some("sound/custom/mp40_far.wav")
        );
        assert_eq!(
            table.last_shot_sound(WeaponId::Mp40),
            Some("sound/custom/mp40_last.wav")
        );
        // Empty reloadSound "" falls back to stock MP40 reload sound.
        assert_eq!(
            table.reload_sound(WeaponId::Mp40),
            Some("sound/weapons/mp40/mp40_reload.wav")
        );
        assert_eq!(
            table.reload_fast_sound(WeaponId::Mp40),
            Some("sound/custom/mp40_fast.wav")
        );
        assert_eq!(
            table.no_ammo_sound(WeaponId::Mp40),
            Some("sound/custom/dry.wav")
        );
        assert_eq!(table.weapon_icon(WeaponId::Mp40), Some("icons/custom_mp40"));
        assert_eq!(
            table.weapon_selected_icon(WeaponId::Mp40),
            Some("icons/custom_mp40_sel")
        );
        assert_eq!(table.weapon_icon_scale(WeaponId::Mp40), 1.5);
        assert_eq!(
            table.weapon_simple_icon(WeaponId::Mp40),
            Some("simpleicons/custom_mp40")
        );
        assert_eq!(
            table.weapon_simple_icon_scale(WeaponId::Mp40),
            Some([2.0, 1.0])
        );
        assert_eq!(
            table.weapon_card_icon(WeaponId::Mp40),
            Some("gfx/limbo/custom_card")
        );
        assert_eq!(table.weapon_card_point_t(WeaponId::Mp40), Some([0.5, 0.75]));

        // Overriding Sten overheat sound while keeping stock fire/reload sounds.
        let mod_sten = r#"weaponDef { client { overheatSound "sound/custom/sten_hiss.wav" } }"#;
        table.load_weap_text(WeaponId::Sten, mod_sten).unwrap();
        assert_eq!(
            table.overheat_sound(WeaponId::Sten),
            Some("sound/custom/sten_hiss.wav")
        );
        assert_eq!(
            table.fire_sound(WeaponId::Sten),
            Some("sound/weapons/sten/sten_fire.wav")
        );
        assert_eq!(
            table.last_shot_sound(WeaponId::Sten),
            Some("sound/weapons/sten/sten_fire.wav")
        );

        // Invalid script returns an error.
        assert!(WeaponAssetOverride::parse_weap("client { }").is_err());

        // ET:Legacy counted sound groups (`CG_RW_ParseWeaponSound`): `<n> "<prefix>"` registers
        // `<prefix>1.wav` .. `<prefix><n>.wav`, capped at `MAX_WEAPON_SOUNDS`.
        let legacy_knife = r#"weaponDef { client {
            flashSound 3 "sound/weapons/knife/knife_slash"
            lastShotSound 9 "sound/custom/last_"
            missileFallSound 3 "sound/weapons/artillery/artillery_fly_"
            reloadSound "sound/custom/reload.wav"
        } }"#;
        let ov = WeaponAssetOverride::parse_weap(legacy_knife).unwrap();
        assert_eq!(
            ov.fire_sounds,
            [
                "sound/weapons/knife/knife_slash1.wav",
                "sound/weapons/knife/knife_slash2.wav",
                "sound/weapons/knife/knife_slash3.wav",
            ]
        );
        assert_eq!(ov.last_shot_sounds.len(), MAX_WEAPON_SOUNDS);
        assert_eq!(ov.last_shot_sounds[4], "sound/custom/last_5.wav");
        assert_eq!(
            ov.missile_fall_sound.as_deref(),
            Some("sound/weapons/artillery/artillery_fly_1.wav")
        );
        assert_eq!(ov.reload_sound.as_deref(), Some("sound/custom/reload.wav"));

        table.clear();
        assert!(table.is_empty());
        assert_eq!(
            table.fire_sound(WeaponId::Mp40),
            Some("sound/weapons/mp40/mp40_fire.wav")
        );
    }

    #[test]
    fn viewmodel_springs_are_frame_rate_independent_across_60_240_360_fps() {
        let simulate_one_second = |fps: u32| -> ViewModelState {
            let ps = PlayerState {
                weapon: WeaponId::Mp40.as_i32(),
                velocity: Vec3::ZERO,
                ..PlayerState::default()
            };
            let mut vm = ViewModelState::new(WeaponId::Mp40, 90.0);
            vm.on_fire();
            // Seed non-zero bob, sway, and FOV delta to exercise every exponential damper + spring.
            vm.bob_offset = Vec3::new(0.4, -0.5, 0.3);
            vm.sway_angles = Vec3::new(2.5, -3.0, -1.8);
            vm.current_fov_deg = 70.0;
            let dt = 1.0 / (fps as f32);
            for _ in 0..fps {
                vm.update(&ps, dt, Vec2::ZERO, 90.0);
            }
            vm
        };

        // Check mid-flight (0.15 s) where recoil spring is actively oscillating, AND full 1.0 s.
        let simulate_duration = |fps: u32, duration_sec: f32| -> ViewModelState {
            let ps = PlayerState {
                weapon: WeaponId::Mp40.as_i32(),
                velocity: Vec3::new(280.0, 0.0, 0.0),
                ..PlayerState::default()
            };
            let mut vm = ViewModelState::new(WeaponId::Mp40, 90.0);
            vm.on_fire();
            vm.sway_angles = Vec3::new(2.5, -3.0, -1.8);
            vm.current_fov_deg = 70.0;
            let steps = (duration_sec * fps as f32).round() as u32;
            let dt = duration_sec / (steps as f32);
            for _ in 0..steps {
                vm.update(&ps, dt, Vec2::ZERO, 90.0);
            }
            vm
        };

        let mid_60 = simulate_duration(60, 0.15);
        let mid_240 = simulate_duration(240, 0.15);
        let mid_360 = simulate_duration(360, 0.15);
        assert!(mid_60.recoil_offset.length() > 0.1, "spring must be active");
        for other in [&mid_240, &mid_360] {
            assert!(
                (mid_60.recoil_offset - other.recoil_offset).length() < 1e-4,
                "mid-flight recoil_offset diverged: {:?} vs {:?}",
                mid_60.recoil_offset,
                other.recoil_offset
            );
            assert!(
                (mid_60.recoil_velocity - other.recoil_velocity).length() < 1e-3,
                "mid-flight recoil_velocity diverged: {:?} vs {:?}",
                mid_60.recoil_velocity,
                other.recoil_velocity
            );
            assert!(
                (mid_60.recoil_angles - other.recoil_angles).length() < 1e-4,
                "mid-flight recoil_angles diverged"
            );
            assert!(
                (mid_60.sway_angles - other.sway_angles).length() < 1e-4,
                "mid-flight sway_angles diverged"
            );
            assert!(
                (mid_60.bob_offset - other.bob_offset).length() < 1e-4,
                "mid-flight bob_offset diverged"
            );
            assert!(
                (mid_60.current_fov_deg - other.current_fov_deg).abs() < 1e-3,
                "mid-flight FOV diverged"
            );
        }

        let end_60 = simulate_one_second(60);
        let end_240 = simulate_one_second(240);
        let end_360 = simulate_one_second(360);
        for other in [&end_240, &end_360] {
            assert!((end_60.recoil_offset - other.recoil_offset).length() < 1e-4);
            assert!((end_60.recoil_angles - other.recoil_angles).length() < 1e-4);
            assert!((end_60.sway_angles - other.sway_angles).length() < 1e-4);
            assert!((end_60.bob_offset - other.bob_offset).length() < 1e-4);
            assert!((end_60.current_fov_deg - other.current_fov_deg).abs() < 1e-3);
        }

        // Non-finite, negative, and huge alt-tab dt spikes must never produce NaN or explode.
        let ps = PlayerState {
            weapon: WeaponId::Mp40.as_i32(),
            ..PlayerState::default()
        };
        let mut guarded = ViewModelState::new(WeaponId::Mp40, 90.0);
        guarded.on_fire();
        for bad_dt in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0, 5.0] {
            guarded.update(&ps, bad_dt, Vec2::new(f32::NAN, f32::INFINITY), f32::NAN);
            assert!(guarded.recoil_offset.is_finite());
            assert!(guarded.recoil_velocity.is_finite());
            assert!(guarded.recoil_angles.is_finite());
            assert!(guarded.sway_angles.is_finite());
            assert!(guarded.bob_offset.is_finite());
            assert!(guarded.current_fov_deg.is_finite());
        }
        assert_eq!(clamp_viewmodel_dt(f32::NAN), 0.0);
        assert_eq!(clamp_viewmodel_dt(-0.5), 0.0);
        assert_eq!(clamp_viewmodel_dt(5.0), 0.1);
    }

    #[test]
    fn weapon_asset_table_projects_surface_bounce_and_impact_sounds() {
        let script = r#"weaponDef {
            client {
                impactSoundRange  600
                impactSoundVolume 96
                missileBouncingSound {
                    default "sound/custom/bounce_default.wav"
                    gravel  2 "sound/custom/bounce_gravel_"
                }
                impactSound {
                    default "sound/custom/impact_default.wav"
                    far     "sound/custom/impact_far.wav"
                    wood    "sound/custom/impact_wood.wav"
                }
            }
        }"#;
        let mut table = WeaponAssetTable::new();
        table
            .load_weap_text(WeaponId::GrenadeLauncher, script)
            .unwrap();
        assert_eq!(
            table.missile_bouncing_sound(WeaponId::GrenadeLauncher, SoundSurface::Gravel, 1),
            Some("sound/custom/bounce_gravel_2.wav")
        );
        // Unspecified surface falls back to `default`.
        assert_eq!(
            table.missile_bouncing_sound(WeaponId::GrenadeLauncher, SoundSurface::Metal, 0),
            Some("sound/custom/bounce_default.wav")
        );
        assert_eq!(
            table.impact_sound(WeaponId::GrenadeLauncher, SoundSurface::Wood, 0, true),
            Some("sound/custom/impact_wood.wav")
        );
        assert_eq!(
            table.impact_sound(WeaponId::GrenadeLauncher, SoundSurface::Glass, 0, true),
            Some("sound/custom/impact_default.wav")
        );
        assert_eq!(
            table.impact_sound(WeaponId::GrenadeLauncher, SoundSurface::Glass, 0, false),
            None
        );
        assert_eq!(
            table.impact_sound(WeaponId::GrenadeLauncher, SoundSurface::Far, 0, false),
            Some("sound/custom/impact_far.wav")
        );
        assert_eq!(
            table.impact_sound_range(WeaponId::GrenadeLauncher),
            Some(600)
        );
        assert_eq!(
            table.impact_sound_volume(WeaponId::GrenadeLauncher),
            Some(96)
        );
    }
}
