//! Game-module dialect the server runs ([`GameProfile`]): vanilla W:ET 2.60b `etmain`,
//! ET:Legacy's `legacy` mod, or major community mods (`etpro`, `jaymod`, `silent`, `nitmod`,
//! `etjump`, `nq` / No Quarter).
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

mod event_tables;
mod wire_maps;

#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};

/// Internal weapon slot for Jaymod / No Quarter M97 Trench Gun shotgun (`56`, above ET:Legacy's `0..56`).
pub const WP_MOD_SHOTGUN: i32 = 56;
/// Internal weapon slot for Jaymod / silEnT / N!tmod / No Quarter poison syringe (`57`).
pub const WP_MOD_POISON_SYRINGE: i32 = 57;
/// Internal weapon slot for Jaymod / silEnT / N!tmod throwing knife (`58`).
pub const WP_MOD_THROWING_KNIFE: i32 = 58;
/// Internal weapon slot for silEnT's PPSh-41 submachine gun (`59`).
pub const WP_MOD_PPSH: i32 = 59;
/// Internal weapon slot for silEnT / N!tmod tripmines (`60`).
pub const WP_MOD_TRIPMINE: i32 = 60;
/// Internal weapon slot for mod-specific artillery / special weapon slots (`61`).
pub const WP_MOD_ARTILLERY: i32 = 61;
/// Internal weapon slot for ETJump's Portal Gun (`62`, ETJump wire `39`).
pub const WP_MOD_PORTAL_GUN: i32 = 62;

/// Jaymod profile-scoped internal weapon slot for Adrenaline Share (`58`, Jaymod wire `51`).
pub const WP_JAY_ADRENALINE_SHARE: i32 = 58;
/// Jaymod profile-scoped internal weapon slot for Poison Gas grenade (`59`, Jaymod wire `53`).
pub const WP_JAY_POISON_GAS: i32 = 59;
/// Jaymod profile-scoped internal weapon slot for Bouncing Betty landmine (`60`, Jaymod wire `54`).
pub const WP_JAY_LANDMINE_BBETTY: i32 = 60;
/// Jaymod profile-scoped internal weapon slot for Poison Gas landmine (`61`, Jaymod wire `55`).
pub const WP_JAY_LANDMINE_PGAS: i32 = 61;
/// Jaymod profile-scoped internal weapon slot for Molotov cocktail (`62`, Jaymod wire `56`).
pub const WP_JAY_MOLOTOV: i32 = 62;

/// No Quarter profile-scoped internal weapon slot for Browning Automatic Rifle (`58`, NQ wire `51`).
pub const WP_NQ_BAR: i32 = 58;
/// No Quarter profile-scoped internal weapon slot for deployed BAR (`59`, NQ wire `52`).
pub const WP_NQ_BAR_SET: i32 = 59;
/// No Quarter profile-scoped internal weapon slot for StG 44 (`60`, NQ wire `53`).
pub const WP_NQ_STG44: i32 = 60;
/// No Quarter profile-scoped internal weapon slot for Venom (`61`, NQ wire `59`).
pub const WP_NQ_VENOM: i32 = 61;
/// No Quarter profile-scoped internal weapon slot for NQ wire `54` (`62`): the Sten MkII
/// (`WP_STEN_MKII`) on 1.2.x, the M1941 Johnson on 1.3.0, which reused the number.
pub const WP_NQ_JOHNSON: i32 = 62;
/// No Quarter profile-scoped internal weapon slot for scoped M1941 Johnson (`63`, NQ wire `62`;
/// 1.3.0 only).
pub const WP_NQ_JOHNSON_SCOPE: i32 = 63;

/// Internal `meansOfDeath_t` value for Jaymod / No Quarter M97 shotgun (`80`, above ET:Legacy's `0..67`).
pub const MOD_MOD_SHOTGUN: i32 = 80;
/// Internal `meansOfDeath_t` value for Jaymod / silEnT / N!tmod / No Quarter poison syringe (`81`).
pub const MOD_MOD_POISON: i32 = 81;
/// Internal `meansOfDeath_t` value for Jaymod / silEnT / N!tmod / No Quarter throwing knife (`82`).
pub const MOD_MOD_THROWING_KNIFE: i32 = 82;
/// Internal `meansOfDeath_t` value for Jaymod / silEnT / N!tmod / No Quarter goomba stomp (`83`).
pub const MOD_MOD_GOOMBA: i32 = 83;
/// Internal `meansOfDeath_t` value for silEnT PPSh-41 (`84`).
pub const MOD_MOD_PPSH: i32 = 84;
/// Internal `meansOfDeath_t` value for silEnT / N!tmod tripmines (`85`).
pub const MOD_MOD_TRIPMINE: i32 = 85;
/// Internal `meansOfDeath_t` value for ETJump Portal Gun (`86`).
pub const MOD_MOD_PORTAL_GUN: i32 = 86;
/// Internal `meansOfDeath_t` value for No Quarter `MOD_FEAR` (`87`).
pub const MOD_MOD_FEAR: i32 = 87;
/// Internal `meansOfDeath_t` value for No Quarter `MOD_CENSORED` (`88`).
pub const MOD_MOD_CENSORED: i32 = 88;
/// Internal `meansOfDeath_t` value for No Quarter BAR (`89`).
pub const MOD_MOD_BAR: i32 = 89;
/// Internal `meansOfDeath_t` value for No Quarter StG 44 (`90`).
pub const MOD_MOD_STG44: i32 = 90;
/// Internal `meansOfDeath_t` value for No Quarter wire `70` (`91`): `MOD_STEN_MKII` on 1.2.x,
/// `MOD_JOHNSON` on 1.3.0.
pub const MOD_MOD_JOHNSON: i32 = 91;
/// Internal `meansOfDeath_t` value for No Quarter Venom (`92`).
pub const MOD_MOD_VENOM: i32 = 92;
/// Internal `meansOfDeath_t` value for No Quarter scoped M1941 Johnson (`93`).
pub const MOD_MOD_JOHNSON_SCOPE: i32 = 93;

/// Internal `entityType_t` for a wire entity type the server's game module defines but ETGold
/// has no equivalent for (a mod's own types, and vanilla types ET:Legacy removed whose numbers
/// it reused). ET:Legacy leaves this slot unused, so nothing handles it: the entity is inert
/// instead of being taken for whatever internal type shares its wire number.
pub const ET_UNMAPPED: i32 = 56;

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
    /// ETJump (`etjump`) trickjump mod (`WP_PORTAL_GUN`). The tables here are 3.5.0 and later
    /// (`ET_EVENTS = 70`); [`crate::WireLayout`] covers the older releases.
    Etjump,
    /// No Quarter (`nq` / `noquarter`) community mod. The tables here are 1.2.9;
    /// [`crate::WireLayout`] covers 1.2.7 / 1.2.8 and 1.3.
    NoQuarter,
}

impl GameProfile {
    /// Detects the game module from the serverinfo `gamename` (set by the game module itself;
    /// preferred) or, without one, the server's `fs_game`.
    ///
    /// Recognizes `legacy`, `etpro`, `jaymod` (including versioned prefixes like `jaymod-2.2.0`),
    /// `silent`, `nitmod` / `n!tmod`, `etjump`, and `nq` / `noquarter`; anything else falls back
    /// to `etmain`.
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
        } else if lower == "etjump" || lower.starts_with("etjump") {
            Self::Etjump
        } else if lower == "nq"
            || lower == "noquarter"
            || lower.starts_with("noquarter")
            || lower.starts_with("nq_")
            || lower.starts_with("nq-")
            || lower.starts_with("nq ")
        {
            Self::NoQuarter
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
            Self::Etjump => ModCapabilities {
                canonical_name: "etjump",
                display_name: "ETJump",
                etmain_derived: true,
                supports_double_jump: false,
                supports_map_voting: false,
                may_require_native_bridge: false,
                custom_guid_cvar: None,
            },
            Self::NoQuarter => ModCapabilities {
                canonical_name: "nq",
                display_name: "No Quarter",
                etmain_derived: true,
                supports_double_jump: true,
                supports_map_voting: true,
                may_require_native_bridge: false,
                custom_guid_cvar: None,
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

    /// `true` for third-party community binary mods (`etpro`, `jaymod`, `silent`, `nitmod`,
    /// `etjump`, `nq`).
    #[inline]
    #[must_use]
    pub const fn is_community_mod(self) -> bool {
        matches!(
            self,
            Self::Etpro
                | Self::Jaymod
                | Self::Silent
                | Self::Nitmod
                | Self::Etjump
                | Self::NoQuarter
        )
    }

    /// `true` when the server networks `STAT_SPRINTTIME` and `STAT_AIRLEFT` in `ps.stats[]`
    /// (ET:Legacy and No Quarter).
    #[inline]
    #[must_use]
    pub const fn networks_stamina_and_air(self) -> bool {
        matches!(self, Self::Legacy | Self::NoQuarter)
    }

    /// `true` when `b_fixedphysics`-style fixed-rate movement is default for this mod.
    #[inline]
    #[must_use]
    pub const fn default_fixed_physics(self) -> bool {
        matches!(self, Self::Etpro)
    }
}
