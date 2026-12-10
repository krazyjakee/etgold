//! Version-aware wire numbering ([`GameDialect`]): the game module a server runs
//! ([`GameProfile`]) plus the revision of that module's enums ([`WireLayout`]).
//!
//! A mod renumbers `entityType_t`, `entity_event_t` and `statIndex_t` between releases, so one
//! table per mod is only right for one range of versions. [`GameProfile`]'s tables describe each
//! mod's reference release (ETJump 3.5.0 and later, No Quarter 1.2.9); [`WireLayout`] names the
//! other releases whose numbering differs, picked from the server's `mod_version` serverinfo key
//! ([`WireLayout::for_version`]). Everything that depends only on which mod it is (weapon and
//! means-of-death numbering, configstring layouts, movement rules) stays on [`GameProfile`].
//!
//! Every layout was read from the mod's own headers at the named tags:
//!
//! - [`WireLayout::Etjump203`], ETJump 2.0.3 .. 2.0.5: `ET_EVENTS = 63` (no tokens), vanilla
//!   event numbers.
//! - [`WireLayout::Etjump206`], ETJump 2.0.6 .. 2.2.0: `ET_EVENTS = 66`, vanilla event numbers.
//! - [`WireLayout::Etjump230`], ETJump 2.3.0: `ET_VELOCITY_PUSH_TRIGGER` at 9, `ET_EVENTS = 67`.
//! - [`WireLayout::Etjump240`], ETJump 2.4.0 .. 3.2.2: `ET_EVENTS = 67`.
//! - [`WireLayout::Etjump330`], ETJump 3.3.0 .. 3.4.2: `ET_EVENTS = 69`.
//! - [`WireLayout::NoQuarter127`], No Quarter 1.2.7 / 1.2.8: no `STAT_AIRLEFT`.
//! - [`WireLayout::NoQuarter130`], No Quarter 1.3.0 (trunk): vanilla entity types,
//!   `ET_EVENTS = 62`, compacted events.
//! - [`WireLayout::NoQuarter131`], No Quarter 1.3.1 and the EoTS fork: 1.3.0 plus
//!   `ET_AIRSTRIKE_PLANE`, `ET_EVENTS = 63`.
//!
//! The matching header dumps are vendored under `etgold-cgame/tests/fixtures/` and checked by
//! `tests/integration/mod_reference_tables.rs` there.

use serde::{Deserialize, Serialize};

use crate::game_profile::{ET_UNMAPPED, GameProfile};

/// Internal (ET:Legacy) `ET_COMMANDMAP_MARKER`.
const ET_COMMANDMAP_MARKER: i32 = 59;
/// Internal (ET:Legacy) `ET_WOLF_OBJECTIVE`.
const ET_WOLF_OBJECTIVE: i32 = 60;
/// Internal (ET:Legacy) `ET_AIRSTRIKE_PLANE`.
const ET_AIRSTRIKE_PLANE: i32 = 61;

/// No Quarter `STAT_AIRLEFT`, added in 1.2.9.
const NQ_STAT_AIRLEFT: usize = 12;

/// No Quarter 1.3.0 (trunk) / 1.3.1 (EoTS) `entity_event_t` (0..108, from `bg_public.h`) to
/// ETGold's internal (ET:Legacy) `entity_event_t` number, or `-1` for NQ-only events with no
/// internal equivalent. 1.3.0 removed 17 of 1.2.9's events and closed the gaps; each name keeps
/// the internal number [`GameProfile::event_from_wire`] gives it on 1.2.9.
const NQ13_EVENT_TO_INTERNAL: [i16; 108] = [
    0,   // 0: EV_NONE
    1,   // 1: EV_FOOTSTEP
    9,   // 2: EV_FOOTSPLASH
    11,  // 3: EV_SWIM
    12,  // 4: EV_STEP_4
    13,  // 5: EV_STEP_8
    14,  // 6: EV_STEP_12
    15,  // 7: EV_STEP_16
    16,  // 8: EV_FALL_SHORT
    17,  // 9: EV_FALL_MEDIUM
    18,  // 10: EV_FALL_FAR
    19,  // 11: EV_FALL_NDIE
    20,  // 12: EV_FALL_DMG_10
    21,  // 13: EV_FALL_DMG_15
    22,  // 14: EV_FALL_DMG_25
    23,  // 15: EV_FALL_DMG_50
    24,  // 16: EV_WATER_TOUCH
    25,  // 17: EV_WATER_LEAVE
    26,  // 18: EV_WATER_UNDER
    27,  // 19: EV_WATER_CLEAR
    28,  // 20: EV_ITEM_PICKUP
    29,  // 21: EV_ITEM_PICKUP_QUIET
    30,  // 22: EV_GLOBAL_ITEM_PICKUP
    31,  // 23: EV_NOAMMO
    32,  // 24: EV_WEAPONSWITCHED
    34,  // 25: EV_FILL_CLIP
    36,  // 26: EV_WEAP_OVERHEAT
    37,  // 27: EV_CHANGE_WEAPON
    38,  // 28: EV_CHANGE_WEAPON_2
    39,  // 29: EV_FIRE_WEAPON
    40,  // 30: EV_FIRE_WEAPONB
    41,  // 31: EV_FIRE_WEAPON_LASTSHOT
    42,  // 32: EV_NOFIRE_UNDERWATER
    43,  // 33: EV_FIRE_WEAPON_MG42
    44,  // 34: EV_FIRE_WEAPON_MOUNTEDMG42
    45,  // 35: EV_ITEM_RESPAWN
    46,  // 36: EV_ITEM_POP
    49,  // 37: EV_GRENADE_BOUNCE
    50,  // 38: EV_GENERAL_SOUND
    51,  // 39: EV_GENERAL_SOUND_VOLUME
    52,  // 40: EV_GLOBAL_SOUND
    53,  // 41: EV_GLOBAL_CLIENT_SOUND
    54,  // 42: EV_GLOBAL_TEAM_SOUND
    55,  // 43: EV_FX_SOUND
    56,  // 44: EV_BULLET_HIT_FLESH
    57,  // 45: EV_BULLET_HIT_WALL
    58,  // 46: EV_MISSILE_HIT
    59,  // 47: EV_MISSILE_MISS
    60,  // 48: EV_RAILTRAIL
    61,  // 49: EV_BULLET
    62,  // 50: EV_LOSE_HAT
    63,  // 51: EV_PAIN
    65,  // 52: EV_DEATH1
    66,  // 53: EV_DEATH2
    67,  // 54: EV_DEATH3
    -1,  // 55: EV_DEATH4 (NQ-only)
    68,  // 56: EV_OBITUARY
    69,  // 57: EV_STOPSTREAMINGSOUND
    73,  // 58: EV_GIB_PLAYER
    75,  // 59: EV_STOPLOOPINGSOUND
    77,  // 60: EV_SMOKE
    78,  // 61: EV_SPARKS
    79,  // 62: EV_SPARKS_ELECTRIC
    80,  // 63: EV_EXPLODE
    81,  // 64: EV_RUBBLE
    82,  // 65: EV_EFFECT
    83,  // 66: EV_MORTAREFX
    84,  // 67: EV_SPINUP
    87,  // 68: EV_MISSILE_MISS_SMALL
    88,  // 69: EV_MISSILE_MISS_LARGE
    89,  // 70: EV_MORTAR_IMPACT
    90,  // 71: EV_MORTAR_MISS
    93,  // 72: EV_SHARD
    94,  // 73: EV_JUNK
    95,  // 74: EV_EMITTER
    96,  // 75: EV_OILPARTICLES
    97,  // 76: EV_OILSLICK
    98,  // 77: EV_OILSLICKREMOVE
    107, // 78: EV_SNOWFLURRY
    109, // 79: EV_DUST
    110, // 80: EV_RUMBLE_EFX
    111, // 81: EV_GUNSPARKS
    112, // 82: EV_FLAMETHROWER_EFFECT
    116, // 83: EV_MG42BULLET_HIT_FLESH
    117, // 84: EV_MG42BULLET_HIT_WALL
    118, // 85: EV_SHAKE
    119, // 86: EV_DISGUISE_SOUND
    120, // 87: EV_BUILDDECAYED_SOUND
    122, // 88: EV_DEBRIS
    123, // 89: EV_ALERT_SPEAKER
    124, // 90: EV_POPUPMESSAGE
    125, // 91: EV_ARTYMESSAGE
    126, // 92: EV_AIRSTRIKEMESSAGE
    127, // 93: EV_MEDIC_CALL
    -1,  // 94: EV_SHOTGUN_PUMP (NQ-only)
    129, // 95: EV_BODY_DP
    -1,  // 96: EV_BOUNCE_SOUND (NQ-only)
    -1,  // 97: EV_KICK (NQ-only)
    -1,  // 98: EV_WOLFKICK_MISS (NQ-only)
    -1,  // 99: EV_WOLFKICK_HIT_FLESH (NQ-only)
    -1,  // 100: EV_WOLFKICK_HIT_WALL (NQ-only)
    -1,  // 101: EV_THROWKNIFE (NQ-only)
    128, // 102: EV_SHOVE_SOUND
    -1,  // 103: EV_WEAPALT (NQ-only)
    -1,  // 104: EV_PRIVATE_MESSAGE (NQ-only)
    -1,  // 105: EV_SHOTGUN_FIRED (NQ-only)
    -1,  // 106: EV_ARTY_DETECTED (NQ-only)
    -1,  // 107: EV_MISSIONMESSAGE (NQ-only)
];

/// Revision of a mod's wire enums, relative to the release [`GameProfile`]'s tables describe.
///
/// Each variant is named after the first release that uses the layout and belongs to one mod
/// ([`Self::family`]); [`Self::Reference`] is every mod's reference release and the only layout
/// of the mods whose numbering does not change between releases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum WireLayout {
    /// The release [`GameProfile`]'s tables describe: ET:Legacy 2.81.0 and later, ETJump 3.5.0
    /// and later, No Quarter 1.2.9. Also used when the server does not say which version it runs.
    #[default]
    Reference,
    /// ET:Legacy 2.80.x and earlier: still emitted the four vanilla bullet-hit events
    /// (`EV_BULLET_HIT_FLESH = 56`, `EV_BULLET_HIT_WALL = 57`, `EV_MG42BULLET_HIT_FLESH = 116`,
    /// `EV_MG42BULLET_HIT_WALL = 117`) removed in ET:Legacy 2.81.0.
    LegacyPre281,
    /// ETJump 2.0.3 .. 2.0.5: portals and bot hints only, `ET_EVENTS = 63`; events numbered as
    /// in vanilla, with ETJump's own from 130.
    Etjump203,
    /// ETJump 2.0.6 .. 2.2.0: adds `ET_TOKEN_*`, `ET_EVENTS = 66`; vanilla event numbers.
    Etjump206,
    /// ETJump 2.3.0: `ET_VELOCITY_PUSH_TRIGGER` inserted at 9 (every later type one up),
    /// `ET_EVENTS = 67`; first release with `EV_GENERAL_CLIENT_SOUND_VOLUME` at 53.
    Etjump230,
    /// ETJump 2.4.0 .. 3.2.2: `ET_VELOCITY_PUSH_TRIGGER` moved to 66, `ET_EVENTS = 67`.
    Etjump240,
    /// ETJump 3.3.0 .. 3.4.2: adds `ET_TELEPORT_TRIGGER_CLIENT` / `ET_FAKEBRUSH`,
    /// `ET_EVENTS = 69`.
    Etjump330,
    /// No Quarter 1.2.7 / 1.2.8: as 1.2.9 without `STAT_AIRLEFT` (breath is not networked).
    NoQuarter127,
    /// No Quarter 1.3.0 (SVN trunk, `1.3.0b`): the four entity types 1.2.x dropped are back
    /// (`ET_MISSILECAM = 61`, `ET_EVENTS = 62`) and `entity_event_t` lost 17 events.
    NoQuarter130,
    /// No Quarter 1.3.1 and the NoQuarter EoTS fork built on it (`mod_version` `NQ EoTS ..`):
    /// 1.3.0 plus `ET_AIRSTRIKE_PLANE = 62`, `ET_EVENTS = 63`.
    NoQuarter131,
}

impl WireLayout {
    /// The mod this layout belongs to, or `None` for [`Self::Reference`] (valid for every mod).
    #[must_use]
    pub const fn family(self) -> Option<GameProfile> {
        match self {
            Self::Reference => None,
            Self::LegacyPre281 => Some(GameProfile::Legacy),
            Self::Etjump203
            | Self::Etjump206
            | Self::Etjump230
            | Self::Etjump240
            | Self::Etjump330 => Some(GameProfile::Etjump),
            Self::NoQuarter127 | Self::NoQuarter130 | Self::NoQuarter131 => {
                Some(GameProfile::NoQuarter)
            }
        }
    }

    /// The layout of `game` at the version its server advertises (`mod_version` serverinfo
    /// key). Mods with one layout, a missing version and a version that does not start with
    /// `major.minor` all give [`Self::Reference`].
    ///
    /// ETJump has advertised `mod_version` since 2.0.3 and No Quarter sets it to `NQ_VERSION`
    /// (`1.2.9`, `1.3.0b`). Unreleased ETJump builds report `unversioned` or a build date and
    /// are taken to be current. The NoQuarter EoTS fork reports its own name and version
    /// (`NQ EoTS 1.0.7b`) under No Quarter's `gamename`, so it is recognized by name.
    #[must_use]
    pub fn for_version(game: GameProfile, mod_version: Option<&str>) -> Self {
        let Some(text) = mod_version else {
            return Self::Reference;
        };
        if matches!(game, GameProfile::NoQuarter) && text.to_ascii_lowercase().contains("eots") {
            return Self::NoQuarter131;
        }
        let Some(version) = parse_version(text) else {
            return Self::Reference;
        };
        match game {
            GameProfile::Legacy => match version {
                v if v < (2, 81, 0) => Self::LegacyPre281,
                _ => Self::Reference,
            },
            GameProfile::Etjump => match version {
                v if v < (2, 0, 6) => Self::Etjump203,
                v if v < (2, 3, 0) => Self::Etjump206,
                (2, 3, 0) => Self::Etjump230,
                v if v < (3, 3, 0) => Self::Etjump240,
                v if v < (3, 5, 0) => Self::Etjump330,
                _ => Self::Reference,
            },
            GameProfile::NoQuarter => match version {
                v if v < (1, 2, 9) => Self::NoQuarter127,
                v if v < (1, 3, 0) => Self::Reference,
                (1, 3, 0) => Self::NoQuarter130,
                _ => Self::NoQuarter131,
            },
            GameProfile::Etmain
            | GameProfile::Etpro
            | GameProfile::Jaymod
            | GameProfile::Silent
            | GameProfile::Nitmod => Self::Reference,
        }
    }
}

/// The leading `major.minor[.patch]` of a mod version string (`"3.4.2"`, `"1.3.0b"`,
/// `"2.0.3 Alpha"`), starting at its first digit. `None` without at least `major.minor`.
fn parse_version(version: &str) -> Option<(u32, u32, u32)> {
    let start = version.find(|c: char| c.is_ascii_digit())?;
    let mut numbers = version[start..].split('.').map(leading_number);
    let major = numbers.next()??;
    let minor = numbers.next()??;
    let patch = numbers.next().flatten().unwrap_or(0);
    Some((major, minor, patch))
}

/// The decimal number `part` starts with.
fn leading_number(part: &str) -> Option<u32> {
    let end = part
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(part.len());
    part[..end].parse().ok()
}

/// The wire numbering of the connected server: which mod it runs and which revision of that
/// mod's enums.
///
/// Carries the tables that change between a mod's releases and forwards the rest to
/// [`GameProfile`], so code converting wire values can use one value for all of them. A bare
/// [`GameProfile`] converts into its [`WireLayout::Reference`] dialect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct GameDialect {
    /// The game module (mod family).
    pub game: GameProfile,
    /// The revision of that module's wire enums.
    pub layout: WireLayout,
}

impl From<GameProfile> for GameDialect {
    fn from(game: GameProfile) -> Self {
        Self::reference(game)
    }
}

impl GameDialect {
    /// `game` at its reference release.
    #[must_use]
    pub const fn reference(game: GameProfile) -> Self {
        Self {
            game,
            layout: WireLayout::Reference,
        }
    }

    /// `game` with `layout`, or its reference release when `layout` belongs to another mod.
    #[must_use]
    pub const fn new(game: GameProfile, layout: WireLayout) -> Self {
        let layout = match (layout.family(), game) {
            (None, _)
            | (Some(GameProfile::Legacy), GameProfile::Legacy)
            | (Some(GameProfile::Etjump), GameProfile::Etjump)
            | (Some(GameProfile::NoQuarter), GameProfile::NoQuarter) => layout,
            _ => WireLayout::Reference,
        };
        Self { game, layout }
    }

    /// `game` at the version its server advertises ([`WireLayout::for_version`]).
    #[must_use]
    pub fn for_version(game: GameProfile, mod_version: Option<&str>) -> Self {
        Self {
            game,
            layout: WireLayout::for_version(game, mod_version),
        }
    }

    /// Detects the game module ([`GameProfile::detect`]) and its layout from the serverinfo
    /// `gamename` / `mod_version` keys and the server's `fs_game`.
    #[must_use]
    pub fn detect(
        gamename: Option<&str>,
        fs_game: Option<&str>,
        mod_version: Option<&str>,
    ) -> Self {
        Self::for_version(GameProfile::detect(gamename, fs_game), mod_version)
    }

    /// The releases this dialect's layout covers, for diagnostics. `None` for mods whose
    /// numbering is the same in every release ETGold knows.
    #[must_use]
    pub const fn layout_label(self) -> Option<&'static str> {
        match (self.game, self.layout) {
            (GameProfile::Legacy, WireLayout::LegacyPre281) => Some("2.80.x and earlier"),
            (GameProfile::Legacy, _) => Some("2.81.0 and later"),
            (GameProfile::Etjump, WireLayout::Etjump203) => Some("2.0.3 .. 2.0.5"),
            (GameProfile::Etjump, WireLayout::Etjump206) => Some("2.0.6 .. 2.2.0"),
            (GameProfile::Etjump, WireLayout::Etjump230) => Some("2.3.0"),
            (GameProfile::Etjump, WireLayout::Etjump240) => Some("2.4.0 .. 3.2.2"),
            (GameProfile::Etjump, WireLayout::Etjump330) => Some("3.3.0 .. 3.4.2"),
            (GameProfile::Etjump, _) => Some("3.5.0 and later"),
            (GameProfile::NoQuarter, WireLayout::NoQuarter127) => Some("1.2.7 / 1.2.8"),
            (GameProfile::NoQuarter, WireLayout::NoQuarter130) => Some("1.3.0"),
            (GameProfile::NoQuarter, WireLayout::NoQuarter131) => Some("1.3.1 / EoTS"),
            (GameProfile::NoQuarter, _) => Some("1.2.9"),
            _ => None,
        }
    }

    /// [`GameProfile::is_legacy`].
    #[inline]
    #[must_use]
    pub const fn is_legacy(self) -> bool {
        self.game.is_legacy()
    }

    /// Internal (ET:Legacy) index of wire configstring `index`, or `None` for a string only this
    /// mod has, which must not be read as the ET:Legacy string that shares its number.
    ///
    /// Only the scalar block below `CS_MODELS` (64) differs between game modules:
    /// - No Quarter (every release from 1.2.7 to EoTS) drops `CS_MAIN_AXIS_OBJECTIVE`,
    ///   `CS_MAIN_ALLIES_OBJECTIVE` and `CS_VERSIONINFO`, so `CS_MUSIC_QUEUE` is 25 and
    ///   `CS_REINFSEEDS` 28; its own `CS_NOQUARTERINFO` (37), `CS_FORCECVAR` (39) and
    ///   `CS_CSMETHODINFO` (42) sit between `CS_SKILLLEVELS` (38), `CS_SVCVAR` (40) and
    ///   `CS_CONFIGNAME` (41).
    /// - ETJump drops `CS_AXIS_MAPS_XP` / `CS_ALLIED_MAPS_XP`, so `CS_INTERMISSION_START_TIME` is
    ///   34 and `CS_CHARGETIMES` 36; its own strings are 40..=42.
    /// - Jaymod places `CS_JAYMODINFO` (40), `CS_WATERMARKINFO` (41), `CS_AVAILABLESTRIKES` (42),
    ///   and `CS_SKILLLEVELS` (43 -> internal `CS_UPGRADERANGE` 44).
    #[must_use]
    pub const fn configstring_from_wire(self, index: u16) -> Option<u16> {
        match (self.game, index) {
            (GameProfile::NoQuarter, 25..=27) => Some(index + 2),
            (GameProfile::NoQuarter, 28..=36) => Some(index + 3),
            (GameProfile::NoQuarter, 38) => Some(44),
            (GameProfile::NoQuarter, 40 | 41) => Some(index + 1),
            (GameProfile::NoQuarter, 37 | 39 | 42)
            | (GameProfile::Etjump, 40..=42)
            | (GameProfile::Jaymod, 40..=42 | 44) => None,
            (GameProfile::Etjump, 34..=37) => Some(index + 2),
            (GameProfile::Jaymod, 43) => Some(44),
            _ => Some(index),
        }
    }

    /// Wire index this mod uses for internal (ET:Legacy) configstring `index`, or `None` when
    /// the mod has no such string (the inverse of [`Self::configstring_from_wire`]).
    #[must_use]
    pub const fn configstring_to_wire(self, index: u16) -> Option<u16> {
        match (self.game, index) {
            (GameProfile::NoQuarter, 25 | 26 | 30 | 40 | 43)
            | (GameProfile::Etjump, 34 | 35 | 40..=44)
            | (GameProfile::Jaymod, 40..=43) => None,
            (GameProfile::NoQuarter, 27..=29) => Some(index - 2),
            (GameProfile::NoQuarter, 31..=39) => Some(index - 3),
            (GameProfile::NoQuarter, 41 | 42) => Some(index - 1),
            (GameProfile::NoQuarter, 44) => Some(38),
            (GameProfile::Etjump, 36..=39) => Some(index - 2),
            (GameProfile::Jaymod, 44) => Some(43),
            _ => Some(index),
        }
    }

    /// Wire `ET_EVENTS` base for temp entities (`eType = ET_EVENTS + entity_event_t`); see
    /// [`GameProfile::et_events_base`] for the reference releases.
    #[must_use]
    pub const fn et_events_base(self) -> i32 {
        match (self.game, self.layout) {
            (GameProfile::Etjump, WireLayout::Etjump203) => 63,
            (GameProfile::Etjump, WireLayout::Etjump206) => 66,
            (GameProfile::Etjump, WireLayout::Etjump230 | WireLayout::Etjump240) => 67,
            (GameProfile::Etjump, WireLayout::Etjump330) => 69,
            (GameProfile::NoQuarter, WireLayout::NoQuarter130) => 62,
            (GameProfile::NoQuarter, WireLayout::NoQuarter131) => 63,
            _ => self.game.et_events_base(),
        }
    }

    /// Converts a non-temp-entity wire `entityType_t` (`< et_events_base()`) into ETGold's
    /// internal (ET:Legacy) numbering; types with no internal equivalent become
    /// [`ET_UNMAPPED`]. See [`GameProfile::entity_type_from_wire`].
    #[must_use]
    pub const fn entity_type_from_wire(self, wire: i32) -> i32 {
        match (self.game, self.layout) {
            // `ET_PORTAL_BLUE` / `_RED` (55, 56), the four bot hints (57..60), then
            // `ET_COMMANDMAP_MARKER` (61) and `ET_WOLF_OBJECTIVE` (62).
            (GameProfile::Etjump, WireLayout::Etjump203) => match wire {
                61 => ET_COMMANDMAP_MARKER,
                62 => ET_WOLF_OBJECTIVE,
                55..=60 => ET_UNMAPPED,
                _ => wire,
            },
            // `ET_VELOCITY_PUSH_TRIGGER` at 9 pushes `ET_TELEPORT_TRIGGER` .. `ET_SUPPLIER` to
            // 10..=55, the portals, tokens and hints to 56..=64, and the last two to 65 / 66.
            (GameProfile::Etjump, WireLayout::Etjump230) => match wire {
                9 | 56..=64 => ET_UNMAPPED,
                10..=55 => wire - 1,
                65 => ET_COMMANDMAP_MARKER,
                66 => ET_WOLF_OBJECTIVE,
                _ => wire,
            },
            // Vanilla numbering: `ET_SNIPER_HINT` (57) / `ET_LANDMINESPOT_HINT` (58) share
            // their numbers with ET:Legacy's `ET_EBS_*`, and NQ's `ET_MISSILECAM` (61) with
            // `ET_AIRSTRIKE_PLANE`.
            (GameProfile::NoQuarter, WireLayout::NoQuarter130) => match wire {
                57 | 58 | 61 => ET_UNMAPPED,
                _ => wire,
            },
            (GameProfile::NoQuarter, WireLayout::NoQuarter131) => match wire {
                57 | 58 | 61 => ET_UNMAPPED,
                62 => ET_AIRSTRIKE_PLANE,
                _ => wire,
            },
            // ETJump 2.0.6 .. 3.4.2 other than 2.3.0 number every type they have as 3.5.0 does;
            // the types they lack sit at or above their `ET_EVENTS` and never get here.
            _ => self.game.entity_type_from_wire(wire),
        }
    }

    /// The internal `entity_event_t` number for an event number sent by this server (toggle
    /// bits already stripped), or `None` for events with no internal equivalent and numbers
    /// past the server's `EV_MAX_EVENTS`. See [`GameProfile::event_from_wire`].
    #[must_use]
    pub const fn event_from_wire(self, wire: i32) -> Option<i32> {
        match (self.game, self.layout) {
            // Before 2.3.0 inserted `EV_GENERAL_CLIENT_SOUND_VOLUME`, ETJump kept vanilla's
            // numbers and put its own events from 130.
            (GameProfile::Etjump, WireLayout::Etjump203) => match wire {
                130 => Some(39), // EV_PORTAL2_FIRE -> EV_FIRE_WEAPON
                131 => Some(47), // EV_PORTAL_TELEPORT -> EV_PLAYER_TELEPORT_IN
                _ => GameProfile::Etmain.event_from_wire(wire),
            },
            (GameProfile::Etjump, WireLayout::Etjump206) => match wire {
                130 | 131 => Some(47), // EV_PORTAL_TELEPORT, EV_LOAD_TELEPORT -> EV_PLAYER_TELEPORT_IN
                _ => GameProfile::Etmain.event_from_wire(wire),
            },
            // ETJump 2.3.0 ends at `EV_UPHILLSTEP = 133` (`EV_MAX_EVENTS = 134`).
            (GameProfile::Etjump, WireLayout::Etjump230) => match wire {
                134 | 135 => None,
                _ => GameProfile::Etjump.event_from_wire(wire),
            },
            (GameProfile::NoQuarter, WireLayout::NoQuarter130 | WireLayout::NoQuarter131) => {
                if wire < 0 || wire as usize >= NQ13_EVENT_TO_INTERNAL.len() {
                    return None;
                }
                let mapped = NQ13_EVENT_TO_INTERNAL[wire as usize];
                if mapped < 0 {
                    None
                } else {
                    Some(mapped as i32)
                }
            }
            _ => self.game.event_from_wire(wire),
        }
    }

    /// The event number this server uses for an internal `entity_event_t` number, or `None`
    /// for events it does not have. See [`GameProfile::event_to_wire`].
    #[must_use]
    pub const fn event_to_wire(self, event: i32) -> Option<i32> {
        match (self.game, self.layout) {
            (GameProfile::Etjump, WireLayout::Etjump203 | WireLayout::Etjump206) => {
                GameProfile::Etmain.event_to_wire(event)
            }
            (GameProfile::NoQuarter, WireLayout::NoQuarter130 | WireLayout::NoQuarter131) => {
                let mut i = 0;
                while i < NQ13_EVENT_TO_INTERNAL.len() {
                    if NQ13_EVENT_TO_INTERNAL[i] as i32 == event {
                        return Some(i as i32);
                    }
                    i += 1;
                }
                None
            }
            _ => self.game.event_to_wire(event),
        }
    }

    /// The internal (ET:Legacy `statIndex_t`) slot for this server's `stats[wire]`, or `None`
    /// for stats with no internal slot. See [`GameProfile::stat_index_from_wire`].
    #[must_use]
    pub const fn stat_index_from_wire(self, wire: usize) -> Option<usize> {
        match (self.game, self.layout, wire) {
            // Not a stat before 1.2.9.
            (GameProfile::NoQuarter, WireLayout::NoQuarter127, NQ_STAT_AIRLEFT) => None,
            _ => self.game.stat_index_from_wire(wire),
        }
    }

    /// `true` when the server networks `STAT_SPRINTTIME` in `ps.stats[]` (ET:Legacy and
    /// No Quarter); otherwise prediction keeps stamina itself.
    #[inline]
    #[must_use]
    pub const fn networks_stamina(self) -> bool {
        self.game.networks_stamina_and_air()
    }

    /// `true` when the server networks `STAT_AIRLEFT` in `ps.stats[]` (ET:Legacy and
    /// No Quarter from 1.2.9); otherwise prediction keeps the breath timer itself.
    #[inline]
    #[must_use]
    pub const fn networks_air(self) -> bool {
        self.game.networks_stamina_and_air() && !matches!(self.layout, WireLayout::NoQuarter127)
    }

    /// [`GameProfile::internal_weapon`]. No mod has renumbered `weapon_t` between the releases
    /// ETGold knows; No Quarter 1.3.0 only renamed 54 and appended 62.
    #[inline]
    #[must_use]
    pub const fn internal_weapon(self, wire: i32) -> Option<i32> {
        self.game.internal_weapon(wire)
    }

    /// [`GameProfile::wire_weapon`].
    #[inline]
    #[must_use]
    pub const fn wire_weapon(self, weapon: i32) -> Option<i32> {
        self.game.wire_weapon(weapon)
    }

    /// [`GameProfile::weapon_from_wire`].
    #[inline]
    #[must_use]
    pub const fn weapon_from_wire(self, wire: i32) -> i32 {
        self.game.weapon_from_wire(wire)
    }

    /// [`GameProfile::weapon_to_wire`].
    #[inline]
    #[must_use]
    pub const fn weapon_to_wire(self, weapon: i32) -> i32 {
        self.game.weapon_to_wire(weapon)
    }

    /// [`GameProfile::means_of_death_from_wire`].
    #[inline]
    #[must_use]
    pub const fn means_of_death_from_wire(self, wire: i32) -> Option<i32> {
        self.game.means_of_death_from_wire(wire)
    }

    /// [`GameProfile::powerup_index_from_wire`]. ETJump reuses the two vanilla powerups it
    /// renamed (2 and 3) for its own prediction flags; neither has an internal slot.
    #[inline]
    #[must_use]
    pub const fn powerup_index_from_wire(self, wire: usize) -> Option<usize> {
        self.game.powerup_index_from_wire(wire)
    }

    /// [`GameProfile::cursor_hint_from_wire`].
    #[inline]
    #[must_use]
    pub const fn cursor_hint_from_wire(self, wire: i32) -> i32 {
        self.game.cursor_hint_from_wire(wire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_version_strings_mods_advertise() {
        assert_eq!(parse_version("3.7.1"), Some((3, 7, 1)));
        assert_eq!(parse_version(" 2.0.3 Alpha"), Some((2, 0, 3)));
        assert_eq!(parse_version("1.3.0b"), Some((1, 3, 0)));
        assert_eq!(parse_version("v3.4.2-12-gabcdef0"), Some((3, 4, 2)));
        assert_eq!(parse_version("3.10"), Some((3, 10, 0)));
        assert_eq!(parse_version("unversioned"), None);
        assert_eq!(parse_version("dev Dec  1 2026 12:00:00"), None);
        assert_eq!(parse_version("3"), None);
        assert_eq!(parse_version("99999999999.1.0"), None);
        assert_eq!(parse_version(""), None);
    }

    #[test]
    fn picks_the_layout_at_each_release_boundary() {
        let etjump = |v| WireLayout::for_version(GameProfile::Etjump, Some(v));
        assert_eq!(etjump("2.0.3 Alpha"), WireLayout::Etjump203);
        assert_eq!(etjump("2.0.5"), WireLayout::Etjump203);
        assert_eq!(etjump("2.0.6"), WireLayout::Etjump206);
        assert_eq!(etjump("2.2.0"), WireLayout::Etjump206);
        assert_eq!(etjump("2.3.0"), WireLayout::Etjump230);
        assert_eq!(etjump("2.4.0"), WireLayout::Etjump240);
        assert_eq!(etjump("3.2.2"), WireLayout::Etjump240);
        assert_eq!(etjump("3.3.0"), WireLayout::Etjump330);
        assert_eq!(etjump("3.4.2"), WireLayout::Etjump330);
        assert_eq!(etjump("3.5.0"), WireLayout::Reference);
        assert_eq!(etjump("3.7.1"), WireLayout::Reference);
        assert_eq!(etjump("unversioned"), WireLayout::Reference);

        let nq = |v| WireLayout::for_version(GameProfile::NoQuarter, Some(v));
        assert_eq!(nq("1.2.7"), WireLayout::NoQuarter127);
        assert_eq!(nq("1.2.8"), WireLayout::NoQuarter127);
        assert_eq!(nq("1.2.9"), WireLayout::Reference);
        assert_eq!(nq("1.3.0b"), WireLayout::NoQuarter130);
        assert_eq!(nq("1.3.1"), WireLayout::NoQuarter131);
        // The EoTS fork counts its own versions from 1.0.
        assert_eq!(nq("NQ EoTS 1.0.7b"), WireLayout::NoQuarter131);

        let legacy = |v| WireLayout::for_version(GameProfile::Legacy, Some(v));
        assert_eq!(legacy("v2.76"), WireLayout::LegacyPre281);
        assert_eq!(legacy("v2.80.2"), WireLayout::LegacyPre281);
        assert_eq!(legacy("v2.81.0"), WireLayout::Reference);
        assert_eq!(legacy("v2.83.1"), WireLayout::Reference);

        assert_eq!(
            WireLayout::for_version(GameProfile::Etjump, None),
            WireLayout::Reference
        );
        // Only ET:Legacy, ETJump, and No Quarter have more than one layout.
        for game in [
            GameProfile::Etmain,
            GameProfile::Etpro,
            GameProfile::Jaymod,
            GameProfile::Silent,
            GameProfile::Nitmod,
        ] {
            assert_eq!(
                WireLayout::for_version(game, Some("1.2.7")),
                WireLayout::Reference
            );
            assert_eq!(GameDialect::reference(game).layout_label(), None);
        }
    }

    #[test]
    fn a_layout_of_another_mod_falls_back_to_the_reference() {
        let mismatched = GameDialect::new(GameProfile::Etjump, WireLayout::NoQuarter130);
        assert_eq!(mismatched, GameDialect::reference(GameProfile::Etjump));
        let legacy = GameDialect::new(GameProfile::Legacy, WireLayout::Etjump203);
        assert_eq!(legacy.layout, WireLayout::Reference);
        let kept = GameDialect::new(GameProfile::NoQuarter, WireLayout::NoQuarter127);
        assert_eq!(kept.layout, WireLayout::NoQuarter127);
        // Built by hand with the wrong layout, the tables still follow the mod.
        let by_hand = GameDialect {
            game: GameProfile::Etpro,
            layout: WireLayout::Etjump203,
        };
        assert_eq!(by_hand.et_events_base(), 61);
        assert_eq!(by_hand.event_from_wire(24), Some(crate::EV_JUMP));
    }

    #[test]
    fn the_reference_layout_matches_the_game_profile_tables() {
        for game in [
            GameProfile::Etmain,
            GameProfile::Legacy,
            GameProfile::Etpro,
            GameProfile::Jaymod,
            GameProfile::Silent,
            GameProfile::Nitmod,
            GameProfile::Etjump,
            GameProfile::NoQuarter,
        ] {
            let dialect = GameDialect::from(game);
            assert_eq!(dialect.et_events_base(), game.et_events_base());
            for wire in 0..160 {
                assert_eq!(
                    dialect.entity_type_from_wire(wire),
                    game.entity_type_from_wire(wire)
                );
                assert_eq!(dialect.event_from_wire(wire), game.event_from_wire(wire));
                assert_eq!(dialect.event_to_wire(wire), game.event_to_wire(wire));
            }
            for wire in 0..16 {
                assert_eq!(
                    dialect.stat_index_from_wire(wire),
                    game.stat_index_from_wire(wire)
                );
            }
            assert_eq!(dialect.networks_air(), game.networks_stamina_and_air());
            assert_eq!(dialect.networks_stamina(), game.networks_stamina_and_air());
        }
    }

    #[test]
    fn old_etjump_layouts_move_the_event_base_and_the_objective_types() {
        let at = |layout| GameDialect::new(GameProfile::Etjump, layout);
        for (layout, base) in [
            (WireLayout::Etjump203, 63),
            (WireLayout::Etjump206, 66),
            (WireLayout::Etjump230, 67),
            (WireLayout::Etjump240, 67),
            (WireLayout::Etjump330, 69),
            (WireLayout::Reference, 70),
        ] {
            let dialect = at(layout);
            assert_eq!(dialect.et_events_base(), base, "{layout:?}");
            // `ET_COMMANDMAP_MARKER` and `ET_WOLF_OBJECTIVE` keep their internal numbers
            // wherever the release puts them.
            let (marker, objective) = match layout {
                WireLayout::Etjump203 => (61, 62),
                WireLayout::Etjump230 => (65, 66),
                _ => (64, 65),
            };
            assert_eq!(dialect.entity_type_from_wire(marker), 59, "{layout:?}");
            assert_eq!(dialect.entity_type_from_wire(objective), 60, "{layout:?}");
            // The portals are ETJump's own in every release.
            let portal = if matches!(layout, WireLayout::Etjump230) {
                56
            } else {
                55
            };
            assert_eq!(
                dialect.entity_type_from_wire(portal),
                ET_UNMAPPED,
                "{layout:?}"
            );
        }
        // 2.3.0 only: one extra type at 9 shifts the vanilla block.
        let shifted = at(WireLayout::Etjump230);
        assert_eq!(shifted.entity_type_from_wire(8), 8);
        assert_eq!(shifted.entity_type_from_wire(9), ET_UNMAPPED);
        assert_eq!(shifted.entity_type_from_wire(10), 9);
        assert_eq!(shifted.entity_type_from_wire(55), 54);

        // Vanilla event numbers before 2.3.0: `EV_MEDIC_CALL` is 129, ETJump's own start at 130.
        let ej203 = at(WireLayout::Etjump203);
        assert_eq!(ej203.event_from_wire(53), Some(52));
        assert_eq!(ej203.event_from_wire(62), Some(crate::EV_VENOM));
        assert_eq!(ej203.event_from_wire(129), Some(127));
        assert_eq!(ej203.event_from_wire(130), Some(39)); // EV_PORTAL2_FIRE -> EV_FIRE_WEAPON
        assert_eq!(ej203.event_from_wire(131), Some(47)); // EV_PORTAL_TELEPORT -> EV_PLAYER_TELEPORT_IN
        assert_eq!(ej203.event_from_wire(132), None);
        assert_eq!(ej203.event_to_wire(127), Some(129));

        let ej206 = at(WireLayout::Etjump206);
        assert_eq!(ej206.event_from_wire(130), Some(47)); // EV_PORTAL_TELEPORT
        assert_eq!(ej206.event_from_wire(131), Some(47)); // EV_LOAD_TELEPORT
        assert_eq!(ej206.event_from_wire(132), None);

        // From 2.3.0: one up after `EV_GENERAL_CLIENT_SOUND_VOLUME` (53).
        let ej230 = at(WireLayout::Etjump230);
        assert_eq!(ej230.event_from_wire(53), Some(51));
        assert_eq!(ej230.event_from_wire(130), Some(127));
        assert_eq!(ej230.event_from_wire(131), Some(47)); // EV_PORTAL_TELEPORT
        assert_eq!(ej230.event_from_wire(132), Some(47)); // EV_LOAD_TELEPORT
        assert_eq!(ej230.event_from_wire(133), Some(1)); // EV_UPHILLSTEP
        assert_eq!(ej230.event_from_wire(134), None);

        for layout in [
            WireLayout::Etjump240,
            WireLayout::Etjump330,
            WireLayout::Reference,
        ] {
            let new = at(layout);
            assert_eq!(new.event_from_wire(53), Some(51), "{layout:?}");
            assert_eq!(new.event_from_wire(54), Some(52), "{layout:?}");
            assert_eq!(new.event_from_wire(63), Some(crate::EV_VENOM), "{layout:?}");
            assert_eq!(new.event_from_wire(130), Some(127), "{layout:?}");
            assert_eq!(new.event_from_wire(131), Some(47), "{layout:?}");
            assert_eq!(new.event_from_wire(132), Some(47), "{layout:?}");
            assert_eq!(new.event_from_wire(133), Some(1), "{layout:?}");
            assert_eq!(new.event_from_wire(134), Some(0), "{layout:?}");
            assert_eq!(new.event_from_wire(135), Some(1), "{layout:?}");
            assert_eq!(new.event_from_wire(136), None, "{layout:?}");
        }
    }

    #[test]
    fn no_quarter_layouts_differ_in_air_stat_entity_types_and_events() {
        let at = |layout| GameDialect::new(GameProfile::NoQuarter, layout);

        let old = at(WireLayout::NoQuarter127);
        assert_eq!(old.et_events_base(), 58);
        assert_eq!(old.stat_index_from_wire(NQ_STAT_AIRLEFT), None);
        assert_eq!(old.stat_index_from_wire(11), Some(8));
        assert!(old.networks_stamina());
        assert!(!old.networks_air());
        assert_eq!(
            at(WireLayout::Reference).stat_index_from_wire(NQ_STAT_AIRLEFT),
            Some(7)
        );
        assert!(at(WireLayout::Reference).networks_air());

        let trunk = at(WireLayout::NoQuarter130);
        assert_eq!(trunk.et_events_base(), 62);
        assert_eq!(trunk.entity_type_from_wire(15), 15);
        assert_eq!(trunk.entity_type_from_wire(54), 54);
        assert_eq!(trunk.entity_type_from_wire(60), 60);
        assert_eq!(trunk.entity_type_from_wire(61), ET_UNMAPPED);
        assert!(trunk.networks_air());
        // `EV_FOOTSPLASH`, `EV_OBITUARY`, `EV_MEDIC_CALL`, `EV_SHOVE_SOUND`.
        assert_eq!(trunk.event_from_wire(2), Some(9));
        assert_eq!(trunk.event_from_wire(56), Some(68));
        assert_eq!(trunk.event_from_wire(93), Some(127));
        assert_eq!(trunk.event_from_wire(102), Some(128));
        assert_eq!(trunk.event_from_wire(55), None);
        assert_eq!(trunk.event_from_wire(108), None);
        assert_eq!(trunk.event_from_wire(-1), None);
        assert_eq!(trunk.event_to_wire(68), Some(56));
        assert_eq!(trunk.event_to_wire(2), None);

        let eots = at(WireLayout::NoQuarter131);
        assert_eq!(eots.et_events_base(), 63);
        assert_eq!(eots.entity_type_from_wire(61), ET_UNMAPPED);
        assert_eq!(eots.entity_type_from_wire(62), ET_AIRSTRIKE_PLANE);
        assert_eq!(eots.event_from_wire(56), Some(68));
    }

    #[test]
    fn low_configstrings_follow_each_mods_header() {
        // ET:Legacy numbering (`bg_public.h`), the internal one.
        const CS_MUSIC_QUEUE: u16 = 27;
        const CS_SCRIPT_MOVER_NAMES: u16 = 28;
        const CS_CONSTRUCTION_NAMES: u16 = 29;
        const CS_REINFSEEDS: u16 = 31;
        const CS_GLOBALFOGVARS: u16 = 33;
        const CS_INTERMISSION_START_TIME: u16 = 36;
        const CS_CHARGETIMES: u16 = 38;
        const CS_FILTERCAMS: u16 = 39;
        const CS_SVCVAR: u16 = 41;
        const CS_CONFIGNAME: u16 = 42;
        const CS_UPGRADERANGE: u16 = 44;

        let nq = GameDialect::reference(GameProfile::NoQuarter);
        for (wire, internal) in [
            (25, CS_MUSIC_QUEUE),
            (26, CS_SCRIPT_MOVER_NAMES),
            (27, CS_CONSTRUCTION_NAMES),
            (28, CS_REINFSEEDS),
            (30, CS_GLOBALFOGVARS),
            (33, CS_INTERMISSION_START_TIME),
            (35, CS_CHARGETIMES),
            (36, CS_FILTERCAMS),
            (38, CS_UPGRADERANGE),
            (40, CS_SVCVAR),
            (41, CS_CONFIGNAME),
        ] {
            assert_eq!(nq.configstring_from_wire(wire), Some(internal), "{wire}");
            assert_eq!(nq.configstring_to_wire(internal), Some(wire), "{internal}");
        }
        // `CS_NOQUARTERINFO`, `CS_FORCECVAR`, `CS_CSMETHODINFO` have no ET:Legacy slot, and No
        // Quarter has no main objectives, `CS_VERSIONINFO`, `CS_MODINFO`, `CS_TEAMRESTRICTIONS`.
        for wire in [37, 39, 42] {
            assert_eq!(nq.configstring_from_wire(wire), None, "{wire}");
        }
        for internal in [25, 26, 30, 40, 43] {
            assert_eq!(nq.configstring_to_wire(internal), None, "{internal}");
        }

        let etjump = GameDialect::reference(GameProfile::Etjump);
        for (wire, internal) in [
            (27, CS_MUSIC_QUEUE),
            (31, CS_REINFSEEDS),
            (33, CS_GLOBALFOGVARS),
            (34, CS_INTERMISSION_START_TIME),
            (36, CS_CHARGETIMES),
            (37, CS_FILTERCAMS),
        ] {
            assert_eq!(
                etjump.configstring_from_wire(wire),
                Some(internal),
                "{wire}"
            );
            assert_eq!(
                etjump.configstring_to_wire(internal),
                Some(wire),
                "{internal}"
            );
        }
        for wire in 40..=42 {
            assert_eq!(etjump.configstring_from_wire(wire), None, "{wire}");
        }
        assert_eq!(etjump.configstring_to_wire(CS_SVCVAR), None);

        let jaymod = GameDialect::reference(GameProfile::Jaymod);
        for wire in [40, 41, 42, 44] {
            assert_eq!(jaymod.configstring_from_wire(wire), None, "{wire}");
        }
        assert_eq!(jaymod.configstring_from_wire(43), Some(CS_UPGRADERANGE));
        assert_eq!(jaymod.configstring_to_wire(CS_UPGRADERANGE), Some(43));
        for internal in 40..=43 {
            assert_eq!(jaymod.configstring_to_wire(internal), None, "{internal}");
        }

        // Everything from `CS_MODELS` (64) up, and every string of the other mods, is unmoved.
        for game in [GameProfile::Legacy, GameProfile::Etmain] {
            let dialect = GameDialect::reference(game);
            for index in 0..64 {
                assert_eq!(dialect.configstring_from_wire(index), Some(index));
                assert_eq!(dialect.configstring_to_wire(index), Some(index));
            }
        }
        for dialect in [nq, etjump, jaymod] {
            for index in (0..25).chain(64..1024) {
                assert_eq!(dialect.configstring_from_wire(index), Some(index));
                assert_eq!(dialect.configstring_to_wire(index), Some(index));
            }
        }
    }
}
