//! Wire-to-internal `entity_event_t` lookup tables for community mods that permuted or compacted
//! the vanilla `entity_event_t` enum (Jaymod and No Quarter).

/// Exact Jaymod 2.2.0 `entity_event_t` (0..145, verified against `martijndhondt/jaymod`
/// `src/bgame/bg_public.h` + `src/bgame/bg_entity_event.h.inc`) to ETGold's internal (ET:Legacy)
/// `entity_event_t` number. Jaymod permuted the entire `entity_event_t` enum; Jaymod-only events
/// map to their closest internal visual/audio equivalent or `0` (`EV_NONE`).
pub(super) const JAYMOD_EVENT_TO_INTERNAL: [i16; 145] = [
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
pub(super) const NQ_EVENT_TO_INTERNAL: [i16; 125] = [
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
