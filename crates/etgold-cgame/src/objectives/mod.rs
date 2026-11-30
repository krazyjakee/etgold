//! Wolfenstein: Enemy Territory configstring indices, map objective & spawnpoint models,
//! fireteam/vote/match timer state, and [`ConfigstringDecoder`].

mod decoder;
mod models;
#[cfg(test)]
mod tests;

pub use crate::entity_const::ET_GAMEMANAGER;
pub use etgold_cvar::{c_atof, c_atoi};

pub use decoder::{
    ConfigstringDecoder, DecodedConfigstring, ExtendedConfigstring, ObjectiveConfigState,
};
pub use models::*;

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
/// Maximum player slots (`MAX_CLIENTS`).
pub const MAX_CLIENTS: u16 = 64;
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
/// Maximum fireteam slots (`MAX_FIRETEAMS`).
pub const MAX_FIRETEAMS: u16 = 12;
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
/// `CS_MAX` (`943`): one past the last game-assigned configstring.
pub const CS_MAX: u16 = CS_STRINGS + MAX_CSSTRINGS;

const _: () = assert!(
    CS_MAX <= MAX_CONFIGSTRINGS,
    "overflow: CS_MAX > MAX_CONFIGSTRINGS"
);

/// Default vote duration in milliseconds (`VOTE_TIME = 30_000`).
pub const VOTE_DURATION_MS: i32 = 30_000;

/// `CS_MULTI_SPAWNTARGETS` `t` bit marking a disabled spawn point (`team_WOLF_objective`).
pub const SPAWN_DISABLED_FLAG: i32 = 256;
/// `trigger_objective_info` spawnflag `AXIS_OBJECTIVE` (`CS_OID_DATA` `s`).
pub const OID_AXIS_OBJECTIVE: i32 = 1;
/// `trigger_objective_info` spawnflag `ALLIED_OBJECTIVE` (`CS_OID_DATA` `s`).
pub const OID_ALLIED_OBJECTIVE: i32 = 2;
/// `OBJECTIVE_DESTROYED` spawnflag set when the objective is blown (`CS_OID_DATA` `s`).
pub const OID_OBJECTIVE_DESTROYED: i32 = 4;
/// `trigger_objective_info` spawnflag `TANK` (`CS_OID_DATA` `s`).
pub const OID_TANK: i32 = 8;
/// `trigger_objective_info` spawnflag `IS_OBJECTIVE` (`CS_OID_DATA` `s`).
pub const OID_IS_OBJECTIVE: i32 = 16;
/// `trigger_objective_info` spawnflag `IS_HEALTHAMMOCABINET` (`CS_OID_DATA` `s`).
pub const OID_IS_HEALTHAMMOCABINET: i32 = 32;
/// `trigger_objective_info` spawnflag `IS_COMMANDPOST` (`CS_OID_DATA` `s`).
pub const OID_IS_COMMANDPOST: i32 = 64;
