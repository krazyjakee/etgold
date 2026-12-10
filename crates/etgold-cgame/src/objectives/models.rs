//! Match, player, fireteam, objective, spawnpoint, vote and team-restriction models.

use super::*;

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
    /// Raw wire `w` weapon ID from `CS_PLAYERS` (preserves extended mod weapons `>= 50`).
    #[serde(default)]
    pub raw_weapon: i32,
    /// Raw wire `lw` latched weapon ID from `CS_PLAYERS` (preserves extended mod weapons `>= 50`).
    #[serde(default)]
    pub raw_latched_weapon: i32,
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
    /// Match enemy kills tracked live from `EV_OBITUARY`.
    #[serde(default)]
    pub kills: i32,
    /// Match deaths tracked live from `EV_OBITUARY`.
    #[serde(default)]
    pub deaths: i32,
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
        let raw_weapon = info
            .get("w")
            .and_then(|v| v.parse::<i32>().ok())
            .unwrap_or(0);
        let raw_latched_weapon = info
            .get("lw")
            .and_then(|v| v.parse::<i32>().ok())
            .unwrap_or(raw_weapon);
        let weapon = WeaponId::from_i32(raw_weapon).unwrap_or(WeaponId::None);
        let latched_weapon = WeaponId::from_i32(raw_latched_weapon).unwrap_or(weapon);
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
            raw_weapon,
            raw_latched_weapon,
            rank,
            medals,
            skill_levels,
            score: 0,
            ping: 0,
            kills: 0,
            deaths: 0,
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
            let ident = atoi(info.get("id").unwrap_or(""));
            if ident < 0 {
                return None;
            }
            let leader = atoi(info.get("l").unwrap_or(""));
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
                private: atoi(info.get("p").unwrap_or("")) != 0,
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
