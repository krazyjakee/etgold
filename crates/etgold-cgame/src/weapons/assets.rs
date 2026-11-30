//! Stock `.weap` file names, weapon HUD icon paths, and [`WeaponAssetTable`] overrides.

use std::collections::BTreeMap;

use etgold_models::{SoundSurface, W_MAX_SND_SURF, WeaponFile, WeaponParseDiagnostic};
use serde::{Deserialize, Serialize};

use super::{WeaponCategory, WeaponId};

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
    pub pickup_sound: Option<String>,
    /// `flashSound` entries (primary fire; ET supports up to 4 variants).
    pub fire_sounds: Vec<String>,
    /// `flashEchoSound` entries (distant echo; ET supports up to 4 variants).
    pub flash_echo_sounds: Vec<String>,
    /// `lastShotSound` entries (last round in clip; ET supports up to 4 variants).
    pub last_shot_sounds: Vec<String>,
    pub ready_sound: Option<String>,
    pub firing_sound: Option<String>,
    pub overheat_sound: Option<String>,
    pub reload_sound: Option<String>,
    pub reload_fast_sound: Option<String>,
    pub spinup_sound: Option<String>,
    pub spindown_sound: Option<String>,
    pub switch_sound: Option<String>,
    pub no_ammo_sound: Option<String>,
    pub missile_sound: Option<String>,
    pub missile_fall_sound: Option<String>,
    /// `missileBouncingSound { <surface> ... }` per-[`SoundSurface`] bounce clips.
    pub missile_bouncing_sounds: [Vec<String>; W_MAX_SND_SURF],
    /// `impactSound { <surface> ... }` per-[`SoundSurface`] impact / explosion clips.
    pub impact_sounds: [Vec<String>; W_MAX_SND_SURF],
    pub impact_sound_range: Option<i32>,
    pub impact_sound_volume: Option<i32>,
    pub weapon_icon: Option<String>,
    pub weapon_icon_scale: Option<f32>,
    pub weapon_selected_icon: Option<String>,
    pub weapon_simple_icon: Option<String>,
    pub weapon_simple_icon_scale: Option<[f32; 2]>,
    pub weapon_card_icon: Option<String>,
    pub weapon_card_scale: Option<[f32; 2]>,
    pub weapon_card_point_s: Option<[f32; 2]>,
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
    /// Parse sound and icon keys from a `.weap` script via the shared [`WeaponFile`] parser.
    pub fn parse_weap(text: &str) -> Result<Self, String> {
        WeaponFile::parse(text)
            .map(Self::from)
            .map_err(|err| err.to_string())
    }

    /// Parse sound and icon keys from a `.weap` script via [`WeaponFile::parse_with_diagnostics`],
    /// preserving non-fatal parser diagnostics for malformed optional fields.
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

    /// Project a shared [`WeaponFile`] into this table for `id` without re-parsing.
    pub fn set_from_weapon_file(&mut self, id: WeaponId, file: &WeaponFile) {
        self.set_override(id, WeaponAssetOverride::from(file));
    }

    /// Parse raw `.weap` script text through the shared [`WeaponFile`] parser and register its
    /// sound/icon overrides for `id`, logging any non-fatal diagnostics.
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
