//! Complete Wolfenstein: Enemy Territory weapon catalog (`WeaponId`, `WeaponDef`) and
//! first-person viewmodel animation/recoil/overheat/spread state (`ViewModelState`) for Issue #26.

use etgold_net::PlayerState;
use etgold_physics::{EntityFlags, PmFlags};
use glam::{Vec2, Vec3};
use serde::{Deserialize, Serialize};

/// Exact Wolfenstein: Enemy Territory / ET:Legacy `weapon_t` enumeration.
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
    /// Panzerfaust anti-tank rocket launcher (`WP_PANZERFAUST = 5`).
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
    /// Allied Engineer M1 Garand carbine (`WP_CARBINE = 24`).
    Carbine = 24,
    /// Allied Covert Ops M1 Garand sniper rifle (`WP_GARAND = 25`).
    Garand = 25,
    /// Engineer landmine (`WP_LANDMINE = 26`).
    Landmine = 26,
    /// Covert Ops satchel charge (`WP_SATCHEL = 27`).
    Satchel = 27,
    /// Covert Ops satchel radio detonator (`WP_SATCHEL_DET = 28`).
    SatchelDet = 28,
    /// Covert Ops smoke grenade (`WP_SMOKE_BOMB = 30`).
    SmokeGrenade = 30,
    /// Soldier Mobile MG42 (`WP_MOBILE_MG42 = 31`).
    MobileMg42 = 31,
    /// Axis Covert Ops K43 rifle (`WP_K43 = 32`).
    K43 = 32,
    /// Covert Ops FG42 paratroop rifle (`WP_FG42 = 33`).
    Fg42 = 33,
    /// Soldier 81mm Mortar (undeployed) (`WP_MORTAR = 35`).
    Mortar = 35,
    /// Dual Akimbo Colt pistols (`WP_AKIMBO_COLT = 37`).
    AkimboColt = 37,
    /// Dual Akimbo Luger pistols (`WP_AKIMBO_LUGER = 38`).
    AkimboLuger = 38,
    /// Axis Kar98k GPG40 rifle grenade (`WP_GPG40 = 39`).
    Gpg40 = 39,
    /// Allied Garand M7 rifle grenade (`WP_M7 = 40`).
    M7 = 40,
    /// Covert Ops silenced Colt (`WP_SILENCED_COLT = 41`).
    SilencedColt = 41,
    /// Allied Covert Ops scoped Garand (`WP_GARAND_SCOPE = 42`).
    GarandScope = 42,
    /// Axis Covert Ops scoped K43 (`WP_K43_SCOPE = 43`).
    K43Scope = 43,
    /// Covert Ops scoped FG42 (`WP_FG42_SCOPE = 44`).
    Fg42Scope = 44,
    /// Soldier Mortar deployed firing mode (`WP_MORTAR_SET = 45`).
    MortarSet = 45,
    /// Medic self-adrenaline needle (`WP_MEDIC_ADRENALINE = 46`).
    Adrenaline = 46,
    /// Dual Akimbo silenced Colts (`WP_AKIMBO_SILENCEDCOLT = 47`).
    AkimboSilencedColt = 47,
    /// Dual Akimbo silenced Lugers (`WP_AKIMBO_SILENCEDLUGER = 48`).
    AkimboSilencedLuger = 48,
    /// Soldier Mobile MG42 bipod deployed (`WP_MOBILE_MG42_SET = 49`).
    MobileMg42Set = 49,
}

impl WeaponId {
    /// Complete list of all supported W:ET player weapons.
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
    ];

    /// Decode a Protocol 84 wire weapon integer into [`WeaponId`].
    #[must_use]
    pub const fn from_i32(v: i32) -> Option<Self> {
        match v {
            0 => Some(Self::None),
            1 => Some(Self::Knife),
            2 => Some(Self::Luger),
            3 => Some(Self::Mp40),
            4 => Some(Self::GrenadeLauncher),
            5 => Some(Self::Panzerfaust),
            6 => Some(Self::Flamethrower),
            7 => Some(Self::Colt),
            8 => Some(Self::Thompson),
            9 => Some(Self::GrenadePineapple),
            10 => Some(Self::Sten),
            11 => Some(Self::MedicSyringe),
            12 => Some(Self::AmmoPack),
            13 => Some(Self::Artillery),
            14 => Some(Self::SilencedLuger),
            15 => Some(Self::Dynamite),
            19 => Some(Self::Medpack),
            20 => Some(Self::Binoculars),
            21 => Some(Self::Pliers),
            22 => Some(Self::SmokeMarker),
            23 => Some(Self::Kar98),
            24 => Some(Self::Carbine),
            25 => Some(Self::Garand),
            26 => Some(Self::Landmine),
            27 => Some(Self::Satchel),
            28 => Some(Self::SatchelDet),
            30 => Some(Self::SmokeGrenade),
            31 => Some(Self::MobileMg42),
            32 => Some(Self::K43),
            33 => Some(Self::Fg42),
            35 => Some(Self::Mortar),
            37 => Some(Self::AkimboColt),
            38 => Some(Self::AkimboLuger),
            39 => Some(Self::Gpg40),
            40 => Some(Self::M7),
            41 => Some(Self::SilencedColt),
            42 => Some(Self::GarandScope),
            43 => Some(Self::K43Scope),
            44 => Some(Self::Fg42Scope),
            45 => Some(Self::MortarSet),
            46 => Some(Self::Adrenaline),
            47 => Some(Self::AkimboSilencedColt),
            48 => Some(Self::AkimboSilencedLuger),
            49 => Some(Self::MobileMg42Set),
            _ => None,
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

def_weapon!(DEF_NONE, id: WeaponId::None, name: "None", cat: WeaponCategory::None, clip: 0, max_ammo: 0, fire_ms: 0, reload_ms: 0, draw_ms: 0, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.0, 0.0), dmg: 0, scope: None, vmodel: "", wmodel: "", fire_snd: "", reload_snd: "", overheat_snd: None, charge: false);
def_weapon!(DEF_KNIFE, id: WeaponId::Knife, name: "Knife", cat: WeaponCategory::Melee, clip: 0, max_ammo: 0, fire_ms: 400, reload_ms: 0, draw_ms: 250, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.4, 0.2), dmg: 10, scope: None, vmodel: "models/weapons2/knife/v_knife.md3", wmodel: "models/weapons2/knife/knife.md3", fire_snd: "sound/weapons/knife/knife_slash1.wav", reload_snd: "", overheat_snd: None, charge: false);
def_weapon!(DEF_LUGER, id: WeaponId::Luger, name: "Luger 9mm", cat: WeaponCategory::Pistol, clip: 8, max_ammo: 24, fire_ms: 175, reload_ms: 1500, draw_ms: 350, overheat: (0, 0, 0.0), spread: 600.0, recoil: (1.2, 0.3), dmg: 18, scope: None, vmodel: "models/weapons2/luger/v_luger.md3", wmodel: "models/weapons2/luger/luger.md3", fire_snd: "sound/weapons/luger/luger_fire.wav", reload_snd: "sound/weapons/luger/luger_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_SILENCED_LUGER, id: WeaponId::SilencedLuger, name: "Silenced Luger", cat: WeaponCategory::Pistol, clip: 8, max_ammo: 24, fire_ms: 175, reload_ms: 1500, draw_ms: 350, overheat: (0, 0, 0.0), spread: 600.0, recoil: (1.0, 0.25), dmg: 18, scope: None, vmodel: "models/weapons2/luger/v_luger.md3", wmodel: "models/weapons2/luger/luger.md3", fire_snd: "sound/weapons/luger/luger_silencer.wav", reload_snd: "sound/weapons/luger/luger_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_COLT, id: WeaponId::Colt, name: "Colt .45", cat: WeaponCategory::Pistol, clip: 8, max_ammo: 24, fire_ms: 175, reload_ms: 1500, draw_ms: 350, overheat: (0, 0, 0.0), spread: 600.0, recoil: (1.2, 0.3), dmg: 18, scope: None, vmodel: "models/weapons2/colt/v_colt.md3", wmodel: "models/weapons2/colt/colt.md3", fire_snd: "sound/weapons/colt/colt_fire.wav", reload_snd: "sound/weapons/colt/colt_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_SILENCED_COLT, id: WeaponId::SilencedColt, name: "Silenced Colt", cat: WeaponCategory::Pistol, clip: 8, max_ammo: 24, fire_ms: 175, reload_ms: 1500, draw_ms: 350, overheat: (0, 0, 0.0), spread: 600.0, recoil: (1.0, 0.25), dmg: 18, scope: None, vmodel: "models/weapons2/colt/v_colt.md3", wmodel: "models/weapons2/colt/colt.md3", fire_snd: "sound/weapons/colt/colt_silencer.wav", reload_snd: "sound/weapons/colt/colt_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_AKIMBO_COLT, id: WeaponId::AkimboColt, name: "Akimbo Colts", cat: WeaponCategory::Pistol, clip: 16, max_ammo: 48, fire_ms: 120, reload_ms: 2100, draw_ms: 400, overheat: (0, 0, 0.0), spread: 650.0, recoil: (1.1, 0.35), dmg: 18, scope: None, vmodel: "models/weapons2/colt/v_colt.md3", wmodel: "models/weapons2/colt/colt.md3", fire_snd: "sound/weapons/colt/colt_fire.wav", reload_snd: "sound/weapons/colt/colt_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_AKIMBO_LUGER, id: WeaponId::AkimboLuger, name: "Akimbo Lugers", cat: WeaponCategory::Pistol, clip: 16, max_ammo: 48, fire_ms: 120, reload_ms: 2100, draw_ms: 400, overheat: (0, 0, 0.0), spread: 650.0, recoil: (1.1, 0.35), dmg: 18, scope: None, vmodel: "models/weapons2/luger/v_luger.md3", wmodel: "models/weapons2/luger/luger.md3", fire_snd: "sound/weapons/luger/luger_fire.wav", reload_snd: "sound/weapons/luger/luger_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_AKIMBO_SILENCED_COLT, id: WeaponId::AkimboSilencedColt, name: "Akimbo Silenced Colts", cat: WeaponCategory::Pistol, clip: 16, max_ammo: 48, fire_ms: 120, reload_ms: 2100, draw_ms: 400, overheat: (0, 0, 0.0), spread: 650.0, recoil: (1.0, 0.3), dmg: 18, scope: None, vmodel: "models/weapons2/colt/v_colt.md3", wmodel: "models/weapons2/colt/colt.md3", fire_snd: "sound/weapons/colt/colt_silencer.wav", reload_snd: "sound/weapons/colt/colt_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_AKIMBO_SILENCED_LUGER, id: WeaponId::AkimboSilencedLuger, name: "Akimbo Silenced Lugers", cat: WeaponCategory::Pistol, clip: 16, max_ammo: 48, fire_ms: 120, reload_ms: 2100, draw_ms: 400, overheat: (0, 0, 0.0), spread: 650.0, recoil: (1.0, 0.3), dmg: 18, scope: None, vmodel: "models/weapons2/luger/v_luger.md3", wmodel: "models/weapons2/luger/luger.md3", fire_snd: "sound/weapons/luger/luger_silencer.wav", reload_snd: "sound/weapons/luger/luger_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_MP40, id: WeaponId::Mp40, name: "MP 40", cat: WeaponCategory::Smg, clip: 32, max_ammo: 96, fire_ms: 112, reload_ms: 2400, draw_ms: 450, overheat: (0, 0, 0.0), spread: 400.0, recoil: (0.85, 0.35), dmg: 18, scope: None, vmodel: "models/weapons2/mp40/v_mp40.md3", wmodel: "models/weapons2/mp40/mp40.md3", fire_snd: "sound/weapons/mp40/mp40_fire.wav", reload_snd: "sound/weapons/mp40/mp40_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_THOMPSON, id: WeaponId::Thompson, name: "Thompson", cat: WeaponCategory::Smg, clip: 30, max_ammo: 90, fire_ms: 112, reload_ms: 2400, draw_ms: 450, overheat: (0, 0, 0.0), spread: 400.0, recoil: (0.85, 0.35), dmg: 18, scope: None, vmodel: "models/weapons2/thompson/v_thompson.md3", wmodel: "models/weapons2/thompson/thompson.md3", fire_snd: "sound/weapons/thompson/thompson_fire.wav", reload_snd: "sound/weapons/thompson/thompson_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_STEN, id: WeaponId::Sten, name: "Sten Mk II", cat: WeaponCategory::Smg, clip: 32, max_ammo: 96, fire_ms: 112, reload_ms: 2600, draw_ms: 450, overheat: (700, 50, 200.0), spread: 200.0, recoil: (0.65, 0.25), dmg: 14, scope: None, vmodel: "models/weapons2/sten/v_sten.md3", wmodel: "models/weapons2/sten/sten.md3", fire_snd: "sound/weapons/sten/sten_fire.wav", reload_snd: "sound/weapons/sten/sten_reload.wav", overheat_snd: Some("sound/weapons/sten/sten_heat.wav"), charge: false);
def_weapon!(DEF_FG42, id: WeaponId::Fg42, name: "FG 42 Paratroop Rifle", cat: WeaponCategory::Rifle, clip: 20, max_ammo: 40, fire_ms: 100, reload_ms: 2100, draw_ms: 500, overheat: (0, 0, 0.0), spread: 500.0, recoil: (1.0, 0.4), dmg: 15, scope: None, vmodel: "models/weapons2/fg42/v_fg42.md3", wmodel: "models/weapons2/fg42/fg42.md3", fire_snd: "sound/weapons/fg42/fg42_fire.wav", reload_snd: "sound/weapons/fg42/fg42_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_FG42_SCOPE, id: WeaponId::Fg42Scope, name: "FG 42 Scoped", cat: WeaponCategory::ScopedRifle, clip: 20, max_ammo: 40, fire_ms: 400, reload_ms: 2100, draw_ms: 300, overheat: (0, 0, 0.0), spread: 200.0, recoil: (1.8, 0.45), dmg: 30, scope: Some(25.0), vmodel: "models/weapons2/fg42/v_fg42.md3", wmodel: "models/weapons2/fg42/fg42.md3", fire_snd: "sound/weapons/fg42/fg42_fire.wav", reload_snd: "sound/weapons/fg42/fg42_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_GARAND, id: WeaponId::Garand, name: "M1 Garand", cat: WeaponCategory::Rifle, clip: 10, max_ammo: 20, fire_ms: 250, reload_ms: 2000, draw_ms: 450, overheat: (0, 0, 0.0), spread: 250.0, recoil: (1.5, 0.35), dmg: 34, scope: None, vmodel: "models/weapons2/garand/v_garand.md3", wmodel: "models/weapons2/garand/garand.md3", fire_snd: "sound/weapons/garand/garand_fire.wav", reload_snd: "sound/weapons/garand/garand_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_GARAND_SCOPE, id: WeaponId::GarandScope, name: "M1 Garand Scoped", cat: WeaponCategory::ScopedRifle, clip: 10, max_ammo: 20, fire_ms: 700, reload_ms: 2000, draw_ms: 300, overheat: (0, 0, 0.0), spread: 100.0, recoil: (2.4, 0.4), dmg: 50, scope: Some(16.0), vmodel: "models/weapons2/garand/v_garand.md3", wmodel: "models/weapons2/garand/garand.md3", fire_snd: "sound/weapons/garand/garand_silencer.wav", reload_snd: "sound/weapons/garand/garand_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_CARBINE, id: WeaponId::Carbine, name: "M1 Garand (Eng)", cat: WeaponCategory::Rifle, clip: 10, max_ammo: 20, fire_ms: 250, reload_ms: 2000, draw_ms: 450, overheat: (0, 0, 0.0), spread: 250.0, recoil: (1.5, 0.35), dmg: 34, scope: None, vmodel: "models/weapons2/garand/v_garand.md3", wmodel: "models/weapons2/garand/garand.md3", fire_snd: "sound/weapons/garand/garand_fire.wav", reload_snd: "sound/weapons/garand/garand_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_K43, id: WeaponId::K43, name: "K43", cat: WeaponCategory::Rifle, clip: 10, max_ammo: 20, fire_ms: 250, reload_ms: 2000, draw_ms: 450, overheat: (0, 0, 0.0), spread: 250.0, recoil: (1.5, 0.35), dmg: 34, scope: None, vmodel: "models/weapons2/k43/v_k43.md3", wmodel: "models/weapons2/k43/k43.md3", fire_snd: "sound/weapons/k43/k43_fire.wav", reload_snd: "sound/weapons/k43/k43_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_K43_SCOPE, id: WeaponId::K43Scope, name: "K43 Scoped", cat: WeaponCategory::ScopedRifle, clip: 10, max_ammo: 20, fire_ms: 700, reload_ms: 2000, draw_ms: 300, overheat: (0, 0, 0.0), spread: 100.0, recoil: (2.4, 0.4), dmg: 50, scope: Some(16.0), vmodel: "models/weapons2/k43/v_k43.md3", wmodel: "models/weapons2/k43/k43.md3", fire_snd: "sound/weapons/k43/k43_silencer.wav", reload_snd: "sound/weapons/k43/k43_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_KAR98, id: WeaponId::Kar98, name: "Kar98k", cat: WeaponCategory::Rifle, clip: 10, max_ammo: 20, fire_ms: 250, reload_ms: 2000, draw_ms: 450, overheat: (0, 0, 0.0), spread: 250.0, recoil: (1.5, 0.35), dmg: 34, scope: None, vmodel: "models/weapons2/kar98/v_kar98.md3", wmodel: "models/weapons2/kar98/kar98.md3", fire_snd: "sound/weapons/k43/k43_fire.wav", reload_snd: "sound/weapons/k43/k43_reload.wav", overheat_snd: None, charge: false);
def_weapon!(DEF_GPG40, id: WeaponId::Gpg40, name: "GPG40 Rifle Grenade", cat: WeaponCategory::Explosive, clip: 1, max_ammo: 4, fire_ms: 1000, reload_ms: 2200, draw_ms: 500, overheat: (0, 0, 0.0), spread: 100.0, recoil: (3.2, 0.5), dmg: 250, scope: None, vmodel: "models/weapons2/kar98/v_kar98.md3", wmodel: "models/weapons2/kar98/kar98.md3", fire_snd: "sound/weapons/grenade/gren_launch.wav", reload_snd: "sound/weapons/k43/k43_reload.wav", overheat_snd: None, charge: true);
def_weapon!(DEF_M7, id: WeaponId::M7, name: "M7 Rifle Grenade", cat: WeaponCategory::Explosive, clip: 1, max_ammo: 4, fire_ms: 1000, reload_ms: 2200, draw_ms: 500, overheat: (0, 0, 0.0), spread: 100.0, recoil: (3.2, 0.5), dmg: 250, scope: None, vmodel: "models/weapons2/garand/v_garand.md3", wmodel: "models/weapons2/garand/garand.md3", fire_snd: "sound/weapons/grenade/gren_launch.wav", reload_snd: "sound/weapons/garand/garand_reload.wav", overheat_snd: None, charge: true);
def_weapon!(DEF_PANZERFAUST, id: WeaponId::Panzerfaust, name: "Panzerfaust", cat: WeaponCategory::Heavy, clip: 1, max_ammo: 4, fire_ms: 2000, reload_ms: 2000, draw_ms: 750, overheat: (0, 0, 0.0), spread: 0.0, recoil: (4.5, 0.6), dmg: 400, scope: None, vmodel: "models/weapons2/panzerfaust/v_pf.md3", wmodel: "models/weapons2/panzerfaust/pf.md3", fire_snd: "sound/weapons/rocket/rocket_fire.wav", reload_snd: "sound/weapons/rocket/rocket_reload.wav", overheat_snd: None, charge: true);
def_weapon!(DEF_FLAMETHROWER, id: WeaponId::Flamethrower, name: "Flamethrower", cat: WeaponCategory::Heavy, clip: 200, max_ammo: 200, fire_ms: 50, reload_ms: 0, draw_ms: 700, overheat: (0, 0, 0.0), spread: 300.0, recoil: (0.2, 0.15), dmg: 5, scope: None, vmodel: "models/weapons2/flamethrower/v_flamethrower.md3", wmodel: "models/weapons2/flamethrower/flamethrower.md3", fire_snd: "sound/weapons/flamethrower/flamethrower_fire.wav", reload_snd: "", overheat_snd: None, charge: false);
def_weapon!(DEF_MOBILE_MG42, id: WeaponId::MobileMg42, name: "Mobile MG42", cat: WeaponCategory::Heavy, clip: 150, max_ammo: 300, fire_ms: 60, reload_ms: 3500, draw_ms: 800, overheat: (1500, 60, 400.0), spread: 2500.0, recoil: (2.2, 1.4), dmg: 18, scope: None, vmodel: "models/weapons2/mg42/v_mg42.md3", wmodel: "models/weapons2/mg42/mg42.md3", fire_snd: "sound/weapons/mg42/mg42_fire.wav", reload_snd: "sound/weapons/mg42/mg42_reload.wav", overheat_snd: Some("sound/weapons/mg42/mg42_heat.wav"), charge: false);
def_weapon!(DEF_MOBILE_MG42_SET, id: WeaponId::MobileMg42Set, name: "Mobile MG42 (Bipod)", cat: WeaponCategory::Heavy, clip: 150, max_ammo: 300, fire_ms: 60, reload_ms: 3500, draw_ms: 400, overheat: (1500, 60, 400.0), spread: 400.0, recoil: (0.45, 0.25), dmg: 18, scope: None, vmodel: "models/weapons2/mg42/v_mg42.md3", wmodel: "models/weapons2/mg42/mg42.md3", fire_snd: "sound/weapons/mg42/mg42_fire.wav", reload_snd: "sound/weapons/mg42/mg42_reload.wav", overheat_snd: Some("sound/weapons/mg42/mg42_heat.wav"), charge: false);
def_weapon!(DEF_MORTAR, id: WeaponId::Mortar, name: "Mortar", cat: WeaponCategory::Heavy, clip: 1, max_ammo: 12, fire_ms: 2500, reload_ms: 0, draw_ms: 800, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.0, 0.0), dmg: 250, scope: None, vmodel: "models/multiplayer/mortar/v_mortar.md3", wmodel: "models/multiplayer/mortar/mortar_3rd.md3", fire_snd: "sound/weapons/mortar/mortar_fire.wav", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_MORTAR_SET, id: WeaponId::MortarSet, name: "Mortar (Deployed)", cat: WeaponCategory::Heavy, clip: 1, max_ammo: 12, fire_ms: 2500, reload_ms: 0, draw_ms: 400, overheat: (0, 0, 0.0), spread: 50.0, recoil: (3.0, 0.2), dmg: 250, scope: None, vmodel: "models/multiplayer/mortar/v_mortar.md3", wmodel: "models/multiplayer/mortar/mortar_3rd.md3", fire_snd: "sound/weapons/mortar/mortar_fire.wav", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_SYRINGE, id: WeaponId::MedicSyringe, name: "Syringe", cat: WeaponCategory::Tool, clip: 1, max_ammo: 10, fire_ms: 900, reload_ms: 0, draw_ms: 300, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.3, 0.0), dmg: 0, scope: None, vmodel: "models/multiplayer/syringe/v_syringe.md3", wmodel: "models/multiplayer/syringe/syringe.md3", fire_snd: "sound/misc/vo_revive.wav", reload_snd: "", overheat_snd: None, charge: false);
def_weapon!(DEF_MEDPACK, id: WeaponId::Medpack, name: "Medpack", cat: WeaponCategory::Supply, clip: 0, max_ammo: 0, fire_ms: 500, reload_ms: 0, draw_ms: 250, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.2, 0.0), dmg: 0, scope: None, vmodel: "models/multiplayer/medpack/v_medpack.md3", wmodel: "models/multiplayer/medpack/medpack_pickup.md3", fire_snd: "sound/misc/medpack_toss.wav", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_AMMO_PACK, id: WeaponId::AmmoPack, name: "Ammo Pack", cat: WeaponCategory::Supply, clip: 0, max_ammo: 0, fire_ms: 500, reload_ms: 0, draw_ms: 250, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.2, 0.0), dmg: 0, scope: None, vmodel: "models/multiplayer/ammopack/v_ammopack.md3", wmodel: "models/multiplayer/ammopack/ammopack_pickup.md3", fire_snd: "sound/misc/ammopack_toss.wav", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_PLIERS, id: WeaponId::Pliers, name: "Pliers", cat: WeaponCategory::Tool, clip: 0, max_ammo: 0, fire_ms: 200, reload_ms: 0, draw_ms: 250, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.15, 0.0), dmg: 0, scope: None, vmodel: "models/multiplayer/pliers/v_pliers.md3", wmodel: "models/multiplayer/pliers/pliers.md3", fire_snd: "sound/weapons/pliers/pliers_use.wav", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_DYNAMITE, id: WeaponId::Dynamite, name: "Dynamite", cat: WeaponCategory::Explosive, clip: 0, max_ammo: 0, fire_ms: 800, reload_ms: 0, draw_ms: 350, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.3, 0.0), dmg: 400, scope: None, vmodel: "models/multiplayer/dynamite/v_dynamite.md3", wmodel: "models/multiplayer/dynamite/dynamite_3rd.md3", fire_snd: "sound/weapons/dynamite/dynamite_plant.wav", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_LANDMINE, id: WeaponId::Landmine, name: "Landmine", cat: WeaponCategory::Explosive, clip: 0, max_ammo: 0, fire_ms: 800, reload_ms: 0, draw_ms: 350, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.2, 0.0), dmg: 250, scope: None, vmodel: "models/multiplayer/landmine/v_landmine.md3", wmodel: "models/multiplayer/landmine/landmine.md3", fire_snd: "sound/weapons/landmine/mine_plant.wav", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_SATCHEL, id: WeaponId::Satchel, name: "Satchel Charge", cat: WeaponCategory::Explosive, clip: 1, max_ammo: 1, fire_ms: 600, reload_ms: 0, draw_ms: 350, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.3, 0.0), dmg: 250, scope: None, vmodel: "models/multiplayer/satchel/v_satchel.md3", wmodel: "models/multiplayer/satchel/satchel.md3", fire_snd: "sound/weapons/satchel/satchel_toss.wav", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_SATCHEL_DET, id: WeaponId::SatchelDet, name: "Satchel Detonator", cat: WeaponCategory::Tool, clip: 0, max_ammo: 0, fire_ms: 500, reload_ms: 0, draw_ms: 250, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.1, 0.0), dmg: 0, scope: None, vmodel: "models/multiplayer/satchel/v_satchel_radio.md3", wmodel: "models/multiplayer/satchel/satchel_radio.md3", fire_snd: "sound/weapons/satchel/satchel_click.wav", reload_snd: "", overheat_snd: None, charge: false);
def_weapon!(DEF_SMOKE_MARKER, id: WeaponId::SmokeMarker, name: "Airstrike Marker", cat: WeaponCategory::Supply, clip: 0, max_ammo: 0, fire_ms: 800, reload_ms: 0, draw_ms: 300, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.3, 0.0), dmg: 0, scope: None, vmodel: "models/multiplayer/smokegrenade/v_smokegrenade.md3", wmodel: "models/multiplayer/smokegrenade/smokegrenade.md3", fire_snd: "sound/weapons/grenade/gren_throw.wav", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_SMOKE_GRENADE, id: WeaponId::SmokeGrenade, name: "Smoke Grenade", cat: WeaponCategory::Supply, clip: 0, max_ammo: 0, fire_ms: 800, reload_ms: 0, draw_ms: 300, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.3, 0.0), dmg: 0, scope: None, vmodel: "models/multiplayer/smokebomb/v_smokebomb.md3", wmodel: "models/multiplayer/smokebomb/smokebomb.md3", fire_snd: "sound/weapons/grenade/gren_throw.wav", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_BINOCULARS, id: WeaponId::Binoculars, name: "Binoculars", cat: WeaponCategory::Optics, clip: 0, max_ammo: 0, fire_ms: 500, reload_ms: 0, draw_ms: 250, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.0, 0.0), dmg: 0, scope: Some(20.0), vmodel: "models/multiplayer/binocs/v_binocs.md3", wmodel: "models/multiplayer/binocs/binocs.md3", fire_snd: "sound/weapons/artillery/arty_call.wav", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_ARTILLERY, id: WeaponId::Artillery, name: "Artillery", cat: WeaponCategory::Explosive, clip: 0, max_ammo: 0, fire_ms: 1000, reload_ms: 0, draw_ms: 0, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.0, 0.0), dmg: 300, scope: None, vmodel: "", wmodel: "", fire_snd: "sound/weapons/artillery/artillery_expl_1.wav", reload_snd: "", overheat_snd: None, charge: true);
def_weapon!(DEF_GRENADE_AXIS, id: WeaponId::GrenadeLauncher, name: "Axis Grenade", cat: WeaponCategory::Explosive, clip: 1, max_ammo: 4, fire_ms: 800, reload_ms: 0, draw_ms: 300, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.4, 0.0), dmg: 250, scope: None, vmodel: "models/weapons2/grenade/v_pineapple.md3", wmodel: "models/weapons2/grenade/pineapple.md3", fire_snd: "sound/weapons/grenade/gren_throw.wav", reload_snd: "", overheat_snd: None, charge: false);
def_weapon!(DEF_GRENADE_ALLIES, id: WeaponId::GrenadePineapple, name: "Allied Grenade", cat: WeaponCategory::Explosive, clip: 1, max_ammo: 4, fire_ms: 800, reload_ms: 0, draw_ms: 300, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.4, 0.0), dmg: 250, scope: None, vmodel: "models/weapons2/grenade/v_pineapple.md3", wmodel: "models/weapons2/grenade/pineapple.md3", fire_snd: "sound/weapons/grenade/gren_throw.wav", reload_snd: "", overheat_snd: None, charge: false);
def_weapon!(DEF_ADRENALINE, id: WeaponId::Adrenaline, name: "Adrenaline", cat: WeaponCategory::Tool, clip: 1, max_ammo: 1, fire_ms: 1000, reload_ms: 0, draw_ms: 250, overheat: (0, 0, 0.0), spread: 0.0, recoil: (0.2, 0.0), dmg: 0, scope: None, vmodel: "models/multiplayer/syringe/v_adrenaline.md3", wmodel: "models/multiplayer/syringe/syringe.md3", fire_snd: "sound/misc/adrenaline.wav", reload_snd: "", overheat_snd: None, charge: true);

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
    }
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
    /// Reloading magazine/clip.
    Reloading,
    /// Locked out due to barrel overheat (Sten / MG42).
    Overheated,
}

/// Client-side first-person weapon viewmodel dynamics: bob, sway, recoil kick spring, reload/draw
/// animation timers, overheat bar (`0.0..=1.0`), scoped FOV, and crosshair spread radius.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewModelState {
    /// Currently equipped weapon.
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
    /// Remaining reload timer in milliseconds (`0` when not reloading).
    pub reload_timer_ms: i32,
    /// Total reload duration for the current reload in milliseconds.
    pub reload_duration_ms: i32,
    /// Remaining draw/raise timer in milliseconds (`0` when ready).
    pub draw_timer_ms: i32,
    /// Total draw duration in milliseconds.
    pub draw_duration_ms: i32,
    /// Remaining fire cooldown in milliseconds.
    pub fire_cooldown_ms: i32,
    /// Raw weapon heat units (when locally simulated) synced with `overheat`.
    pub heat_units: f32,
    /// Normalized overheat bar in `0.0..=1.0`.
    pub overheat: f32,
    /// `true` when barrel reached `overheat_threshold` and is cooling down.
    pub is_overheated: bool,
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
        Self::new(WeaponId::Knife, 90.0)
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
            reload_timer_ms: 0,
            reload_duration_ms: 0,
            draw_timer_ms: 0,
            draw_duration_ms: def.draw_time_ms as i32,
            fire_cooldown_ms: 0,
            heat_units: 0.0,
            overheat: 0.0,
            is_overheated: false,
            is_scoped: def.scoped_fov_deg.is_some(),
            current_fov_deg: def.scoped_fov_deg.unwrap_or(base_fov_deg),
            crosshair_spread_radius: 4.0,
            recoil_side_sign: 1.0,
        }
    }

    /// Trigger a weapon switch animation to `new_weapon`.
    pub fn on_weapon_switch(&mut self, new_weapon: WeaponId) {
        if new_weapon == self.active_weapon {
            return;
        }
        let def = new_weapon.def();
        self.active_weapon = new_weapon;
        self.draw_duration_ms = def.draw_time_ms as i32;
        self.draw_timer_ms = self.draw_duration_ms;
        self.reload_timer_ms = 0;
        self.reload_duration_ms = 0;
        self.fire_cooldown_ms = 0;
        self.heat_units = 0.0;
        self.overheat = 0.0;
        self.is_overheated = false;
        self.is_scoped = def.scoped_fov_deg.is_some();
        self.anim_state = if self.draw_timer_ms > 0 {
            WeaponAnimState::Raising
        } else {
            WeaponAnimState::Idle
        };
    }

    /// Apply a firing impulse (recoil kick spring, fire cooldown, and barrel heat accumulation).
    pub fn on_fire(&mut self) {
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

        if def.can_overheat() {
            self.heat_units = (self.heat_units + f32::from(def.heat_per_shot))
                .min(f32::from(def.overheat_threshold));
            self.overheat = (self.heat_units / f32::from(def.overheat_threshold)).clamp(0.0, 1.0);
            if self.heat_units >= f32::from(def.overheat_threshold) {
                self.is_overheated = true;
                self.anim_state = WeaponAnimState::Overheated;
            }
        }
    }

    /// Begin a reload animation cycle for the active weapon (no-op if weapon is non-reloadable).
    pub fn on_reload(&mut self) {
        let def = self.active_weapon.def();
        if def.reload_time_ms == 0 {
            return;
        }
        self.reload_duration_ms = def.reload_time_ms as i32;
        self.reload_timer_ms = self.reload_duration_ms;
        self.anim_state = WeaponAnimState::Reloading;
    }

    /// Normalized reload progress in `0.0..=1.0` (`None` when not reloading).
    #[must_use]
    pub fn reload_progress(&self) -> Option<f32> {
        if self.reload_timer_ms > 0 && self.reload_duration_ms > 0 {
            let done = self.reload_duration_ms - self.reload_timer_ms;
            Some((done as f32 / self.reload_duration_ms as f32).clamp(0.0, 1.0))
        } else {
            None
        }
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

    /// Advance timers, spring physics, bob, sway, overheat bar, FOV, and crosshair spread.
    pub fn update(
        &mut self,
        ps: &PlayerState,
        dt_sec: f32,
        look_delta_deg: Vec2,
        base_fov_deg: f32,
    ) {
        let dt = dt_sec.clamp(0.0, 0.2);
        let dt_ms = (dt * 1000.0).round() as i32;

        if let Some(ps_weapon) = WeaponId::from_i32(ps.weapon)
            && ps_weapon != WeaponId::None
            && ps_weapon != self.active_weapon
        {
            self.on_weapon_switch(ps_weapon);
        }

        let def = self.active_weapon.def();

        // Advance draw / reload / fire timers.
        self.draw_timer_ms = (self.draw_timer_ms - dt_ms).max(0);
        self.reload_timer_ms = (self.reload_timer_ms - dt_ms).max(0);
        self.fire_cooldown_ms = (self.fire_cooldown_ms - dt_ms).max(0);

        // Overheat sync: prefer server-replicated `ps.cur_weap_heat` (0..=255) when non-zero;
        // otherwise decay locally simulated heat units.
        if def.can_overheat() {
            if ps.cur_weap_heat > 0 {
                self.overheat = (ps.cur_weap_heat as f32 / 255.0).clamp(0.0, 1.0);
                self.heat_units = self.overheat * f32::from(def.overheat_threshold);
                if ps.cur_weap_heat >= 255 {
                    self.is_overheated = true;
                }
            } else if self.fire_cooldown_ms == 0 {
                self.heat_units = (self.heat_units - def.cool_rate_per_sec * dt).max(0.0);
                self.overheat =
                    (self.heat_units / f32::from(def.overheat_threshold)).clamp(0.0, 1.0);
                if self.heat_units <= 0.0 {
                    self.is_overheated = false;
                }
            }
        } else {
            self.heat_units = 0.0;
            self.overheat = 0.0;
            self.is_overheated = false;
        }

        // Update animation FSM state.
        self.anim_state = if self.draw_timer_ms > 0 {
            WeaponAnimState::Raising
        } else if self.reload_timer_ms > 0 {
            WeaponAnimState::Reloading
        } else if self.is_overheated {
            WeaponAnimState::Overheated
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

        // Look sway (lagged spring damping toward 0).
        let target_sway = Vec3::new(
            (look_delta_deg.x * 0.15).clamp(-4.0, 4.0),
            (-look_delta_deg.y * 0.15).clamp(-4.0, 4.0),
            (-look_delta_deg.y * 0.1).clamp(-3.0, 3.0),
        );
        let sway_blend = 1.0 - (-dt * 14.0).exp();
        self.sway_angles = self.sway_angles.lerp(target_sway, sway_blend);

        // Critically-damped recoil kick spring (`F = -k*x - c*v`).
        let stiffness = 180.0_f32;
        let damping = 22.0_f32;
        let accel = -stiffness * self.recoil_offset - damping * self.recoil_velocity;
        self.recoil_velocity += accel * dt;
        self.recoil_offset += self.recoil_velocity * dt;
        let angle_decay = (-dt * 14.0).exp();
        self.recoil_angles *= angle_decay;

        // Scoped FOV.
        self.is_scoped = def.scoped_fov_deg.is_some();
        let target_fov = def
            .scoped_fov_deg
            .unwrap_or(base_fov_deg.clamp(60.0, 120.0));
        let fov_blend = 1.0 - (-dt * 20.0).exp();
        self.current_fov_deg += (target_fov - self.current_fov_deg) * fov_blend;

        // Crosshair spread radius (accounts for weapon base spread, stance, speed, and server
        // `aim_spread_scale`).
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
    fn viewmodel_overheat_recoil_and_scoped_fov_behave_accurately() {
        let ps = PlayerState {
            weapon: WeaponId::Sten.as_i32(),
            ..PlayerState::default()
        };
        let mut vm = ViewModelState::new(WeaponId::Sten, 90.0);

        // Fire 14 rounds of Sten (14 * 50 = 700 threshold -> overheated!).
        for _ in 0..14 {
            vm.on_fire();
        }
        assert!(vm.is_overheated);
        assert!((vm.overheat - 1.0).abs() < 1e-5);
        assert!(vm.recoil_angles.x < 0.0);

        // Cool down over 4 seconds -> heat returns to 0 and recoil springs back near 0.
        for _ in 0..80 {
            vm.update(&ps, 0.05, Vec2::ZERO, 90.0);
        }
        assert!(!vm.is_overheated);
        assert!(vm.overheat < 1e-4);
        assert!(vm.recoil_offset.length() < 0.05);
        assert!(vm.recoil_angles.length() < 0.05);

        // Switch to scoped Garand -> FOV narrows toward 16° and reload timer works.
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

        vm.on_reload();
        assert_eq!(vm.anim_state, WeaponAnimState::Reloading);
        assert!(vm.reload_progress().is_some());
    }
}
