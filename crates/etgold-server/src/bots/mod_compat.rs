//! Mod-awareness layer (`ModBotCompat`) adapting bot weapon IDs, cvar lookups, and `team`/`class`
//! client command formatting safely across stock `etmain`, `legacy`, and popular third-party
//! `qagame` mods (`silent`, `nitmod`, `jaymod`, `etpro`, `noquarter`).
//!
//! Pure Rust (Bevy-free). Never panics on unknown weapon IDs (`0..=255`) or malformed cvar values,
//! and never emits invalid `team`/`class` weapon arguments for the active mod.

use etgold_cvar::CvarRegistry;
use etgold_physics::bg_classes::{
    WP_AKIMBO_COLT, WP_AKIMBO_LUGER, WP_AKIMBO_SILENCEDCOLT, WP_AKIMBO_SILENCEDLUGER, WP_BAZOOKA,
    WP_CARBINE, WP_COLT, WP_FG42, WP_FLAMETHROWER, WP_GARAND, WP_GPG40, WP_K43, WP_KAR98, WP_KNIFE,
    WP_KNIFE_KABAR, WP_LUGER, WP_M7, WP_MOBILE_BROWNING, WP_MOBILE_BROWNING_SET, WP_MOBILE_MG42,
    WP_MOBILE_MG42_SET, WP_MORTAR, WP_MORTAR_SET, WP_MORTAR2, WP_MORTAR2_SET, WP_MP34, WP_MP40,
    WP_NONE, WP_PANZERFAUST, WP_SILENCED_COLT, WP_SILENCER, WP_STEN, WP_THOMPSON,
};

use super::combat::{WeaponCategory, weapon_combat_spec};
use super::lifecycle::BotClass;
use super::path::BotTeam;

/// Detected Wolfenstein: Enemy Territory game mod (`fs_game` / `gamename`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum EtModKind {
    /// Stock W:ET 2.60b (`etmain`).
    #[default]
    EtMain,
    /// ET:Legacy (`legacy` / `etlegacy`).
    Legacy,
    /// silEnT mod (`silent`).
    Silent,
    /// N!tmod (`nitmod` / `n!tmod`).
    NitMod,
    /// Jaymod (`jaymod`).
    JayMod,
    /// ETPro (`etpro`).
    EtPro,
    /// NoQuarter (`noquarter` / `nq`).
    NoQuarter,
    /// Unrecognized third-party mod — treated conservatively using stock W:ET 2.60b commands/IDs.
    Unknown,
}

impl EtModKind {
    /// All seven explicitly supported ET mods.
    pub const KNOWN_MODS: [Self; 7] = [
        Self::EtMain,
        Self::Legacy,
        Self::Silent,
        Self::NitMod,
        Self::JayMod,
        Self::EtPro,
        Self::NoQuarter,
    ];

    /// Detect the active mod from `fs_game` and `gamename` cvar values.
    ///
    /// Checks `gamename` first (since modded servers sometimes keep custom `fs_game` folder names
    /// like `nq129` or `etmain`), then falls back to `fs_game`.
    #[must_use]
    pub fn detect(fs_game: Option<&str>, gamename: Option<&str>) -> Self {
        if let Some(kind) = gamename.and_then(Self::parse_token)
            && kind != Self::EtMain
        {
            return kind;
        }
        if let Some(kind) = fs_game.and_then(Self::parse_token) {
            return kind;
        }
        if let Some(kind) = gamename.and_then(Self::parse_token) {
            return kind;
        }
        Self::Unknown
    }

    /// Canonical lowercase mod identifier.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EtMain => "etmain",
            Self::Legacy => "legacy",
            Self::Silent => "silent",
            Self::NitMod => "nitmod",
            Self::JayMod => "jaymod",
            Self::EtPro => "etpro",
            Self::NoQuarter => "noquarter",
            Self::Unknown => "unknown",
        }
    }

    fn parse_token(raw: &str) -> Option<Self> {
        let norm = raw.trim().to_ascii_lowercase();
        if norm.is_empty() {
            return None;
        }
        if norm.contains("noquarter")
            || norm == "nq"
            || norm.starts_with("nq_")
            || norm.starts_with("nq1")
        {
            return Some(Self::NoQuarter);
        }
        if norm.contains("silent") {
            return Some(Self::Silent);
        }
        if norm.contains("nitmod") || norm.contains("n!tmod") {
            return Some(Self::NitMod);
        }
        if norm.contains("jaymod") {
            return Some(Self::JayMod);
        }
        if norm.contains("etpro") {
            return Some(Self::EtPro);
        }
        if norm.contains("legacy") || norm.contains("etlegacy") {
            return Some(Self::Legacy);
        }
        if norm == "etmain" || norm == "et" || norm.contains("enemy territory") {
            return Some(Self::EtMain);
        }
        None
    }
}

/// Logical server cvar key whose exact cvar name may differ across W:ET mods.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModCvarKey {
    MaxPanzers,
    MaxMortars,
    MaxFlamers,
    MaxMg42s,
    MaxRiflegrenades,
    MaxLandmines,
    MaxSoldiers,
    MaxMedics,
    MaxEngineers,
    MaxFieldOps,
    MaxCovertOps,
    FriendlyFire,
    HeavyWeaponRestriction,
}

/// Mod-specific compatibility adapter for weapons, cvars, and team/class commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModBotCompat {
    mod_kind: EtModKind,
}

impl Default for ModBotCompat {
    fn default() -> Self {
        Self::new(EtModKind::Legacy)
    }
}

impl ModBotCompat {
    /// Construct a [`ModBotCompat`] for `mod_kind`.
    #[inline]
    #[must_use]
    pub const fn new(mod_kind: EtModKind) -> Self {
        Self { mod_kind }
    }

    /// Detect the active mod from `fs_game` and `gamename`.
    #[inline]
    #[must_use]
    pub fn detect(fs_game: Option<&str>, gamename: Option<&str>) -> Self {
        Self::new(EtModKind::detect(fs_game, gamename))
    }

    /// Detect the active mod directly from `cvars` (`fs_game` and `gamename`).
    #[must_use]
    pub fn from_cvars(cvars: &CvarRegistry) -> Self {
        Self::detect(cvars.get_str("fs_game"), cvars.get_str("gamename"))
    }

    /// Detected [`EtModKind`].
    #[inline]
    #[must_use]
    pub const fn mod_kind(self) -> EtModKind {
        self.mod_kind
    }

    /// Returns `true` when the active mod natively supports ET:Legacy's asymmetric weapon IDs
    /// (`WP_BAZOOKA`, `WP_MOBILE_BROWNING`, `WP_MORTAR2`, `WP_MP34`, `WP_KNIFE_KABAR`).
    #[inline]
    #[must_use]
    pub const fn supports_legacy_weapon_ids(self) -> bool {
        matches!(self.mod_kind, EtModKind::Legacy)
    }

    /// Translate a canonical ETGold/ET:Legacy weapon ID (`WP_*`) into a guaranteed-valid weapon
    /// ID for the active mod's `team`/`class` loadout command.
    ///
    /// - On `legacy`: keeps ET:Legacy asymmetric weapons (`Bazooka`, `Browning`, `Mortar2`,
    ///   `MP34`, `Ka-Bar`).
    /// - On `etmain`, `etpro`, `silent`, `nitmod`, `jaymod`, `noquarter`, and `unknown`: maps
    ///   ET:Legacy-only IDs (`48..=54`) cleanly back to stock W:ET 2.60b equivalents so `qagame`
    ///   never receives an unrecognized weapon ID in a `team`/`class` command.
    #[must_use]
    pub const fn adapt_loadout_weapon(self, canonical_weapon: u8, team: BotTeam) -> u8 {
        let wp = canonical_weapon as i32;
        if wp <= WP_NONE {
            return default_smg_for_team(team);
        }
        if self.supports_legacy_weapon_ids() {
            if wp <= WP_MP34 {
                return canonical_weapon;
            }
            return default_smg_for_team(team);
        }

        // Conservative stock W:ET 2.60b weapon table supported across etmain/etpro/silent/
        // nitmod/jaymod/noquarter.
        match wp {
            WP_KNIFE_KABAR => WP_KNIFE as u8,
            WP_MOBILE_BROWNING => WP_MOBILE_MG42 as u8,
            WP_MOBILE_BROWNING_SET => WP_MOBILE_MG42_SET as u8,
            WP_MORTAR2 => WP_MORTAR as u8,
            WP_MORTAR2_SET => WP_MORTAR_SET as u8,
            WP_BAZOOKA => WP_PANZERFAUST as u8,
            WP_MP34 => WP_STEN as u8,
            1..=WP_MOBILE_MG42_SET => canonical_weapon,
            _ => default_smg_for_team(team),
        }
    }

    /// Safely classify ANY raw weapon ID (`0..=255`) reported by the active mod without ever
    /// panicking on extra mod-specific weapons (e.g. silEnT PPSh, Jaymod/NQ shotgun/STG44/Venom).
    #[must_use]
    pub const fn classify_mod_weapon(self, mod_weapon_id: u8) -> WeaponCategory {
        let wp = mod_weapon_id as i32;
        if wp <= WP_NONE {
            return WeaponCategory::Utility;
        }
        if wp <= WP_MOBILE_MG42_SET || (self.supports_legacy_weapon_ids() && wp <= WP_MP34) {
            return weapon_combat_spec(mod_weapon_id).category;
        }
        // Extra mod weapons beyond stock `WP_MOBILE_MG42_SET` (`47`): degrade gracefully to a
        // safe hitscan combat category so bots can still aim and fire without panicking.
        match self.mod_kind {
            EtModKind::NoQuarter | EtModKind::JayMod | EtModKind::Silent | EtModKind::NitMod => {
                WeaponCategory::Rifle
            }
            _ => WeaponCategory::Smg,
        }
    }

    /// Ordered list of cvar names to probe for `key` on the active mod.
    #[must_use]
    pub const fn cvar_aliases(self, key: ModCvarKey) -> &'static [&'static str] {
        match (self.mod_kind, key) {
            (EtModKind::NoQuarter, ModCvarKey::MaxPanzers) => {
                &["team_maxPanzer", "team_maxPanzers"]
            }
            (_, ModCvarKey::MaxPanzers) => &["team_maxPanzers", "team_maxPanzer"],

            (EtModKind::NoQuarter, ModCvarKey::MaxMortars) => {
                &["team_maxMortar", "team_maxMortars"]
            }
            (_, ModCvarKey::MaxMortars) => &["team_maxMortars", "team_maxMortar"],

            (EtModKind::NoQuarter, ModCvarKey::MaxFlamers) => {
                &["team_maxFlamer", "team_maxFlamers"]
            }
            (_, ModCvarKey::MaxFlamers) => &["team_maxFlamers", "team_maxFlamer"],

            (EtModKind::NoQuarter, ModCvarKey::MaxMg42s) => &["team_maxMG42", "team_maxMg42s"],
            (_, ModCvarKey::MaxMg42s) => &["team_maxMg42s", "team_maxMG42"],

            (EtModKind::NoQuarter, ModCvarKey::MaxRiflegrenades) => {
                &["team_maxRifleGrenade", "team_maxRiflegrenades"]
            }
            (_, ModCvarKey::MaxRiflegrenades) => &["team_maxRiflegrenades", "team_maxRifleGrenade"],

            (_, ModCvarKey::MaxLandmines) => &["team_maxLandmines", "team_maxMines"],

            (_, ModCvarKey::MaxSoldiers) => &["team_maxSoldiers"],
            (_, ModCvarKey::MaxMedics) => &["team_maxMedics"],
            (_, ModCvarKey::MaxEngineers) => &["team_maxEngineers"],
            (_, ModCvarKey::MaxFieldOps) => &["team_maxFieldops"],
            (_, ModCvarKey::MaxCovertOps) => &["team_maxCovertops"],

            (_, ModCvarKey::FriendlyFire) => &["g_friendlyFire"],
            (_, ModCvarKey::HeavyWeaponRestriction) => &["g_heavyWeaponRestriction"],
        }
    }

    /// Look up the first matching cvar string for `key` in `cvars` using [`Self::cvar_aliases`].
    #[must_use]
    pub fn get_cvar_str<'a>(self, cvars: &'a CvarRegistry, key: ModCvarKey) -> Option<&'a str> {
        for &name in self.cvar_aliases(key) {
            if let Some(val) = cvars.get_str(name) {
                return Some(val);
            }
        }
        None
    }

    /// Format a guaranteed-valid `team` client command for the active mod (`"team s"`,
    /// `"team <r|b> <c>"`, or `"team <r|b> <c> <wp1> [wp2]"`).
    ///
    /// Invalid or out-of-class weapon IDs are adapted or omitted rather than emitting broken
    /// commands to `qagame`.
    #[must_use]
    pub fn format_team_command(
        self,
        team: BotTeam,
        class: BotClass,
        primary_weapon: Option<u8>,
        secondary_weapon: Option<u8>,
    ) -> String {
        if team == BotTeam::Spectator {
            return "team s".to_owned();
        }
        let team_arg = team.et_team_cmd_arg();
        let class_arg = class.et_class_cmd_arg();
        let adapted_primary = primary_weapon
            .map(|w| self.adapt_loadout_weapon(w, team))
            .filter(|&w| is_valid_primary_for_class(w, class, self.supports_legacy_weapon_ids()));
        let adapted_secondary = secondary_weapon
            .map(|w| self.adapt_loadout_weapon(w, team))
            .filter(|&w| is_valid_secondary_for_class(w, class));

        match (adapted_primary, adapted_secondary) {
            (Some(w1), Some(w2)) => format!("team {team_arg} {class_arg} {w1} {w2}"),
            (Some(w1), None) => format!("team {team_arg} {class_arg} {w1}"),
            (None, _) => format!("team {team_arg} {class_arg}"),
        }
    }

    /// Format a guaranteed-valid `class` client command for the active mod (`"class <c>"` or
    /// `"class <c> <wp1> [wp2]"`).
    #[must_use]
    pub fn format_class_command(
        self,
        team: BotTeam,
        class: BotClass,
        primary_weapon: Option<u8>,
        secondary_weapon: Option<u8>,
    ) -> String {
        let class_arg = class.et_class_cmd_arg();
        let adapted_primary = primary_weapon
            .map(|w| self.adapt_loadout_weapon(w, team))
            .filter(|&w| is_valid_primary_for_class(w, class, self.supports_legacy_weapon_ids()));
        let adapted_secondary = secondary_weapon
            .map(|w| self.adapt_loadout_weapon(w, team))
            .filter(|&w| is_valid_secondary_for_class(w, class));

        match (adapted_primary, adapted_secondary) {
            (Some(w1), Some(w2)) => format!("class {class_arg} {w1} {w2}"),
            (Some(w1), None) => format!("class {class_arg} {w1}"),
            (None, _) => format!("class {class_arg}"),
        }
    }
}

#[inline]
const fn default_smg_for_team(team: BotTeam) -> u8 {
    match team {
        BotTeam::Axis => WP_MP40 as u8,
        BotTeam::Allies | BotTeam::Spectator => WP_THOMPSON as u8,
    }
}

const fn is_valid_primary_for_class(wp: u8, class: BotClass, allow_legacy: bool) -> bool {
    let id = wp as i32;
    match class {
        BotClass::Soldier => {
            matches!(
                id,
                WP_MP40
                    | WP_THOMPSON
                    | WP_PANZERFAUST
                    | WP_MOBILE_MG42
                    | WP_FLAMETHROWER
                    | WP_MORTAR
            ) || (allow_legacy && matches!(id, WP_BAZOOKA | WP_MOBILE_BROWNING | WP_MORTAR2))
        }
        BotClass::Medic | BotClass::FieldOps => matches!(id, WP_MP40 | WP_THOMPSON),
        BotClass::Engineer => {
            matches!(
                id,
                WP_MP40 | WP_THOMPSON | WP_KAR98 | WP_CARBINE | WP_GPG40 | WP_M7
            )
        }
        BotClass::CovertOps => {
            matches!(id, WP_STEN | WP_FG42 | WP_K43 | WP_GARAND) || (allow_legacy && id == WP_MP34)
        }
    }
}

const fn is_valid_secondary_for_class(wp: u8, class: BotClass) -> bool {
    let id = wp as i32;
    match class {
        BotClass::Soldier => matches!(
            id,
            WP_LUGER | WP_COLT | WP_AKIMBO_LUGER | WP_AKIMBO_COLT | WP_MP40 | WP_THOMPSON
        ),
        BotClass::CovertOps => matches!(
            id,
            WP_SILENCER | WP_SILENCED_COLT | WP_AKIMBO_SILENCEDLUGER | WP_AKIMBO_SILENCEDCOLT
        ),
        BotClass::Medic | BotClass::Engineer | BotClass::FieldOps => {
            matches!(id, WP_LUGER | WP_COLT | WP_AKIMBO_LUGER | WP_AKIMBO_COLT)
        }
    }
}

#[cfg(test)]
mod tests {
    use etgold_cvar::CvarFlags;

    use super::*;

    #[test]
    fn detects_all_seven_et_mods_and_unknown_fallback() {
        assert_eq!(
            EtModKind::detect(Some("etmain"), Some("etmain")),
            EtModKind::EtMain
        );
        assert_eq!(
            EtModKind::detect(Some("legacy"), Some("legacy")),
            EtModKind::Legacy
        );
        assert_eq!(
            EtModKind::detect(Some("silent"), Some("silEnT")),
            EtModKind::Silent
        );
        assert_eq!(
            EtModKind::detect(Some("nitmod"), Some("N!tmod")),
            EtModKind::NitMod
        );
        assert_eq!(
            EtModKind::detect(Some("jaymod"), Some("jaymod")),
            EtModKind::JayMod
        );
        assert_eq!(
            EtModKind::detect(Some("etpro"), Some("etpro")),
            EtModKind::EtPro
        );
        assert_eq!(
            EtModKind::detect(Some("nq"), Some("NoQuarter")),
            EtModKind::NoQuarter
        );
        assert_eq!(
            EtModKind::detect(Some("etmain"), Some("etpro")),
            EtModKind::EtPro,
            "gamename overrides generic etmain fs_game"
        );
        assert_eq!(
            EtModKind::detect(Some("custom_mod_xyz"), None),
            EtModKind::Unknown
        );
    }

    #[test]
    fn adapts_legacy_weapons_safely_and_never_panics_on_unknown_ids() {
        let legacy = ModBotCompat::new(EtModKind::Legacy);
        assert_eq!(
            legacy.adapt_loadout_weapon(WP_BAZOOKA as u8, BotTeam::Allies),
            WP_BAZOOKA as u8
        );
        assert_eq!(
            legacy.adapt_loadout_weapon(WP_MOBILE_BROWNING as u8, BotTeam::Allies),
            WP_MOBILE_BROWNING as u8
        );
        assert_eq!(
            legacy.adapt_loadout_weapon(WP_MP34 as u8, BotTeam::Axis),
            WP_MP34 as u8
        );

        for mod_kind in [
            EtModKind::EtMain,
            EtModKind::EtPro,
            EtModKind::Silent,
            EtModKind::NitMod,
            EtModKind::JayMod,
            EtModKind::NoQuarter,
            EtModKind::Unknown,
        ] {
            let compat = ModBotCompat::new(mod_kind);
            assert_eq!(
                compat.adapt_loadout_weapon(WP_BAZOOKA as u8, BotTeam::Allies),
                WP_PANZERFAUST as u8
            );
            assert_eq!(
                compat.adapt_loadout_weapon(WP_MOBILE_BROWNING as u8, BotTeam::Allies),
                WP_MOBILE_MG42 as u8
            );
            assert_eq!(
                compat.adapt_loadout_weapon(WP_MORTAR2 as u8, BotTeam::Axis),
                WP_MORTAR as u8
            );
            assert_eq!(
                compat.adapt_loadout_weapon(WP_MP34 as u8, BotTeam::Axis),
                WP_STEN as u8
            );
            // Must never panic on any raw u8 weapon ID (`0..=255`).
            for raw_id in 0..=u8::MAX {
                let _cat = compat.classify_mod_weapon(raw_id);
                let adapted = compat.adapt_loadout_weapon(raw_id, BotTeam::Axis);
                assert!(adapted > 0);
            }
        }
    }

    #[test]
    fn resolves_mod_cvar_aliases_and_formats_valid_team_class_commands() {
        let mut nq_cvars = CvarRegistry::new();
        let _ = nq_cvars.register("fs_game", "nq", CvarFlags::empty());
        let _ = nq_cvars.register("gamename", "NoQuarter", CvarFlags::empty());
        let _ = nq_cvars.register("team_maxPanzer", "1", CvarFlags::empty());
        let _ = nq_cvars.register("team_maxRifleGrenade", "0", CvarFlags::empty());

        let nq = ModBotCompat::from_cvars(&nq_cvars);
        assert_eq!(nq.mod_kind(), EtModKind::NoQuarter);
        assert_eq!(
            nq.get_cvar_str(&nq_cvars, ModCvarKey::MaxPanzers),
            Some("1")
        );
        assert_eq!(
            nq.get_cvar_str(&nq_cvars, ModCvarKey::MaxRiflegrenades),
            Some("0")
        );

        // ETPro translates Bazooka to Panzerfaust (5) and strips mismatched class weapons.
        let etpro = ModBotCompat::new(EtModKind::EtPro);
        assert_eq!(
            etpro.format_team_command(
                BotTeam::Allies,
                BotClass::Soldier,
                Some(WP_BAZOOKA as u8),
                Some(WP_COLT as u8),
            ),
            format!("team b s {WP_PANZERFAUST} {WP_COLT}")
        );
        // Medic cannot spawn with a Panzerfaust -> invalid primary is safely omitted.
        assert_eq!(
            etpro.format_class_command(
                BotTeam::Axis,
                BotClass::Medic,
                Some(WP_PANZERFAUST as u8),
                Some(WP_LUGER as u8),
            ),
            "class m"
        );
        assert_eq!(
            etpro.format_team_command(BotTeam::Spectator, BotClass::Soldier, None, None),
            "team s"
        );
    }
}
