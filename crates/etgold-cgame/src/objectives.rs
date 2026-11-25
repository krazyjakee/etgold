//! Wolfenstein: Enemy Territory configstring indices, map objective & spawnpoint models,
//! fireteam/vote/match timer state, and [`ConfigstringDecoder`] for Issue #27.

use etgold_cvar::{InfoString, strip_colors};
use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::classes::{ClassChargeConfig, PlayerClass, SK_NUM_SKILLS, Team};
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
    /// Pre-match countdown (`GS_WARMUP_COUNTDOWN = 3`).
    WarmupCountdown,
    /// End-of-round intermission (`GS_INTERMISSION = 4`).
    Intermission,
    /// Waiting for initial players (`GS_WAITING_FOR_PLAYERS = 5`).
    WaitingForPlayers,
    /// Match reset transition (`GS_RESET = 1`).
    Reset,
}

impl GameStateKind {
    /// Decode W:ET `gamestate_t` integer.
    #[must_use]
    pub const fn from_i32(v: i32) -> Self {
        match v {
            0 => Self::Playing,
            1 => Self::Reset,
            2 => Self::Warmup,
            3 => Self::WarmupCountdown,
            4 => Self::Intermission,
            5 => Self::WaitingForPlayers,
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
        let total_ms = (self.time_limit_min * 60_000.0).round() as i32;
        let elapsed = (server_time_ms - self.level_start_time_ms).max(0);
        Some((total_ms - elapsed).max(0))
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
    let elapsed = (server_time_ms - level_start_ms + offset_ms).rem_euclid(interval_ms);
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
        (self.start_time_ms + self.duration_ms - server_time_ms).max(0)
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
        let get = |k: &str| info.get(k).unwrap_or("").to_owned();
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
        // `ExtractInt`: concatenated digits, negated by a leading `-`.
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
            n = 0;
        } else if limit.trim_start().starts_with('-') {
            n = -n;
        }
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

/// `CG_ChargeTimesChanged`: `[Axis, Allies]` charge times from the `x0..x4` / `a0..a4` keys
/// (soldier, medic, engineer, field ops, covert ops; `Q_atoi("")` is `0`).
#[must_use]
pub fn parse_charge_times(value: &str) -> [ClassChargeConfig; 2] {
    let info = InfoString::parse(value);
    let ms = |key: String| {
        info.get(&key)
            .and_then(|v| v.trim().parse::<i32>().ok())
            .unwrap_or(0)
    };
    ['x', 'a'].map(|team| ClassChargeConfig {
        soldier_ms: ms(format!("{team}0")),
        medic_ms: ms(format!("{team}1")),
        engineer_ms: ms(format!("{team}2")),
        fieldops_ms: ms(format!("{team}3")),
        covertops_ms: ms(format!("{team}4")),
    })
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

/// Stateless decoder translating raw Protocol 84 `(index, value)` configstrings into typed
/// [`DecodedConfigstring`] updates.
pub struct ConfigstringDecoder;

impl ConfigstringDecoder {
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
                // W:ET CS_MULTI_INFO encodes `d` as 0 = Axis, 1 = Allies.
                let defender = match info.get("d").and_then(|v| v.parse::<i32>().ok()) {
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
                let winner = match info.get("winner").and_then(|v| v.parse::<i32>().ok()) {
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
                let axis_offset_ms = info
                    .get("g_axisReinforceOffset")
                    .or_else(|| info.get("r"))
                    .and_then(|v| v.parse::<i32>().ok());
                let allies_offset_ms = info
                    .get("g_alliedReinforceOffset")
                    .or_else(|| info.get("b"))
                    .and_then(|v| v.parse::<i32>().ok());
                DecodedConfigstring::WolfInfo {
                    game_state: gs,
                    axis_offset_ms,
                    allies_offset_ms,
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
                let spawn = if value.trim().is_empty() {
                    None
                } else {
                    let info = InfoString::parse(value);
                    let name = info
                        .get("n")
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| value.to_owned());
                    let team = info
                        .get("t")
                        .and_then(|v| v.parse::<i32>().ok())
                        .map(Team::from_i32)
                        .unwrap_or(Team::Free);
                    let active = info
                        .get("a")
                        .and_then(|v| v.parse::<i32>().ok())
                        .is_none_or(|v| v != 0);
                    let origin = parse_origin_fields(&info);
                    Some(SpawnPointInfo {
                        index: slot + 1,
                        name,
                        team,
                        active,
                        origin,
                    })
                };
                DecodedConfigstring::SpawnTarget { index: slot, spawn }
            }
            i if (CS_OID_TRIGGERS..(CS_OID_TRIGGERS + MAX_OID_TRIGGERS)).contains(&i) => {
                DecodedConfigstring::OidTrigger {
                    index: (i - CS_OID_TRIGGERS) as u8,
                    name: value.to_owned(),
                }
            }
            i if (CS_OID_DATA..(CS_OID_DATA + MAX_OID_TRIGGERS)).contains(&i) => {
                let info = InfoString::parse(value);
                let owner = info
                    .get("t")
                    .and_then(|v| v.parse::<i32>().ok())
                    .map(Team::from_i32)
                    .unwrap_or(Team::Free);
                let origin = parse_origin_fields(&info).unwrap_or(Vec3::ZERO);
                let stage = info
                    .get("c")
                    .and_then(|v| v.parse::<u8>().ok())
                    .unwrap_or(0);
                let state = match info.get("s").and_then(|v| v.parse::<i32>().ok()) {
                    Some(1) => ObjectiveState::Constructed,
                    Some(2) => ObjectiveState::Destroyed,
                    _ => ObjectiveState::Active,
                };
                DecodedConfigstring::OidData {
                    index: (i - CS_OID_DATA) as u8,
                    owner,
                    origin,
                    state,
                    stage,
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
                assert_eq!(axis_offset_ms, Some(5000));
                assert_eq!(allies_offset_ms, Some(2000));
            }
            other => panic!("unexpected decode: {other:?}"),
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
}
