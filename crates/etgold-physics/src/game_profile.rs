//! Game-module dialect the server runs ([`GameProfile`]): vanilla W:ET 2.60b `etmain`,
//! ET:Legacy's `legacy` mod, or major community mods (`etpro`, `jaymod`, `silent`, `nitmod`).
//!
//! Each game module numbers `weapon_t`, `statIndex_t`, `powerup_t`, `entity_event_t`, and
//! `meansOfDeath_t` in its own dialect and may enable mod-specific `PmoveSingle` rules.
//! Everything in ETGold works in the canonical internal (ET:Legacy + extended mod slots `56..64`)
//! numbering and stats layout; the cgame converts incoming playerstates and entity states on
//! ingest ([`GameProfile::weapon_from_wire`], [`GameProfile::stat_index_from_wire`],
//! [`GameProfile::powerup_index_from_wire`], [`GameProfile::event_from_wire`],
//! [`GameProfile::means_of_death_from_wire`]) and `usercmd_t.weapon` on the way out
//! ([`GameProfile::weapon_to_wire`]). The physics reads [`crate::PmoveConfig::game`] for the
//! weapon tables and movement rules.
//!
//! The vanilla values come from W:ET 2.60b `bg_public.h` (`weapon_t` 822-850,
//! `statIndex_t` 612-621, `powerup_t` 697-717, `entity_event_t` 957-1089) as cited by the
//! compatibility audit; ET:Legacy's `bg_public.h` only documents its own layout.

use serde::{Deserialize, Serialize};

/// Internal weapon slot for Jaymod's M97 Trench Gun shotgun (`56`, above ET:Legacy's `0..56`).
pub const WP_MOD_SHOTGUN: i32 = 56;
/// Internal weapon slot for Jaymod / silEnT / N!tmod poison syringe (`57`).
pub const WP_MOD_POISON_SYRINGE: i32 = 57;
/// Internal weapon slot for Jaymod / silEnT / N!tmod throwing knife (`58`).
pub const WP_MOD_THROWING_KNIFE: i32 = 58;
/// Internal weapon slot for silEnT's PPSh-41 submachine gun (`59`).
pub const WP_MOD_PPSH: i32 = 59;
/// Internal weapon slot for silEnT / N!tmod tripmines (`60`).
pub const WP_MOD_TRIPMINE: i32 = 60;
/// Internal weapon slot for mod-specific artillery / special weapon slots (`61`).
pub const WP_MOD_ARTILLERY: i32 = 61;

/// Internal `meansOfDeath_t` value for Jaymod M97 shotgun (`80`, above ET:Legacy's `0..67`).
pub const MOD_MOD_SHOTGUN: i32 = 80;
/// Internal `meansOfDeath_t` value for Jaymod / silEnT / N!tmod poison syringe (`81`).
pub const MOD_MOD_POISON: i32 = 81;
/// Internal `meansOfDeath_t` value for Jaymod / silEnT / N!tmod throwing knife (`82`).
pub const MOD_MOD_THROWING_KNIFE: i32 = 82;
/// Internal `meansOfDeath_t` value for Jaymod / silEnT / N!tmod goomba stomp (`83`).
pub const MOD_MOD_GOOMBA: i32 = 83;
/// Internal `meansOfDeath_t` value for silEnT PPSh-41 (`84`).
pub const MOD_MOD_PPSH: i32 = 84;
/// Internal `meansOfDeath_t` value for silEnT / N!tmod tripmines (`85`).
pub const MOD_MOD_TRIPMINE: i32 = 85;

/// Capability metadata describing a [`GameProfile`]'s gameplay and protocol features.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ModCapabilities {
    /// Canonical lowercase mod identifier (`"etmain"`, `"legacy"`, `"etpro"`, `"jaymod"`,
    /// `"silent"`, `"nitmod"`).
    pub canonical_name: &'static str,
    /// Human-readable display label for server browser tooltips and diagnostics.
    pub display_name: &'static str,
    /// Whether the mod inherits the W:ET 2.60b `etmain` base enum layout.
    pub etmain_derived: bool,
    /// Whether the mod supports double-jump `pmove` physics when server cvars enable it.
    pub supports_double_jump: bool,
    /// Whether the mod supports intermission map voting (`mapvote`).
    pub supports_map_voting: bool,
    /// Whether servers running this mod may enforce a closed-source client integrity check
    /// (e.g., ETPro `b_anticheat 1`) that requires the optional 32-bit native `cgame` bridge.
    pub may_require_native_bridge: bool,
    /// Optional mod-specific persistent GUID userinfo key (`sil_guid`, `n_guid`, `etpro_guid`).
    pub custom_guid_cvar: Option<&'static str>,
}

/// Game-module dialect of the connected server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum GameProfile {
    /// Vanilla W:ET 2.60b `etmain` (and unrecognized `etmain`-derived mods), on any engine.
    Etmain,
    /// ET:Legacy `legacy` mod (`MODNAME`). The default until a server says otherwise, matching
    /// the tables ETGold is written against.
    #[default]
    Legacy,
    /// ETPro (`etpro`, e.g. 3.2.6) competitive mod.
    Etpro,
    /// Jaymod (`jaymod`, e.g. 2.1.x / 2.2.0) community mod.
    Jaymod,
    /// silEnT (`silent`, e.g. 0.8.x / 0.9.x) community mod.
    Silent,
    /// N!tmod (`nitmod` / `n!tmod`, e.g. 2.3.x) community mod.
    Nitmod,
}

/// Vanilla `WP_TRIPMINE`, removed by ET:Legacy (re-enabled by silEnT / N!tmod).
const ETMAIN_WP_TRIPMINE: i32 = 29;
/// Vanilla `WP_LOCKPICK`, removed by ET:Legacy.
const ETMAIN_WP_LOCKPICK: i32 = 36;
/// Vanilla `WP_NUM_WEAPONS`.
const ETMAIN_WP_NUM_WEAPONS: i32 = 50;
/// First ET:Legacy-only weapon (`WP_KNIFE_KABAR`).
const LEGACY_FIRST_NEW_WEAPON: i32 = 48;
/// ET:Legacy `WP_NUM_WEAPONS`.
const LEGACY_WP_NUM_WEAPONS: i32 = 56;
/// Vanilla `EV_JUMP`: the first event ET:Legacy renumbered (it dropped `EV_JUMP`).
const ETMAIN_EV_JUMP: i32 = 24;
/// Vanilla `EV_VENOM`, also dropped by ET:Legacy.
const ETMAIN_EV_VENOM: i32 = 62;
/// Vanilla `EV_MAX_EVENTS` (`EV_MEDIC_CALL = 129` is the last vanilla event).
const ETMAIN_EV_MAX_EVENTS: i32 = 130;
/// ET:Legacy `EV_MEDIC_CALL`, its last event shared with vanilla.
const LEGACY_EV_MEDIC_CALL: i32 = 127;

impl GameProfile {
    /// Detects the game module from the serverinfo `gamename` (set by the game module itself;
    /// preferred) or, without one, the server's `fs_game`.
    ///
    /// Recognizes `legacy`, `etpro`, `jaymod` (including versioned prefixes like `jaymod-2.2.0`),
    /// `silent`, and `nitmod` / `n!tmod`; anything else falls back to `etmain`.
    #[must_use]
    pub fn detect(gamename: Option<&str>, fs_game: Option<&str>) -> Self {
        let name = gamename
            .map(str::trim)
            .filter(|g| !g.is_empty())
            .or_else(|| fs_game.map(str::trim));
        let Some(raw) = name else {
            return Self::Etmain;
        };
        let lower = raw.to_ascii_lowercase();
        if lower == "legacy" {
            Self::Legacy
        } else if lower == "etpro" || lower.starts_with("etpro") {
            Self::Etpro
        } else if lower == "jaymod" || lower.starts_with("jaymod") {
            Self::Jaymod
        } else if lower == "silent" || lower.starts_with("silent") {
            Self::Silent
        } else if lower == "nitmod"
            || lower == "n!tmod"
            || lower.starts_with("nitmod")
            || lower.starts_with("n!tmod")
        {
            Self::Nitmod
        } else {
            Self::Etmain
        }
    }

    /// Static capability descriptor for this mod profile.
    #[inline]
    #[must_use]
    pub const fn capabilities(self) -> ModCapabilities {
        match self {
            Self::Etmain => ModCapabilities {
                canonical_name: "etmain",
                display_name: "W:ET 2.60b (etmain)",
                etmain_derived: true,
                supports_double_jump: false,
                supports_map_voting: false,
                may_require_native_bridge: false,
                custom_guid_cvar: None,
            },
            Self::Legacy => ModCapabilities {
                canonical_name: "legacy",
                display_name: "ET:Legacy",
                etmain_derived: false,
                supports_double_jump: false,
                supports_map_voting: false,
                may_require_native_bridge: false,
                custom_guid_cvar: None,
            },
            Self::Etpro => ModCapabilities {
                canonical_name: "etpro",
                display_name: "ETPro",
                etmain_derived: true,
                supports_double_jump: false,
                supports_map_voting: false,
                may_require_native_bridge: true,
                custom_guid_cvar: Some("etpro_guid"),
            },
            Self::Jaymod => ModCapabilities {
                canonical_name: "jaymod",
                display_name: "Jaymod",
                etmain_derived: true,
                supports_double_jump: true,
                supports_map_voting: false,
                may_require_native_bridge: false,
                custom_guid_cvar: None,
            },
            Self::Silent => ModCapabilities {
                canonical_name: "silent",
                display_name: "silEnT",
                etmain_derived: true,
                supports_double_jump: true,
                supports_map_voting: true,
                may_require_native_bridge: true,
                custom_guid_cvar: Some("sil_guid"),
            },
            Self::Nitmod => ModCapabilities {
                canonical_name: "nitmod",
                display_name: "N!tmod",
                etmain_derived: true,
                supports_double_jump: true,
                supports_map_voting: true,
                may_require_native_bridge: true,
                custom_guid_cvar: Some("n_guid"),
            },
        }
    }

    /// Canonical lowercase mod name (`"etmain"`, `"legacy"`, `"etpro"`, `"jaymod"`, `"silent"`,
    /// `"nitmod"`).
    #[inline]
    #[must_use]
    pub const fn canonical_name(self) -> &'static str {
        self.capabilities().canonical_name
    }

    /// `true` for the ET:Legacy `legacy` mod.
    #[inline]
    #[must_use]
    pub const fn is_legacy(self) -> bool {
        matches!(self, Self::Legacy)
    }

    /// `true` for any mod built on the W:ET 2.60b `etmain` base layout (`etmain`, `etpro`,
    /// `jaymod`, `silent`, `nitmod`).
    #[inline]
    #[must_use]
    pub const fn is_etmain_derived(self) -> bool {
        !self.is_legacy()
    }

    /// `true` for third-party community binary mods (`etpro`, `jaymod`, `silent`, `nitmod`).
    #[inline]
    #[must_use]
    pub const fn is_community_mod(self) -> bool {
        matches!(
            self,
            Self::Etpro | Self::Jaymod | Self::Silent | Self::Nitmod
        )
    }

    /// `true` when `b_fixedphysics`-style fixed-rate movement is default for this mod.
    #[inline]
    #[must_use]
    pub const fn default_fixed_physics(self) -> bool {
        matches!(self, Self::Etpro)
    }

    /// The internal (ET:Legacy + extended mod slots `56..64`) weapon for a weapon number sent by
    /// this server, or `None` when it has no internal equivalent (e.g. vanilla `WP_LOCKPICK`).
    /// Numbers outside the server's `weapon_t` are returned unchanged.
    #[must_use]
    pub const fn internal_weapon(self, wire: i32) -> Option<i32> {
        match self {
            Self::Legacy => Some(wire),
            Self::Etmain | Self::Etpro => match wire {
                ETMAIN_WP_TRIPMINE | ETMAIN_WP_LOCKPICK => None,
                // WP_SMOKE_BOMB (30) .. WP_MORTAR (35): one slot down.
                30..=35 => Some(wire - 1),
                // WP_AKIMBO_COLT (37) .. WP_MOBILE_MG42_SET (49): two slots down.
                37..ETMAIN_WP_NUM_WEAPONS => Some(wire - 2),
                ETMAIN_WP_NUM_WEAPONS..64 => None,
                _ => Some(wire),
            },
            Self::Jaymod => match wire {
                ETMAIN_WP_TRIPMINE | ETMAIN_WP_LOCKPICK => None,
                30..=35 => Some(wire - 1),
                37..ETMAIN_WP_NUM_WEAPONS => Some(wire - 2),
                // Jaymod extensions beyond vanilla WP_NUM_WEAPONS (50):
                50 => Some(WP_MOD_SHOTGUN),
                51 => Some(WP_MOD_POISON_SYRINGE),
                52 => Some(WP_MOD_THROWING_KNIFE),
                53..64 => None,
                _ => Some(wire),
            },
            Self::Silent => match wire {
                ETMAIN_WP_TRIPMINE => Some(WP_MOD_TRIPMINE),
                ETMAIN_WP_LOCKPICK => None,
                30..=35 => Some(wire - 1),
                37..ETMAIN_WP_NUM_WEAPONS => Some(wire - 2),
                // silEnT extensions beyond vanilla WP_NUM_WEAPONS (50):
                50 => Some(WP_MOD_PPSH),
                51 => Some(WP_MOD_POISON_SYRINGE),
                52 => Some(WP_MOD_THROWING_KNIFE),
                53..64 => None,
                _ => Some(wire),
            },
            Self::Nitmod => match wire {
                ETMAIN_WP_TRIPMINE => Some(WP_MOD_TRIPMINE),
                ETMAIN_WP_LOCKPICK => None,
                30..=35 => Some(wire - 1),
                37..ETMAIN_WP_NUM_WEAPONS => Some(wire - 2),
                // N!tmod extensions beyond vanilla WP_NUM_WEAPONS (50):
                50 => Some(WP_MOD_POISON_SYRINGE),
                51 => Some(WP_MOD_THROWING_KNIFE),
                52 => Some(WP_MOD_ARTILLERY),
                53..64 => None,
                _ => Some(wire),
            },
        }
    }

    /// The weapon number this server uses for an internal weapon, or `None` for weapons this
    /// server does not define (e.g. ET:Legacy-only `WP_KNIFE_KABAR` .. `WP_AIRSTRIKE` on `etmain`
    /// or another mod's custom weapons).
    #[must_use]
    pub const fn wire_weapon(self, weapon: i32) -> Option<i32> {
        match self {
            Self::Legacy => {
                if weapon >= LEGACY_WP_NUM_WEAPONS {
                    None
                } else {
                    Some(weapon)
                }
            }
            Self::Etmain | Self::Etpro => match weapon {
                29..=34 => Some(weapon + 1),
                35..LEGACY_FIRST_NEW_WEAPON => Some(weapon + 2),
                LEGACY_FIRST_NEW_WEAPON..64 => None,
                _ => Some(weapon),
            },
            Self::Jaymod => match weapon {
                29..=34 => Some(weapon + 1),
                35..LEGACY_FIRST_NEW_WEAPON => Some(weapon + 2),
                WP_MOD_SHOTGUN => Some(50),
                WP_MOD_POISON_SYRINGE => Some(51),
                WP_MOD_THROWING_KNIFE => Some(52),
                LEGACY_FIRST_NEW_WEAPON..64 => None,
                _ => Some(weapon),
            },
            Self::Silent => match weapon {
                29..=34 => Some(weapon + 1),
                35..LEGACY_FIRST_NEW_WEAPON => Some(weapon + 2),
                WP_MOD_TRIPMINE => Some(ETMAIN_WP_TRIPMINE),
                WP_MOD_PPSH => Some(50),
                WP_MOD_POISON_SYRINGE => Some(51),
                WP_MOD_THROWING_KNIFE => Some(52),
                LEGACY_FIRST_NEW_WEAPON..64 => None,
                _ => Some(weapon),
            },
            Self::Nitmod => match weapon {
                29..=34 => Some(weapon + 1),
                35..LEGACY_FIRST_NEW_WEAPON => Some(weapon + 2),
                WP_MOD_TRIPMINE => Some(ETMAIN_WP_TRIPMINE),
                WP_MOD_POISON_SYRINGE => Some(50),
                WP_MOD_THROWING_KNIFE => Some(51),
                WP_MOD_ARTILLERY => Some(52),
                LEGACY_FIRST_NEW_WEAPON..64 => None,
                _ => Some(weapon),
            },
        }
    }

    /// [`Self::internal_weapon`], with weapons that have no internal equivalent as `WP_NONE`.
    /// Use for playerstate / entity state `weapon` fields.
    #[must_use]
    pub const fn weapon_from_wire(self, wire: i32) -> i32 {
        match self.internal_weapon(wire) {
            Some(weapon) => weapon,
            None => 0,
        }
    }

    /// [`Self::wire_weapon`], with weapons the server does not have as `WP_NONE`. Use for
    /// `usercmd_t.weapon` and weapon numbers in client commands.
    #[must_use]
    pub const fn weapon_to_wire(self, weapon: i32) -> i32 {
        match self.wire_weapon(weapon) {
            Some(wire) => wire,
            None => 0,
        }
    }

    /// The internal `entity_event_t` number for an event number sent by this server (toggle
    /// bits already stripped), or `None` past the server's `EV_MAX_EVENTS`.
    ///
    /// Vanilla numbers `EV_JUMP` at 24 and `EV_VENOM` at 62, both dropped by ET:Legacy, which
    /// kept every other vanilla slot (commenting out the unused ones). So vanilla 25 .. 61 are
    /// ET:Legacy 24 .. 60, vanilla 63 .. `EV_MEDIC_CALL` (129) are ET:Legacy 61 .. 127, and the
    /// two dropped events get the internal-only [`crate::EV_JUMP`] / [`crate::EV_VENOM`].
    #[must_use]
    pub const fn event_from_wire(self, wire: i32) -> Option<i32> {
        match self {
            Self::Legacy => Some(wire),
            Self::Etmain | Self::Etpro | Self::Jaymod | Self::Silent | Self::Nitmod => match wire {
                0..ETMAIN_EV_JUMP => Some(wire),
                ETMAIN_EV_JUMP => Some(crate::EV_JUMP),
                25..ETMAIN_EV_VENOM => Some(wire - 1),
                ETMAIN_EV_VENOM => Some(crate::EV_VENOM),
                63..ETMAIN_EV_MAX_EVENTS => Some(wire - 2),
                _ => None,
            },
        }
    }

    /// The event number this server uses for an internal `entity_event_t` number, or `None`
    /// for events it does not have (ET:Legacy's `EV_SHOVE_SOUND` .. on `etmain`-derived mods).
    #[must_use]
    pub const fn event_to_wire(self, event: i32) -> Option<i32> {
        match self {
            Self::Legacy => Some(event),
            Self::Etmain | Self::Etpro | Self::Jaymod | Self::Silent | Self::Nitmod => {
                match event {
                    0..ETMAIN_EV_JUMP => Some(event),
                    crate::EV_JUMP => Some(ETMAIN_EV_JUMP),
                    crate::EV_VENOM => Some(ETMAIN_EV_VENOM),
                    24..=60 => Some(event + 1),
                    61..=LEGACY_EV_MEDIC_CALL => Some(event + 2),
                    _ => None,
                }
            }
        }
    }

    /// The internal (ET:Legacy + extended mod `meansOfDeath_t`) value of a means of death sent
    /// by this server (`EV_OBITUARY`'s `eventParm`), or `None` for dropped/unknown MODs.
    #[must_use]
    pub const fn means_of_death_from_wire(self, wire: i32) -> Option<i32> {
        match self {
            Self::Legacy => Some(wire),
            Self::Etmain | Self::Etpro => match wire {
                0..=4 => Some(wire),
                // MOD_KNIFE (6) .. MOD_GARAND (12), after MOD_ROCKET.
                6..=12 => Some(wire - 1),
                // MOD_SILENCER (14) .. MOD_GRENADE_PINEAPPLE (20), after MOD_SNOOPERSCOPE.
                14..=20 => Some(wire - 2),
                // MOD_MAPMORTAR (22) .. MOD_KICKED (24), after MOD_CROSS.
                22..=24 => Some(wire - 3),
                // MOD_DYNAMITE (26) .. MOD_SATCHEL (46), after MOD_GRABBER.
                26..=46 => Some(wire - 4),
                // MOD_SMOKEBOMB (48) .. MOD_SWITCHTEAM (64), after MOD_TRIPMINE.
                48..=64 => Some(wire - 5),
                _ => None,
            },
            Self::Jaymod => match wire {
                0..=4 => Some(wire),
                6..=12 => Some(wire - 1),
                14..=20 => Some(wire - 2),
                22..=24 => Some(wire - 3),
                26..=46 => Some(wire - 4),
                48..=64 => Some(wire - 5),
                // Jaymod extensions beyond vanilla MOD_SWITCHTEAM (64):
                65 => Some(MOD_MOD_SHOTGUN),
                66 => Some(MOD_MOD_POISON),
                67 => Some(MOD_MOD_THROWING_KNIFE),
                68 => Some(MOD_MOD_GOOMBA),
                _ => None,
            },
            Self::Silent => match wire {
                0..=4 => Some(wire),
                6..=12 => Some(wire - 1),
                14..=20 => Some(wire - 2),
                22..=24 => Some(wire - 3),
                26..=46 => Some(wire - 4),
                47 => Some(MOD_MOD_TRIPMINE),
                48..=64 => Some(wire - 5),
                // silEnT extensions beyond vanilla MOD_SWITCHTEAM (64):
                65 => Some(MOD_MOD_PPSH),
                66 => Some(MOD_MOD_POISON),
                67 => Some(MOD_MOD_THROWING_KNIFE),
                68 => Some(MOD_MOD_GOOMBA),
                _ => None,
            },
            Self::Nitmod => match wire {
                0..=4 => Some(wire),
                6..=12 => Some(wire - 1),
                14..=20 => Some(wire - 2),
                22..=24 => Some(wire - 3),
                26..=46 => Some(wire - 4),
                47 => Some(MOD_MOD_TRIPMINE),
                48..=64 => Some(wire - 5),
                // N!tmod extensions beyond vanilla MOD_SWITCHTEAM (64):
                65 => Some(MOD_MOD_POISON),
                66 => Some(MOD_MOD_THROWING_KNIFE),
                67 => Some(MOD_MOD_GOOMBA),
                _ => None,
            },
        }
    }

    /// The internal (ET:Legacy `statIndex_t`) slot for this server's `stats[wire]`, or `None`
    /// for vanilla stats ET:Legacy dropped (`STAT_CLIENTS_READY`, `STAT_CAPTUREHOLD_*`).
    ///
    /// Vanilla: `HEALTH, KEYS, DEAD_YAW, CLIENTS_READY, MAX_HEALTH, PLAYER_CLASS,
    /// CAPTUREHOLD_RED, CAPTUREHOLD_BLUE, XP`. ET:Legacy: `HEALTH, KEYS, DEAD_YAW, MAX_HEALTH,
    /// PLAYER_CLASS, XP, PS_FLAGS, AIRLEFT, SPRINTTIME, ANTIWARP_DELAY`. The ET:Legacy-only
    /// `PS_FLAGS` / `AIRLEFT` / `SPRINTTIME` slots have no vanilla source.
    #[must_use]
    pub const fn stat_index_from_wire(self, wire: usize) -> Option<usize> {
        match self {
            Self::Legacy => Some(wire),
            Self::Etmain | Self::Etpro | Self::Jaymod | Self::Silent | Self::Nitmod => {
                match wire {
                    0..=2 => Some(wire),
                    3 | 6 | 7 => None,
                    4 | 5 => Some(wire - 1),
                    8 => Some(5),
                    // Unused by vanilla; the ET:Legacy-only slots are filled by the cgame.
                    _ => None,
                }
            }
        }
    }

    /// The internal (ET:Legacy `powerup_t`) slot for this server's `powerups[wire]` (or bit
    /// `wire` of `entityState_t.powerups`), or `None` for the vanilla powerups ET:Legacy
    /// dropped (`PW_FIRE`, `PW_ELECTRIC`, `PW_BREATHER`).
    ///
    /// Vanilla `PW_NOFATIGUE = 5` .. `PW_ADRENALINE = 12` are ET:Legacy `4` .. `11`;
    /// `PW_INVULNERABLE`, `PW_BLACKOUT = 14` and `PW_MVCLIENTLIST = 15` match.
    #[must_use]
    pub const fn powerup_index_from_wire(self, wire: usize) -> Option<usize> {
        match self {
            Self::Legacy => Some(wire),
            Self::Etmain | Self::Etpro | Self::Jaymod | Self::Silent | Self::Nitmod => match wire {
                2..=4 => None,
                5..=12 => Some(wire - 1),
                _ => Some(wire),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_prefers_gamename_and_recognizes_all_supported_mods() {
        assert_eq!(
            GameProfile::detect(Some("legacy"), None),
            GameProfile::Legacy
        );
        assert_eq!(
            GameProfile::detect(Some("LEGACY"), Some("etpro")),
            GameProfile::Legacy
        );
        assert_eq!(
            GameProfile::detect(Some("etmain"), Some("legacy")),
            GameProfile::Etmain
        );
        assert_eq!(GameProfile::detect(Some("etpro"), None), GameProfile::Etpro);
        assert_eq!(GameProfile::detect(None, Some("ETPro")), GameProfile::Etpro);
        assert_eq!(
            GameProfile::detect(Some("jaymod"), None),
            GameProfile::Jaymod
        );
        assert_eq!(
            GameProfile::detect(None, Some("jaymod-2.2.0")),
            GameProfile::Jaymod
        );
        assert_eq!(
            GameProfile::detect(Some("silent"), None),
            GameProfile::Silent
        );
        assert_eq!(
            GameProfile::detect(None, Some("silEnT")),
            GameProfile::Silent
        );
        assert_eq!(
            GameProfile::detect(Some("nitmod"), None),
            GameProfile::Nitmod
        );
        assert_eq!(
            GameProfile::detect(None, Some("n!tmod")),
            GameProfile::Nitmod
        );
        assert_eq!(
            GameProfile::detect(Some(" "), Some("legacy")),
            GameProfile::Legacy
        );
        assert_eq!(GameProfile::detect(None, Some("")), GameProfile::Etmain);
        assert_eq!(GameProfile::detect(None, None), GameProfile::Etmain);
        assert_eq!(GameProfile::default(), GameProfile::Legacy);
    }

    #[test]
    fn mod_capabilities_reflect_each_profile() {
        assert!(!GameProfile::Legacy.is_etmain_derived());
        assert!(GameProfile::Etpro.is_etmain_derived());
        assert!(GameProfile::Etpro.default_fixed_physics());
        assert!(GameProfile::Etpro.capabilities().may_require_native_bridge);
        assert_eq!(
            GameProfile::Etpro.capabilities().custom_guid_cvar,
            Some("etpro_guid")
        );

        assert!(GameProfile::Jaymod.capabilities().supports_double_jump);
        assert!(!GameProfile::Jaymod.capabilities().supports_map_voting);

        assert!(GameProfile::Silent.capabilities().supports_double_jump);
        assert!(GameProfile::Silent.capabilities().supports_map_voting);
        assert_eq!(
            GameProfile::Silent.capabilities().custom_guid_cvar,
            Some("sil_guid")
        );

        assert!(GameProfile::Nitmod.capabilities().supports_double_jump);
        assert!(GameProfile::Nitmod.capabilities().supports_map_voting);
        assert_eq!(
            GameProfile::Nitmod.capabilities().custom_guid_cvar,
            Some("n_guid")
        );
    }

    #[test]
    fn mod_extended_weapons_and_mods_round_trip() {
        // Jaymod: M97 shotgun (50), poison (51), throwing knife (52).
        for (wire, internal) in [
            (50, WP_MOD_SHOTGUN),
            (51, WP_MOD_POISON_SYRINGE),
            (52, WP_MOD_THROWING_KNIFE),
        ] {
            assert_eq!(GameProfile::Jaymod.internal_weapon(wire), Some(internal));
            assert_eq!(GameProfile::Jaymod.wire_weapon(internal), Some(wire));
        }
        assert_eq!(GameProfile::Jaymod.wire_weapon(WP_MOD_PPSH), None);
        assert_eq!(
            GameProfile::Jaymod.means_of_death_from_wire(65),
            Some(MOD_MOD_SHOTGUN)
        );
        assert_eq!(
            GameProfile::Jaymod.means_of_death_from_wire(68),
            Some(MOD_MOD_GOOMBA)
        );

        // silEnT: tripmine (29), PPSh-41 (50), poison (51), throwing knife (52).
        for (wire, internal) in [
            (29, WP_MOD_TRIPMINE),
            (50, WP_MOD_PPSH),
            (51, WP_MOD_POISON_SYRINGE),
            (52, WP_MOD_THROWING_KNIFE),
        ] {
            assert_eq!(GameProfile::Silent.internal_weapon(wire), Some(internal));
            assert_eq!(GameProfile::Silent.wire_weapon(internal), Some(wire));
        }
        assert_eq!(GameProfile::Silent.wire_weapon(WP_MOD_SHOTGUN), None);
        assert_eq!(
            GameProfile::Silent.means_of_death_from_wire(47),
            Some(MOD_MOD_TRIPMINE)
        );
        assert_eq!(
            GameProfile::Silent.means_of_death_from_wire(65),
            Some(MOD_MOD_PPSH)
        );

        // N!tmod: tripmine (29), poison (50), throwing knife (51), artillery (52).
        for (wire, internal) in [
            (29, WP_MOD_TRIPMINE),
            (50, WP_MOD_POISON_SYRINGE),
            (51, WP_MOD_THROWING_KNIFE),
            (52, WP_MOD_ARTILLERY),
        ] {
            assert_eq!(GameProfile::Nitmod.internal_weapon(wire), Some(internal));
            assert_eq!(GameProfile::Nitmod.wire_weapon(internal), Some(wire));
        }
        assert_eq!(
            GameProfile::Nitmod.means_of_death_from_wire(47),
            Some(MOD_MOD_TRIPMINE)
        );
        assert_eq!(
            GameProfile::Nitmod.means_of_death_from_wire(65),
            Some(MOD_MOD_POISON)
        );

        // ET:Legacy does not accept mod-only weapons >= 56.
        assert_eq!(GameProfile::Legacy.wire_weapon(WP_MOD_SHOTGUN), None);
    }

    #[test]
    fn etmain_weapon_numbers_skip_tripmine_and_lockpick() {
        let e = GameProfile::Etmain;
        // Vanilla -> ET:Legacy weapon numbers.
        for (vanilla, legacy) in [
            (28, 28), // WP_SATCHEL_DET
            (30, 29), // WP_SMOKE_BOMB
            (31, 30), // WP_MOBILE_MG42
            (32, 31), // WP_K43
            (34, 33), // WP_DUMMY_MG42
            (35, 34), // WP_MORTAR
            (37, 35), // WP_AKIMBO_COLT
            (43, 41), // WP_K43_SCOPE
            (45, 43), // WP_MORTAR_SET
            (49, 47), // WP_MOBILE_MG42_SET
        ] {
            assert_eq!(
                e.internal_weapon(vanilla),
                Some(legacy),
                "vanilla {vanilla}"
            );
            assert_eq!(e.wire_weapon(legacy), Some(vanilla), "legacy {legacy}");
        }
        assert_eq!(e.internal_weapon(29), None);
        assert_eq!(e.internal_weapon(36), None);
        assert_eq!(e.weapon_from_wire(29), 0);
        // WP_MOBILE_BROWNING does not exist on etmain.
        assert_eq!(e.wire_weapon(49), None);
        assert_eq!(e.weapon_to_wire(49), 0);
        for w in 0..50 {
            if let Some(internal) = e.internal_weapon(w) {
                assert_eq!(e.wire_weapon(internal), Some(w));
            }
        }
        let l = GameProfile::Legacy;
        for w in 0..56 {
            assert_eq!(l.weapon_from_wire(w), w);
            assert_eq!(l.weapon_to_wire(w), w);
        }
    }

    #[test]
    fn etmain_events_skip_jump_and_venom_and_round_trip() {
        let e = GameProfile::Etmain;
        for (vanilla, internal) in [
            (0, 0),   // EV_NONE
            (23, 23), // EV_FALL_DMG_50
            (24, crate::EV_JUMP),
            (25, 24), // EV_WATER_TOUCH
            (34, 33), // EV_EMPTYCLIP (commented out in ET:Legacy, slot kept)
            (40, 39), // EV_FIRE_WEAPON
            (61, 60), // EV_RAILTRAIL
            (62, crate::EV_VENOM),
            (63, 61),   // EV_BULLET
            (70, 68),   // EV_OBITUARY
            (71, 69),   // EV_STOPSTREAMINGSOUND
            (126, 124), // EV_POPUPMESSAGE
            (129, 127), // EV_MEDIC_CALL
        ] {
            assert_eq!(
                e.event_from_wire(vanilla),
                Some(internal),
                "vanilla {vanilla}"
            );
            assert_eq!(
                e.event_to_wire(internal),
                Some(vanilla),
                "internal {internal}"
            );
        }
        assert_eq!(e.event_from_wire(130), None);
        assert_eq!(e.event_from_wire(-1), None);
        // ET:Legacy-only EV_SHOVE_SOUND .. EV_PLAYER_REVIVE.
        for legacy_only in 128..134 {
            assert_eq!(e.event_to_wire(legacy_only), None);
        }
        for wire in 0..ETMAIN_EV_MAX_EVENTS {
            let internal = e.event_from_wire(wire).expect("vanilla event");
            assert_eq!(e.event_to_wire(internal), Some(wire));
        }
        let l = GameProfile::Legacy;
        for raw in 0..134 {
            assert_eq!(l.event_from_wire(raw), Some(raw));
            assert_eq!(l.event_to_wire(raw), Some(raw));
        }
    }

    #[test]
    fn etmain_means_of_death_skip_the_dropped_vanilla_mods() {
        let e = GameProfile::Etmain;
        for (vanilla, legacy) in [
            (1, 1),   // MOD_MACHINEGUN
            (6, 5),   // MOD_KNIFE
            (12, 11), // MOD_GARAND
            (14, 12), // MOD_SILENCER
            (24, 21), // MOD_KICKED
            (37, 33), // MOD_SUICIDE
            (41, 37), // MOD_CARBINE
            (46, 42), // MOD_SATCHEL
            (48, 43), // MOD_SMOKEBOMB
            (55, 50), // MOD_K43
            (64, 59), // MOD_SWITCHTEAM
        ] {
            assert_eq!(
                e.means_of_death_from_wire(vanilla),
                Some(legacy),
                "{vanilla}"
            );
        }
        for dropped in [5, 13, 21, 25, 47, 65] {
            assert_eq!(e.means_of_death_from_wire(dropped), None, "{dropped}");
        }
        assert_eq!(GameProfile::Legacy.means_of_death_from_wire(37), Some(37));
    }

    #[test]
    fn etmain_stats_and_powerups_map_to_legacy_slots() {
        let e = GameProfile::Etmain;
        // STAT_PLAYER_CLASS 5 -> 4, STAT_XP 8 -> 5, STAT_MAX_HEALTH 4 -> 3.
        assert_eq!(e.stat_index_from_wire(5), Some(4));
        assert_eq!(e.stat_index_from_wire(8), Some(5));
        assert_eq!(e.stat_index_from_wire(4), Some(3));
        assert_eq!(e.stat_index_from_wire(3), None);
        assert_eq!(e.stat_index_from_wire(0), Some(0));
        // PW_NOFATIGUE 5 -> 4, PW_ADRENALINE 12 -> 11, PW_OPS_CLASS_3 11 -> 10, PW_BREATHER gone.
        assert_eq!(e.powerup_index_from_wire(5), Some(4));
        assert_eq!(e.powerup_index_from_wire(12), Some(11));
        assert_eq!(e.powerup_index_from_wire(11), Some(10));
        assert_eq!(e.powerup_index_from_wire(4), None);
        assert_eq!(e.powerup_index_from_wire(1), Some(1));
        assert_eq!(e.powerup_index_from_wire(15), Some(15));
        assert_eq!(GameProfile::Legacy.stat_index_from_wire(8), Some(8));
        assert_eq!(GameProfile::Legacy.powerup_index_from_wire(12), Some(12));
    }
}
