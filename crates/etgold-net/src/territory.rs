//! Shared Protocol 84 / `EtGoldNative` Territory, Frontline, and Conquest wire constants.

use serde::{Deserialize, Serialize};

use crate::msg::MAX_STRING_CHARS;
use crate::protocol::{CS_PLAYERS_EXT, MAX_CONFIGSTRINGS};

/// Native gametype ID for **Territory** (adjacency lattice from team HQs).
pub const GT_WOLF_TERRITORY: i32 = 7;
/// Native gametype ID for **Frontline** (linear sector chain with active front).
pub const GT_WOLF_FRONTLINE: i32 = 8;
/// Native gametype ID for **Conquest** (free-form non-HQ capture with ticket bleed).
pub const GT_WOLF_CONQUEST: i32 = 9;

/// Supported territory configstring wire schema version.
pub const TERRITORY_WIRE_VERSION: u8 = 1;

/// Reserved configstring slot (`943`) for mode metadata, tickets, scores, active front, and winner.
pub const CS_TERRITORY_META: u16 = 943;
/// First reserved configstring slot (`944..954`) for chunked region state records.
pub const CS_TERRITORY_REGIONS_BASE: u16 = 944;
/// Number of configstring slots reserved for region state records (`944..954`).
pub const MAX_TERRITORY_REGION_SLOTS: usize = 10;
/// First reserved configstring slot (`954..958`) for chunked adjacency link index pairs.
pub const CS_TERRITORY_LINKS_BASE: u16 = 954;
/// Number of configstring slots reserved for adjacency links (`954..958`).
pub const MAX_TERRITORY_LINK_SLOTS: usize = 4;
/// First reserved configstring slot (`958..960`) for time-based capture-point telemetry.
pub const CS_TERRITORY_CAPPOINTS_BASE: u16 = 958;
/// Number of configstring slots reserved for capture-point telemetry (`958..960`).
pub const MAX_TERRITORY_CAPPOINT_SLOTS: usize = 2;
/// Exclusive upper bound of the reserved territory configstring range (`960 == CS_PLAYERS_EXT`).
pub const CS_TERRITORY_END: u16 = CS_TERRITORY_CAPPOINTS_BASE + MAX_TERRITORY_CAPPOINT_SLOTS as u16;

/// Maximum byte budget per emitted territory configstring (strictly below `MAX_STRING_CHARS`).
pub const MAX_TERRITORY_CONFIGSTRING_BYTES: usize = 960;

const _: () = assert!(
    MAX_TERRITORY_CONFIGSTRING_BYTES < MAX_STRING_CHARS,
    "territory configstring budget must stay strictly under MAX_STRING_CHARS"
);
const _: () = assert!(
    (CS_TERRITORY_REGIONS_BASE as usize) + MAX_TERRITORY_REGION_SLOTS
        == CS_TERRITORY_LINKS_BASE as usize
        && (CS_TERRITORY_LINKS_BASE as usize) + MAX_TERRITORY_LINK_SLOTS
            == CS_TERRITORY_CAPPOINTS_BASE as usize
        && (CS_TERRITORY_CAPPOINTS_BASE as usize) + MAX_TERRITORY_CAPPOINT_SLOTS
            <= CS_PLAYERS_EXT as usize
        && (CS_PLAYERS_EXT as usize) < MAX_CONFIGSTRINGS,
    "territory configstrings must fit cleanly in reserved slots 943..CS_PLAYERS_EXT"
);

/// Wire flag bit: region is the Axis HQ.
pub const REGION_FLAG_HQ_AXIS: u8 = 1 << 0;
/// Wire flag bit: region is the Allies HQ.
pub const REGION_FLAG_HQ_ALLIES: u8 = 1 << 1;
/// Wire flag bit: region is disconnected from its owning team's HQ.
pub const REGION_FLAG_CUT_OFF: u8 = 1 << 2;
/// Wire flag bit: region has an active fight or non-idle capture contest.
pub const REGION_FLAG_CONTESTED: u8 = 1 << 3;
/// Wire flag bit: region has an active engineer-constructed forward spawn.
pub const REGION_FLAG_FORWARD_SPAWN: u8 = 1 << 4;
/// Wire flag bit: region has an active unblocked squad rally point.
pub const REGION_FLAG_RALLY_POINT: u8 = 1 << 5;
/// Wire flag bit: Axis may currently attack/capture this region.
pub const REGION_FLAG_ATTACKABLE_AXIS: u8 = 1 << 6;
/// Wire flag bit: Allies may currently attack/capture this region.
pub const REGION_FLAG_ATTACKABLE_ALLIES: u8 = 1 << 7;
/// Extended wire flag bit (optional 16th region field): region is disabled for this round by the
/// small-population layout (`min_players`). Older servers omit the field, which decodes as active.
pub const REGION_EXT_FLAG_INACTIVE: u8 = 1 << 0;

/// Spawn ID offset reserved for engineer-constructed territory forward spawns (`65..=128`).
pub const TERRITORY_FORWARD_SPAWN_ID_BASE: u8 = 65;
/// Spawn ID offset reserved for territory fireteam squad rally points (`129..=192`).
pub const TERRITORY_RALLY_SPAWN_ID_BASE: u8 = 129;

/// Maximum expanded fireteams per team in Native 128-player mode (`16` Axis + `16` Allies).
pub const MAX_NATIVE_FIRETEAMS_PER_TEAM: usize = 16;
/// Maximum players per expanded fireteam (`16 * 8 = 128`).
pub const MAX_NATIVE_FIRETEAM_SIZE: usize = 8;

/// Phonetic callsigns for up to 16 expanded Allied fireteams.
pub const NATIVE_FIRETEAM_NAMES_ALLIES: [&str; MAX_NATIVE_FIRETEAMS_PER_TEAM] = [
    "Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot", "Golf", "Hotel", "India", "Juliet",
    "Kilo", "Lima", "Mike", "November", "Oscar", "Papa",
];

/// Phonetic callsigns for up to 16 expanded Axis fireteams.
pub const NATIVE_FIRETEAM_NAMES_AXIS: [&str; MAX_NATIVE_FIRETEAMS_PER_TEAM] = [
    "Anton",
    "Berta",
    "Caesar",
    "Dora",
    "Emil",
    "Friedrich",
    "Gustav",
    "Heinrich",
    "Ida",
    "Julius",
    "Kaufmann",
    "Ludwig",
    "Martha",
    "Nordpol",
    "Otto",
    "Paula",
];

/// Returns `true` if configstring `index` belongs to the reserved territory range (`943..960`).
#[must_use]
pub const fn is_territory_configstring(index: u16) -> bool {
    index >= CS_TERRITORY_META && index < CS_TERRITORY_END
}

/// Active territory game-mode preset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum TerritoryMode {
    /// Adjacency lattice from team HQs with supply cut-off enforcement.
    #[default]
    Territory = 0,
    /// Linear sector chain with an advancing/retreating front line.
    Frontline = 1,
    /// Fully connected free-form non-HQ capture with ticket bleed.
    Conquest = 2,
}

impl TerritoryMode {
    /// Decode a Native `g_gametype` integer (`7..=9`).
    #[must_use]
    pub const fn from_gametype(gametype: i32) -> Option<Self> {
        match gametype {
            GT_WOLF_TERRITORY => Some(Self::Territory),
            GT_WOLF_FRONTLINE => Some(Self::Frontline),
            GT_WOLF_CONQUEST => Some(Self::Conquest),
            _ => None,
        }
    }

    /// Return the corresponding Native `g_gametype` integer (`7..=9`).
    #[must_use]
    pub const fn gametype_id(self) -> i32 {
        match self {
            Self::Territory => GT_WOLF_TERRITORY,
            Self::Frontline => GT_WOLF_FRONTLINE,
            Self::Conquest => GT_WOLF_CONQUEST,
        }
    }

    /// Compact numeric wire ID (`0`, `1`, `2`).
    #[must_use]
    pub const fn wire_id(self) -> u8 {
        self as u8
    }

    /// Decode a compact wire ID (`0`, `1`, `2`).
    #[must_use]
    pub const fn from_wire_id(id: u8) -> Option<Self> {
        match id {
            0 => Some(Self::Territory),
            1 => Some(Self::Frontline),
            2 => Some(Self::Conquest),
            _ => None,
        }
    }

    /// Human-readable mode title for HUD and server status output.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Territory => "Territory",
            Self::Frontline => "Frontline",
            Self::Conquest => "Conquest",
        }
    }
}
