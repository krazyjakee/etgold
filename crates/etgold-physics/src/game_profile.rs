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
/// ETJump `EV_GENERAL_CLIENT_SOUND_VOLUME`, inserted right after `EV_GENERAL_SOUND_VOLUME` (52).
const ETJUMP_EV_GENERAL_CLIENT_SOUND_VOLUME: i32 = 53;
/// ETJump `EV_VENOM` (shifted +1 from vanilla 62).
const ETJUMP_EV_VENOM: i32 = 63;
/// ETJump `EV_MEDIC_CALL` (shifted +1 from vanilla 129).
const ETJUMP_EV_MEDIC_CALL: i32 = 130;

/// Exact Jaymod 2.2.0 `entity_event_t` (0..145, verified against `martijndhondt/jaymod`
/// `src/bgame/bg_public.h` + `src/bgame/bg_entity_event.h.inc`) to ETGold's internal (ET:Legacy)
/// `entity_event_t` number. Jaymod permuted the entire `entity_event_t` enum; Jaymod-only events
/// map to their closest internal visual/audio equivalent or `0` (`EV_NONE`).
const JAYMOD_EVENT_TO_INTERNAL: [i16; 145] = [
    0,   // 0: EV_NONE
    65,  // 1: EV_DEATH1
    66,  // 2: EV_DEATH2
    67,  // 3: EV_DEATH3
    12,  // 4: EV_STEP_4
    13,  // 5: EV_STEP_8
    14,  // 6: EV_STEP_12
    15,  // 7: EV_STEP_16
    36,  // 8: EV_WEAP_OVERHEAT
    44,  // 9: EV_FIRE_WEAPON_MOUNTEDMG42
    126, // 10: EV_AIRSTRIKEMESSAGE
    75,  // 11: EV_STOPLOOPINGSOUND
    116, // 12: EV_MG42BULLET_HIT_FLESH
    6,   // 13: EV_FOOTSTEP_ROOF
    45,  // 14: EV_ITEM_RESPAWN
    39,  // 15: EV_THROW_KNIFE (Jaymod-only -> EV_FIRE_WEAPON)
    39,  // 16: EV_THROW_MOLOTOV (Jaymod-only -> EV_FIRE_WEAPON)
    22,  // 17: EV_FALL_DMG_25
    8,   // 18: EV_FOOTSTEP_CARPET
    7,   // 19: EV_FOOTSTEP_SNOW
    4,   // 20: EV_FOOTSTEP_GRASS
    111, // 21: EV_GUNSPARKS
    103, // 22: EV_FLAKGUN4
    88,  // 23: EV_MISSILE_MISS_LARGE
    30,  // 24: EV_GLOBAL_ITEM_PICKUP
    69,  // 25: EV_STOPSTREAMINGSOUND
    43,  // 26: EV_FIRE_WEAPON_MG42
    115, // 27: EV_GIVEPAGE
    58,  // 28: EV_MISSILE_HIT
    125, // 29: EV_ARTYMESSAGE
    112, // 30: EV_FLAMETHROWER_EFFECT
    70,  // 31: EV_POWERUP_QUAD
    127, // 32: EV_MEDIC_CALL
    24,  // 33: EV_WATER_TOUCH
    91,  // 34: EV_SPIT_HIT
    57,  // 35: EV_BULLET_HIT_WALL
    97,  // 36: EV_OILSLICK
    114, // 37: EV_POPUPBOOK
    109, // 38: EV_DUST
    110, // 39: EV_RUMBLE_EFX
    73,  // 40: EV_GIB_PLAYER
    40,  // 41: EV_FIRE_WEAPONB
    0,   // 42: EV_COUGH (Jaymod-only -> EV_NONE)
    9,   // 43: EV_FOOTSPLASH
    122, // 44: EV_DEBRIS
    38,  // 45: EV_CHANGE_WEAPON_2
    49,  // 46: EV_GRENADE_BOUNCE
    63,  // 47: EV_PAIN
    26,  // 48: EV_WATER_UNDER
    42,  // 49: EV_NOFIRE_UNDERWATER
    105, // 50: EV_EXERT2
    18,  // 51: EV_FALL_FAR
    0,   // 52: EV_HEADSHOT (Jaymod-only -> EV_NONE)
    85,  // 53: EV_SNOW_ON
    31,  // 54: EV_NOAMMO
    23,  // 55: EV_FALL_DMG_50
    98,  // 56: EV_OILSLICKREMOVE
    50,  // 57: EV_GENERAL_SOUND
    5,   // 58: EV_FOOTSTEP_GRAVEL
    86,  // 59: EV_SNOW_OFF
    51,  // 60: EV_GENERAL_SOUND_VOLUME
    52,  // 61: EV_GLOBAL_SOUND
    60,  // 62: EV_RAILTRAIL
    59,  // 63: EV_MISSILE_MISS
    71,  // 64: EV_POWERUP_BATTLESUIT
    104, // 65: EV_EXERT1
    47,  // 66: EV_PLAYER_TELEPORT_IN
    2,   // 67: EV_FOOTSTEP_METAL
    77,  // 68: EV_SMOKE
    80,  // 69: EV_EXPLODE
    32,  // 70: EV_WEAPONSWITCHED
    81,  // 71: EV_RUBBLE
    121, // 72: EV_FIRE_WEAPON_AAGUN
    10,  // 73: EV_FOOTWADE
    34,  // 74: EV_FILL_CLIP
    28,  // 75: EV_ITEM_PICKUP
    16,  // 76: EV_FALL_SHORT
    90,  // 77: EV_MORTAR_MISS
    48,  // 78: EV_PLAYER_TELEPORT_OUT
    3,   // 79: EV_FOOTSTEP_WOOD
    19,  // 80: EV_FALL_NDIE
    21,  // 81: EV_FALL_DMG_15
    0,   // 82: EV_KILLSPREE (Jaymod-only -> EV_NONE)
    56,  // 83: EV_BULLET_HIT_FLESH
    102, // 84: EV_FLAKGUN3
    20,  // 85: EV_FALL_DMG_10
    64,  // 86: EV_CROUCH_PAIN
    82,  // 87: EV_EFFECT
    11,  // 88: EV_SWIM
    100, // 89: EV_FLAKGUN1
    117, // 90: EV_MG42BULLET_HIT_WALL
    68,  // 91: EV_OBITUARY
    113, // 92: EV_POPUP
    96,  // 93: EV_OILPARTICLES
    95,  // 94: EV_EMITTER
    89,  // 95: EV_MORTAR_IMPACT
    106, // 96: EV_EXERT3
    35,  // 97: EV_MG42_FIXED
    72,  // 98: EV_POWERUP_REGEN
    120, // 99: EV_BUILDDECAYED_SOUND
    0,   // 100: EV_BOT_DEBUG_RADIUS (Jaymod-only -> EV_NONE)
    0,   // 101: EV_LOSESPREE (Jaymod-only -> EV_NONE)
    101, // 102: EV_FLAKGUN2
    61,  // 103: EV_BULLET
    99,  // 104: EV_MG42EFX
    0,   // 105: EV_FIRSTBLOOD (Jaymod-only -> EV_NONE)
    62,  // 106: EV_LOSE_HAT
    41,  // 107: EV_FIRE_WEAPON_LASTSHOT
    83,  // 108: EV_MORTAREFX
    94,  // 109: EV_JUNK
    39,  // 110: EV_FIRE_WEAPON
    79,  // 111: EV_SPARKS_ELECTRIC
    25,  // 112: EV_WATER_LEAVE
    74,  // 113: EV_DEBUG_LINE
    39,  // 114: EV_ALT_ATTACK2 (Jaymod-only -> EV_FIRE_WEAPON)
    0,   // 115: EV_MULTIKILL (Jaymod-only -> EV_NONE)
    78,  // 116: EV_SPARKS
    134, // 117: EV_JUMP
    93,  // 118: EV_SHARD
    55,  // 119: EV_FX_SOUND
    27,  // 120: EV_WATER_CLEAR
    1,   // 121: EV_FOOTSTEP
    37,  // 122: EV_CHANGE_WEAPON
    108, // 123: EV_CONCUSSIVE
    123, // 124: EV_ALERT_SPEAKER
    107, // 125: EV_SNOWFLURRY
    124, // 126: EV_POPUPMESSAGE
    38,  // 127: EV_M97_PUMP (Jaymod-only -> EV_CHANGE_WEAPON_2)
    118, // 128: EV_SHAKE
    29,  // 129: EV_ITEM_PICKUP_QUIET
    84,  // 130: EV_SPINUP
    87,  // 131: EV_MISSILE_MISS_SMALL
    53,  // 132: EV_GLOBAL_CLIENT_SOUND
    76,  // 133: EV_TAUNT
    135, // 134: EV_VENOM
    33,  // 135: EV_EMPTYCLIP
    119, // 136: EV_DISGUISE_SOUND
    92,  // 137: EV_SPIT_MISS
    46,  // 138: EV_ITEM_POP
    49,  // 139: EV_LANDMINE_LAUNCH (Jaymod-only -> EV_GRENADE_BOUNCE)
    74,  // 140: EV_BOT_DEBUG_LINE (Jaymod-only -> EV_DEBUG_LINE)
    54,  // 141: EV_GLOBAL_TEAM_SOUND
    17,  // 142: EV_FALL_MEDIUM
    39,  // 143: EV_M97 (Jaymod-only -> EV_FIRE_WEAPON)
    0,   // 144: EV_BONK (Jaymod-only -> EV_NONE)
];

/// Exact No Quarter 1.2.7 / 1.2.9 `entity_event_t` (0..125, verified against `nq` 1.2.9
/// `bg_public.h`) to ETGold's internal (ET:Legacy) `entity_event_t` number, or `-1` for NQ-only
/// events with no internal equivalent.
const NQ_EVENT_TO_INTERNAL: [i16; 125] = [
    0,   // 0: EV_NONE
    1,   // 1: EV_FOOTSTEP
    2,   // 2: EV_FOOTSTEP_METAL
    3,   // 3: EV_FOOTSTEP_WOOD
    4,   // 4: EV_FOOTSTEP_GRASS
    5,   // 5: EV_FOOTSTEP_GRAVEL
    6,   // 6: EV_FOOTSTEP_ROOF
    7,   // 7: EV_FOOTSTEP_SNOW
    8,   // 8: EV_FOOTSTEP_CARPET
    9,   // 9: EV_FOOTSPLASH
    10,  // 10: EV_FOOTWADE
    11,  // 11: EV_SWIM
    12,  // 12: EV_STEP_4
    13,  // 13: EV_STEP_8
    14,  // 14: EV_STEP_12
    15,  // 15: EV_STEP_16
    16,  // 16: EV_FALL_SHORT
    17,  // 17: EV_FALL_MEDIUM
    18,  // 18: EV_FALL_FAR
    19,  // 19: EV_FALL_NDIE
    20,  // 20: EV_FALL_DMG_10
    21,  // 21: EV_FALL_DMG_15
    22,  // 22: EV_FALL_DMG_25
    23,  // 23: EV_FALL_DMG_50
    24,  // 24: EV_WATER_TOUCH
    25,  // 25: EV_WATER_LEAVE
    26,  // 26: EV_WATER_UNDER
    27,  // 27: EV_WATER_CLEAR
    28,  // 28: EV_ITEM_PICKUP
    29,  // 29: EV_ITEM_PICKUP_QUIET
    30,  // 30: EV_GLOBAL_ITEM_PICKUP
    31,  // 31: EV_NOAMMO
    32,  // 32: EV_WEAPONSWITCHED
    34,  // 33: EV_FILL_CLIP
    36,  // 34: EV_WEAP_OVERHEAT
    37,  // 35: EV_CHANGE_WEAPON
    38,  // 36: EV_CHANGE_WEAPON_2
    39,  // 37: EV_FIRE_WEAPON
    40,  // 38: EV_FIRE_WEAPONB
    41,  // 39: EV_FIRE_WEAPON_LASTSHOT
    42,  // 40: EV_NOFIRE_UNDERWATER
    43,  // 41: EV_FIRE_WEAPON_MG42
    44,  // 42: EV_FIRE_WEAPON_MOUNTEDMG42
    45,  // 43: EV_ITEM_RESPAWN
    46,  // 44: EV_ITEM_POP
    49,  // 45: EV_GRENADE_BOUNCE
    50,  // 46: EV_GENERAL_SOUND
    51,  // 47: EV_GENERAL_SOUND_VOLUME
    52,  // 48: EV_GLOBAL_SOUND
    53,  // 49: EV_GLOBAL_CLIENT_SOUND
    54,  // 50: EV_GLOBAL_TEAM_SOUND
    55,  // 51: EV_FX_SOUND
    56,  // 52: EV_BULLET_HIT_FLESH
    57,  // 53: EV_BULLET_HIT_WALL
    58,  // 54: EV_MISSILE_HIT
    59,  // 55: EV_MISSILE_MISS
    60,  // 56: EV_RAILTRAIL
    61,  // 57: EV_BULLET
    62,  // 58: EV_LOSE_HAT
    63,  // 59: EV_PAIN
    64,  // 60: EV_CROUCH_PAIN
    65,  // 61: EV_DEATH1
    66,  // 62: EV_DEATH2
    67,  // 63: EV_DEATH3
    -1,  // 64: EV_DEATH4 (NQ-only)
    68,  // 65: EV_OBITUARY
    69,  // 66: EV_STOPSTREAMINGSOUND
    70,  // 67: EV_POWERUP_QUAD
    71,  // 68: EV_POWERUP_BATTLESUIT
    72,  // 69: EV_POWERUP_REGEN
    73,  // 70: EV_GIB_PLAYER
    74,  // 71: EV_DEBUG_LINE
    75,  // 72: EV_STOPLOOPINGSOUND
    77,  // 73: EV_SMOKE
    78,  // 74: EV_SPARKS
    79,  // 75: EV_SPARKS_ELECTRIC
    80,  // 76: EV_EXPLODE
    81,  // 77: EV_RUBBLE
    82,  // 78: EV_EFFECT
    83,  // 79: EV_MORTAREFX
    84,  // 80: EV_SPINUP
    85,  // 81: EV_SNOW_ON
    86,  // 82: EV_SNOW_OFF
    87,  // 83: EV_MISSILE_MISS_SMALL
    88,  // 84: EV_MISSILE_MISS_LARGE
    89,  // 85: EV_MORTAR_IMPACT
    90,  // 86: EV_MORTAR_MISS
    93,  // 87: EV_SHARD
    94,  // 88: EV_JUNK
    95,  // 89: EV_EMITTER
    96,  // 90: EV_OILPARTICLES
    97,  // 91: EV_OILSLICK
    98,  // 92: EV_OILSLICKREMOVE
    99,  // 93: EV_MG42EFX
    107, // 94: EV_SNOWFLURRY
    109, // 95: EV_DUST
    110, // 96: EV_RUMBLE_EFX
    111, // 97: EV_GUNSPARKS
    112, // 98: EV_FLAMETHROWER_EFFECT
    116, // 99: EV_MG42BULLET_HIT_FLESH
    117, // 100: EV_MG42BULLET_HIT_WALL
    118, // 101: EV_SHAKE
    119, // 102: EV_DISGUISE_SOUND
    120, // 103: EV_BUILDDECAYED_SOUND
    122, // 104: EV_DEBRIS
    123, // 105: EV_ALERT_SPEAKER
    124, // 106: EV_POPUPMESSAGE
    125, // 107: EV_ARTYMESSAGE
    126, // 108: EV_AIRSTRIKEMESSAGE
    127, // 109: EV_MEDIC_CALL
    -1,  // 110: EV_SHOTGUN_PUMP
    -1,  // 111: EV_SPAWN
    129, // 112: EV_BODY_DP
    -1,  // 113: EV_BOUNCE_SOUND
    -1,  // 114: EV_KICK
    -1,  // 115: EV_WOLFKICK_MISS
    -1,  // 116: EV_WOLFKICK_HIT_FLESH
    -1,  // 117: EV_WOLFKICK_HIT_WALL
    -1,  // 118: EV_THROWKNIFE
    128, // 119: EV_SHOVE_SOUND
    -1,  // 120: EV_WEAPALT
    -1,  // 121: EV_PRIVATE_MESSAGE
    -1,  // 122: EV_SHOTGUN_FIRED
    -1,  // 123: EV_ARTY_DETECTED
    -1,  // 124: EV_MISSIONMESSAGE
];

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

    /// Wire `ET_EVENTS` base for temp entities (`eType = ET_EVENTS + entity_event_t`).
    ///
    /// - No Quarter 1.2.7 / 1.2.9 (dropped `ET_EF_SPOTLIGHT`, `ET_WAYPOINT`, `ET_BOTGOAL_INDICATOR`,
    ///   `ET_AAGUN` and added `ET_MISSILECAM`): `58`
    /// - Vanilla `etmain` / `etpro` / `silent` / `nitmod`: `61`
    /// - ET:Legacy (`ET_AIRSTRIKE_PLANE` at `61`): `62`
    /// - Jaymod (`ET_BULLET_VOLUME` 61, `ET_ALIGNED_HIT_VOLUME` 62, `ET_ORIENTED_HIT_VOLUME` 63): `64`
    /// - ETJump (portals, tokens, velocity push/teleport/fakebrush/static_client): `70`
    ///
    /// These are each mod's reference release; [`crate::GameDialect::et_events_base`] has the
    /// other releases (ETJump before 3.5.0, No Quarter 1.3).
    #[inline]
    #[must_use]
    pub const fn et_events_base(self) -> i32 {
        match self {
            Self::Legacy => 62,
            Self::NoQuarter => 58,
            Self::Jaymod => 64,
            Self::Etjump => 70,
            Self::Etmain | Self::Etpro | Self::Silent | Self::Nitmod => 61,
        }
    }

    /// Converts a non-temp-entity wire `entityType_t` (`< et_events_base()`) into ETGold's
    /// internal (ET:Legacy) `entityType_t` numbering. Types with no internal equivalent become
    /// [`ET_UNMAPPED`], never the internal type that happens to share their wire number.
    ///
    /// Checked against the mods' own headers (`tests/fixtures/noquarter_1.2.9_r4387.txt`,
    /// `tests/fixtures/etjump_3.7.1.txt` in `etgold-cgame`).
    #[inline]
    #[must_use]
    pub const fn entity_type_from_wire(self, wire: i32) -> i32 {
        match self {
            Self::Legacy => wire,
            // No Quarter 1.2.7 / 1.2.9 dropped `ET_EF_SPOTLIGHT` (15), `ET_WAYPOINT` (36),
            // `ET_BOTGOAL_INDICATOR` (40), and `ET_AAGUN` (50).
            Self::NoQuarter => match wire {
                0..=14 => wire,
                15..=34 => wire + 1,
                35..=37 => wire + 2,
                38..=46 => wire + 3,
                // `ET_SNIPER_HINT` (53) / `ET_LANDMINESPOT_HINT` (54) would land on ET:Legacy's
                // `ET_EBS_FIRETEAM` / `ET_EBS_SHOUTCAST`; `ET_MISSILECAM` (57) is NQ's own.
                53 | 54 | 57 => ET_UNMAPPED,
                47..=56 => wire + 4,
                _ => wire,
            },
            // ETJump 3.5.0 .. 3.7.1 put its own types between the vanilla block and
            // `ET_EVENTS = 70`: `ET_PORTAL_BLUE` / `_RED` (55, 56), `ET_TOKEN_*` (57..59), the
            // four bot hints (60..63), then `ET_COMMANDMAP_MARKER` (64), `ET_WOLF_OBJECTIVE`
            // (65) and `ET_VELOCITY_PUSH_TRIGGER` .. `ET_STATIC_CLIENT` (66..69). Left as they
            // are, 57..61 read as other internal types and 62..69 as temp-entity events.
            Self::Etjump => match wire {
                64 => 59,
                65 => 60,
                55..=69 => ET_UNMAPPED,
                _ => wire,
            },
            // Jaymod adds `ET_BULLET_VOLUME` (61), `ET_ALIGNED_HIT_VOLUME` (62), and
            // `ET_ORIENTED_HIT_VOLUME` (63) before `ET_EVENTS` (64).
            Self::Jaymod => match wire {
                57 | 58 | 61..=63 => ET_UNMAPPED,
                _ => wire,
            },
            // Vanilla `ET_SNIPER_HINT` (57) / `ET_LANDMINESPOT_HINT` (58): ET:Legacy reused
            // both numbers for `ET_EBS_FIRETEAM` / `ET_EBS_SHOUTCAST`.
            Self::Etmain | Self::Etpro | Self::Silent | Self::Nitmod => match wire {
                57 | 58 => ET_UNMAPPED,
                _ => wire,
            },
        }
    }

    /// `true` when the server networks `STAT_SPRINTTIME` and `STAT_AIRLEFT` in `ps.stats[]`
    /// (ET:Legacy and No Quarter).
    #[inline]
    #[must_use]
    pub const fn networks_stamina_and_air(self) -> bool {
        matches!(self, Self::Legacy | Self::NoQuarter)
    }

    /// Converts a wire `ps.server_cursor_hint` (`hintType_t`) into ETGold's internal
    /// (ET:Legacy) numbering.
    #[must_use]
    pub const fn cursor_hint_from_wire(self, wire: i32) -> i32 {
        match self {
            Self::Legacy => wire,
            Self::Etmain
            | Self::Etpro
            | Self::Jaymod
            | Self::Silent
            | Self::Nitmod
            | Self::Etjump => {
                // Vanilla W:ET 2.60b / `etmain` places `HINT_BAD_USER` at `48`, whereas ET:Legacy
                // inserted `HINT_RESTRICTED` at `48` and shifted `HINT_BAD_USER` to `49`.
                if wire == 48 { 49 } else { wire }
            }
            Self::NoQuarter => match wire {
                0..=13 => wire,
                // NQ dropped `HINT_TREASURE` (14) and shifted `HINT_KNIFE`..`HINT_WATER` down 1.
                14..=17 => wire + 1,
                18 => 25, // HINT_WEAPON
                19 => 26, // HINT_AMMO
                20 => 28, // HINT_POWERUP
                21 => 29, // HINT_INVENTORY -> HINT_HOLDABLE
                // NQ compacted `HINT_BUILD` (29)..`HINT_SATCHELCHARGE` (37) -> internal 38..46.
                29..=37 => wire + 9,
                38 | 39 => 25, // HINT_PISTOL / HINT_LUGER -> HINT_WEAPON
                40 => 40,      // HINT_REVIVE_ACTIVATE -> HINT_REVIVE
                41 => 49,      // HINT_BAD_USER
                _ => wire,
            },
        }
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
                // Jaymod 2.2.0 extensions beyond vanilla WP_NUM_WEAPONS (50) (`bg_public.h`):
                50 => Some(WP_MOD_POISON_SYRINGE),
                51 => Some(WP_JAY_ADRENALINE_SHARE),
                52 => Some(WP_MOD_SHOTGUN),
                53 => Some(WP_JAY_POISON_GAS),
                54 => Some(WP_JAY_LANDMINE_BBETTY),
                55 => Some(WP_JAY_LANDMINE_PGAS),
                56 => Some(WP_JAY_MOLOTOV),
                57..64 => None,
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
            Self::Etjump => match wire {
                ETMAIN_WP_TRIPMINE | ETMAIN_WP_LOCKPICK => None,
                30..=35 => Some(wire - 1),
                // WP_AKIMBO_COLT (37), WP_AKIMBO_LUGER (38).
                37 | 38 => Some(wire - 2),
                // ETJump inserted WP_PORTAL_GUN at 39, shifting WP_GPG40 (40)..WP_MOBILE_MG42_SET (50).
                39 => Some(WP_MOD_PORTAL_GUN),
                40..=50 => Some(wire - 3),
                51..64 => None,
                _ => Some(wire),
            },
            Self::NoQuarter => match wire {
                // 0..=16 match ET:Legacy; NQ dropped WP_MAPMORTAR (17), WP_TRIPMINE, WP_LOCKPICK.
                0..=16 => Some(wire),
                // VERYBIGEXPLOSION (17)..WP_MOBILE_MG42_SET (46) -> internal 18..=47.
                17..=46 => Some(wire + 1),
                47 => Some(WP_MOD_SHOTGUN),
                48 => Some(48), // WP_KNIFE_KABAR
                49 => Some(49), // WP_MOBILE_BROWNING
                50 => Some(50), // WP_MOBILE_BROWNING_SET
                51 => Some(WP_NQ_BAR),
                52 => Some(WP_NQ_BAR_SET),
                53 => Some(WP_NQ_STG44),
                54 => Some(WP_NQ_JOHNSON),
                55 => Some(53), // WP_BAZOOKA
                56 => Some(54), // WP_MP34
                57 => Some(51), // WP_MORTAR2
                58 => Some(52), // WP_MORTAR2_SET
                59 => Some(WP_NQ_VENOM),
                60 => Some(WP_MOD_POISON_SYRINGE),
                61 => None, // WP_FOOTKICK (non-equippable melee kick ID)
                62 => Some(WP_NQ_JOHNSON_SCOPE),
                63 => None,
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
                WP_MOD_SHOTGUN => Some(52),
                WP_MOD_POISON_SYRINGE => Some(50),
                WP_JAY_ADRENALINE_SHARE => Some(51),
                WP_JAY_POISON_GAS => Some(53),
                WP_JAY_LANDMINE_BBETTY => Some(54),
                WP_JAY_LANDMINE_PGAS => Some(55),
                WP_JAY_MOLOTOV => Some(56),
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
            Self::Etjump => match weapon {
                29..=34 => Some(weapon + 1),
                35 | 36 => Some(weapon + 2),
                37..LEGACY_FIRST_NEW_WEAPON => Some(weapon + 3),
                WP_MOD_PORTAL_GUN => Some(39),
                LEGACY_FIRST_NEW_WEAPON..64 => None,
                _ => Some(weapon),
            },
            Self::NoQuarter => match weapon {
                0..=16 => Some(weapon),
                17 => None, // WP_MAPMORTAR dropped by No Quarter
                18..=47 => Some(weapon - 1),
                48 => Some(48), // WP_KNIFE_KABAR
                49 => Some(49), // WP_MOBILE_BROWNING
                50 => Some(50), // WP_MOBILE_BROWNING_SET
                51 => Some(57), // WP_MORTAR2
                52 => Some(58), // WP_MORTAR2_SET
                53 => Some(55), // WP_BAZOOKA
                54 => Some(56), // WP_MP34
                55 => None,     // WP_AIRSTRIKE (ET:Legacy-only)
                WP_MOD_SHOTGUN => Some(47),
                WP_MOD_POISON_SYRINGE => Some(60),
                WP_NQ_BAR => Some(51),
                WP_NQ_BAR_SET => Some(52),
                WP_NQ_STG44 => Some(53),
                WP_NQ_VENOM => Some(59),
                WP_NQ_JOHNSON => Some(54),
                WP_NQ_JOHNSON_SCOPE => Some(62),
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
            Self::Etmain | Self::Etpro | Self::Silent | Self::Nitmod => match wire {
                0..ETMAIN_EV_JUMP => Some(wire),
                ETMAIN_EV_JUMP => Some(crate::EV_JUMP),
                25..ETMAIN_EV_VENOM => Some(wire - 1),
                ETMAIN_EV_VENOM => Some(crate::EV_VENOM),
                63..ETMAIN_EV_MAX_EVENTS => Some(wire - 2),
                _ => None,
            },
            Self::Jaymod => {
                if wire < 0 || wire as usize >= JAYMOD_EVENT_TO_INTERNAL.len() {
                    return None;
                }
                Some(JAYMOD_EVENT_TO_INTERNAL[wire as usize] as i32)
            }
            Self::Etjump => match wire {
                0..ETMAIN_EV_JUMP => Some(wire),
                ETMAIN_EV_JUMP => Some(crate::EV_JUMP),
                25..ETJUMP_EV_GENERAL_CLIENT_SOUND_VOLUME => Some(wire - 1),
                // ETJump `EV_GENERAL_CLIENT_SOUND_VOLUME` (53) -> `EV_GENERAL_SOUND_VOLUME` (51).
                ETJUMP_EV_GENERAL_CLIENT_SOUND_VOLUME => Some(51),
                54..ETJUMP_EV_VENOM => Some(wire - 2),
                ETJUMP_EV_VENOM => Some(crate::EV_VENOM),
                64..=ETJUMP_EV_MEDIC_CALL => Some(wire - 3),
                // ETJump 2.4.0+ custom events past `EV_MEDIC_CALL` (130):
                // 131: EV_PORTAL_TELEPORT, 132: EV_LOAD_TELEPORT -> EV_PLAYER_TELEPORT_IN (47)
                131 | 132 => Some(47),
                // 133: EV_UPHILLSTEP, 135: EV_CUSHIONFALLSTEP -> EV_FOOTSTEP (1)
                133 | 135 => Some(1),
                // 134: EV_PORTAL_TRAIL -> EV_NONE (0)
                134 => Some(0),
                _ => None,
            },
            Self::NoQuarter => {
                if wire < 0 || wire as usize >= NQ_EVENT_TO_INTERNAL.len() {
                    return None;
                }
                let mapped = NQ_EVENT_TO_INTERNAL[wire as usize];
                if mapped < 0 {
                    None
                } else {
                    Some(mapped as i32)
                }
            }
        }
    }

    /// The event number this server uses for an internal `entity_event_t` number, or `None`
    /// for events it does not have (ET:Legacy's `EV_SHOVE_SOUND` .. on `etmain`-derived mods).
    #[must_use]
    pub const fn event_to_wire(self, event: i32) -> Option<i32> {
        match self {
            Self::Legacy => Some(event),
            Self::Etmain | Self::Etpro | Self::Silent | Self::Nitmod => match event {
                0..ETMAIN_EV_JUMP => Some(event),
                crate::EV_JUMP => Some(ETMAIN_EV_JUMP),
                crate::EV_VENOM => Some(ETMAIN_EV_VENOM),
                24..=60 => Some(event + 1),
                61..=LEGACY_EV_MEDIC_CALL => Some(event + 2),
                _ => None,
            },
            Self::Jaymod => {
                // `EV_FIRE_WEAPON` (39) has Jaymod-only fallback aliases (`EV_THROW_KNIFE = 15`,
                // `EV_THROW_MOLOTOV = 16`) earlier in `JAYMOD_EVENT_TO_INTERNAL`, so return its
                // canonical Jaymod wire slot directly.
                if event == 39 {
                    return Some(110);
                }
                let mut i = 0;
                while i < JAYMOD_EVENT_TO_INTERNAL.len() {
                    if JAYMOD_EVENT_TO_INTERNAL[i] as i32 == event {
                        return Some(i as i32);
                    }
                    i += 1;
                }
                None
            }
            Self::Etjump => match event {
                0..ETMAIN_EV_JUMP => Some(event),
                crate::EV_JUMP => Some(ETMAIN_EV_JUMP),
                crate::EV_VENOM => Some(ETJUMP_EV_VENOM),
                24..=51 => Some(event + 1),
                52..=60 => Some(event + 2),
                61..=LEGACY_EV_MEDIC_CALL => Some(event + 3),
                _ => None,
            },
            Self::NoQuarter => {
                let mut i = 0;
                while i < NQ_EVENT_TO_INTERNAL.len() {
                    if NQ_EVENT_TO_INTERNAL[i] as i32 == event {
                        return Some(i as i32);
                    }
                    i += 1;
                }
                None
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
                // Jaymod 2.2.0 extensions beyond vanilla MOD_SWITCHTEAM (64) (`bg_public.h`):
                65 => Some(MOD_MOD_GOOMBA),
                66 => Some(MOD_MOD_POISON),         // MOD_POISON_SYRINGE
                67 => Some(MOD_MOD_THROWING_KNIFE), // MOD_THROWING_KNIFE
                68 => Some(MOD_MOD_FEAR),           // MOD_FEAR
                69 => Some(33),                     // MOD_REFLECTED_FF -> MOD_SUICIDE
                70 => Some(MOD_MOD_SHOTGUN),        // MOD_M97
                71 => Some(MOD_MOD_POISON),         // MOD_POISON_GAS
                72 => Some(17),                     // MOD_MOLOTOV -> MOD_FLAMETHROWER
                73 => Some(60),                     // MOD_SHOVED -> MOD_SHOVE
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
            Self::Etjump => match wire {
                0..=4 => Some(wire),
                6..=12 => Some(wire - 1),
                14..=20 => Some(wire - 2),
                22..=24 => Some(wire - 3),
                26..=46 => Some(wire - 4),
                // MOD_SMOKEBOMB (48) .. MOD_SMOKEGRENADE (62).
                48..=62 => Some(wire - 5),
                // ETJump inserted MOD_PORTAL_GUN at 63, shifting MOD_SWAP_PLACES (64) & MOD_SWITCHTEAM (65).
                63 => Some(MOD_MOD_PORTAL_GUN),
                64 => Some(58), // MOD_SWAP_PLACES
                65 => Some(59), // MOD_SWITCHTEAM
                _ => None,
            },
            Self::NoQuarter => match wire {
                // NQ 0..=59 match ET:Legacy `meansOfDeath_t` 1-to-1.
                0..=59 => Some(wire),
                60 => Some(MOD_MOD_GOOMBA),
                61 => Some(MOD_MOD_POISON),
                62 => Some(MOD_MOD_FEAR),
                63 => Some(MOD_MOD_CENSORED),
                64 => Some(MOD_MOD_SHOTGUN),
                65 => Some(65), // MOD_BACKSTAB
                66 => Some(62), // MOD_MOBILE_BROWNING
                67 => Some(MOD_MOD_BAR),
                68 => Some(MOD_MOD_STG44),
                69 => Some(64), // MOD_BAZOOKA
                70 => Some(MOD_MOD_JOHNSON),
                71 => Some(66), // MOD_MP34
                72 => Some(MOD_MOD_VENOM),
                73 => Some(60), // MOD_SHOVE
                74 => Some(MOD_MOD_THROWING_KNIFE),
                75 => Some(MOD_MOD_JOHNSON_SCOPE),
                _ => None,
            },
        }
    }

    /// The internal (ET:Legacy `statIndex_t`) slot for this server's `stats[wire]`, or `None`
    /// for vanilla stats ET:Legacy dropped (`STAT_CLIENTS_READY`, `STAT_CAPTUREHOLD_*`).
    ///
    /// Vanilla: `HEALTH, KEYS, DEAD_YAW, CLIENTS_READY, MAX_HEALTH, PLAYER_CLASS,
    /// CAPTUREHOLD_RED, CAPTUREHOLD_BLUE, XP`. ET:Legacy: `HEALTH, KEYS, DEAD_YAW, MAX_HEALTH,
    /// PLAYER_CLASS, XP, PS_FLAGS, AIRLEFT, SPRINTTIME, ANTIWARP_DELAY`. No Quarter puts
    /// `STAT_XP` at `6`, `STAT_PS_FLAGS` at `10`, `STAT_SPRINTTIME` at `11`, and `STAT_AIRLEFT`
    /// at `12`.
    #[must_use]
    pub const fn stat_index_from_wire(self, wire: usize) -> Option<usize> {
        match self {
            Self::Legacy => Some(wire),
            Self::Etmain
            | Self::Etpro
            | Self::Jaymod
            | Self::Silent
            | Self::Nitmod
            | Self::Etjump => match wire {
                0..=2 => Some(wire),
                3 | 6 | 7 => None,
                4 | 5 => Some(wire - 1),
                8 => Some(5),
                // Unused by vanilla; the ET:Legacy-only slots are filled by the cgame.
                _ => None,
            },
            Self::NoQuarter => match wire {
                0..=2 => Some(wire),
                4..=6 => Some(wire - 1), // MAX_HEALTH(3), PLAYER_CLASS(4), XP(5)
                10 => Some(6),           // STAT_PS_FLAGS
                11 => Some(8),           // STAT_SPRINTTIME
                12 => Some(7),           // STAT_AIRLEFT
                _ => None,
            },
        }
    }

    /// The internal (ET:Legacy `powerup_t`) slot for this server's `powerups[wire]` (or bit
    /// `wire` of `entityState_t.powerups`), or `None` for the vanilla powerups ET:Legacy
    /// dropped (`PW_FIRE`, `PW_ELECTRIC`, `PW_BREATHER`).
    ///
    /// Vanilla `PW_NOFATIGUE = 5` .. `PW_ADRENALINE = 12` are ET:Legacy `4` .. `11`;
    /// `PW_INVULNERABLE`, `PW_BLACKOUT = 14` and `PW_MVCLIENTLIST = 15` match.
    /// No Quarter already places `PW_NOFATIGUE = 4` .. `PW_ADRENALINE = 11` in the same slots as
    /// ET:Legacy (`2`/`3` are `PW_FLAKJACKET`/`PW_HELMET`, `12`/`13` are NQ-only).
    #[must_use]
    pub const fn powerup_index_from_wire(self, wire: usize) -> Option<usize> {
        match self {
            Self::Legacy => Some(wire),
            Self::Etmain
            | Self::Etpro
            | Self::Jaymod
            | Self::Silent
            | Self::Nitmod
            | Self::Etjump => match wire {
                2..=4 => None,
                5..=12 => Some(wire - 1),
                _ => Some(wire),
            },
            Self::NoQuarter => match wire {
                0..=1 | 4..=11 | 14..=15 => Some(wire),
                _ => None,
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
            GameProfile::detect(Some("etjump"), None),
            GameProfile::Etjump
        );
        assert_eq!(
            GameProfile::detect(None, Some("ETJump-3.2.0")),
            GameProfile::Etjump
        );
        assert_eq!(
            GameProfile::detect(Some("nq"), None),
            GameProfile::NoQuarter
        );
        assert_eq!(
            GameProfile::detect(None, Some("NoQuarter")),
            GameProfile::NoQuarter
        );
        assert_eq!(
            GameProfile::detect(None, Some("nq_129")),
            GameProfile::NoQuarter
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

        assert!(GameProfile::Etjump.is_community_mod());
        assert_eq!(GameProfile::Etjump.et_events_base(), 70);
        assert!(!GameProfile::Etjump.networks_stamina_and_air());

        assert!(GameProfile::NoQuarter.is_community_mod());
        assert_eq!(GameProfile::NoQuarter.et_events_base(), 58);
        assert_eq!(GameProfile::NoQuarter.entity_type_from_wire(38), 41); // ET_CORPSE
        assert_eq!(GameProfile::NoQuarter.entity_type_from_wire(46), 49); // ET_GAMEMANAGER
        assert_eq!(GameProfile::NoQuarter.entity_type_from_wire(55), 59); // ET_COMMANDMAP_MARKER
        assert_eq!(GameProfile::NoQuarter.entity_type_from_wire(56), 60); // ET_WOLF_OBJECTIVE
        // A mod's own entity types never take the internal type sharing their wire number.
        assert_eq!(
            GameProfile::NoQuarter.entity_type_from_wire(57),
            ET_UNMAPPED
        );
        assert_eq!(GameProfile::Etjump.entity_type_from_wire(41), 41); // ET_CORPSE
        assert_eq!(GameProfile::Etjump.entity_type_from_wire(64), 59); // ET_COMMANDMAP_MARKER
        assert_eq!(GameProfile::Etjump.entity_type_from_wire(65), 60); // ET_WOLF_OBJECTIVE
        for wire in (55..=63).chain(66..=69) {
            assert_eq!(GameProfile::Etjump.entity_type_from_wire(wire), ET_UNMAPPED);
        }
        assert_eq!(GameProfile::Etmain.entity_type_from_wire(57), ET_UNMAPPED);
        assert_eq!(GameProfile::Legacy.entity_type_from_wire(57), 57); // ET_EBS_FIRETEAM
        assert!(GameProfile::NoQuarter.networks_stamina_and_air());
        assert!(GameProfile::NoQuarter.capabilities().supports_double_jump);
        assert!(GameProfile::NoQuarter.capabilities().supports_map_voting);
    }

    #[test]
    fn etjump_and_noquarter_tables_round_trip() {
        // ETJump: WP_PORTAL_GUN at 39 shifts WP_GPG40 (40)..WP_MOBILE_MG42_SET (50) by +1 vs vanilla.
        assert_eq!(
            GameProfile::Etjump.internal_weapon(39),
            Some(WP_MOD_PORTAL_GUN)
        );
        assert_eq!(GameProfile::Etjump.wire_weapon(WP_MOD_PORTAL_GUN), Some(39));
        assert_eq!(GameProfile::Etjump.internal_weapon(40), Some(37)); // WP_GPG40
        assert_eq!(GameProfile::Etjump.wire_weapon(37), Some(40));
        assert_eq!(GameProfile::Etjump.internal_weapon(50), Some(47)); // WP_MOBILE_MG42_SET
        assert_eq!(GameProfile::Etjump.wire_weapon(47), Some(50));
        // ETJump events: EV_GENERAL_CLIENT_SOUND_VOLUME (53) shifts EV_OBITUARY to 71 and EV_MEDIC_CALL to 130.
        assert_eq!(GameProfile::Etjump.event_from_wire(53), Some(51));
        assert_eq!(GameProfile::Etjump.event_from_wire(64), Some(61)); // EV_BULLET
        assert_eq!(GameProfile::Etjump.event_from_wire(71), Some(68)); // EV_OBITUARY
        assert_eq!(GameProfile::Etjump.event_to_wire(68), Some(71));
        assert_eq!(GameProfile::Etjump.event_from_wire(130), Some(127)); // EV_MEDIC_CALL
        assert_eq!(GameProfile::Etjump.event_to_wire(127), Some(130));
        // ETJump MODs: MOD_PORTAL_GUN (63) shifts MOD_SWITCHTEAM to 65.
        assert_eq!(
            GameProfile::Etjump.means_of_death_from_wire(63),
            Some(MOD_MOD_PORTAL_GUN)
        );
        assert_eq!(GameProfile::Etjump.means_of_death_from_wire(65), Some(59));

        // No Quarter: dropped WP_MAPMORTAR, WP_TRIPMINE, WP_LOCKPICK and added 47..62.
        for (wire, internal) in [
            (18, 19),             // WP_MEDKIT
            (29, 30),             // WP_MOBILE_MG42
            (46, 47),             // WP_MOBILE_MG42_SET
            (47, WP_MOD_SHOTGUN), // WP_SHOTGUN
            (49, 49),             // WP_MOBILE_BROWNING
            (51, WP_NQ_BAR),      // WP_BAR
            (52, WP_NQ_BAR_SET),  // WP_BAR_SET
            (53, WP_NQ_STG44),    // WP_STG44
            (54, WP_NQ_JOHNSON),  // WP_JOHNSON
            (55, 53),             // WP_BAZOOKA
            (56, 54),             // WP_MP34
            (57, 51),             // WP_MORTAR2
            (59, WP_NQ_VENOM),    // WP_VENOM
            (60, WP_MOD_POISON_SYRINGE),
            (62, WP_NQ_JOHNSON_SCOPE),
        ] {
            assert_eq!(
                GameProfile::NoQuarter.internal_weapon(wire),
                Some(internal),
                "nq wire {wire}"
            );
            assert_eq!(
                GameProfile::NoQuarter.wire_weapon(internal),
                Some(wire),
                "nq internal {internal}"
            );
        }
        // NQ 1.2.7 / 1.2.9 events: EV_STEP_4 (12 -> 12), EV_FALL_DMG_10 (20 -> 20),
        // EV_FIRE_WEAPON (37 -> 39), EV_BULLET (57 -> 61), EV_OBITUARY (65 -> 68),
        // EV_MEDIC_CALL (109 -> 127), EV_BODY_DP (112 -> 129), EV_SHOVE_SOUND (119 -> 128).
        for (wire, internal) in [
            (12, 12),
            (20, 20),
            (37, 39),
            (57, 61),
            (65, 68),
            (109, 127),
            (112, 129),
            (119, 128),
        ] {
            assert_eq!(GameProfile::NoQuarter.event_from_wire(wire), Some(internal));
            assert_eq!(GameProfile::NoQuarter.event_to_wire(internal), Some(wire));
        }
        // NQ stats: STAT_XP (6 -> 5), STAT_PS_FLAGS (10 -> 6), STAT_SPRINTTIME (11 -> 8), STAT_AIRLEFT (12 -> 7).
        assert_eq!(GameProfile::NoQuarter.stat_index_from_wire(6), Some(5));
        assert_eq!(GameProfile::NoQuarter.stat_index_from_wire(10), Some(6));
        assert_eq!(GameProfile::NoQuarter.stat_index_from_wire(11), Some(8));
        assert_eq!(GameProfile::NoQuarter.stat_index_from_wire(12), Some(7));
        // NQ hints: HINT_BUILD (29 -> 38), HINT_REVIVE (31 -> 40), HINT_BAD_USER (41 -> 49).
        assert_eq!(GameProfile::NoQuarter.cursor_hint_from_wire(29), 38);
        assert_eq!(GameProfile::NoQuarter.cursor_hint_from_wire(31), 40);
        assert_eq!(GameProfile::NoQuarter.cursor_hint_from_wire(41), 49);
        // NQ MODs.
        assert_eq!(
            GameProfile::NoQuarter.means_of_death_from_wire(67),
            Some(MOD_MOD_BAR)
        );
        assert_eq!(
            GameProfile::NoQuarter.means_of_death_from_wire(68),
            Some(MOD_MOD_STG44)
        );
        assert_eq!(
            GameProfile::NoQuarter.means_of_death_from_wire(72),
            Some(MOD_MOD_VENOM)
        );
        assert_eq!(
            GameProfile::NoQuarter.means_of_death_from_wire(73),
            Some(60) // MOD_SHOVE
        );
    }

    #[test]
    fn mod_extended_weapons_and_mods_round_trip() {
        // Jaymod 2.2.0: poison syringe (50), adrenaline share (51), M97 shotgun (52),
        // poison gas (53), bouncing betty (54), poison gas landmine (55), molotov (56).
        for (wire, internal) in [
            (50, WP_MOD_POISON_SYRINGE),
            (51, WP_JAY_ADRENALINE_SHARE),
            (52, WP_MOD_SHOTGUN),
            (53, WP_JAY_POISON_GAS),
            (54, WP_JAY_LANDMINE_BBETTY),
            (55, WP_JAY_LANDMINE_PGAS),
            (56, WP_JAY_MOLOTOV),
        ] {
            assert_eq!(GameProfile::Jaymod.internal_weapon(wire), Some(internal));
            assert_eq!(GameProfile::Jaymod.wire_weapon(internal), Some(wire));
        }
        assert_eq!(GameProfile::Jaymod.wire_weapon(63), None);
        assert_eq!(GameProfile::Jaymod.et_events_base(), 64);
        assert_eq!(GameProfile::Jaymod.entity_type_from_wire(61), ET_UNMAPPED);
        assert_eq!(GameProfile::Jaymod.entity_type_from_wire(63), ET_UNMAPPED);
        assert_eq!(GameProfile::Jaymod.event_from_wire(121), Some(1)); // EV_FOOTSTEP
        assert_eq!(GameProfile::Jaymod.event_from_wire(110), Some(39)); // EV_FIRE_WEAPON
        assert_eq!(GameProfile::Jaymod.event_to_wire(39), Some(110));
        assert_eq!(GameProfile::Jaymod.event_from_wire(91), Some(68)); // EV_OBITUARY
        assert_eq!(GameProfile::Jaymod.event_to_wire(68), Some(91));
        assert_eq!(
            GameProfile::Jaymod.means_of_death_from_wire(65),
            Some(MOD_MOD_GOOMBA)
        );
        assert_eq!(
            GameProfile::Jaymod.means_of_death_from_wire(70),
            Some(MOD_MOD_SHOTGUN)
        );
        assert_eq!(GameProfile::Jaymod.means_of_death_from_wire(73), Some(60));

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
