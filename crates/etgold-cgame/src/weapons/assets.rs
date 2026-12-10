//! `.weap` script sound overrides (`CG_RegisterWeaponFromWeaponFile`) with stock fallbacks.

use super::*;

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

/// Candidate VFS `.weap` script paths (`weapons/<name>.weap`) for an internal weapon ID (`0..64`)
/// on a given [`etgold_physics::GameProfile`].
///
/// Standard weapons (`0..56`) resolve through [`weap_file_path`]; extended community mod weapons
/// (`56..64`) resolve through [`mod_weapon_metadata_for`], with NQ 1.2.9's `stenMk2.weap` tried
/// ahead of 1.3.0's `johnson.weap` for shared slot `WP_NQ_JOHNSON` (wire `54`).
#[must_use]
pub fn weap_file_paths_for(game: etgold_physics::GameProfile, weapon: i32) -> Vec<String> {
    if let Some(id) = WeaponId::from_i32(weapon) {
        return weap_file_path(id).into_iter().collect();
    }
    if matches!(game, etgold_physics::GameProfile::NoQuarter)
        && weapon == etgold_physics::WP_NQ_JOHNSON
    {
        return vec![
            "weapons/stenMk2.weap".to_owned(),
            "weapons/johnson.weap".to_owned(),
        ];
    }
    mod_weapon_metadata_for(game, weapon)
        .map(|meta| format!("weapons/{}.weap", meta.weap_stem))
        .into_iter()
        .collect()
}

/// Metadata for community mod extended weapon slots (`56..62`: Jaymod, silEnT, N!tmod).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModWeaponMeta {
    /// Human-readable HUD name (e.g. `"M97 Shotgun"`, `"PPSh-41"`).
    pub display_name: &'static str,
    /// Expected `.weap` script stem (`weapons/<weap_stem>.weap`).
    pub weap_stem: &'static str,
    /// Weapon bank index (`1..=9`) for bank cycling.
    pub bank_index: usize,
    /// Graceful stock [`WeaponId`] fallback for viewmodels/worldmodels when custom mod `.pk3`
    /// assets are absent.
    pub fallback_weapon: WeaponId,
}

/// Resolve display, `.weap` script stem, bank, and fallback viewmodel metadata for an extended
/// mod weapon slot (`WP_MOD_*` / `WP_NQ_*`) on a given [`etgold_physics::GameProfile`], or `None`
/// for standard / unknown IDs.
#[must_use]
pub const fn mod_weapon_metadata_for(
    game: etgold_physics::GameProfile,
    weapon: i32,
) -> Option<ModWeaponMeta> {
    use etgold_physics::{
        GameProfile, WP_JAY_ADRENALINE_SHARE, WP_JAY_LANDMINE_BBETTY, WP_JAY_LANDMINE_PGAS,
        WP_JAY_MOLOTOV, WP_JAY_POISON_GAS, WP_MOD_ARTILLERY, WP_MOD_POISON_SYRINGE,
        WP_MOD_PORTAL_GUN, WP_MOD_PPSH, WP_MOD_SHOTGUN, WP_MOD_THROWING_KNIFE, WP_MOD_TRIPMINE,
        WP_NQ_BAR, WP_NQ_BAR_SET, WP_NQ_JOHNSON, WP_NQ_JOHNSON_SCOPE, WP_NQ_STG44, WP_NQ_VENOM,
    };
    if matches!(game, GameProfile::Jaymod) {
        return match weapon {
            WP_MOD_SHOTGUN => Some(ModWeaponMeta {
                display_name: "M97 Shotgun",
                weap_stem: "m97",
                bank_index: 3,
                fallback_weapon: WeaponId::Kar98,
            }),
            WP_MOD_POISON_SYRINGE => Some(ModWeaponMeta {
                display_name: "Poison Syringe",
                weap_stem: "poison",
                bank_index: 5,
                fallback_weapon: WeaponId::MedicSyringe,
            }),
            WP_JAY_ADRENALINE_SHARE => Some(ModWeaponMeta {
                display_name: "Adrenaline",
                weap_stem: "adrenaline",
                bank_index: 5,
                fallback_weapon: WeaponId::Adrenaline,
            }),
            WP_JAY_POISON_GAS => Some(ModWeaponMeta {
                display_name: "Poison Gas",
                weap_stem: "poisongas",
                bank_index: 4,
                fallback_weapon: WeaponId::SmokeGrenade,
            }),
            WP_JAY_LANDMINE_BBETTY => Some(ModWeaponMeta {
                display_name: "Bouncing Betty",
                weap_stem: "landmine",
                bank_index: 6,
                fallback_weapon: WeaponId::Landmine,
            }),
            WP_JAY_LANDMINE_PGAS => Some(ModWeaponMeta {
                display_name: "Gas Landmine",
                weap_stem: "landmine",
                bank_index: 6,
                fallback_weapon: WeaponId::Landmine,
            }),
            WP_JAY_MOLOTOV => Some(ModWeaponMeta {
                display_name: "Molotov",
                weap_stem: "molotov",
                bank_index: 4,
                fallback_weapon: WeaponId::GrenadePineapple,
            }),
            _ => None,
        };
    }
    if matches!(game, GameProfile::NoQuarter) {
        return match weapon {
            WP_MOD_SHOTGUN => Some(ModWeaponMeta {
                display_name: "M97 Shotgun",
                weap_stem: "shotgun",
                bank_index: 3,
                fallback_weapon: WeaponId::Kar98,
            }),
            WP_MOD_POISON_SYRINGE => Some(ModWeaponMeta {
                display_name: "Poison Syringe",
                weap_stem: "poison",
                bank_index: 5,
                fallback_weapon: WeaponId::MedicSyringe,
            }),
            WP_NQ_BAR => Some(ModWeaponMeta {
                display_name: "BAR",
                weap_stem: "bar",
                bank_index: 3,
                fallback_weapon: WeaponId::Fg42,
            }),
            WP_NQ_BAR_SET => Some(ModWeaponMeta {
                display_name: "BAR (Deployed)",
                weap_stem: "bar",
                bank_index: 3,
                fallback_weapon: WeaponId::Fg42,
            }),
            WP_NQ_STG44 => Some(ModWeaponMeta {
                display_name: "StG 44",
                weap_stem: "stg44",
                bank_index: 3,
                fallback_weapon: WeaponId::Mp40,
            }),
            WP_NQ_VENOM => Some(ModWeaponMeta {
                display_name: "Venom",
                weap_stem: "venom",
                bank_index: 3,
                fallback_weapon: WeaponId::MobileMg42,
            }),
            // No Quarter 1.2.x `WP_STEN_MKII`; 1.3.0 gives the same wire number (54) to the
            // M1941 Johnson (`weap_file_paths_for` also tries its `johnson.weap`).
            WP_NQ_JOHNSON => Some(ModWeaponMeta {
                display_name: "Sten MkII",
                weap_stem: "stenMk2",
                bank_index: 3,
                fallback_weapon: WeaponId::Sten,
            }),
            WP_NQ_JOHNSON_SCOPE => Some(ModWeaponMeta {
                display_name: "Johnson Scope",
                weap_stem: "johnson",
                bank_index: 3,
                fallback_weapon: WeaponId::Fg42Scope,
            }),
            _ => None,
        };
    }
    match weapon {
        WP_MOD_SHOTGUN => Some(ModWeaponMeta {
            display_name: "M97 Shotgun",
            weap_stem: "shotgun",
            bank_index: 3,
            fallback_weapon: WeaponId::Kar98,
        }),
        WP_MOD_POISON_SYRINGE => Some(ModWeaponMeta {
            display_name: "Poison Syringe",
            weap_stem: "poison",
            bank_index: 5,
            fallback_weapon: WeaponId::MedicSyringe,
        }),
        WP_MOD_THROWING_KNIFE => Some(ModWeaponMeta {
            display_name: "Throwing Knife",
            weap_stem: "knife",
            bank_index: 1,
            fallback_weapon: WeaponId::Knife,
        }),
        WP_MOD_PPSH => Some(ModWeaponMeta {
            display_name: "PPSh-41",
            weap_stem: "ppsh",
            bank_index: 3,
            fallback_weapon: WeaponId::Mp40,
        }),
        WP_MOD_TRIPMINE => Some(ModWeaponMeta {
            display_name: "Tripmine",
            weap_stem: "tripmine",
            bank_index: 7,
            fallback_weapon: WeaponId::Landmine,
        }),
        WP_MOD_ARTILLERY => Some(ModWeaponMeta {
            display_name: "Artillery",
            weap_stem: "arty",
            bank_index: 5,
            fallback_weapon: WeaponId::Artillery,
        }),
        WP_MOD_PORTAL_GUN => Some(ModWeaponMeta {
            display_name: "Portal Gun",
            weap_stem: "portalgun",
            bank_index: 3,
            fallback_weapon: WeaponId::Colt,
        }),
        _ => None,
    }
}

/// Resolve display, `.weap` script stem, bank, and fallback viewmodel metadata for an extended
/// mod weapon slot (`WP_MOD_*`), or `None` for standard / unknown IDs.
#[must_use]
pub const fn mod_weapon_metadata(weapon: i32) -> Option<ModWeaponMeta> {
    mod_weapon_metadata_for(etgold_physics::GameProfile::Silent, weapon)
}

/// Resolve a wire/internal weapon number into a renderable [`WeaponId`], falling back to the
/// stock fallback model for extended community mod weapons on `game`.
#[must_use]
pub const fn weapon_id_or_mod_fallback_for(
    game: etgold_physics::GameProfile,
    raw: i32,
) -> Option<WeaponId> {
    if let Some(id) = WeaponId::from_i32(raw) {
        return Some(id);
    }
    match mod_weapon_metadata_for(game, raw) {
        Some(meta) => Some(meta.fallback_weapon),
        None => None,
    }
}

/// Resolve a wire/internal weapon number into a renderable [`WeaponId`], falling back to the
/// stock fallback model for extended community mod weapons (`WP_MOD_*`).
#[must_use]
pub const fn weapon_id_or_mod_fallback(raw: i32) -> Option<WeaponId> {
    weapon_id_or_mod_fallback_for(etgold_physics::GameProfile::Silent, raw)
}

/// Per-weapon sound overrides parsed from a `weapons/<name>.weap` `client { ... }` block.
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
    /// `missileFallSound` entries (falling mortar/artillery whistle variants).
    pub missile_fall_sounds: Vec<String>,
    /// `missileBouncingSound { <surface> ... }` per-[`SoundSurface`] bounce clips.
    pub missile_bouncing_sounds: [Vec<String>; W_MAX_SND_SURF],
    /// `impactSound { <surface> ... }` per-[`SoundSurface`] impact / explosion clips.
    pub impact_sounds: [Vec<String>; W_MAX_SND_SURF],
    pub impact_sound_range: Option<i32>,
    pub impact_sound_volume: Option<i32>,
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
            missile_fall_sounds: file.sounds.missile_fall,
            missile_bouncing_sounds: file.sounds.missile_bouncing,
            impact_sounds: file.sounds.impact,
            impact_sound_range: file.sounds.impact_range,
            impact_sound_volume: file.sounds.impact_volume,
        }
    }
}

impl From<&WeaponFile> for WeaponAssetOverride {
    fn from(file: &WeaponFile) -> Self {
        Self::from(file.clone())
    }
}

impl WeaponAssetOverride {
    /// Parse the sound keys of a `.weap` script via [`WeaponFile::parse_with_diagnostics`],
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
    /// Sound overrides for extended community-mod weapon IDs (`56..64`, e.g. `WP_NQ_BAR`,
    /// `WP_NQ_STG44`, `WP_MOD_SHOTGUN`, `WP_NQ_VENOM`, `WP_MOD_PPSH`, `WP_MOD_PORTAL_GUN`).
    #[serde(default)]
    mod_overrides: BTreeMap<i32, WeaponAssetOverride>,
}

impl WeaponAssetTable {
    /// Create an empty override table (all lookups resolve to stock defaults).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            overrides: BTreeMap::new(),
            mod_overrides: BTreeMap::new(),
        }
    }

    /// Register or replace the parsed `.weap` override for `id`.
    pub fn set_override(&mut self, id: WeaponId, asset_override: WeaponAssetOverride) {
        self.overrides.insert(id, asset_override);
    }

    /// Register or replace the parsed `.weap` override for any internal weapon ID (`0..64`),
    /// routing standard weapons to `overrides` and extended mod slots (`56..64`) to
    /// `mod_overrides`.
    pub fn set_raw_override(&mut self, weapon: i32, asset_override: WeaponAssetOverride) {
        if let Some(id) = WeaponId::from_i32(weapon) {
            self.overrides.insert(id, asset_override);
        } else {
            self.mod_overrides.insert(weapon, asset_override);
        }
    }

    /// Project a shared [`WeaponFile`] into this table for `id` without re-parsing.
    pub fn set_from_weapon_file(&mut self, id: WeaponId, file: &WeaponFile) {
        self.set_override(id, WeaponAssetOverride::from(file));
    }

    /// Parse raw `.weap` script text through the shared [`WeaponFile`] parser and register its
    /// sound overrides for `id`, logging any non-fatal diagnostics.
    pub fn load_weap_text(&mut self, id: WeaponId, text: &str) -> Result<(), String> {
        self.load_weap_text_raw(id.as_i32(), text)
    }

    /// Parse raw `.weap` script text for any internal weapon ID (`0..64`, including extended mod
    /// weapons) and register its sound overrides.
    pub fn load_weap_text_raw(&mut self, weapon: i32, text: &str) -> Result<(), String> {
        let (parsed, diagnostics) = WeaponAssetOverride::parse_weap_with_diagnostics(text)?;
        for diag in diagnostics {
            tracing::debug!(
                weapon,
                line = diag.line,
                message = %diag.message,
                "weapon script diagnostic"
            );
        }
        self.set_raw_override(weapon, parsed);
        Ok(())
    }

    /// Inspect the registered override for `id`, if any.
    #[must_use]
    pub fn get_override(&self, id: WeaponId) -> Option<&WeaponAssetOverride> {
        self.overrides.get(&id)
    }

    /// Inspect the registered override for any internal weapon ID (`0..64`), including extended
    /// mod weapons.
    #[must_use]
    pub fn get_override_raw(&self, weapon: i32) -> Option<&WeaponAssetOverride> {
        if let Some(id) = WeaponId::from_i32(weapon) {
            self.overrides.get(&id)
        } else {
            self.mod_overrides.get(&weapon)
        }
    }

    /// Remove all registered overrides (restoring pure stock defaults).
    pub fn clear(&mut self) {
        self.overrides.clear();
        self.mod_overrides.clear();
    }

    /// Number of weapons with registered `.weap` overrides.
    #[must_use]
    pub fn len(&self) -> usize {
        self.overrides.len() + self.mod_overrides.len()
    }

    /// Returns `true` when no `.weap` overrides are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.overrides.is_empty() && self.mod_overrides.is_empty()
    }

    /// Reload sound path for any internal weapon ID (`0..64`), checking its `.weap` override
    /// first and falling back to `fallback`'s stock reload sound.
    #[must_use]
    pub fn reload_sound_raw(&self, weapon: i32, fallback: WeaponId) -> Option<&str> {
        if let Some(snd) = self
            .get_override_raw(weapon)
            .and_then(|ov| ov.reload_sound.as_deref())
        {
            return Some(snd);
        }
        let stock = fallback.def().reload_sound_path;
        (!stock.is_empty()).then_some(stock)
    }

    /// Dry-fire sound (`noAmmoSound`) for any internal weapon ID (`0..64`).
    #[must_use]
    pub fn no_ammo_sound_raw(&self, weapon: i32) -> Option<&str> {
        self.get_override_raw(weapon)
            .and_then(|ov| ov.no_ammo_sound.as_deref())
    }

    /// Spinup / charge sound (`spinupSound`) for any internal weapon ID (`0..64`).
    #[must_use]
    pub fn spinup_sound_raw(&self, weapon: i32) -> Option<&str> {
        self.get_override_raw(weapon)
            .and_then(|ov| ov.spinup_sound.as_deref())
    }

    /// Weapon switch / mode toggle sound (`switchSound`) for any internal weapon ID (`0..64`).
    #[must_use]
    pub fn switch_sound_raw(&self, weapon: i32) -> Option<&str> {
        self.get_override_raw(weapon)
            .and_then(|ov| ov.switch_sound.as_deref())
    }

    /// Surface-indexed `impactSound` for any internal weapon ID (`0..64`).
    #[must_use]
    pub fn impact_sound_raw(
        &self,
        weapon: i32,
        surface: SoundSurface,
        variant: usize,
        force_default: bool,
    ) -> Option<&str> {
        let ov = self.get_override_raw(weapon)?;
        pick_surface_sound(&ov.impact_sounds, surface, variant, force_default)
    }

    /// Impact sound volume (`impactSoundVolume`, `0..=255`) for any internal weapon ID (`0..64`).
    #[must_use]
    pub fn impact_sound_volume_raw(&self, weapon: i32) -> Option<i32> {
        self.get_override_raw(weapon)
            .and_then(|ov| ov.impact_sound_volume)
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

    /// Falling mortar / shell whistle (`missileFallSound`, first variant).
    #[must_use]
    pub fn missile_fall_sound(&self, id: WeaponId) -> Option<&str> {
        self.missile_fall_sound_variant(id, 0)
    }

    /// Indexed falling mortar / shell whistle variant (`missileFallSound[index % len]`).
    #[must_use]
    pub fn missile_fall_sound_variant(&self, id: WeaponId, index: usize) -> Option<&str> {
        let clips = &self.overrides.get(&id)?.missile_fall_sounds;
        (!clips.is_empty()).then(|| clips[index % clips.len()].as_str())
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
