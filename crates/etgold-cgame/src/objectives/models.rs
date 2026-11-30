//! Objective, match, player, fireteam, vote, team-restriction, and command-map data models.

use std::collections::BTreeMap;

use etgold_cvar::{CmdArgs, InfoString, c_atof, c_atoi, strip_colors};
use etgold_net::EntityState;
use glam::Vec3;
use serde::{Deserialize, Serialize};

use super::{
    MAX_CLIENTS, OID_IS_COMMANDPOST, OID_IS_HEALTHAMMOCABINET, OID_IS_OBJECTIVE,
    OID_OBJECTIVE_DESTROYED, OID_TANK,
};
use crate::classes::{ClassChargeConfig, PlayerClass, SK_NUM_SKILLS, Team};
use crate::engine_api::{CGameVoiceChat, VoiceChatMode};
use crate::entity_const::ET_GAMEMANAGER;
use crate::weapons::WeaponId;

const MAX_GENTITIES: i32 = 1024;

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

pub const FIRETEAM_NAMES_ALLIES: [&str; 6] = ["Able", "Baker", "Charlie", "Dog", "Easy", "Fox"];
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
    pub const PLAYER: i32 = 0;
    pub const PLAYER_REVIVE: i32 = 1;
    pub const PLAYER_DISGUISED: i32 = 2;
    pub const PLAYER_OBJECTIVE: i32 = 3;
    pub const CONSTRUCT: i32 = 4;
    pub const DESTRUCT: i32 = 5;
    pub const DESTRUCT_2: i32 = 6;
    pub const LANDMINE: i32 = 7;
    pub const TANK: i32 = 8;
    pub const TANK_DEAD: i32 = 9;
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
