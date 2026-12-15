//! Wolfenstein: Enemy Territory configstring indices, map objective & spawnpoint models,
//! fireteam/vote/match timer state, and [`ConfigstringDecoder`].

use std::collections::BTreeMap;

use etgold_cvar::{CmdArgs, InfoString, atof, atoi, strip_colors};
use etgold_net::EntityState;
use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::bg_public::ET_GAMEMANAGER;
use crate::classes::{ClassChargeConfig, PlayerClass, SK_NUM_SKILLS, Team};
use crate::engine_api::{CGameVoiceChat, VoiceChatMode};
use crate::weapons::WeaponId;

mod commands;
mod config_state;
mod decoder;
mod models;

pub use commands::{
    MapEntityInfo, ScoreEntry, TeamInfoEntry, chat_localized, map_entity_type,
    parse_jaymod_map_entities, parse_map_entities, parse_team_chat, parse_team_info,
    parse_voice_chat, strip_localization_markers,
};
pub use config_state::{
    DlightStyle, MAX_MAPS_PER_CAMPAIGN, MAX_OBJECTIVES, OID_IS_OBJECTIVE, OID_TANK,
    ObjectiveConfigState, ObjectiveHint, ObjectiveStatus, OidInfo, ScreenFade,
};
use config_state::{
    ExtendedConfigstring, MultiObjectiveStatus, OID_ALLIED_OBJECTIVE, OID_AXIS_OBJECTIVE,
    OID_OBJECTIVE_DESTROYED, SPAWN_DISABLED_FLAG,
};
use decoder::{CampaignMapsXp, MAX_GENTITIES};
pub use decoder::{
    ConfigstringDecoder, DecodedConfigstring, decode_fireteam_member_mask, fireteam_callsign,
    looks_like_fireteam_configstring, parse_charge_times, parse_fireteam_configstring,
    parse_fireteam_configstring_for,
};
pub use models::{
    ActiveVote, FIRETEAM_NAMES_ALLIES, FIRETEAM_NAMES_AXIS, FireteamInfo, GT_WOLF_LMS,
    GameStateKind, MatchInfo, ObjectiveMarker, ObjectiveState, PlayerInfo, SkillLevelTable,
    SpawnPointInfo, TeamLandmineSupply, TeamRestrictions, VOTE_DURATION_MS, extract_int,
    parse_shader_state, parse_upgrade_range,
};

// Exact W:ET / ET:Legacy configstring slot indices (`bg_public.h`).

/// `CS_SERVERINFO` (`0`): mapname, sv_hostname, timelimit, etc.
pub const CS_SERVERINFO: u16 = 0;
/// `CS_SYSTEMINFO` (`1`): sv_serverid, sv_pure, sv_paks, sv_fps, etc.
pub const CS_SYSTEMINFO: u16 = 1;
/// `CS_MUSIC` (`2`): background music track.
pub const CS_MUSIC: u16 = 2;
/// `CS_MESSAGE` (`3`): map title / message.
pub const CS_MESSAGE: u16 = 3;
/// `CS_MOTD` (`4`): message of the day.
pub const CS_MOTD: u16 = 4;
/// `CS_WARMUP` (`5`): warmup countdown end timestamp (ms).
pub const CS_WARMUP: u16 = 5;
/// `CS_VOTE_TIME` (`6`): active vote start timestamp (ms).
pub const CS_VOTE_TIME: u16 = 6;
/// `CS_VOTE_STRING` (`7`): active vote prompt text.
pub const CS_VOTE_STRING: u16 = 7;
/// `CS_VOTE_YES` (`8`): current yes vote count.
pub const CS_VOTE_YES: u16 = 8;
/// `CS_VOTE_NO` (`9`): current no vote count.
pub const CS_VOTE_NO: u16 = 9;
/// `CS_GAME_VERSION` (`10`): game/mod version string.
pub const CS_GAME_VERSION: u16 = 10;
/// `CS_LEVEL_START_TIME` (`11`): level start server timestamp (ms).
pub const CS_LEVEL_START_TIME: u16 = 11;
/// `CS_INTERMISSION` (`12`): non-zero during end-of-round intermission.
pub const CS_INTERMISSION: u16 = 12;
/// `CS_MULTI_INFO` (`13`): number of objectives & defender team.
pub const CS_MULTI_INFO: u16 = 13;
/// `CS_MULTI_MAPWINNER` (`14`): winning team (`\winner\0|1`).
pub const CS_MULTI_MAPWINNER: u16 = 14;
/// `CS_MULTI_OBJECTIVE` (`15`): objective status bitflags.
pub const CS_MULTI_OBJECTIVE: u16 = 15;
/// `CS_SCREENFADE` (`17`): screen fade to black/normal.
pub const CS_SCREENFADE: u16 = 17;
/// `CS_FOGVARS` (`18`): current fog state/settings.
pub const CS_FOGVARS: u16 = 18;
/// `CS_SKYBOXORG` (`19`): skybox view origin.
pub const CS_SKYBOXORG: u16 = 19;
pub const CS_TARGETEFFECT: u16 = 20;
/// `CS_WOLFINFO` (`21`): `gamestate`, `g_currentRound`, reinforcement offsets/intervals.
pub const CS_WOLFINFO: u16 = 21;
/// `CS_FIRSTBLOOD` (`22`): team that drew first blood.
pub const CS_FIRSTBLOOD: u16 = 22;
/// `CS_ROUNDSCORES1` (`23`): Axis round wins.
pub const CS_ROUNDSCORES1: u16 = 23;
/// `CS_ROUNDSCORES2` (`24`): Allied round wins.
pub const CS_ROUNDSCORES2: u16 = 24;
/// `CS_MAIN_AXIS_OBJECTIVE` (`25`): primary Axis objective index.
pub const CS_MAIN_AXIS_OBJECTIVE: u16 = 25;
/// `CS_MAIN_ALLIES_OBJECTIVE` (`26`): primary Allies objective index.
pub const CS_MAIN_ALLIES_OBJECTIVE: u16 = 26;
pub const CS_MUSIC_QUEUE: u16 = 27;
pub const CS_SCRIPT_MOVER_NAMES: u16 = 28;
pub const CS_CONSTRUCTION_NAMES: u16 = 29;
/// `CS_VERSIONINFO` (`30`): versioning info for demo playback compatibility.
pub const CS_VERSIONINFO: u16 = 30;
/// `CS_REINFSEEDS` (`31`): reinforcement seeds.
pub const CS_REINFSEEDS: u16 = 31;
/// `CS_SERVERTOGGLES` (`32`): enabled/disabled server settings (voting UI).
pub const CS_SERVERTOGGLES: u16 = 32;
pub const CS_GLOBALFOGVARS: u16 = 33;
pub const CS_AXIS_MAPS_XP: u16 = 34;
pub const CS_ALLIED_MAPS_XP: u16 = 35;
pub const CS_INTERMISSION_START_TIME: u16 = 36;
pub const CS_ENDGAME_STATS: u16 = 37;
pub const CS_CHARGETIMES: u16 = 38;
pub const CS_FILTERCAMS: u16 = 39;
pub const CS_MODINFO: u16 = 40;
pub const CS_SVCVAR: u16 = 41;
pub const CS_CONFIGNAME: u16 = 42;
/// `CS_TEAMRESTRICTIONS` (`43`): class restrictions changed.
pub const CS_TEAMRESTRICTIONS: u16 = 43;
/// `CS_UPGRADERANGE` (`44`): upgrade range levels changed.
pub const CS_UPGRADERANGE: u16 = 44;
/// ETJump `CS_ETJUMP_WS_KEYS` (`41`, raw wire index): worldspawn physics flags infostring
/// (`\njd\...\ob\...`).
pub const CS_ETJUMP_WS_KEYS: u16 = 41;
/// ETPro `CS_ETPRO_FORCECVAR` (`49`): pipe-delimited forced client cvar rules.
pub const CS_ETPRO_FORCECVAR: u16 = 49;
/// ETPro `CS_ETPRO_CLASSLIMITS` (`54`): per-class team limit infostring (`S\...\M\...\E\...\F\...\C\...`).
pub const CS_ETPRO_CLASSLIMITS: u16 = 54;

// Block-allocated ranges below are derived exactly as in `bg_public.h` so a single wrong size
// cannot silently shift every following slot (as `CS_FIRETEAMS` once did).

/// Maximum networked model configstrings (`MAX_MODELS`).
pub const MAX_MODELS: u16 = 256;
/// Maximum networked sound configstrings (`MAX_SOUNDS`).
pub const MAX_SOUNDS: u16 = 256;
/// Maximum shader remap configstrings (`MAX_CS_SHADERS`).
pub const MAX_CS_SHADERS: u16 = 32;
/// Maximum skin configstrings (`MAX_CS_SKINS`).
pub const MAX_CS_SKINS: u16 = 64;
/// Maximum character configstrings (`MAX_CHARACTERS`).
pub const MAX_CHARACTERS: u16 = 16;
/// Maximum player slots in Classic Protocol 84 (`MAX_CLIENTS`).
pub const MAX_CLIENTS: u16 = 64;
/// Maximum player slots in ETGold Native mode (`NATIVE_MAX_CLIENTS = 128`).
pub const MAX_CLIENTS_NATIVE: u16 = 128;
/// Maximum spawnpoint entries (`MAX_MULTI_SPAWNTARGETS`).
pub const MAX_MULTI_SPAWNTARGETS: u16 = 16;
/// Maximum objective info triggers (`MAX_OID_TRIGGERS`).
pub const MAX_OID_TRIGGERS: u16 = 18;
/// Maximum dynamic light configstrings (`MAX_DLIGHT_CONFIGSTRINGS`).
pub const MAX_DLIGHT_CONFIGSTRINGS: u16 = 16;
/// Maximum spline configstrings (`MAX_SPLINE_CONFIGSTRINGS`).
pub const MAX_SPLINE_CONFIGSTRINGS: u16 = 8;
/// Maximum tag-connect configstrings (`MAX_TAGCONNECTS`).
pub const MAX_TAGCONNECTS: u16 = 64;
/// Maximum fireteam slots in Classic Protocol 84 (`MAX_FIRETEAMS`).
pub const MAX_FIRETEAMS: u16 = 12;
/// Maximum expanded fireteams per team in ETGold Native 128-player mode (`16` Axis + `16` Allies).
pub const MAX_NATIVE_FIRETEAMS_PER_TEAM: usize = 16;
/// Maximum total expanded fireteams across both teams in ETGold Native mode (`32`).
pub const MAX_NATIVE_FIRETEAMS: u16 = (MAX_NATIVE_FIRETEAMS_PER_TEAM * 2) as u16;
/// Additional extended fireteam configstring slots beyond Classic [`MAX_FIRETEAMS`] (`20`).
pub const MAX_FIRETEAMS_EXT: u16 = MAX_NATIVE_FIRETEAMS - MAX_FIRETEAMS;
/// Phonetic callsigns for up to 16 expanded Native Allied fireteams (matching `etgold-server`).
pub const NATIVE_FIRETEAM_NAMES_ALLIES: [&str; MAX_NATIVE_FIRETEAMS_PER_TEAM] = [
    "Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot", "Golf", "Hotel", "India", "Juliet",
    "Kilo", "Lima", "Mike", "November", "Oscar", "Papa",
];
/// Phonetic callsigns for up to 16 expanded Native Axis fireteams (matching `etgold-server`).
pub const NATIVE_FIRETEAM_NAMES_AXIS: [&str; MAX_NATIVE_FIRETEAMS_PER_TEAM] = [
    "Anton", "Bruno", "Casar", "Dora", "Emil", "Fritz", "Gustav", "Heinrich", "Ida", "Julius",
    "Kaufmann", "Ludwig", "Martha", "Nordpol", "Otto", "Paula",
];
/// Maximum custom MOTD lines (`MAX_MOTDLINES`).
pub const MAX_MOTDLINES: u16 = 6;
/// Maximum generic string configstrings (`MAX_CSSTRINGS`).
pub const MAX_CSSTRINGS: u16 = 32;
/// Total configstring slots (`MAX_CONFIGSTRINGS`).
pub const MAX_CONFIGSTRINGS: u16 = 1024;

/// `CS_MODELS` (`64`), `64..320`.
pub const CS_MODELS: u16 = 64;
/// `CS_SOUNDS` (`320`), `320..576`.
pub const CS_SOUNDS: u16 = CS_MODELS + MAX_MODELS;
/// `CS_SHADERS` (`576`), `576..608`.
pub const CS_SHADERS: u16 = CS_SOUNDS + MAX_SOUNDS;
/// `CS_SHADERSTATE` (`608`).
pub const CS_SHADERSTATE: u16 = CS_SHADERS + MAX_CS_SHADERS;
/// `CS_SKINS` (`609`), `609..673`.
pub const CS_SKINS: u16 = CS_SHADERSTATE + 1;
/// `CS_CHARACTERS` (`673`), `673..689`.
pub const CS_CHARACTERS: u16 = CS_SKINS + MAX_CS_SKINS;
/// `CS_PLAYERS` (`689`), `689..753`.
pub const CS_PLAYERS: u16 = CS_CHARACTERS + MAX_CHARACTERS;
/// `CS_MULTI_SPAWNTARGETS` (`753`), `753..769`.
pub const CS_MULTI_SPAWNTARGETS: u16 = CS_PLAYERS + MAX_CLIENTS;
/// `CS_OID_TRIGGERS` (`769`), `769..787`.
pub const CS_OID_TRIGGERS: u16 = CS_MULTI_SPAWNTARGETS + MAX_MULTI_SPAWNTARGETS;
/// `CS_OID_DATA` (`787`), `787..805`.
pub const CS_OID_DATA: u16 = CS_OID_TRIGGERS + MAX_OID_TRIGGERS;
/// `CS_DLIGHTS` (`805`), `805..821`.
pub const CS_DLIGHTS: u16 = CS_OID_DATA + MAX_OID_TRIGGERS;
/// `CS_SPLINES` (`821`), `821..829`.
pub const CS_SPLINES: u16 = CS_DLIGHTS + MAX_DLIGHT_CONFIGSTRINGS;
/// `CS_TAGCONNECTS` (`829`), `829..893`.
pub const CS_TAGCONNECTS: u16 = CS_SPLINES + MAX_SPLINE_CONFIGSTRINGS;
/// `CS_FIRETEAMS` (`893`), `893..905`.
pub const CS_FIRETEAMS: u16 = CS_TAGCONNECTS + MAX_TAGCONNECTS;
/// `CS_CUSTMOTD` (`905`), `905..911`.
pub const CS_CUSTMOTD: u16 = CS_FIRETEAMS + MAX_FIRETEAMS;
/// `CS_STRINGS` (`911`), `911..943`.
pub const CS_STRINGS: u16 = CS_CUSTMOTD + MAX_MOTDLINES;
/// `CS_FIRETEAMS_EXT` (`923`), `923..943`: ETGold Native extended fireteam slots `12..32`
/// sharing the upper tail of `CS_STRINGS` only when the payload is a fireteam infostring
/// ([`looks_like_fireteam_configstring`]), preserving 100% Classic `CS_STRINGS` compatibility.
pub const CS_FIRETEAMS_EXT: u16 = CS_MAX - MAX_FIRETEAMS_EXT;
/// `CS_MAX` (`943`): one past the last game-assigned configstring.
pub const CS_MAX: u16 = CS_STRINGS + MAX_CSSTRINGS;
/// `CS_CUSTOM_START` (`943`), `943..960`: custom / Lua / Territory configstring range between
/// `CS_MAX` and `CS_PLAYERS_EXT`.
pub const CS_CUSTOM_START: u16 = CS_MAX;
/// Number of custom / Lua configstring slots (`17`, `943..960`).
pub const MAX_CUSTOM_CS: u16 = CS_PLAYERS_EXT - CS_CUSTOM_START;
/// `CS_PLAYERS_EXT` (`960`), `960..1024`: ETGold Native extended player-info configstrings for
/// client slots `64..128` (strictly above `CS_MAX` and within `MAX_CONFIGSTRINGS`).
pub const CS_PLAYERS_EXT: u16 = 960;

/// Map a fireteam configstring `(index, value)` to its zero-based fireteam slot (`0..32`),
/// supporting both stock Classic `CS_FIRETEAMS..CS_FIRETEAMS + 12` (`0..12`) and Native
/// `CS_FIRETEAMS_EXT..CS_FIRETEAMS_EXT + 20` (`12..32`, only when `value` is a fireteam
/// infostring so stock `CS_STRINGS` popup texts remain untouched).
#[must_use]
pub fn fireteam_configstring_slot(index: u16, value: &str) -> Option<u8> {
    if (CS_FIRETEAMS..CS_FIRETEAMS + MAX_FIRETEAMS).contains(&index) {
        Some((index - CS_FIRETEAMS) as u8)
    } else if (CS_FIRETEAMS_EXT..CS_FIRETEAMS_EXT + MAX_FIRETEAMS_EXT).contains(&index)
        && looks_like_fireteam_configstring(value)
    {
        Some((MAX_FIRETEAMS + (index - CS_FIRETEAMS_EXT)) as u8)
    } else {
        None
    }
}

/// Map a player-info configstring index (`CS_PLAYERS..CS_PLAYERS + 64` for slots `0..64`, or
/// `CS_PLAYERS_EXT..CS_PLAYERS_EXT + 64` for Native slots `64..128`) to its client slot number.
#[must_use]
pub const fn configstring_to_client_num(index: u16) -> Option<i32> {
    if index >= CS_PLAYERS && index < CS_PLAYERS + MAX_CLIENTS {
        Some((index - CS_PLAYERS) as i32)
    } else if index >= CS_PLAYERS_EXT && index < CS_PLAYERS_EXT + MAX_CLIENTS {
        Some((MAX_CLIENTS + (index - CS_PLAYERS_EXT)) as i32)
    } else {
        None
    }
}

const _: () = assert!(
    MAX_CLIENTS_NATIVE as usize == etgold_net::NATIVE_MAX_CLIENTS,
    "MAX_CLIENTS_NATIVE must match etgold_net::NATIVE_MAX_CLIENTS"
);

const _: () = assert!(
    CS_MAX <= MAX_CONFIGSTRINGS,
    "overflow: CS_MAX > MAX_CONFIGSTRINGS"
);

const _: () = assert!(
    CS_FIRETEAMS_EXT >= CS_STRINGS && CS_FIRETEAMS_EXT + MAX_FIRETEAMS_EXT <= CS_MAX,
    "CS_FIRETEAMS_EXT must fit strictly within CS_STRINGS..=CS_MAX"
);

const _: () = assert!(
    CS_PLAYERS_EXT >= CS_MAX && CS_PLAYERS_EXT + 64 <= MAX_CONFIGSTRINGS,
    "CS_PLAYERS_EXT must lie at or above CS_MAX and fit 64 slots within MAX_CONFIGSTRINGS"
);

#[cfg(test)]
mod tests;
