//! Wolfenstein: Enemy Territory configstring indices, map objective & spawnpoint models,
//! fireteam/vote/match timer state, and [`ConfigstringDecoder`] for Issue #27.

use std::collections::BTreeMap;

use etgold_cvar::{CmdArgs, InfoString, strip_colors};
use etgold_net::EntityState;
use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::classes::{ClassChargeConfig, PlayerClass, SK_NUM_SKILLS, Team, entity_types};
use crate::engine_api::{CGameVoiceChat, VoiceChatMode};
use crate::weapons::WeaponId;

// ---------------------------------------------------------------------------
// Exact W:ET / ET:Legacy Configstring Slot Indices (`bg_public.h`)
// ---------------------------------------------------------------------------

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
/// `CS_TARGETEFFECT` (`20`).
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
/// `CS_MUSIC_QUEUE` (`27`).
pub const CS_MUSIC_QUEUE: u16 = 27;
/// `CS_SCRIPT_MOVER_NAMES` (`28`).
pub const CS_SCRIPT_MOVER_NAMES: u16 = 28;
/// `CS_CONSTRUCTION_NAMES` (`29`).
pub const CS_CONSTRUCTION_NAMES: u16 = 29;
/// `CS_VERSIONINFO` (`30`): versioning info for demo playback compatibility.
pub const CS_VERSIONINFO: u16 = 30;
/// `CS_REINFSEEDS` (`31`): reinforcement seeds.
pub const CS_REINFSEEDS: u16 = 31;
/// `CS_SERVERTOGGLES` (`32`): enabled/disabled server settings (voting UI).
pub const CS_SERVERTOGGLES: u16 = 32;
/// `CS_GLOBALFOGVARS` (`33`).
pub const CS_GLOBALFOGVARS: u16 = 33;
/// `CS_AXIS_MAPS_XP` (`34`).
pub const CS_AXIS_MAPS_XP: u16 = 34;
/// `CS_ALLIED_MAPS_XP` (`35`).
pub const CS_ALLIED_MAPS_XP: u16 = 35;
/// `CS_INTERMISSION_START_TIME` (`36`).
pub const CS_INTERMISSION_START_TIME: u16 = 36;
/// `CS_ENDGAME_STATS` (`37`).
pub const CS_ENDGAME_STATS: u16 = 37;
/// `CS_CHARGETIMES` (`38`).
pub const CS_CHARGETIMES: u16 = 38;
/// `CS_FILTERCAMS` (`39`).
pub const CS_FILTERCAMS: u16 = 39;
/// `CS_MODINFO` (`40`).
pub const CS_MODINFO: u16 = 40;
/// `CS_SVCVAR` (`41`).
pub const CS_SVCVAR: u16 = 41;
/// `CS_CONFIGNAME` (`42`).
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
/// `CS_MAX` (`943`): one past the last game-assigned configstring.
pub const CS_MAX: u16 = CS_STRINGS + MAX_CSSTRINGS;

const _: () = assert!(
    CS_MAX <= MAX_CONFIGSTRINGS,
    "overflow: CS_MAX > MAX_CONFIGSTRINGS"
);

/// Default vote duration in milliseconds (`VOTE_TIME = 30_000`).
pub const VOTE_DURATION_MS: i32 = 30_000;

/// Match lifecycle phase from `CS_WOLFINFO` (`gamestate_t`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GameStateKind {
    /// Active match (`GS_PLAYING = 0`).
    #[default]
    Playing,
    /// Waiting for players / ready up (`GS_WARMUP = 2`).
    Warmup,
    /// Pre-match countdown (`GS_WARMUP_COUNTDOWN = 1`).
    WarmupCountdown,
    /// End-of-round intermission (`GS_INTERMISSION = 3`).
    Intermission,
    /// Waiting for initial players (`GS_WAITING_FOR_PLAYERS = 4`).
    WaitingForPlayers,
    /// Match reset transition (`GS_RESET = 5`).
    Reset,
}

impl GameStateKind {
    /// Decode W:ET `gamestate_t` (`q_shared.h`; the same order in vanilla 2.60b and ET:Legacy:
    /// `GS_INITIALIZE = -1, GS_PLAYING, GS_WARMUP_COUNTDOWN, GS_WARMUP, GS_INTERMISSION,
    /// GS_WAITING_FOR_PLAYERS, GS_RESET`).
    #[must_use]
    pub const fn from_i32(v: i32) -> Self {
        match v {
            1 => Self::WarmupCountdown,
            2 => Self::Warmup,
            3 => Self::Intermission,
            4 => Self::WaitingForPlayers,
            5 => Self::Reset,
            _ => Self::Playing,
        }
    }
}

/// Match timers, reinforcement wave intervals, and global server metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatchInfo {
    /// Active map name (`mapname` from `CS_SERVERINFO`).
    pub map_name: String,
    /// Server hostname (`sv_hostname` from `CS_SERVERINFO`).
    pub hostname: String,
    /// Map title (`CS_MESSAGE`).
    pub map_message: String,
    /// Game version / mod string (`CS_GAME_VERSION`).
    pub game_version: String,
    /// Current round phase (`CS_WOLFINFO` `gamestate`).
    pub game_state: GameStateKind,
    /// Server timestamp when the round started (`CS_LEVEL_START_TIME`).
    pub level_start_time_ms: i32,
    /// Round time limit in minutes (`timelimit` from `CS_SERVERINFO`).
    pub time_limit_min: f32,
    /// Warmup countdown target timestamp (`CS_WARMUP`).
    pub warmup_end_time_ms: i32,
    /// Axis reinforcement wave interval in milliseconds (`g_redlimbotime`, default `30_000`).
    pub axis_reinforce_interval_ms: i32,
    /// Allies reinforcement wave interval in milliseconds (`g_bluelimbotime`, default `20_000`).
    pub allies_reinforce_interval_ms: i32,
    /// Axis wave phase offset in milliseconds (`g_axisReinforceOffset` / `CS_WOLFINFO`).
    pub axis_reinforce_offset_ms: i32,
    /// Allies wave phase offset in milliseconds.
    pub allies_reinforce_offset_ms: i32,
    /// Defending team from `CS_MULTI_INFO` (`d`).
    pub defender_team: Team,
    /// Total map objective count from `CS_MULTI_INFO` (`numobjectives`).
    pub num_objectives: u8,
    /// Primary Axis objective index (`CS_MAIN_AXIS_OBJECTIVE`).
    pub main_axis_objective: u8,
    /// Primary Allies objective index (`CS_MAIN_ALLIES_OBJECTIVE`).
    pub main_allies_objective: u8,
    /// Winning team from `CS_MULTI_MAPWINNER`, if match ended.
    pub winner: Option<Team>,
    /// Server-configured class recharge durations.
    pub charge_config: ClassChargeConfig,
    /// Server tick rate (`sv_fps` from `CS_SYSTEMINFO`, default `20`).
    pub sv_fps: i32,
    /// Whether `sv_pure` is active.
    pub sv_pure: bool,
    /// Game type (`g_gametype` from `CS_SERVERINFO`, `gametype_t`; [`GT_WOLF_LMS`] = `5`).
    pub gametype: i32,
}

/// `GT_WOLF_LMS` (Last Man Standing) `gametype_t` value.
pub const GT_WOLF_LMS: i32 = 5;

impl Default for MatchInfo {
    fn default() -> Self {
        Self {
            map_name: String::new(),
            hostname: String::new(),
            map_message: String::new(),
            game_version: String::new(),
            game_state: GameStateKind::Playing,
            level_start_time_ms: 0,
            time_limit_min: 30.0,
            warmup_end_time_ms: 0,
            axis_reinforce_interval_ms: 30_000,
            allies_reinforce_interval_ms: 20_000,
            axis_reinforce_offset_ms: 0,
            allies_reinforce_offset_ms: 0,
            defender_team: Team::Axis,
            num_objectives: 0,
            main_axis_objective: 0,
            main_allies_objective: 0,
            winner: None,
            charge_config: ClassChargeConfig::default(),
            sv_fps: 20,
            sv_pure: false,
            gametype: 4,
        }
    }
}

impl MatchInfo {
    /// Remaining time in milliseconds before the next Axis reinforcement wave spawns.
    #[must_use]
    pub fn axis_respawn_remaining_ms(&self, server_time_ms: i32) -> i32 {
        reinforce_remaining_ms(
            server_time_ms,
            self.level_start_time_ms,
            self.axis_reinforce_interval_ms,
            self.axis_reinforce_offset_ms,
        )
    }

    /// Remaining time in milliseconds before the next Allies reinforcement wave spawns.
    #[must_use]
    pub fn allies_respawn_remaining_ms(&self, server_time_ms: i32) -> i32 {
        reinforce_remaining_ms(
            server_time_ms,
            self.level_start_time_ms,
            self.allies_reinforce_interval_ms,
            self.allies_reinforce_offset_ms,
        )
    }

    /// Remaining match time in milliseconds (`None` if `time_limit_min <= 0.0`).
    #[must_use]
    pub fn match_remaining_ms(&self, server_time_ms: i32) -> Option<i32> {
        if self.time_limit_min <= 0.0 {
            return None;
        }
        let total_ms = i64::from((self.time_limit_min * 60_000.0).round() as i32);
        let elapsed = (i64::from(server_time_ms) - i64::from(self.level_start_time_ms)).max(0);
        Some((total_ms - elapsed).clamp(0, i64::from(i32::MAX)) as i32)
    }
}

fn reinforce_remaining_ms(
    server_time_ms: i32,
    level_start_ms: i32,
    interval_ms: i32,
    offset_ms: i32,
) -> i32 {
    if interval_ms <= 0 {
        return 0;
    }
    let elapsed = (i64::from(server_time_ms) - i64::from(level_start_ms) + i64::from(offset_ms))
        .rem_euclid(i64::from(interval_ms)) as i32;
    let rem = interval_ms - elapsed;
    if rem == interval_ms { 0 } else { rem }
}

/// Decoded scoreboard & HUD metadata for a single connected player (`CS_PLAYERS + client_num`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerInfo {
    /// Client slot (`0..63`).
    pub client_num: i32,
    /// Raw player name (with Quake `^` color codes).
    pub name: String,
    /// Color-stripped plain player name.
    pub clean_name: String,
    /// Active team.
    pub team: Team,
    /// Active player class.
    pub class: PlayerClass,
    /// Latched class selected in Limbo for next respawn.
    pub latched_class: PlayerClass,
    /// Active primary weapon.
    pub weapon: WeaponId,
    /// Latched weapon selected in Limbo for next respawn.
    pub latched_weapon: WeaponId,
    /// Military rank (`0..=10`).
    pub rank: u8,
    /// Earned medals bitmask.
    pub medals: u32,
    /// Skill levels (`0..=4`) across all 7 [`crate::classes::SkillCategory`] tracks.
    pub skill_levels: [u8; SK_NUM_SKILLS],
    /// Current XP / score (updated via `scores` server command).
    pub score: i32,
    /// Network ping in milliseconds.
    pub ping: i32,
    /// Spoofed enemy player name when Covert Ops disguised (`dn` key).
    pub disguised_name: Option<String>,
    /// Spoofed rank when Covert Ops disguised (`dr` key).
    pub disguised_rank: u8,
    /// Active fireteam ID (`0..11`), if member of a fireteam.
    pub fireteam_id: Option<u8>,
    /// Custom character (`ch` key: a `CS_CHARACTERS` index), if the server set one.
    #[serde(default)]
    pub character: Option<i32>,
}

impl PlayerInfo {
    /// Parse a `CS_PLAYERS` infostring (`\n\name\t\1\c\0\r\3\m\0000000\s\1234000\w\3...`).
    #[must_use]
    pub fn parse_configstring(client_num: i32, raw: &str) -> Option<Self> {
        if raw.trim().is_empty() {
            return None;
        }
        let info = InfoString::parse(raw);
        let name = info.get("n").unwrap_or("").to_owned();
        if name.is_empty() {
            return None;
        }
        let clean_name = strip_colors(&name);
        let team = info
            .get("t")
            .and_then(|v| v.parse::<i32>().ok())
            .map(Team::from_i32)
            .unwrap_or(Team::Spectator);
        let class = info
            .get("c")
            .and_then(|v| v.parse::<i32>().ok())
            .and_then(PlayerClass::from_i32)
            .unwrap_or(PlayerClass::Soldier);
        let latched_class = info
            .get("lc")
            .and_then(|v| v.parse::<i32>().ok())
            .and_then(PlayerClass::from_i32)
            .unwrap_or(class);
        let weapon = info
            .get("w")
            .and_then(|v| v.parse::<i32>().ok())
            .and_then(WeaponId::from_i32)
            .unwrap_or(WeaponId::None);
        let latched_weapon = info
            .get("lw")
            .and_then(|v| v.parse::<i32>().ok())
            .and_then(WeaponId::from_i32)
            .unwrap_or(weapon);
        let rank = info
            .get("r")
            .and_then(|v| v.parse::<u8>().ok())
            .unwrap_or(0)
            .min(10);

        let mut skill_levels = [0u8; SK_NUM_SKILLS];
        if let Some(s) = info.get("s") {
            for (i, ch) in s.chars().take(SK_NUM_SKILLS).enumerate() {
                if let Some(d) = ch.to_digit(10) {
                    skill_levels[i] = (d as u8).min(4);
                }
            }
        }

        let mut medals = 0u32;
        if let Some(m) = info.get("m") {
            for (i, ch) in m.chars().take(SK_NUM_SKILLS).enumerate() {
                if ch != '0' {
                    medals |= 1u32 << i;
                }
            }
        }

        let disguised_name = info
            .get("dn")
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let disguised_rank = info
            .get("dr")
            .and_then(|v| v.parse::<u8>().ok())
            .unwrap_or(0)
            .min(10);

        Some(Self {
            client_num,
            name,
            clean_name,
            team,
            class,
            latched_class,
            weapon,
            latched_weapon,
            rank,
            medals,
            skill_levels,
            score: 0,
            ping: 0,
            disguised_name,
            disguised_rank,
            fireteam_id: None,
            character: info.get("ch").and_then(|v| v.trim().parse::<i32>().ok()),
        })
    }

    /// Return this player's skill level in their active class's primary skill category.
    #[must_use]
    pub const fn active_class_skill_level(&self) -> u8 {
        self.skill_levels[self.class.primary_skill() as usize]
    }
}

/// Decoded fireteam entry (`CS_FIRETEAMS + id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FireteamInfo {
    /// Fireteam slot index (`0..11`).
    pub id: u8,
    /// Fireteam designation (e.g. `"Alpha"`, `"Bravo"`, or custom).
    pub name: String,
    /// Owning team.
    pub team: Team,
    /// Fireteam leader client number.
    pub leader_client_num: i32,
    /// Member client slots.
    pub members: Vec<i32>,
    /// Whether fireteam is invite-only / private.
    pub private: bool,
}

/// `bg_fireteamNamesAllies`.
pub const FIRETEAM_NAMES_ALLIES: [&str; 6] = ["Able", "Baker", "Charlie", "Dog", "Easy", "Fox"];
/// `bg_fireteamNamesAxis`.
pub const FIRETEAM_NAMES_AXIS: [&str; 6] = ["Anton", "Bruno", "Casar", "Dora", "Emil", "Fritz"];

impl FireteamInfo {
    /// Parse a `CS_FIRETEAMS` infostring without player info (the team of an ET:Legacy
    /// fireteam defaults to Allies); see [`Self::parse_configstring_for`].
    #[must_use]
    pub fn parse_configstring(slot_id: u8, raw: &str) -> Option<Self> {
        Self::parse_configstring_for(slot_id, raw, |_| None)
    }

    /// Parse a `CS_FIRETEAMS` infostring. ET:Legacy (`G_UpdateFireteamConfigString`) sends
    /// `\id\<ident-1>\l\<leader>\p\<private>\c\<%.8x%.8x member bitmask>` (`id -1` = unused);
    /// as in `CG_ParseFireteams` the team is the leader's (`team_of`, Allies if unknown) and the
    /// name `bg_fireteamNames*[ident]`. The legacy `\n\Alpha\t\2\l\1\m\1,2,3` layout (no `c`
    /// key) is still accepted.
    #[must_use]
    pub fn parse_configstring_for(
        slot_id: u8,
        raw: &str,
        team_of: impl Fn(i32) -> Option<Team>,
    ) -> Option<Self> {
        if raw.trim().is_empty() {
            return None;
        }
        let info = InfoString::parse(raw);
        if let Some(mask) = info.get("c") {
            let ident = c_atoi(info.get("id").unwrap_or(""));
            if ident < 0 {
                return None;
            }
            let leader = c_atoi(info.get("l").unwrap_or(""));
            // `Q_sscanf("0x%8s", "%x")`: first 8 hex digits are clients 32..63, next 8 are 0..31.
            let word = |range: std::ops::Range<usize>| {
                mask.get(range.start..range.end.min(mask.len()))
                    .and_then(|h| u32::from_str_radix(h, 16).ok())
                    .unwrap_or(0)
            };
            let (high, low) = (word(0..8), word(8..16));
            let members = (0..i32::from(MAX_CLIENTS))
                .filter(|&j| {
                    if j < 32 {
                        low & (1 << j) != 0
                    } else {
                        high & (1 << (j - 32)) != 0
                    }
                })
                .collect();
            let team = team_of(leader).unwrap_or(Team::Allies);
            let names = if team == Team::Axis {
                &FIRETEAM_NAMES_AXIS
            } else {
                &FIRETEAM_NAMES_ALLIES
            };
            let id = u8::try_from(ident).unwrap_or(u8::MAX);
            return Some(Self {
                id,
                name: names
                    .get(usize::from(id))
                    .copied()
                    .unwrap_or("Fireteam")
                    .to_owned(),
                team,
                leader_client_num: leader,
                members,
                private: c_atoi(info.get("p").unwrap_or("")) != 0,
            });
        }
        let leader = info.get("l").and_then(|v| v.parse::<i32>().ok())?;
        let id = info
            .get("id")
            .and_then(|v| v.parse::<u8>().ok())
            .unwrap_or(slot_id);
        let team = info
            .get("t")
            .and_then(|v| v.parse::<i32>().ok())
            .map(Team::from_i32)
            .unwrap_or(Team::Allies);
        let private = info
            .get("p")
            .and_then(|v| v.parse::<i32>().ok())
            .is_some_and(|v| v != 0);

        let default_names = [
            "Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot", "Golf", "Hotel", "India",
            "Juliet", "Kilo", "Lima",
        ];
        let name = info
            .get("n")
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                default_names
                    .get(usize::from(id))
                    .copied()
                    .unwrap_or("Fireteam")
                    .to_owned()
            });

        let mut members = Vec::new();
        if let Some(m_list) = info.get("m") {
            for tok in m_list.split([',', ' ']).filter(|t| !t.is_empty()) {
                if let Ok(cid) = tok.parse::<i32>()
                    && !members.contains(&cid)
                {
                    members.push(cid);
                }
            }
        }
        if !members.contains(&leader) {
            members.insert(0, leader);
        }

        Some(Self {
            id,
            name,
            team,
            leader_client_num: leader,
            members,
            private,
        })
    }
}

/// Objective completion / construction state on the Command Map.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ObjectiveState {
    /// Objective active / uncompleted.
    #[default]
    Active,
    /// Constructible built or objective captured.
    Constructed,
    /// Objective destroyed / blown up.
    Destroyed,
}

/// Command Map objective marker decoded from `CS_OID_TRIGGERS` / `CS_OID_DATA`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObjectiveMarker {
    /// Objective slot (`0..17`).
    pub index: u8,
    /// Display name (e.g. `"Old City Wall"`, `"Tank Barrier #1"`).
    pub name: String,
    /// Controlling team.
    pub owner: Team,
    /// World origin (Z-up) for Command Map projection.
    pub origin: Vec3,
    /// Current objective status.
    pub state: ObjectiveState,
    /// Constructible stage (`0` = unbuilt, `1..` = built stages).
    pub constructible_stage: u8,
}

/// Limbo / Command Map spawnpoint entry (`CS_MULTI_SPAWNTARGETS + idx`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpawnPointInfo {
    /// Spawnpoint index (`1..=16`).
    pub index: u8,
    /// Spawnpoint display label (e.g. `"Allied Old City Spawn"`).
    pub name: String,
    /// Team currently owning this spawnpoint.
    pub team: Team,
    /// Whether this spawnpoint is selectable.
    pub active: bool,
    /// Optional world coordinates (Z-up).
    pub origin: Option<Vec3>,
}

/// Active callvote state decoded from `CS_VOTE_TIME`, `CS_VOTE_STRING`, `CS_VOTE_YES`, `CS_VOTE_NO`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveVote {
    /// Server timestamp when the vote started (`CS_VOTE_TIME`).
    pub start_time_ms: i32,
    /// Vote question string (`CS_VOTE_STRING`).
    pub vote_string: String,
    /// Current yes count (`CS_VOTE_YES`).
    pub yes_votes: i32,
    /// Current no count (`CS_VOTE_NO`).
    pub no_votes: i32,
    /// Vote timeout duration in milliseconds (default `30_000`).
    pub duration_ms: i32,
}

impl ActiveVote {
    /// Remaining vote time in milliseconds (`0` when expired).
    #[must_use]
    pub fn remaining_ms(&self, server_time_ms: i32) -> i32 {
        (i64::from(self.start_time_ms) + i64::from(self.duration_ms) - i64::from(server_time_ms))
            .clamp(0, i64::from(i32::MAX)) as i32
    }

    /// Returns `true` if the vote is still open at `server_time_ms`.
    #[must_use]
    pub fn is_active(&self, server_time_ms: i32) -> bool {
        self.start_time_ms > 0 && self.remaining_ms(server_time_ms) > 0
    }
}

/// Limbo class / heavy-weapon limits from `CS_TEAMRESTRICTIONS` (`CG_TeamRestrictionsChanged`).
///
/// Limit strings are kept verbatim (`-1` unlimited, `N` players, `N.` / `N.-` percent of the team
/// rounded up / down); evaluate them with [`TeamRestrictions::max_count`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamRestrictions {
    /// Per-class limits `c0..c4` (Soldier, Medic, Engineer, Field Ops, Covert Ops).
    pub max_classes: [String; 5],
    /// Mortar limit (`w0`).
    pub max_mortars: String,
    /// Flamethrower limit (`w1`).
    pub max_flamers: String,
    /// Mobile MG42 / MG limit (`w2`).
    pub max_machineguns: String,
    /// Panzerfaust / Bazooka limit (`w3`).
    pub max_rockets: String,
    /// Rifle grenade limit (`w4`).
    pub max_rifle_grenades: String,
    /// Landmine limit (`w5`).
    pub max_landmines: String,
    /// Maximum players per team (`m`, `0` = unlimited).
    pub max_players: i32,
}

impl Default for TeamRestrictions {
    fn default() -> Self {
        let unlimited = || "-1".to_owned();
        Self {
            max_classes: std::array::from_fn(|_| unlimited()),
            max_mortars: unlimited(),
            max_flamers: unlimited(),
            max_machineguns: unlimited(),
            max_rockets: unlimited(),
            max_rifle_grenades: unlimited(),
            max_landmines: unlimited(),
            max_players: 0,
        }
    }
}

impl TeamRestrictions {
    /// Parse a `CS_TEAMRESTRICTIONS` infostring (`\c0\-1\...\w0\1\...\m\0`).
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        let info = InfoString::parse(raw);
        let get = |k: &str| {
            info.get(k)
                .filter(|v| !v.is_empty())
                .unwrap_or("-1")
                .to_owned()
        };
        Self {
            max_classes: std::array::from_fn(|i| get(&format!("c{i}"))),
            max_mortars: get("w0"),
            max_flamers: get("w1"),
            max_machineguns: get("w2"),
            max_rockets: get("w3"),
            max_rifle_grenades: get("w4"),
            max_landmines: get("w5"),
            max_players: info
                .get("m")
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0),
        }
    }

    /// Evaluate a limit string for a team of `player_count` (`CG_LimboPanel_MaxCount`).
    #[must_use]
    pub fn max_count(limit: &str, player_count: i32) -> i32 {
        let n = extract_int(limit);
        if n == -1 {
            return i32::from(MAX_CLIENTS);
        }
        let pct = n as f32 * player_count as f32 * 0.01;
        if limit.contains(".-") {
            pct.floor() as i32
        } else if limit.contains('.') {
            pct.ceil() as i32
        } else {
            n
        }
    }

    /// Raw integer team landmine cap (`ExtractInt(cg.maxLandmines)` in `CG_PlayerAmmoValue`).
    #[must_use]
    pub fn max_landmines_limit(&self) -> i32 {
        extract_int(&self.max_landmines)
    }
}

/// Parses `ExtractInt(limit)`: concatenated ASCII digits, negated by a leading `-`.
#[must_use]
pub fn extract_int(limit: &str) -> i32 {
    let mut n: i32 = 0;
    let mut overflow = false;
    for b in limit.bytes() {
        if b.is_ascii_digit() {
            match n
                .checked_mul(10)
                .and_then(|v| v.checked_add(i32::from(b - b'0')))
            {
                Some(v) => n = v,
                None => {
                    overflow = true;
                    break;
                }
            }
        }
    }
    if overflow {
        0
    } else if limit.trim_start().starts_with('-') {
        -n
    } else {
        n
    }
}

/// `ET_GAMEMANAGER` (`entityType_t::ET_GAMEMANAGER = 49`).
pub const ET_GAMEMANAGER: i32 = entity_types::ET_GAMEMANAGER;

/// Remaining team landmine supply `[Axis, Allies]` decoded from the snapshot's `ET_GAMEMANAGER`
/// entity (`otherEntityNum` = Axis, `otherEntityNum2` = Allies; `CG_PlayerAmmoValue`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamLandmineSupply {
    /// Remaining Axis landmines (`gameManager.otherEntityNum`).
    pub axis: i32,
    /// Remaining Allies landmines (`gameManager.otherEntityNum2`).
    pub allies: i32,
}

impl TeamLandmineSupply {
    /// Extracts the team landmine counts from the `ET_GAMEMANAGER` entity in `entities`,
    /// returning `None` when no game manager entity is present in the snapshot.
    #[must_use]
    pub fn from_entities(entities: &[EntityState]) -> Option<Self> {
        entities
            .iter()
            .find(|e| e.e_type == ET_GAMEMANAGER)
            .map(|e| Self {
                axis: e.other_entity_num.max(0),
                allies: e.other_entity_num2.max(0),
            })
    }

    /// Remaining landmine count for `team` (`TEAM_AXIS` reads `axis`, `TEAM_ALLIES` reads
    /// `allies`, matching `CG_PlayerAmmoValue`).
    #[must_use]
    pub const fn for_team(self, team: Team) -> i32 {
        match team {
            Team::Axis => self.axis,
            Team::Allies => self.allies,
            Team::Free | Team::Spectator => 0,
        }
    }
}

/// Skill upgrade XP thresholds (levels 1..=4) per [`crate::classes::SkillCategory`] from
/// `CS_UPGRADERANGE` (`CG_SkillLevelsChanged`).
pub type SkillLevelTable = [[i32; 4]; SK_NUM_SKILLS];

/// Parse a `CS_UPGRADERANGE` infostring (`\bs\20,50,90,140\en\...`). Keys are ordered by
/// `SK_*`: `bs`, `en`, `md`, `fo`, `lw`, `sd` (heavy weapons), `cv`.
#[must_use]
pub fn parse_upgrade_range(raw: &str) -> SkillLevelTable {
    let info = InfoString::parse(raw);
    let mut table = [[0; 4]; SK_NUM_SKILLS];
    for (row, key) in table
        .iter_mut()
        .zip(["bs", "en", "md", "fo", "lw", "sd", "cv"])
    {
        for (slot, tok) in row.iter_mut().zip(info.get(key).unwrap_or("").split(',')) {
            *slot = tok.trim().parse().unwrap_or(0);
        }
    }
    table
}

/// Parse `CS_SHADERSTATE` (`<orig>=<new>:<timeOffset>@...`) into `(original_index, new_index,
/// time_offset)` triples indexing the `CS_SHADERS` table (`CG_ShaderStateChanged`).
#[must_use]
pub fn parse_shader_state(raw: &str) -> Vec<(usize, usize, f32)> {
    let mut out = Vec::new();
    let mut rest = raw;
    while !rest.is_empty() {
        let Some((orig, after)) = rest.split_once('=') else {
            break;
        };
        let Some((new, after)) = after.split_once(':') else {
            break;
        };
        let Some((time, after)) = after.split_once('@') else {
            break;
        };
        if let (Ok(o), Ok(n)) = (orig.trim().parse(), new.trim().parse()) {
            out.push((o, n, time.trim().parse().unwrap_or(0.0)));
        }
        rest = after;
    }
    out
}

/// One `sc0` / `sc1` scoreboard row (`CG_ParseScore`, 7 values per client).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScoreEntry {
    /// Client slot.
    pub client_num: i32,
    /// Score / XP.
    pub score: i32,
    /// Ping in ms.
    pub ping: i32,
    /// Time on server in minutes.
    pub time_min: i32,
    /// Powerup bits.
    pub powerups: i32,
    /// Score flags (ready / `SCORE_*`).
    pub score_flags: i32,
    /// Lives left (`-1` = unlimited).
    pub respawns_left: i32,
}

/// Teammate overlay data from `tinfo` (`CG_ParseTeamInfo`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct TeamInfoEntry {
    /// Client slot.
    pub client_num: i32,
    /// Server-side location (`teamState.location`, world units).
    pub location: Vec3,
    /// Health (`0` when dead / limbo).
    pub health: i32,
    /// Powerup bits.
    pub powerups: i32,
    /// Ping in ms.
    pub ping: i32,
}

/// `ME_*` command map entity type (`mapEntityType_t`).
pub mod map_entity_type {
    /// `ME_PLAYER`.
    pub const PLAYER: i32 = 0;
    /// `ME_PLAYER_REVIVE`.
    pub const PLAYER_REVIVE: i32 = 1;
    /// `ME_PLAYER_DISGUISED`.
    pub const PLAYER_DISGUISED: i32 = 2;
    /// `ME_PLAYER_OBJECTIVE`.
    pub const PLAYER_OBJECTIVE: i32 = 3;
    /// `ME_CONSTRUCT`.
    pub const CONSTRUCT: i32 = 4;
    /// `ME_DESTRUCT`.
    pub const DESTRUCT: i32 = 5;
    /// `ME_DESTRUCT_2`.
    pub const DESTRUCT_2: i32 = 6;
    /// `ME_LANDMINE`.
    pub const LANDMINE: i32 = 7;
    /// `ME_TANK`.
    pub const TANK: i32 = 8;
    /// `ME_TANK_DEAD`.
    pub const TANK_DEAD: i32 = 9;
    /// `ME_COMMANDMAP_MARKER`.
    pub const COMMANDMAP_MARKER: i32 = 10;
}

/// Command map entity from `entnfo` (`CG_ParseMapEntity`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MapEntityInfo {
    /// `ME_*` type (see [`map_entity_type`]).
    pub kind: i32,
    /// Owning team (`Axis` block first, then `Allies`).
    pub team: Team,
    /// World position (sent in 128-unit steps; `z` only with command map layers).
    pub origin: Vec3,
    /// Yaw in degrees (players, landmines; `None` for constructibles, tanks and markers).
    pub yaw: Option<i32>,
    /// Type-specific data (client number, objective index, ...).
    pub data: i32,
}

/// Parse `entnfo <axis_count> <allied_count> <entities...>`; `layers` mirrors `cgs.ccLayers`
/// (an extra `z` per entity).
#[must_use]
pub fn parse_map_entities(args: &[String], layers: bool) -> Vec<MapEntityInfo> {
    let num = |i: usize| args.get(i).map_or(0, |s| c_atoi(s));
    let axis = num(1).max(0) as usize;
    let allies = num(2).max(0) as usize;
    let mut offset = 3usize;
    let mut out = Vec::with_capacity(axis + allies);
    for (team, count) in [(Team::Axis, axis), (Team::Allies, allies)] {
        for _ in 0..count {
            if offset >= args.len() {
                return out;
            }
            let kind = num(offset);
            offset += 1;
            let x = num(offset) * 128;
            let y = num(offset + 1) * 128;
            offset += 2;
            let z = if layers {
                offset += 1;
                num(offset - 1) * 128
            } else {
                0
            };
            let yaw = if matches!(
                kind,
                map_entity_type::CONSTRUCT
                    | map_entity_type::DESTRUCT
                    | map_entity_type::DESTRUCT_2
                    | map_entity_type::TANK
                    | map_entity_type::TANK_DEAD
                    | map_entity_type::COMMANDMAP_MARKER
            ) {
                None
            } else {
                offset += 1;
                Some(num(offset - 1))
            };
            let data = num(offset);
            offset += 1;
            out.push(MapEntityInfo {
                kind,
                team,
                origin: Vec3::new(x as f32, y as f32, z as f32),
                yaw,
                data,
            });
        }
    }
    out
}

/// `tinfo` (`CG_ParseTeamInfo`). ET:Legacy sends `tinfo <n> (client x y z health powerups
/// ping)*`; vanilla `etmain` (`g_team.c`, `NUMARGS 5`) sends `tinfo <n> (client x y health
/// powerups)*`, so its entries have `z = 0` and `ping = 0` (the caller keeps the scoreboard
/// ping). Parsing stops at the first out-of-range client, like the reference.
#[must_use]
pub fn parse_team_info(args: &CmdArgs, legacy: bool) -> Vec<TeamInfoEntry> {
    let n = c_atoi(args.argv(1));
    if !(0..i32::from(MAX_CLIENTS)).contains(&n) {
        return Vec::new();
    }
    let stride = if legacy { 7 } else { 5 };
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..n as usize {
        let v = |k: usize| c_atoi(args.argv(i * stride + 2 + k));
        let client_num = v(0);
        if !(0..i32::from(MAX_CLIENTS)).contains(&client_num) {
            break;
        }
        out.push(if legacy {
            TeamInfoEntry {
                client_num,
                location: Vec3::new(v(1) as f32, v(2) as f32, v(3) as f32),
                health: v(4),
                powerups: v(5),
                ping: v(6),
            }
        } else {
            TeamInfoEntry {
                client_num,
                location: Vec3::new(v(1) as f32, v(2) as f32, 0.0),
                health: v(3),
                powerups: v(4),
                ping: 0,
            }
        });
    }
    out
}

/// `CG_VoiceChat` for `vchat` / `vtchat` / `vbchat` (`mode` must not be
/// [`VoiceChatMode::Hq`]).
///
/// * ET:Legacy: `cmd voiceOnly client id [x y z] random vsayNum "custom"`;
/// * vanilla `etmain` (`G_VoiceTo`): `cmd voiceOnly client color id [x y z]`, the variant being
///   picked client-side (`rand() % numSounds`); `random` (`0.0..1.0`) stands in for that.
///
/// `custom_message` is returned raw (not unescaped).
#[must_use]
pub fn parse_voice_chat(
    args: &CmdArgs,
    mode: VoiceChatMode,
    legacy: bool,
    random: f32,
) -> CGameVoiceChat {
    let id_arg = if legacy { 3 } else { 4 };
    let origin = (mode != VoiceChatMode::All).then(|| {
        let v = |i: usize| c_atoi(args.argv(id_arg + i)) as f32;
        Vec3::new(v(1), v(2), v(3))
    });
    let mut chat = CGameVoiceChat {
        mode,
        client_num: c_atoi(args.argv(2)),
        voice_id: args.argv(id_arg).to_owned(),
        voice_only: c_atoi(args.argv(1)) != 0,
        origin,
        random,
        vsay_num: -1,
        custom_message: String::new(),
    };
    if legacy {
        let skip = if origin.is_some() { 3 } else { 0 };
        chat.random = c_atof(args.argv(4 + skip));
        chat.vsay_num = c_atoi(args.argv(5 + skip));
        args.argv(6 + skip).clone_into(&mut chat.custom_message);
    }
    chat
}

/// Sender context of a `tchat` line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TeamChatArgs {
    /// Sending client (`argv 2`).
    pub client_num: i32,
    /// Sender origin for the location string (`None` on vanilla, whose text already carries
    /// the location).
    pub origin: Option<Vec3>,
    /// The text has `[lon]` / `[lof]` markers to strip ([`strip_localization_markers`]).
    pub localize: bool,
}

/// `tchat` argument layouts, told apart by argument count:
///
/// * ET:Legacy 2.84+: `tchat "^Cmsg" client x y z` (6 args);
/// * ET:Legacy 2.83.x: `tchat "^Cmsg" client localize x y z` (7 args, origin in argv 4-6);
/// * vanilla `etmain`: `tchat "[lof](name^7) (loc): ^Cmsg" client localize` (4 args).
#[must_use]
pub fn parse_team_chat(args: &CmdArgs) -> TeamChatArgs {
    let v = |i: usize| c_atoi(args.argv(i)) as f32;
    let (origin, localize) = match args.argc() {
        argc if argc >= 7 => (Some(Vec3::new(v(4), v(5), v(6))), c_atoi(args.argv(3)) != 0),
        6 => (Some(Vec3::new(v(3), v(4), v(5))), false),
        _ => (None, c_atoi(args.argv(3)) != 0),
    };
    TeamChatArgs {
        client_num: c_atoi(args.argv(2)),
        origin,
        localize,
    }
}

/// Whether a `chat "text" client [localize]` line asks for [`strip_localization_markers`]
/// (vanilla and ET:Legacy 2.83 send the flag in argv 3; 2.84+ send no flag).
#[must_use]
pub fn chat_localized(args: &CmdArgs) -> bool {
    c_atoi(args.argv(3)) != 0
}

/// `CG_LocalizeServerCommand`: remove the `[lon]` / `[lof]` (localize on / off) markers servers
/// embed in `print`, `cpm`, `cp` and localized `chat` / `tchat` text. etgold does not translate,
/// so every segment is kept verbatim (vanilla behaviour; ET:Legacy additionally drops text
/// before the first marker, which its own server never sends).
#[must_use]
pub fn strip_localization_markers(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find('[') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        if tail.starts_with("[lon]") || tail.starts_with("[lof]") {
            rest = &tail[5..];
        } else {
            out.push('[');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

/// C `atoi`: optional leading whitespace and sign, then decimal digits; `0` if none.
#[must_use]
pub fn c_atoi(s: &str) -> i32 {
    let s = s.trim_start();
    let (neg, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let mut v: i32 = 0;
    for b in digits.bytes().take_while(u8::is_ascii_digit) {
        v = v.wrapping_mul(10).wrapping_add(i32::from(b - b'0'));
    }
    if neg { v.wrapping_neg() } else { v }
}

/// C `atof` prefix parse (`Q_atof`): longest leading float, `0.0` if none.
#[must_use]
pub fn c_atof(s: &str) -> f32 {
    let s = s.trim_start();
    let end = s
        .char_indices()
        .take_while(|&(i, c)| c.is_ascii_digit() || c == '.' || ((c == '-' || c == '+') && i == 0))
        .map(|(i, c)| i + c.len_utf8())
        .last()
        .unwrap_or(0);
    (1..=end)
        .rev()
        .find_map(|e| s[..e].parse::<f32>().ok())
        .unwrap_or(0.0)
}

/// Semantic update emitted by [`ConfigstringDecoder::decode`].
#[derive(Debug, Clone, PartialEq)]
pub enum DecodedConfigstring {
    /// `CS_SERVERINFO` (`0`) parsed.
    ServerInfo(InfoString),
    /// `CS_SYSTEMINFO` (`1`) parsed.
    SystemInfo(InfoString),
    /// `CS_MESSAGE` (`3`).
    MapMessage(String),
    /// `CS_WARMUP` (`5`).
    WarmupEndTime(i32),
    /// `CS_VOTE_TIME` (`6`).
    VoteTime(i32),
    /// `CS_VOTE_STRING` (`7`).
    VoteString(String),
    /// `CS_VOTE_YES` (`8`).
    VoteYes(i32),
    /// `CS_VOTE_NO` (`9`).
    VoteNo(i32),
    /// `CS_GAME_VERSION` (`10`).
    GameVersion(String),
    /// `CS_LEVEL_START_TIME` (`11`).
    LevelStartTime(i32),
    /// `CS_INTERMISSION` (`12`).
    Intermission(bool),
    /// `CS_MULTI_INFO` (`13`).
    MultiInfo {
        /// Defending team.
        defender: Team,
        /// Number of map objectives.
        num_objectives: u8,
    },
    /// `CS_MULTI_MAPWINNER` (`14`).
    MapWinner(Option<Team>),
    /// `CS_WOLFINFO` (`21`).
    WolfInfo {
        /// Match game state.
        game_state: GameStateKind,
        /// Axis reinforcement offset in ms (if present).
        axis_offset_ms: Option<i32>,
        /// Allies reinforcement offset in ms (if present).
        allies_offset_ms: Option<i32>,
    },
    /// `CS_MAIN_AXIS_OBJECTIVE` (`25`).
    MainAxisObjective(u8),
    /// `CS_MAIN_ALLIES_OBJECTIVE` (`26`).
    MainAlliesObjective(u8),
    /// `CS_MODELS + offset`.
    Model {
        /// Zero-based model index (`0..255`).
        index: usize,
        /// VFS model path.
        path: String,
    },
    /// `CS_SOUNDS + offset`.
    Sound {
        /// Zero-based sound index (`0..255`).
        index: usize,
        /// VFS sound path.
        path: String,
    },
    /// `CS_PLAYERS + client_num`.
    Player {
        /// Client slot (`0..63`).
        client_num: i32,
        /// Decoded player metadata (`None` if disconnected / cleared).
        info: Option<PlayerInfo>,
    },
    /// `CS_MULTI_SPAWNTARGETS + offset`.
    SpawnTarget {
        /// Zero-based spawn slot (`0..15`).
        index: u8,
        /// Decoded spawnpoint (`None` if cleared).
        spawn: Option<SpawnPointInfo>,
    },
    /// `CS_OID_TRIGGERS + offset`.
    OidTrigger {
        /// Objective index (`0..17`).
        index: u8,
        /// Objective display name (`""` if cleared).
        name: String,
    },
    /// `CS_OID_DATA + offset`.
    OidData {
        /// Objective index (`0..17`).
        index: u8,
        /// Controlling team.
        owner: Team,
        /// World origin (Z-up).
        origin: Vec3,
        /// Objective state.
        state: ObjectiveState,
        /// Constructible stage.
        stage: u8,
    },
    /// `CS_SHADERS + offset`: game shader name table used by `CS_SHADERSTATE`.
    Shader {
        /// Zero-based shader index (`0..31`).
        index: usize,
        /// Shader name.
        name: String,
    },
    /// `CS_SHADERSTATE` raw remap list (see [`parse_shader_state`]).
    ShaderState(String),
    /// `CS_TEAMRESTRICTIONS`.
    TeamRestrictions(TeamRestrictions),
    /// `CS_UPGRADERANGE`.
    UpgradeRange(SkillLevelTable),
    /// `CS_CONFIGNAME` (server config / competition settings name).
    ConfigName(String),
    /// `CS_VERSIONINFO` (server version string for demo compatibility).
    VersionInfo(String),
    /// `CS_CHARGETIMES` (`CG_ChargeTimesChanged`): per-team class charge times, `[Axis, Allies]`
    /// (`x0..x4` / `a0..a4`).
    ChargeTimes([ClassChargeConfig; 2]),
    /// `CS_TAGCONNECTS + offset` (`CG_ParseTagConnect`): `entity_num` is attached to
    /// `tag_name` of `tag_parent` (map script `attachtotag`, a player on a tank).
    TagConnect {
        /// Attached entity.
        entity_num: i32,
        /// Parent entity (`cg_entities[entNum].tagParent`).
        tag_parent: i32,
        /// Parent model tag (`cg_entities[entNum].tagName`, e.g. `tag_turret`).
        tag_name: String,
    },
    /// `CS_SCREENFADE` (`CG_ParseScreenFade`): fade the screen to `alpha` black.
    ScreenFade(ScreenFade),
    /// `CS_TARGETEFFECT`: shader (`textures/<name>`) for `EV_EFFECT` rubble; empty for none.
    TargetEffect(String),
    /// `CS_DLIGHTS + slot` (`CG_SetupDlightstyles`): a scripted dlight's light style (`None`
    /// when the slot is empty).
    Dlight {
        /// Slot (`0..MAX_DLIGHT_CONFIGSTRINGS`; the reference reads `1..` up to the first empty).
        slot: u16,
        /// Decoded style.
        style: Option<DlightStyle>,
    },
    /// `CS_FIRETEAMS + offset`.
    Fireteam {
        /// Fireteam slot (`0..11`).
        id: u8,
        /// Decoded fireteam (`None` if disbanded).
        fireteam: Option<FireteamInfo>,
    },
    /// Unhandled or informational configstring index.
    Other {
        /// Raw configstring index.
        index: u16,
        /// Raw string value.
        value: String,
    },
}

/// `CG_ChargeTimesChanged`: `[Axis, Allies]` charge times (soldier, medic, engineer, field ops,
/// covert ops; `Q_atoi("")` is `0`). ET:Legacy sends `x0..x4` / `a0..a4`; vanilla `etmain`
/// (`g_main.c`) sends `axs_sld`, `axs_mdc`, `axs_eng`, `axs_lnt`, `axs_cvo` and the `ald_*`
/// equivalents. The key sets are disjoint, so the dialect is detected from the string.
#[must_use]
pub fn parse_charge_times(value: &str) -> [ClassChargeConfig; 2] {
    let info = InfoString::parse(value);
    let ms = |key: &str| c_atoi(info.get(key).unwrap_or(""));
    if info.get("axs_sld").is_some() || info.get("ald_sld").is_some() {
        return ["axs", "ald"].map(|team| ClassChargeConfig {
            soldier_ms: ms(&format!("{team}_sld")),
            medic_ms: ms(&format!("{team}_mdc")),
            engineer_ms: ms(&format!("{team}_eng")),
            fieldops_ms: ms(&format!("{team}_lnt")),
            covertops_ms: ms(&format!("{team}_cvo")),
        });
    }
    ['x', 'a'].map(|team| ClassChargeConfig {
        soldier_ms: ms(&format!("{team}0")),
        medic_ms: ms(&format!("{team}1")),
        engineer_ms: ms(&format!("{team}2")),
        fieldops_ms: ms(&format!("{team}3")),
        covertops_ms: ms(&format!("{team}4")),
    })
}

/// `MAX_REINFSEEDS`.
pub const MAX_REINFSEEDS: usize = 8;
/// `REINF_BLUEDELT`: Allies seed-index shift in the first `CS_REINFSEEDS` token.
pub const REINF_BLUEDELT: u32 = 3;
/// `REINF_REDDELT`: Axis seed-index shift in the second `CS_REINFSEEDS` token.
pub const REINF_REDDELT: u32 = 2;
/// `aReinfSeeds` (`bg_misc.c`, identical in vanilla and ET:Legacy).
pub const REINF_SEEDS: [i32; MAX_REINFSEEDS] = [11, 3, 13, 7, 2, 5, 1, 17];

/// `CG_ParseReinforcementTimes`: decode `CS_REINFSEEDS`
/// (`"<allies idx << 3 | junk> <axis idx << 2 | junk> <8 seeded values>"`, `G_loadMatchGame`)
/// into the `[Axis, Allies]` wave offsets in ms (`cgs.aReinfOffset[team]`). A team stays `None`
/// when the string ends before its value (the reference then keeps the previous offset).
#[must_use]
pub fn parse_reinforcement_seeds(value: &str) -> [Option<i32>; 2] {
    let tokens: Vec<&str> = value.split(' ').collect();
    let allies_index = c_atoi(tokens[0]) >> REINF_BLUEDELT;
    let Some(axis_token) = tokens.get(1) else {
        return [None, None];
    };
    let axis_index = c_atoi(axis_token) / (1 << REINF_REDDELT);
    let offset = |index: i32| {
        let j = usize::try_from(index)
            .ok()
            .filter(|&j| j < MAX_REINFSEEDS)?;
        let raw = tokens.get(2 + j)?;
        Some(c_atoi(raw) / REINF_SEEDS[j] * 1000)
    };
    // Axis is decoded first; a truncated string aborts before Allies.
    match offset(axis_index) {
        None if tokens.len() < 2 + MAX_REINFSEEDS => [None, None],
        axis => [axis, offset(allies_index)],
    }
}

impl MatchInfo {
    /// Apply a `CS_REINFSEEDS` string ([`parse_reinforcement_seeds`]) to the per-team wave
    /// offsets used by [`Self::axis_respawn_remaining_ms`] / [`Self::allies_respawn_remaining_ms`].
    pub fn apply_reinforcement_seeds(&mut self, value: &str) {
        let [axis, allies] = parse_reinforcement_seeds(value);
        if let Some(ms) = axis {
            self.axis_reinforce_offset_ms = ms;
        }
        if let Some(ms) = allies {
            self.allies_reinforce_offset_ms = ms;
        }
    }
}

/// `CG_ParseTagConnect`: `"entNum tagParent tagName"` → `(entNum, tagParent, tagName)`;
/// empty or out-of-range strings are ignored (the reference errors out), a missing tag name
/// reads as empty (`trap_R_LerpTag` then finds no tag and uses the parent's origin).
#[must_use]
pub fn parse_tag_connect(value: &str) -> Option<(i32, i32, String)> {
    let mut tokens = value.split_whitespace();
    let entity_num = tokens.next()?.parse::<i32>().ok()?;
    let tag_parent = tokens.next()?.parse::<i32>().ok()?;
    let tag_name = tokens.next().unwrap_or_default();
    let valid = |n: i32| (0..MAX_GENTITIES).contains(&n);
    if valid(entity_num) && valid(tag_parent) {
        Some((entity_num, tag_parent, tag_name.to_owned()))
    } else {
        None
    }
}

/// `MAX_GENTITIES`.
const MAX_GENTITIES: i32 = 1024;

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

/// `CS_SCREENFADE`: `"alpha startTime duration"` (`cgs.fadeAlpha`, `cgs.fadeStartTime`,
/// `cgs.fadeDuration`); the fade colour is always black.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ScreenFade {
    /// Target alpha `0.0..=1.0` (`Q_atof`).
    pub alpha: f32,
    /// Server time the fade starts (ms).
    pub start_time: i32,
    /// Fade duration (ms).
    pub duration: i32,
}

impl ScreenFade {
    /// `CG_ParseScreenFade` (`COM_Parse` tokens; missing tokens read as `0`).
    #[must_use]
    pub fn parse(value: &str) -> Self {
        let mut tokens = value.split_whitespace();
        let alpha = c_atof(tokens.next().unwrap_or_default());
        let mut int = || {
            tokens
                .next()
                .and_then(|t| t.parse::<i32>().ok())
                .unwrap_or(0)
        };
        let start_time = int();
        let duration = int();
        Self {
            alpha,
            start_time,
            duration,
        }
    }
}

/// One `CS_DLIGHTS` light style: `"entNum styleString offset soundId attenuation"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DlightStyle {
    /// Entity carrying the light (`cg_entities[entnum].dl_stylestring`).
    pub entity_num: i32,
    /// Style characters (`'a'` dark .. `'z'` bright, one per 100 ms), already shifted by the
    /// attenuation and clamped to `a..=z`.
    pub style: String,
    /// Starting frame in the style string (`dl_frame`).
    pub offset: i32,
    /// `CS_SOUNDS` index played as the style wraps (`dl_sound`, `0` = none).
    pub sound: i32,
    /// Attenuation / amplification added to every style character (`dl_atten`).
    pub atten: i32,
}

impl DlightStyle {
    /// Parse one `CS_DLIGHTS` string (`CG_SetupDlightstyles`); `None` when empty or the entity
    /// number is out of range.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        let mut tokens = value.split_whitespace();
        let entity_num = tokens.next()?.parse::<i32>().ok()?;
        if !(0..MAX_GENTITIES).contains(&entity_num) {
            return None;
        }
        let raw = tokens.next().unwrap_or_default();
        let mut int = || {
            tokens
                .next()
                .and_then(|t| t.parse::<i32>().ok())
                .unwrap_or(0)
        };
        let offset = int();
        let sound = int();
        let atten = int();
        let style = raw
            .bytes()
            .map(|c| (i32::from(c) + atten).clamp(i32::from(b'a'), i32::from(b'z')) as u8)
            .map(char::from)
            .collect();
        Some(Self {
            entity_num,
            style,
            offset,
            sound,
            atten,
        })
    }
}

/// `MAX_MAPS_PER_CAMPAIGN` (`bg_public.h`).
pub const MAX_MAPS_PER_CAMPAIGN: usize = 10;
/// `MAX_OBJECTIVES` (`bg_public.h`): `CS_MULTI_OBJECTIVE` keys `x1..x8` / `a1..a8`.
pub const MAX_OBJECTIVES: usize = 8;

/// One `CS_MULTI_OBJECTIVE` entry (`G_ScriptAction_ObjectiveStatus`: `0` default, `1`
/// complete, `2` failed).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ObjectiveStatus {
    /// Not yet resolved (`0`, or the key is absent).
    #[default]
    Default,
    /// Objective accomplished (`1`).
    Complete,
    /// Objective failed (`2`).
    Failed,
}

impl ObjectiveStatus {
    /// `Q_atoi(Info_ValueForKey(cs, "x<N>"))` → status.
    #[must_use]
    pub fn from_i32(v: i32) -> Self {
        match v {
            1 => Self::Complete,
            2 => Self::Failed,
            _ => Self::Default,
        }
    }
}

/// `CS_MULTI_OBJECTIVE` (`15`): per-team limbo objective status (`x<N>` Axis, `a<N>` Allies,
/// `N = 1..=MAX_OBJECTIVES`; `cg_limbopanel.c` / `cg_info.c`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultiObjectiveStatus {
    /// Axis objective status, objective `N` at index `N - 1`.
    pub axis: [ObjectiveStatus; MAX_OBJECTIVES],
    /// Allied objective status.
    pub allies: [ObjectiveStatus; MAX_OBJECTIVES],
}

impl MultiObjectiveStatus {
    /// Decode the `CS_MULTI_OBJECTIVE` info string.
    #[must_use]
    pub fn parse(value: &str) -> Self {
        let info = InfoString::parse(value);
        let read = |prefix: char| {
            std::array::from_fn(|i| {
                ObjectiveStatus::from_i32(c_atoi(
                    info.get(&format!("{prefix}{}", i + 1)).unwrap_or(""),
                ))
            })
        };
        Self {
            axis: read('x'),
            allies: read('a'),
        }
    }

    /// Status of 0-based objective `index` for `team` (`Default` for spectators / out of range).
    #[must_use]
    pub fn status(&self, team: Team, index: usize) -> ObjectiveStatus {
        let table = match team {
            Team::Axis => &self.axis,
            Team::Allies => &self.allies,
            Team::Spectator | Team::Free => return ObjectiveStatus::Default,
        };
        table.get(index).copied().unwrap_or_default()
    }
}

/// Full `CS_OID_DATA` entry (`oidInfo_t`, `CG_ParseOIDInfo`). Absent keys keep the reference's
/// memset defaults (`0`, empty name, no custom image).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OidInfo {
    /// `e`: entity number of the objective's target (`entityNum`).
    pub entity_num: i32,
    /// `o`: objective flags (`objflags`, e.g. `CONSTRUCTIBLE_*` / `OBJECTIVE_*` bits).
    pub objflags: i32,
    /// `s`: `trigger_objective_info` spawnflags.
    pub spawnflags: i32,
    /// `cix`: `CS_SHADERS` index of the Axis custom command-map icon.
    pub custom_image_axis: Option<i32>,
    /// `cia`: `CS_SHADERS` index of the Allied custom command-map icon.
    pub custom_image_allies: Option<i32>,
    /// `n`: display name (`track`).
    pub name: String,
    /// `x` / `y` / `z` origin (integer `Q_atoi` units, Z-up).
    pub origin: Vec3,
}

impl OidInfo {
    /// Decode a `CS_OID_DATA + i` string; `None` when cleared (`!info || !*info`).
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        if value.is_empty() {
            return None;
        }
        let info = InfoString::parse(value);
        let int = |key: &str| info.get(key).filter(|v| !v.is_empty()).map(c_atoi);
        Some(Self {
            entity_num: int("e").unwrap_or(0),
            objflags: int("o").unwrap_or(0),
            spawnflags: int("s").unwrap_or(0),
            custom_image_axis: int("cix"),
            custom_image_allies: int("cia"),
            name: info.get("n").unwrap_or("").to_owned(),
            origin: Vec3::new(
                int("x").unwrap_or(0) as f32,
                int("y").unwrap_or(0) as f32,
                int("z").unwrap_or(0) as f32,
            ),
        })
    }

    /// Returns `true` when this objective has been marked destroyed (`OID_OBJECTIVE_DESTROYED`).
    #[must_use]
    pub const fn is_destroyed(&self) -> bool {
        self.spawnflags & OID_OBJECTIVE_DESTROYED != 0
    }

    /// Returns `true` when this objective tracks a tank or escort vehicle (`OID_TANK`).
    #[must_use]
    pub const fn is_tank(&self) -> bool {
        self.spawnflags & OID_TANK != 0
    }

    /// Returns `true` when flagged as a mission objective (`OID_IS_OBJECTIVE`).
    #[must_use]
    pub const fn is_mission_objective(&self) -> bool {
        self.spawnflags & OID_IS_OBJECTIVE != 0
    }

    /// Returns `true` when this trigger marks a health/ammo cabinet (`OID_IS_HEALTHAMMOCABINET`).
    #[must_use]
    pub const fn is_cabinet(&self) -> bool {
        self.spawnflags & OID_IS_HEALTHAMMOCABINET != 0
    }

    /// Returns `true` when this trigger marks a command post (`OID_IS_COMMANDPOST`).
    #[must_use]
    pub const fn is_command_post(&self) -> bool {
        self.spawnflags & OID_IS_COMMANDPOST != 0
    }

    /// Returns `true` when `objflags` includes the bit for 1-based limbo objective `objective_num`
    /// (`1..=31`).
    #[must_use]
    pub const fn matches_objective_bit(&self, objective_num: u8) -> bool {
        if objective_num == 0 || objective_num > 31 {
            return false;
        }
        (self.objflags & (1_i32 << (objective_num - 1))) != 0
    }
}

/// Per-team campaign XP table `[map][skill]` (`cgs.tdbAxisMapsXP` / `tdbAlliedMapsXP`).
pub type CampaignMapsXp = [[i32; SK_NUM_SKILLS]; MAX_MAPS_PER_CAMPAIGN];

/// `CG_ParseTeamXPs`: whitespace tokens, map-major (`SK_NUM_SKILLS` values per map), stopping at
/// the first missing token.
#[must_use]
pub fn parse_team_maps_xp(value: &str) -> CampaignMapsXp {
    let mut table = [[0; SK_NUM_SKILLS]; MAX_MAPS_PER_CAMPAIGN];
    let mut tokens = value.split_ascii_whitespace();
    for map in &mut table {
        for skill in map.iter_mut() {
            let Some(token) = tokens.next() else {
                return table;
            };
            *skill = c_atoi(token);
        }
    }
    table
}

/// `"<entnum>\<description>"` info strings (`CS_SCRIPT_MOVER_NAMES` / `CS_CONSTRUCTION_NAMES`)
/// keyed by entity number.
#[must_use]
pub fn parse_entity_names(value: &str) -> BTreeMap<i32, String> {
    InfoString::parse(value)
        .iter()
        .filter_map(|(k, v)| Some((k.trim().parse::<i32>().ok()?, v.to_owned())))
        .collect()
}

/// Configstrings that [`ConfigstringDecoder::decode`] still reports as
/// [`DecodedConfigstring::Other`] (or, for `CS_OID_DATA`, only partially), decoded in full by
/// [`ConfigstringDecoder::decode_extended`].
#[derive(Debug, Clone, PartialEq)]
pub enum ExtendedConfigstring {
    /// `CS_MULTI_OBJECTIVE` (`15`).
    MultiObjective(MultiObjectiveStatus),
    /// `CS_ROUNDSCORES1` (Axis) / `CS_ROUNDSCORES2` (Allies): bitmask of campaign maps won
    /// (`g_axiswins` / `g_alliedwins`, bit `i` = map `i`; `cg.teamWonRounds`).
    RoundScores {
        /// Team the mask belongs to.
        team: Team,
        /// Won-maps bitmask.
        won_maps: i32,
    },
    /// `CS_SCRIPT_MOVER_NAMES` (`28`): `script_mover` `description` by entity number.
    ScriptMoverNames(BTreeMap<i32, String>),
    /// `CS_CONSTRUCTION_NAMES` (`29`): constructible marker `description` by entity number.
    ConstructionNames(BTreeMap<i32, String>),
    /// `CS_AXIS_MAPS_XP` / `CS_ALLIED_MAPS_XP` (`34` / `35`).
    TeamMapsXp {
        /// Team the table belongs to.
        team: Team,
        /// `[map][skill]` XP.
        xp: Box<CampaignMapsXp>,
    },
    /// `CS_INTERMISSION_START_TIME` (`36`): server time intermission began
    /// (`cgs.intermissionStartTime`).
    IntermissionStartTime(i32),
    /// `CS_FILTERCAMS` (`39`): `g_filtercams` (`cg.filtercams`).
    FilterCams(bool),
    /// `CS_CUSTMOTD + line` (`905..911`): `server_motd0..5`.
    CustomMotd {
        /// Line (`0..MAX_MOTDLINES`).
        line: u8,
        /// Line text (empty when unset).
        text: String,
    },
    /// `CS_OID_DATA + index`: full `oidInfo_t` (`None` when cleared).
    OidData {
        /// Objective index (`0..MAX_OID_TRIGGERS`).
        index: u8,
        /// Decoded entry.
        info: Option<OidInfo>,
    },
}

/// Objective / campaign / name-table configstring state kept beside
/// [`crate::state::CGameState`] (applied via [`Self::apply_configstring`] for every
/// configstring).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ObjectiveConfigState {
    /// `CS_MULTI_OBJECTIVE`.
    pub multi_objective: MultiObjectiveStatus,
    /// `[Axis, Allies]` won-campaign-maps bitmasks (`CS_ROUNDSCORES1` / `2`).
    pub won_maps: [i32; 2],
    /// `CS_SCRIPT_MOVER_NAMES`.
    pub script_mover_names: BTreeMap<i32, String>,
    /// `CS_CONSTRUCTION_NAMES`.
    pub construction_names: BTreeMap<i32, String>,
    /// `CS_AXIS_MAPS_XP`.
    pub axis_maps_xp: CampaignMapsXp,
    /// `CS_ALLIED_MAPS_XP`.
    pub allied_maps_xp: CampaignMapsXp,
    /// `CS_INTERMISSION_START_TIME` (`0` when unset).
    pub intermission_start_time_ms: i32,
    /// `CS_FILTERCAMS`.
    pub filter_cams: bool,
    /// `CS_CUSTMOTD + 0..6`.
    pub custom_motd: [String; MAX_MOTDLINES as usize],
    /// Full `CS_OID_DATA` entries by objective index.
    pub oid_info: BTreeMap<u8, OidInfo>,
}

impl ObjectiveConfigState {
    /// Decode and apply `(index, value)`; returns `true` when the index is one of
    /// [`ExtendedConfigstring`]'s.
    pub fn apply_configstring(&mut self, index: u16, value: &str) -> bool {
        let Some(decoded) = ConfigstringDecoder::decode_extended(index, value) else {
            return false;
        };
        match decoded {
            ExtendedConfigstring::MultiObjective(status) => self.multi_objective = status,
            ExtendedConfigstring::RoundScores { team, won_maps } => {
                self.won_maps[usize::from(team == Team::Allies)] = won_maps;
            }
            ExtendedConfigstring::ScriptMoverNames(names) => self.script_mover_names = names,
            ExtendedConfigstring::ConstructionNames(names) => self.construction_names = names,
            ExtendedConfigstring::TeamMapsXp { team, xp } => match team {
                Team::Allies => self.allied_maps_xp = *xp,
                _ => self.axis_maps_xp = *xp,
            },
            ExtendedConfigstring::IntermissionStartTime(t) => self.intermission_start_time_ms = t,
            ExtendedConfigstring::FilterCams(on) => self.filter_cams = on,
            ExtendedConfigstring::CustomMotd { line, text } => {
                if let Some(slot) = self.custom_motd.get_mut(usize::from(line)) {
                    *slot = text;
                }
            }
            ExtendedConfigstring::OidData { index, info } => match info {
                Some(info) => {
                    self.oid_info.insert(index, info);
                }
                None => {
                    self.oid_info.remove(&index);
                }
            },
        }
        true
    }

    /// Display name of a `script_mover` / constructible marker under the crosshair
    /// (`CG_DrawCrosshairNames`): movers first, then construction names.
    #[must_use]
    pub fn entity_display_name(&self, entity_num: i32) -> Option<&str> {
        self.script_mover_names
            .get(&entity_num)
            .or_else(|| self.construction_names.get(&entity_num))
            .map(String::as_str)
    }

    /// Winner of campaign map `map` (`cg_debriefing.c`: Axis bit checked first).
    #[must_use]
    pub fn campaign_map_winner(&self, map: usize) -> Option<Team> {
        let bit = 1_i32.checked_shl(u32::try_from(map).ok()?)?;
        if self.won_maps[0] & bit != 0 {
            Some(Team::Axis)
        } else if self.won_maps[1] & bit != 0 {
            Some(Team::Allies)
        } else {
            None
        }
    }

    /// Campaign maps won by `[Axis, Allies]` over the first `map_count` maps.
    #[must_use]
    pub fn campaign_wins(&self, map_count: usize) -> [usize; 2] {
        (0..map_count.min(MAX_MAPS_PER_CAMPAIGN)).fold([0, 0], |mut acc, map| {
            match self.campaign_map_winner(map) {
                Some(Team::Axis) => acc[0] += 1,
                Some(Team::Allies) => acc[1] += 1,
                _ => {}
            }
            acc
        })
    }

    /// Total campaign XP per skill for `team` (summed over maps).
    #[must_use]
    pub fn team_campaign_xp(&self, team: Team) -> [i32; SK_NUM_SKILLS] {
        let table = match team {
            Team::Allies => &self.allied_maps_xp,
            _ => &self.axis_maps_xp,
        };
        let mut total = [0_i32; SK_NUM_SKILLS];
        for map in table {
            for (sum, xp) in total.iter_mut().zip(map) {
                *sum = sum.saturating_add(*xp);
            }
        }
        total
    }

    /// Custom MOTD lines up to the first empty one (`CG_createMOTDWindow`).
    pub fn motd_lines(&self) -> impl Iterator<Item = &str> {
        self.custom_motd
            .iter()
            .map(String::as_str)
            .take_while(|line| !line.is_empty())
    }
}

/// Stateless decoder translating raw Protocol 84 `(index, value)` configstrings into typed
/// [`DecodedConfigstring`] updates.
pub struct ConfigstringDecoder;

impl ConfigstringDecoder {
    /// Decode the objective / campaign / name-table configstrings of [`ExtendedConfigstring`]
    /// (`None` for every other index).
    #[must_use]
    pub fn decode_extended(index: u16, value: &str) -> Option<ExtendedConfigstring> {
        Some(match index {
            CS_MULTI_OBJECTIVE => {
                ExtendedConfigstring::MultiObjective(MultiObjectiveStatus::parse(value))
            }
            CS_ROUNDSCORES1 | CS_ROUNDSCORES2 => ExtendedConfigstring::RoundScores {
                team: if index == CS_ROUNDSCORES1 {
                    Team::Axis
                } else {
                    Team::Allies
                },
                won_maps: c_atoi(value),
            },
            CS_SCRIPT_MOVER_NAMES => {
                ExtendedConfigstring::ScriptMoverNames(parse_entity_names(value))
            }
            CS_CONSTRUCTION_NAMES => {
                ExtendedConfigstring::ConstructionNames(parse_entity_names(value))
            }
            CS_AXIS_MAPS_XP | CS_ALLIED_MAPS_XP => ExtendedConfigstring::TeamMapsXp {
                team: if index == CS_AXIS_MAPS_XP {
                    Team::Axis
                } else {
                    Team::Allies
                },
                xp: Box::new(parse_team_maps_xp(value)),
            },
            CS_INTERMISSION_START_TIME => {
                ExtendedConfigstring::IntermissionStartTime(c_atoi(value))
            }
            CS_FILTERCAMS => ExtendedConfigstring::FilterCams(c_atoi(value) != 0),
            i if (CS_CUSTMOTD..(CS_CUSTMOTD + MAX_MOTDLINES)).contains(&i) => {
                ExtendedConfigstring::CustomMotd {
                    line: (i - CS_CUSTMOTD) as u8,
                    text: value.to_owned(),
                }
            }
            i if (CS_OID_DATA..(CS_OID_DATA + MAX_OID_TRIGGERS)).contains(&i) => {
                ExtendedConfigstring::OidData {
                    index: (i - CS_OID_DATA) as u8,
                    info: OidInfo::parse(value),
                }
            }
            _ => return None,
        })
    }

    /// Decode a single configstring entry `(index, value)`.
    #[must_use]
    pub fn decode(index: u16, value: &str) -> DecodedConfigstring {
        match index {
            CS_SERVERINFO => DecodedConfigstring::ServerInfo(InfoString::parse(value)),
            CS_SYSTEMINFO => DecodedConfigstring::SystemInfo(InfoString::parse(value)),
            CS_MESSAGE => DecodedConfigstring::MapMessage(value.to_owned()),
            CS_WARMUP => DecodedConfigstring::WarmupEndTime(value.trim().parse().unwrap_or(0)),
            CS_VOTE_TIME => DecodedConfigstring::VoteTime(value.trim().parse().unwrap_or(0)),
            CS_VOTE_STRING => DecodedConfigstring::VoteString(value.to_owned()),
            CS_VOTE_YES => DecodedConfigstring::VoteYes(value.trim().parse().unwrap_or(0)),
            CS_VOTE_NO => DecodedConfigstring::VoteNo(value.trim().parse().unwrap_or(0)),
            CS_GAME_VERSION => DecodedConfigstring::GameVersion(value.to_owned()),
            CS_LEVEL_START_TIME => {
                DecodedConfigstring::LevelStartTime(value.trim().parse().unwrap_or(0))
            }
            CS_INTERMISSION => {
                DecodedConfigstring::Intermission(value.trim().parse::<i32>().is_ok_and(|v| v != 0))
            }
            CS_MULTI_INFO => {
                let info = InfoString::parse(value);
                // 0 = Axis, 1 = Allies: ET:Legacy sends `d`, vanilla `etmain` `defender`.
                let defender = match info
                    .get("d")
                    .or_else(|| info.get("defender"))
                    .and_then(|v| v.parse::<i32>().ok())
                {
                    Some(1) => Team::Allies,
                    _ => Team::Axis,
                };
                let num_objectives = info
                    .get("numobjectives")
                    .or_else(|| info.get("o"))
                    .and_then(|v| v.parse::<u8>().ok())
                    .unwrap_or(0);
                DecodedConfigstring::MultiInfo {
                    defender,
                    num_objectives,
                }
            }
            CS_MULTI_MAPWINNER => {
                let info = InfoString::parse(value);
                // ET:Legacy sends `w`, vanilla `etmain` `winner` (`-1` = none yet).
                let winner = match info
                    .get("w")
                    .or_else(|| info.get("winner"))
                    .and_then(|v| v.parse::<i32>().ok())
                {
                    Some(0) => Some(Team::Axis),
                    Some(1) => Some(Team::Allies),
                    _ => None,
                };
                DecodedConfigstring::MapWinner(winner)
            }
            CS_WOLFINFO => {
                let info = InfoString::parse(value);
                let gs = info
                    .get("gamestate")
                    .and_then(|v| v.parse::<i32>().ok())
                    .map(GameStateKind::from_i32)
                    .unwrap_or(GameStateKind::Playing);
                // Neither server puts the wave offsets here; they come from `CS_REINFSEEDS`
                // ([`parse_reinforcement_seeds`]).
                DecodedConfigstring::WolfInfo {
                    game_state: gs,
                    axis_offset_ms: None,
                    allies_offset_ms: None,
                }
            }
            CS_MAIN_AXIS_OBJECTIVE => {
                DecodedConfigstring::MainAxisObjective(value.trim().parse().unwrap_or(0))
            }
            CS_SHADERSTATE => DecodedConfigstring::ShaderState(value.to_owned()),
            CS_TEAMRESTRICTIONS => {
                DecodedConfigstring::TeamRestrictions(TeamRestrictions::parse(value))
            }
            CS_UPGRADERANGE => DecodedConfigstring::UpgradeRange(parse_upgrade_range(value)),
            CS_CONFIGNAME => DecodedConfigstring::ConfigName(value.to_owned()),
            CS_VERSIONINFO => DecodedConfigstring::VersionInfo(value.to_owned()),
            CS_CHARGETIMES => DecodedConfigstring::ChargeTimes(parse_charge_times(value)),
            i if (CS_TAGCONNECTS..(CS_TAGCONNECTS + MAX_TAGCONNECTS)).contains(&i) => {
                match parse_tag_connect(value) {
                    Some((entity_num, tag_parent, tag_name)) => DecodedConfigstring::TagConnect {
                        entity_num,
                        tag_parent,
                        tag_name,
                    },
                    None => DecodedConfigstring::Other {
                        index: i,
                        value: value.to_owned(),
                    },
                }
            }
            CS_SCREENFADE => DecodedConfigstring::ScreenFade(ScreenFade::parse(value)),
            CS_TARGETEFFECT => DecodedConfigstring::TargetEffect(value.trim().to_owned()),
            i if (CS_DLIGHTS..(CS_DLIGHTS + MAX_DLIGHT_CONFIGSTRINGS)).contains(&i) => {
                DecodedConfigstring::Dlight {
                    slot: i - CS_DLIGHTS,
                    style: DlightStyle::parse(value),
                }
            }
            i if (CS_SHADERS..(CS_SHADERS + MAX_CS_SHADERS)).contains(&i) => {
                DecodedConfigstring::Shader {
                    index: usize::from(i - CS_SHADERS),
                    name: value.to_owned(),
                }
            }
            CS_MAIN_ALLIES_OBJECTIVE => {
                DecodedConfigstring::MainAlliesObjective(value.trim().parse().unwrap_or(0))
            }
            i if (CS_MODELS..(CS_MODELS + MAX_MODELS)).contains(&i) => DecodedConfigstring::Model {
                index: usize::from(i - CS_MODELS),
                path: value.to_owned(),
            },
            i if (CS_SOUNDS..(CS_SOUNDS + MAX_SOUNDS)).contains(&i) => DecodedConfigstring::Sound {
                index: usize::from(i - CS_SOUNDS),
                path: value.to_owned(),
            },
            i if (CS_PLAYERS..(CS_PLAYERS + MAX_CLIENTS)).contains(&i) => {
                let client_num = i32::from(i - CS_PLAYERS);
                DecodedConfigstring::Player {
                    client_num,
                    info: PlayerInfo::parse_configstring(client_num, value),
                }
            }
            i if (CS_MULTI_SPAWNTARGETS..(CS_MULTI_SPAWNTARGETS + MAX_MULTI_SPAWNTARGETS))
                .contains(&i) =>
            {
                let slot = (i - CS_MULTI_SPAWNTARGETS) as u8;
                // `CG_ParseSpawns`: the name is `s` (ET:Legacy) / `spawn_targ` (vanilla); `t` is
                // the team with bit `256` flagging a disabled spawn (`cg_commandmap.c`).
                let info = InfoString::parse(value);
                let spawn = info
                    .get("s")
                    .or_else(|| info.get("spawn_targ"))
                    .filter(|name| !name.is_empty())
                    .map(|name| {
                        let t = c_atoi(info.get("t").unwrap_or(""));
                        SpawnPointInfo {
                            index: slot + 1,
                            name: name.to_owned(),
                            team: Team::from_i32(t & 0xF),
                            active: t & SPAWN_DISABLED_FLAG == 0,
                            origin: parse_origin_fields(&info),
                        }
                    });
                DecodedConfigstring::SpawnTarget { index: slot, spawn }
            }
            i if (CS_OID_TRIGGERS..(CS_OID_TRIGGERS + MAX_OID_TRIGGERS)).contains(&i) => {
                DecodedConfigstring::OidTrigger {
                    index: (i - CS_OID_TRIGGERS) as u8,
                    name: value.to_owned(),
                }
            }
            i if (CS_OID_DATA..(CS_OID_DATA + MAX_OID_TRIGGERS)).contains(&i) => {
                // `CG_ParseOIDInfo`: `e`, `o`, `cix` / `cia`, `n`, `x` / `y` / `z` and the
                // `trigger_objective_info` spawnflags `s` (`AXIS_OBJECTIVE`, `ALLIED_OBJECTIVE`,
                // `OBJECTIVE_DESTROYED`); there is no stage key.
                let info = InfoString::parse(value);
                let spawnflags = c_atoi(info.get("s").unwrap_or(""));
                let owner = match spawnflags & (OID_AXIS_OBJECTIVE | OID_ALLIED_OBJECTIVE) {
                    OID_AXIS_OBJECTIVE => Team::Axis,
                    OID_ALLIED_OBJECTIVE => Team::Allies,
                    _ => Team::Free,
                };
                let state = if spawnflags & OID_OBJECTIVE_DESTROYED != 0 {
                    ObjectiveState::Destroyed
                } else {
                    ObjectiveState::Active
                };
                DecodedConfigstring::OidData {
                    index: (i - CS_OID_DATA) as u8,
                    owner,
                    origin: parse_origin_fields(&info).unwrap_or(Vec3::ZERO),
                    state,
                    stage: 0,
                }
            }
            i if (CS_FIRETEAMS..(CS_FIRETEAMS + MAX_FIRETEAMS)).contains(&i) => {
                let id = (i - CS_FIRETEAMS) as u8;
                DecodedConfigstring::Fireteam {
                    id,
                    fireteam: FireteamInfo::parse_configstring(id, value),
                }
            }
            _ => DecodedConfigstring::Other {
                index,
                value: value.to_owned(),
            },
        }
    }
}

fn parse_origin_fields(info: &InfoString) -> Option<Vec3> {
    let x = info.get("x").and_then(|v| v.parse::<f32>().ok())?;
    let y = info.get("y").and_then(|v| v.parse::<f32>().ok())?;
    let z = info
        .get("z")
        .and_then(|v| v.parse::<f32>().ok())
        .unwrap_or(0.0);
    Some(Vec3::new(x, y, z))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configstring_decoder_handles_players_objectives_votes_and_wolfinfo() {
        let player_cs =
            r"\n\^1Axis^7Medic\t\1\c\1\lc\1\w\3\lw\3\r\5\s\2141301\m\0010000\dn\AlliedGuy\dr\2";
        match ConfigstringDecoder::decode(CS_PLAYERS + 4, player_cs) {
            DecodedConfigstring::Player {
                client_num,
                info: Some(p),
            } => {
                assert_eq!(client_num, 4);
                assert_eq!(p.clean_name, "AxisMedic");
                assert_eq!(p.team, Team::Axis);
                assert_eq!(p.class, PlayerClass::Medic);
                assert_eq!(p.weapon, WeaponId::Mp40);
                assert_eq!(p.rank, 5);
                assert_eq!(p.active_class_skill_level(), 4);
                assert_eq!(p.disguised_name.as_deref(), Some("AlliedGuy"));
                assert_eq!(p.disguised_rank, 2);
            }
            other => panic!("unexpected decode: {other:?}"),
        }

        match ConfigstringDecoder::decode(CS_MULTI_INFO, r"\d\1\numobjectives\4") {
            DecodedConfigstring::MultiInfo {
                defender,
                num_objectives,
            } => {
                assert_eq!(defender, Team::Allies);
                assert_eq!(num_objectives, 4);
            }
            other => panic!("unexpected decode: {other:?}"),
        }

        match ConfigstringDecoder::decode(
            CS_WOLFINFO,
            r"\gamestate\0\g_axisReinforceOffset\5000\g_alliedReinforceOffset\2000",
        ) {
            DecodedConfigstring::WolfInfo {
                game_state,
                axis_offset_ms,
                allies_offset_ms,
            } => {
                assert_eq!(game_state, GameStateKind::Playing);
                // #238: wave offsets come from `CS_REINFSEEDS`, never `CS_WOLFINFO`.
                assert_eq!(axis_offset_ms, None);
                assert_eq!(allies_offset_ms, None);
            }
            other => panic!("unexpected decode: {other:?}"),
        }

        // `gamestate_t` (q_shared.h, vanilla 2.60b and ET:Legacy): intermission is 3, so the
        // HUD does not show "WARMUP" then and the debriefing opens.
        for (raw, want) in [
            (-1, GameStateKind::Playing), // GS_INITIALIZE
            (0, GameStateKind::Playing),
            (1, GameStateKind::WarmupCountdown),
            (2, GameStateKind::Warmup),
            (3, GameStateKind::Intermission),
            (4, GameStateKind::WaitingForPlayers),
            (5, GameStateKind::Reset),
        ] {
            assert_eq!(GameStateKind::from_i32(raw), want, "gamestate {raw}");
            match ConfigstringDecoder::decode(CS_WOLFINFO, &format!(r"\gamestate\{raw}")) {
                DecodedConfigstring::WolfInfo { game_state, .. } => {
                    assert_eq!(game_state, want, "CS_WOLFINFO gamestate {raw}");
                }
                other => panic!("unexpected decode: {other:?}"),
            }
        }

        match ConfigstringDecoder::decode(CS_OID_TRIGGERS + 2, "Old City Wall") {
            DecodedConfigstring::OidTrigger { index, name } => {
                assert_eq!(index, 2);
                assert_eq!(name, "Old City Wall");
            }
            other => panic!("unexpected decode: {other:?}"),
        }

        let match_info = MatchInfo {
            level_start_time_ms: 1000,
            time_limit_min: 10.0,
            axis_reinforce_interval_ms: 30_000,
            axis_reinforce_offset_ms: 0,
            ..MatchInfo::default()
        };
        assert_eq!(match_info.axis_respawn_remaining_ms(11_000), 20_000);
        assert_eq!(match_info.match_remaining_ms(61_000), Some(540_000));
    }

    #[test]
    fn fireteam_configstring_parses_et_legacy_bitmask_layout() {
        // `G_UpdateFireteamConfigString`: ident 3 (-1), leader 32, private, members 32 and 2.
        let raw = r"\id\3\l\32\p\1\c\0000000100000004";
        let axis =
            FireteamInfo::parse_configstring_for(5, raw, |c| (c == 32).then_some(Team::Axis))
                .expect("in use");
        assert_eq!(axis.id, 3);
        assert_eq!(axis.name, "Dora");
        assert_eq!(axis.team, Team::Axis);
        assert_eq!(axis.leader_client_num, 32);
        assert_eq!(axis.members, vec![2, 32]);
        assert!(axis.private);

        // Unknown leader team: Allies names.
        let allies = FireteamInfo::parse_configstring(5, raw).unwrap();
        assert_eq!((allies.team, allies.name.as_str()), (Team::Allies, "Dog"));

        // `id -1` is an unused slot.
        assert!(FireteamInfo::parse_configstring(0, r"\id\-1").is_none());
        let empty =
            FireteamInfo::parse_configstring(0, r"\id\0\l\4\p\0\c\0000000000000000").unwrap();
        assert!(empty.members.is_empty());
        assert!(!empty.private);
        assert_eq!(empty.name, "Able");
    }

    fn spawn(index: u16, raw: &str) -> Option<SpawnPointInfo> {
        match ConfigstringDecoder::decode(CS_MULTI_SPAWNTARGETS + index, raw) {
            DecodedConfigstring::SpawnTarget { spawn, .. } => spawn,
            other => panic!("unexpected decode: {other:?}"),
        }
    }

    #[test]
    fn spawn_targets_read_server_keys_and_disabled_bit() {
        // #237: ET:Legacy `G_UpdateSpawnPointState` (`s`) and vanilla `objective_Register`
        // (`spawn_targ`); `t` carries the team plus bit 256 for a disabled spawn.
        let legacy = spawn(0, r"\s\Forward Bunker\x\-1024\y\512\t\1").unwrap();
        assert_eq!(legacy.index, 1);
        assert_eq!(legacy.name, "Forward Bunker");
        assert_eq!(legacy.team, Team::Axis);
        assert!(legacy.active);
        assert_eq!(legacy.origin, Some(Vec3::new(-1024.0, 512.0, 0.0)));

        let vanilla = spawn(3, r"\spawn_targ\Old City\x\10\y\20\z\30\t\258").unwrap();
        assert_eq!(vanilla.index, 4);
        assert_eq!(vanilla.name, "Old City");
        assert_eq!(vanilla.team, Team::Allies);
        assert!(!vanilla.active, "bit 256 disables the spawn");
        assert_eq!(vanilla.origin, Some(Vec3::new(10.0, 20.0, 30.0)));

        assert!(spawn(1, "").is_none());
        assert!(
            spawn(1, r"\x\1\y\2\t\1").is_none(),
            "no name: not a spawn point"
        );
    }

    #[test]
    fn oid_data_decodes_spawnflags_owner_and_destroyed_state() {
        let oid = |raw: &str| match ConfigstringDecoder::decode(CS_OID_DATA + 2, raw) {
            DecodedConfigstring::OidData {
                index,
                owner,
                origin,
                state,
                stage,
            } => {
                assert_eq!((index, stage), (2, 0));
                (owner, origin, state)
            }
            other => panic!("unexpected decode: {other:?}"),
        };
        // `SP_trigger_objective_info`: `AXIS_OBJECTIVE` (1) is an Axis objective, not built.
        assert_eq!(
            oid(r"\e\120\o\0\s\1\n\Tank Barrier\x\100\y\-200\z\8"),
            (
                Team::Axis,
                Vec3::new(100.0, -200.0, 8.0),
                ObjectiveState::Active
            )
        );
        // `ALLIED_OBJECTIVE` (2) is an Allied objective, not destroyed.
        assert_eq!(
            oid(r"\e\121\s\2\n\Gate").0,
            Team::Allies,
            "allied objective"
        );
        assert_eq!(oid(r"\e\121\s\2\n\Gate").2, ObjectiveState::Active);
        // `OBJECTIVE_DESTROYED` (4) once blown.
        assert_eq!(oid(r"\s\5").2, ObjectiveState::Destroyed);
        assert_eq!(oid(r"\s\0").0, Team::Free);
    }

    #[test]
    fn map_winner_and_defender_accept_both_dialect_keys() {
        let winner = |raw: &str| match ConfigstringDecoder::decode(CS_MULTI_MAPWINNER, raw) {
            DecodedConfigstring::MapWinner(w) => w,
            other => panic!("unexpected decode: {other:?}"),
        };
        assert_eq!(winner(r"\w\0"), Some(Team::Axis), "ET:Legacy");
        assert_eq!(winner(r"\w\1"), Some(Team::Allies));
        assert_eq!(winner(r"\w\-1"), None);
        assert_eq!(winner(r"\winner\1"), Some(Team::Allies), "vanilla");
        assert_eq!(winner(""), None);

        let defender = |raw: &str| match ConfigstringDecoder::decode(CS_MULTI_INFO, raw) {
            DecodedConfigstring::MultiInfo { defender, .. } => defender,
            other => panic!("unexpected decode: {other:?}"),
        };
        assert_eq!(defender(r"\d\1\o\3"), Team::Allies, "ET:Legacy");
        assert_eq!(
            defender(r"\numobjectives\3\defender\1"),
            Team::Allies,
            "vanilla"
        );
        assert_eq!(defender(r"\defender\0"), Team::Axis);
    }

    #[test]
    fn reinforcement_seeds_decode_like_cg_parse_reinforcement_times() {
        // `G_loadMatchGame`: allies index 5 (`5 << 3 | 6`), axis index 2 (`2 << 2 | 1`), then
        // `aRandomValues[i] = (rand() % 16) * aReinfSeeds[i]`.
        let values = [4 * 11, 9 * 3, 12 * 13, 0, 15 * 2, 7 * 5, 1, 3 * 17];
        let raw = format!(
            "{} {} {}",
            (5 << REINF_BLUEDELT) + 6,
            (2 << REINF_REDDELT) + 1,
            values.map(|v| v.to_string()).join(" ")
        );
        assert_eq!(parse_reinforcement_seeds(&raw), [Some(12_000), Some(7_000)]);

        let mut info = MatchInfo {
            level_start_time_ms: 0,
            axis_reinforce_interval_ms: 30_000,
            allies_reinforce_interval_ms: 20_000,
            ..MatchInfo::default()
        };
        assert_eq!(info.axis_respawn_remaining_ms(10_000), 20_000);
        info.apply_reinforcement_seeds(&raw);
        assert_eq!(info.axis_reinforce_offset_ms, 12_000);
        assert_eq!(info.allies_reinforce_offset_ms, 7_000);
        // `cg_draw.c`: `deployTime - (aReinfOffset[team] + cg.time - levelStartTime) % deployTime`.
        assert_eq!(info.axis_respawn_remaining_ms(10_000), 8_000);
        assert_eq!(info.allies_respawn_remaining_ms(10_000), 3_000);

        // Empty / truncated strings keep the previous offsets.
        assert_eq!(parse_reinforcement_seeds(""), [None, None]);
        assert_eq!(parse_reinforcement_seeds("40 9 44"), [None, None]);
        info.apply_reinforcement_seeds("");
        assert_eq!(info.axis_reinforce_offset_ms, 12_000);
    }

    #[test]
    fn charge_times_accept_vanilla_and_legacy_keys() {
        let legacy = parse_charge_times(r"\x0\30000\a0\20000\x1\45000\a3\40000\x4\30000");
        assert_eq!(legacy[0].soldier_ms, 30_000);
        assert_eq!(legacy[1].soldier_ms, 20_000);
        assert_eq!(legacy[0].medic_ms, 45_000);
        assert_eq!(legacy[1].fieldops_ms, 40_000);
        assert_eq!(legacy[0].covertops_ms, 30_000);

        // #236: vanilla `g_main.c` key names.
        let vanilla = parse_charge_times(
            r"\axs_sld\20000\ald_sld\20000\axs_mdc\45000\ald_mdc\45000\axs_eng\30000\ald_eng\30000\axs_lnt\40000\ald_lnt\40000\axs_cvo\30000\ald_cvo\30000",
        );
        for team in vanilla {
            assert_eq!(
                (
                    team.soldier_ms,
                    team.medic_ms,
                    team.engineer_ms,
                    team.fieldops_ms,
                    team.covertops_ms
                ),
                (20_000, 45_000, 30_000, 40_000, 30_000)
            );
        }
    }

    #[test]
    fn team_info_uses_dialect_stride() {
        let legacy = CmdArgs::tokenize("tinfo 2 3 100 200 300 80 0 50 7 -10 -20 -30 0 4 90");
        let rows = parse_team_info(&legacy, true);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].location, Vec3::new(100.0, 200.0, 300.0));
        assert_eq!((rows[0].health, rows[0].ping), (80, 50));
        assert_eq!(
            (rows[1].client_num, rows[1].powerups, rows[1].ping),
            (7, 4, 90)
        );

        // #236: vanilla `client x y health powerups`.
        let vanilla = CmdArgs::tokenize("tinfo 3 3 100 200 80 0 7 -10 -20 0 4 9 1 2 55 0");
        let rows = parse_team_info(&vanilla, false);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].location, Vec3::new(100.0, 200.0, 0.0));
        assert_eq!((rows[0].health, rows[0].powerups), (80, 0));
        assert_eq!(
            (rows[1].client_num, rows[1].health, rows[1].powerups),
            (7, 0, 4)
        );
        assert_eq!((rows[2].client_num, rows[2].health), (9, 55));

        assert!(parse_team_info(&CmdArgs::tokenize("tinfo 99"), true).is_empty());
    }

    #[test]
    fn voice_chat_reads_vanilla_color_argument() {
        // ET:Legacy `vtchat voiceOnly client id x y z random vsayNum "custom"`.
        let legacy = CmdArgs::tokenize(r#"vtchat 0 4 Medic 10 20 30 0.5 2 "hurry""#);
        let chat = parse_voice_chat(&legacy, VoiceChatMode::Team, true, 0.9);
        assert_eq!(chat.voice_id, "Medic");
        assert_eq!(chat.client_num, 4);
        assert_eq!(chat.origin, Some(Vec3::new(10.0, 20.0, 30.0)));
        assert_eq!((chat.random, chat.vsay_num), (0.5, 2));
        assert_eq!(chat.custom_message, "hurry");

        // Vanilla `G_VoiceTo`: `vtchat voiceOnly client color id x y z`.
        let vanilla = CmdArgs::tokenize("vtchat 0 4 5 Medic 10 20 30");
        let chat = parse_voice_chat(&vanilla, VoiceChatMode::Team, false, 0.25);
        assert_eq!(chat.voice_id, "Medic", "argv 4, not the colour digit");
        assert_eq!(chat.origin, Some(Vec3::new(10.0, 20.0, 30.0)));
        assert_eq!((chat.random, chat.vsay_num), (0.25, -1));
        assert!(chat.custom_message.is_empty());

        let all = CmdArgs::tokenize("vchat 1 2 2 FollowMe");
        let chat = parse_voice_chat(&all, VoiceChatMode::All, false, 0.0);
        assert_eq!((chat.voice_id.as_str(), chat.origin), ("FollowMe", None));
        assert!(chat.voice_only);
    }

    #[test]
    fn team_chat_layout_follows_argument_count() {
        // #246: ET:Legacy 2.83.x `tchat "^5msg" client localize x y z`.
        let v283 = parse_team_chat(&CmdArgs::tokenize(r#"tchat "^5hi" 3 0 100 200 300"#));
        assert_eq!(v283.client_num, 3);
        assert_eq!(v283.origin, Some(Vec3::new(100.0, 200.0, 300.0)));
        assert!(!v283.localize);
        // 2.84+ `tchat "^5msg" client x y z`.
        let master = parse_team_chat(&CmdArgs::tokenize(r#"tchat "^5hi" 3 100 200 300"#));
        assert_eq!(master.origin, Some(Vec3::new(100.0, 200.0, 300.0)));
        assert!(!master.localize);
        // Vanilla `tchat "[lof](name^7) (loc): ^5msg" client localize`.
        let vanilla = parse_team_chat(&CmdArgs::tokenize(r#"tchat "[lof](A^7) (B): ^5hi" 3 1"#));
        assert_eq!((vanilla.client_num, vanilla.origin), (3, None));
        assert!(vanilla.localize);

        assert!(chat_localized(&CmdArgs::tokenize(r#"chat "x" 3 1"#)));
        assert!(!chat_localized(&CmdArgs::tokenize(r#"chat "x" 3"#)));
    }

    #[test]
    fn localization_markers_are_stripped() {
        // #247: `g_client.c` join line, vanilla team chat prefix, vote `cp`.
        assert_eq!(
            strip_localization_markers("[lof]ETGold_E2E [lon]entered the game\n"),
            "ETGold_E2E entered the game\n"
        );
        assert_eq!(
            strip_localization_markers("[lof](Name^7) (Axis Base): ^5need ammo"),
            "(Name^7) (Axis Base): ^5need ammo"
        );
        assert_eq!(
            strip_localization_markers("Client[lof] 3 [lon]is not active"),
            "Client 3 is not active"
        );
        assert_eq!(
            strip_localization_markers("[lon]Server:[lof] g_speed [lon]changed to[lof] 320"),
            "Server: g_speed changed to 320"
        );
        assert_eq!(
            strip_localization_markers("[x] [lo] [lofn] [[lon]"),
            "[x] [lo] [lofn] ["
        );
        assert_eq!(strip_localization_markers("plain"), "plain");
        assert_eq!(strip_localization_markers("end[lon]"), "end");
    }

    #[test]
    fn extended_configstrings_decode_objective_campaign_and_name_tables() {
        // #305: every index below used to fall through to `DecodedConfigstring::Other`.
        let mut st = ObjectiveConfigState::default();
        assert!(st.apply_configstring(CS_MULTI_OBJECTIVE, r"\x1\1\a1\2\x3\2"));
        assert_eq!(
            st.multi_objective.status(Team::Axis, 0),
            ObjectiveStatus::Complete
        );
        assert_eq!(
            st.multi_objective.status(Team::Allies, 0),
            ObjectiveStatus::Failed
        );
        assert_eq!(
            st.multi_objective.status(Team::Axis, 2),
            ObjectiveStatus::Failed
        );
        assert_eq!(
            st.multi_objective.status(Team::Allies, 1),
            ObjectiveStatus::Default
        );
        assert_eq!(
            st.multi_objective.status(Team::Spectator, 0),
            ObjectiveStatus::Default
        );

        // `g_axiswins` / `g_alliedwins` bitmasks: Axis won map 0 and 2, Allies map 1.
        assert!(st.apply_configstring(CS_ROUNDSCORES1, "5"));
        assert!(st.apply_configstring(CS_ROUNDSCORES2, "2"));
        assert_eq!(st.won_maps, [5, 2]);
        assert_eq!(st.campaign_map_winner(0), Some(Team::Axis));
        assert_eq!(st.campaign_map_winner(1), Some(Team::Allies));
        assert_eq!(st.campaign_map_winner(3), None);
        assert_eq!(st.campaign_map_winner(64), None);
        assert_eq!(st.campaign_wins(3), [2, 1]);

        assert!(st.apply_configstring(CS_SCRIPT_MOVER_NAMES, r"\120\the Tank\121\Truck"));
        assert!(st.apply_configstring(CS_CONSTRUCTION_NAMES, r"\300\Command Post"));
        assert_eq!(st.entity_display_name(120), Some("the Tank"));
        assert_eq!(st.entity_display_name(121), Some("Truck"));
        assert_eq!(st.entity_display_name(300), Some("Command Post"));
        assert_eq!(st.entity_display_name(5), None);
        // `g_main.c` clears the mover names on map start.
        assert!(st.apply_configstring(CS_SCRIPT_MOVER_NAMES, ""));
        assert_eq!(st.entity_display_name(120), None);

        // Two maps of 7 skills; a truncated third map stops parsing (`CG_ParseTeamXPs`).
        assert!(st.apply_configstring(CS_AXIS_MAPS_XP, "1 2 3 4 5 6 7 10 20 30 40 50 60 70 99"));
        assert!(st.apply_configstring(CS_ALLIED_MAPS_XP, "8 0 0 0 0 0 1"));
        assert_eq!(st.axis_maps_xp[1], [10, 20, 30, 40, 50, 60, 70]);
        assert_eq!(st.axis_maps_xp[2][0], 99);
        assert_eq!(
            st.team_campaign_xp(Team::Axis),
            [11 + 99, 22, 33, 44, 55, 66, 77]
        );
        assert_eq!(st.team_campaign_xp(Team::Allies), [8, 0, 0, 0, 0, 0, 1]);

        assert!(st.apply_configstring(CS_INTERMISSION_START_TIME, "123456"));
        assert_eq!(st.intermission_start_time_ms, 123_456);
        assert!(st.apply_configstring(CS_FILTERCAMS, "1"));
        assert!(st.filter_cams);
        assert!(st.apply_configstring(CS_FILTERCAMS, "0"));
        assert!(!st.filter_cams);

        assert!(st.apply_configstring(CS_CUSTMOTD, "Welcome"));
        assert!(st.apply_configstring(CS_CUSTMOTD + 1, "^1Rules"));
        assert!(st.apply_configstring(CS_CUSTMOTD + 3, "hidden after gap"));
        assert_eq!(st.motd_lines().collect::<Vec<_>>(), ["Welcome", "^1Rules"]);
        assert_eq!(st.custom_motd[3], "hidden after gap");

        // Unrelated slots are not claimed.
        assert!(!st.apply_configstring(CS_MESSAGE, "Goldrush"));
        assert!(!st.apply_configstring(CS_STRINGS, "x"));
        assert!(ConfigstringDecoder::decode_extended(CS_CHARGETIMES, "").is_none());
    }

    #[test]
    fn oid_data_keeps_entity_owner_custom_images_and_name() {
        // #305: `CG_ParseOIDInfo` fields `e`, `o`, `cix`, `cia`, `n`.
        let raw = r"\e\212\o\3\cix\4\cia\5\n\Old City Wall\s\1\x\-1024\y\512\z\64";
        let mut st = ObjectiveConfigState::default();
        assert!(st.apply_configstring(CS_OID_DATA + 2, raw));
        let info = &st.oid_info[&2];
        assert_eq!(info.entity_num, 212);
        assert_eq!(info.objflags, 3);
        assert_eq!(info.custom_image_axis, Some(4));
        assert_eq!(info.custom_image_allies, Some(5));
        assert_eq!(info.name, "Old City Wall");
        assert_eq!(info.spawnflags, OID_AXIS_OBJECTIVE);
        assert_eq!(info.origin, Vec3::new(-1024.0, 512.0, 64.0));
        assert!(!info.is_destroyed());
        assert!(info.matches_objective_bit(1));
        assert!(info.matches_objective_bit(2));
        assert!(!info.matches_objective_bit(3));
        assert!(!info.matches_objective_bit(0));

        let tank = OidInfo::parse(r"\e\44\o\4\s\26\n\the Tank\x\0\y\0\z\0").unwrap();
        assert!(tank.is_tank());
        assert!(tank.is_mission_objective());
        assert!(!tank.is_cabinet());
        assert!(!tank.is_command_post());
        assert!(tank.matches_objective_bit(3));

        let cab = OidInfo::parse(r"\e\45\o\0\s\32\n\Health Cabinet").unwrap();
        assert!(cab.is_cabinet());
        let cp = OidInfo::parse(r"\e\46\o\0\s\68\n\Command Post").unwrap();
        assert!(cp.is_command_post());
        assert!(cp.is_destroyed());

        // No custom images → `None`; clearing removes the slot.
        let bare = OidInfo::parse(r"\e\7\x\1\y\2").unwrap();
        assert_eq!(bare.custom_image_axis, None);
        assert_eq!(bare.objflags, 0);
        assert!(bare.name.is_empty());
        assert!(st.apply_configstring(CS_OID_DATA + 2, ""));
        assert!(!st.oid_info.contains_key(&2));

        // The legacy decoder output is unchanged for `CGameState`.
        assert!(matches!(
            ConfigstringDecoder::decode(CS_OID_DATA + 2, raw),
            DecodedConfigstring::OidData {
                index: 2,
                owner: Team::Axis,
                ..
            }
        ));
    }

    #[test]
    fn team_landmine_supply_reads_game_manager_and_handles_absence() {
        assert_eq!(TeamLandmineSupply::from_entities(&[]), None);
        let mut gm = EntityState {
            number: 500,
            e_type: ET_GAMEMANAGER,
            other_entity_num: 7,
            other_entity_num2: 4,
            ..EntityState::default()
        };
        let supply = TeamLandmineSupply::from_entities(&[gm]).expect("game manager present");
        assert_eq!(supply.for_team(Team::Axis), 7);
        assert_eq!(supply.for_team(Team::Allies), 4);
        assert_eq!(supply.for_team(Team::Spectator), 0);

        // Armed/removed mines update the counts cleanly.
        gm.other_entity_num = 6;
        gm.other_entity_num2 = 5;
        let updated = TeamLandmineSupply::from_entities(&[gm]).expect("updated game manager");
        assert_eq!(updated.for_team(Team::Axis), 6);
        assert_eq!(updated.for_team(Team::Allies), 5);

        let limits = TeamRestrictions::parse(r"\w5\10");
        assert_eq!(limits.max_landmines_limit(), 10);
        assert_eq!(TeamRestrictions::default().max_landmines_limit(), -1);
    }
}
