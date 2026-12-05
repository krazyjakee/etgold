//! Round flow on the Native host (`native-host.md` workstream 14, D6 #1 #2 #3 #8 #10 #11, #193):
//! the ET:Legacy qagame game-state machine `GS_WARMUP` -> `GS_WARMUP_COUNTDOWN` -> `map_restart`
//! -> `GS_PLAYING` -> `G_LogExit` -> `BeginIntermission` (`GS_INTERMISSION`, `PM_INTERMISSION`)
//! -> `CheckIntermissionExit` -> `ExitLevel` (`nextmap`).
//!
//! * `g_main.c:CheckWolfMP`: warmup waits for `match_minplayers` and the `ready` threshold
//!   (`match_readypercent`) when `g_doWarmup` is set, otherwise it counts down at once; the
//!   countdown (`g_warmup` + 1 s, `CS_WARMUP`) ends in `map_restart 0`, which re-inits the host in
//!   `GS_PLAYING` with a fresh `CS_LEVEL_START_TIME` (`reinforce.rs`).
//! * `g_main.c:CheckExitRules`: on maps without territories the timelimit ends the round (the
//!   authored defending team wins) and so do the `egw_win_objectives` (`wm_endround`). Territory
//!   maps keep the territory engine's own win rules, intermission timer and `imready` handling in
//!   the server's territory bridge; the host only freezes play while it is up.
//! * `g_main.c:BeginIntermission` / `MoveClientToIntermission`: every client goes `PM_INTERMISSION`
//!   at the `info_player_intermission` spot and the host stops simulating the world.
//! * `g_main.c:CheckIntermissionExit` / `ExitLevel`: `g_intermissionTime` or
//!   `g_intermissionReadyPercent` of the playing humans `imready`, then the server's `nextmap`
//!   (`vstr nextmap`, else the configured map rotation); `map_restart 0` when no map was loaded.
//! * `g_session.c:G_WriteSessionData` / `G_ReadSessionData`: team, class and weapons survive a
//!   `map_restart` or map change, so the warmup restart keeps the teams.
//! * `g_cmds.c:SetTeam` / `g_team.c:G_teamJoinCheck`: `team_maxplayers` and
//!   `g_teamForceBalance` refuse a join to the bigger team.
//!
//! The source of truth is the `gamestate` cvar (`g_gamestate`), mirrored into `CS_WOLFINFO`.
//! Without a cvar system (unit-test bridges) it never parses and the round flow stays inert.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use etgold_cvar::CvarFlags;
use etgold_net::CS_TERRITORY_META;
use etgold_physics::{CollisionWorld, EntityFlags, PmType};
use glam::Vec3;

use super::NativeVehicleGameHost;
use super::follow::FollowState;
use crate::game_abi::{GameEngineBridge, sanitized_player_name};
use crate::interest::EntityTeam;
use crate::objectives::{ObjectiveKind, ObjectiveState, ObjectiveTeamRule};
use crate::vehicles::player::{NativePlayer, TeamChoice, parse_team_command};
use crate::vehicles::{parse_entity_blocks, parse_team, parse_vec3};

/// `GS_PLAYING`.
pub(in crate::vehicles) const GS_PLAYING: i32 = 0;
/// `GS_WARMUP_COUNTDOWN`.
pub(in crate::vehicles) const GS_WARMUP_COUNTDOWN: i32 = 1;
/// `GS_WARMUP`.
pub(in crate::vehicles) const GS_WARMUP: i32 = 2;
/// `GS_INTERMISSION`.
pub(in crate::vehicles) const GS_INTERMISSION: i32 = 3;

/// `CS_WARMUP` (`5`): level time the countdown restarts the map.
const CS_WARMUP: u16 = 5;
/// `CS_INTERMISSION` (`12`).
const CS_INTERMISSION: u16 = 12;
/// `CS_MULTI_MAPWINNER` (`14`): `\w\0` Axis, `\w\1` Allies, `\w\-1` none.
const CS_MULTI_MAPWINNER: u16 = 14;
/// `CS_WOLFINFO` (`21`): `\gamestate\N`.
const CS_WOLFINFO: u16 = 21;
/// `CS_INTERMISSION_START_TIME` (`36`).
const CS_INTERMISSION_START_TIME: u16 = 36;
/// `EXEC_APPEND`.
const EXEC_APPEND: i32 = 2;
/// `MATCH_MINPLAYERS` (bg_public.h).
const MATCH_MINPLAYERS: &str = "4";
/// `ExitLevel` asked for the next map this long ago and the host is still here: the
/// `CheckExitRules` "failed to load the next map" fallback (`map_restart 0`).
const EXIT_LEVEL_GRACE_MS: i32 = 1_000;
/// Retry interval of that fallback.
const EXIT_LEVEL_RETRY_MS: i32 = 5_000;
/// Most `egw_win_objectives` entries.
const MAX_WIN_OBJECTIVES: usize = 64;
/// `EF_READY` (`playerState_t::eFlags`): client is ready to advance from intermission.
const EF_READY: i32 = 0x0000_0008;
/// `EF_VOTED` (`playerState_t::eFlags`): client cast a post-match map vote this intermission.
const EF_VOTED: i32 = 0x0000_4000;
/// Maximum candidate maps advertised in `immaplist`.
const MAX_MAP_VOTE_CANDIDATES: usize = 32;
/// Maximum recent maps retained in session map history for `last_played` / `times_played`.
const MAX_MAP_HISTORY: usize = 64;
/// Reliable server command byte cap for `immaplist` (safely under `MAX_STRING_CHARS = 1024`).
const MAX_IMMAPLIST_CMD_BYTES: usize = 950;

/// Classic-only commands that do not exist on ETGold Native servers (#195): handled as clean
/// no-ops with an informative print instead of silently disappearing.
const UNSUPPORTED_NATIVE_COMMANDS: &[&str] = &[
    "ref",
    "specinvite",
    "specuninvite",
    "speclock",
    "specunlock",
    "mvadd",
    "mvall",
    "mvallies",
    "mvaxis",
    "mvnone",
];

/// Commands `G_commandCheck` refuses during intermission (`CMD_USAGE_NO_INTERMISSION`), plus the
/// Native host's own `tapout` / `limbo` / `seat` / `resupply` gameplay commands.
const NO_INTERMISSION_COMMANDS: &[&str] = &[
    "callvote",
    "cv",
    "dropobj",
    "fireteam",
    "follow",
    "follownext",
    "followprev",
    "forcetapout",
    "tapout",
    "limbo",
    "kill",
    "ready",
    "readyteam",
    "unready",
    "setspawnpt",
    "seat",
    "resupply",
];

/// `g_session.c` session data kept across `map_restart` / map changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vehicles) struct SessionData {
    pub spectator: bool,
    pub team: EntityTeam,
    pub latched_class: i32,
    pub primary_weapon: i32,
    pub secondary_weapon: i32,
    pub has_chosen_team: bool,
}

impl SessionData {
    /// `G_WriteClientSessionData`.
    fn write(p: &NativePlayer) -> Self {
        Self {
            spectator: p.spectator,
            team: p.team,
            latched_class: p.latched_class,
            primary_weapon: p.primary_weapon,
            secondary_weapon: p.secondary_weapon,
            has_chosen_team: p.has_chosen_team,
        }
    }

    /// `G_ReadSessionData`: the latched class and weapons the next `ClientSpawn` equips.
    pub(in crate::vehicles) fn read_into(self, p: &mut NativePlayer) {
        p.latched_class = self.latched_class;
        p.primary_weapon = self.primary_weapon;
        p.secondary_weapon = self.secondary_weapon;
        p.has_chosen_team = self.has_chosen_team;
    }
}

/// Per-map round rules authored on `worldspawn` and `info_player_intermission`.
#[derive(Debug, Clone, Default, PartialEq)]
pub(in crate::vehicles) struct RoundMapRules {
    /// `egw_defending_team`: wins at the timelimit (`wm_set_defending_team` + `wm_setwinner`).
    pub defending_team: Option<EntityTeam>,
    /// `egw_win_objectives`: `egw_objective` ids whose completion ends the round (`wm_endround`).
    pub win_objectives: Vec<String>,
    /// First `info_player_intermission`: `(origin, view angles)`.
    pub intermission_point: Option<(Vec3, Vec3)>,
}

/// Post-match map vote state (`immaplist`, `mapvote` / `immapvote`, `imvotetally`, #193).
#[derive(Debug, Default)]
pub(in crate::vehicles) struct IntermissionMapVote {
    /// Candidate map stems offered this intermission (`id` = index `0..candidates.len()`).
    pub candidates: Vec<String>,
    /// Active per-client votes (`client_num -> candidate index`).
    pub votes: HashMap<i32, usize>,
    /// Clients that have already received `immaplist` for this intermission.
    pub sent_list_to: HashSet<i32>,
    /// Last broadcast tally `(voters, eligible_humans, counts)` to avoid duplicate sends.
    pub last_tally: Option<(usize, usize, Vec<usize>)>,
}

/// Round flow state (`level.warmupTime`, `level.intermissiontime`, `pers.ready`, sessions).
#[derive(Debug, Default)]
pub(in crate::vehicles) struct RoundState {
    /// `level.warmupTime`: level time the countdown restarts the map (`0` = none).
    pub warmup_time_ms: i32,
    /// `level.lastRestartTime`.
    pub last_restart_ms: i32,
    /// `level.intermissionQueued`: `G_LogExit` ran; intermission starts next frame.
    pub intermission_queued: bool,
    /// `level.intermissiontime`.
    pub intermission_ms: Option<i32>,
    /// The world is frozen for intermission (ours or the territory bridge's).
    pub in_intermission: bool,
    /// Level time `ExitLevel` asked the server for the next map.
    pub exit_level_ms: Option<i32>,
    /// Level time of the last `map_restart 0` fallback.
    pub exit_fallback_ms: Option<i32>,
    /// `pers.ready` (warmup `ready` and intermission `imready`).
    pub ready: HashSet<i32>,
    /// Clients already moved to the intermission point.
    pub frozen: HashSet<i32>,
    /// `G_WriteSessionData`, read back by `client_begin`.
    pub sessions: HashMap<i32, SessionData>,
    /// Keep team/loadout sessions across the next `map_restart` (only set for warmup countdown
    /// transitions into `GS_PLAYING` or back to `GS_WARMUP`; fresh rounds clear sessions so every
    /// human returns to the team/loadout onboarding flow).
    pub preserve_sessions_next_restart: bool,
    /// Spectator / limbo follow state (`host/follow.rs`).
    pub follow: HashMap<i32, FollowState>,
    /// Post-match map vote candidates and ballots for the active intermission (#193).
    pub map_vote: IntermissionMapVote,
    /// Ordered history of maps played on this host (oldest first) for `immaplist` metadata.
    pub map_history: Vec<String>,
    /// Authored map rules.
    pub map: RoundMapRules,
}

/// `g_gamestate`, `None` without a cvar system.
fn read_gamestate(engine: &dyn GameEngineBridge) -> Option<i32> {
    engine.cvar_string("gamestate").trim().parse::<i32>().ok()
}

/// `trap_Cvar_Set("gamestate")` plus the `CVAR_WOLFINFO` mirror in `CS_WOLFINFO`.
fn set_gamestate(engine: &mut dyn GameEngineBridge, gamestate: i32) {
    engine.cvar_set("gamestate", &gamestate.to_string());
    engine.set_configstring(CS_WOLFINFO, &format!("\\gamestate\\{gamestate}"));
}

/// `cvar.integer` (`atoi`, so `"1.5"` reads `1`), else `default`.
fn cvar_int(engine: &dyn GameEngineBridge, name: &str, default: i32) -> i32 {
    let raw = engine.cvar_string(name);
    let t = raw.trim();
    t.parse::<i32>()
        .ok()
        .or_else(|| {
            t.parse::<f32>()
                .ok()
                .filter(|v| v.is_finite())
                .map(|v| v as i32)
        })
        .unwrap_or(default)
}

/// `cvar.value`, else `default`.
fn cvar_float(engine: &dyn GameEngineBridge, name: &str, default: f32) -> f32 {
    engine
        .cvar_string(name)
        .trim()
        .parse::<f32>()
        .unwrap_or(default)
}

/// The server's territory bridge runs this map's match (it publishes `CS_TERRITORY_META`).
fn territory_active(engine: &dyn GameEngineBridge) -> bool {
    !engine.get_configstring(CS_TERRITORY_META).trim().is_empty()
}

/// `wm_setwinner`: `CS_MULTI_MAPWINNER`.
fn set_map_winner(engine: &mut dyn GameEngineBridge, winner: Option<EntityTeam>) {
    let w = match winner {
        Some(EntityTeam::Axis) => "0",
        Some(EntityTeam::Allies) => "1",
        _ => "-1",
    };
    engine.set_configstring(CS_MULTI_MAPWINNER, &format!("\\w\\{w}"));
}

const fn enemy_of(team: EntityTeam) -> EntityTeam {
    match team {
        EntityTeam::Axis => EntityTeam::Allies,
        EntityTeam::Allies => EntityTeam::Axis,
        EntityTeam::Neutral => EntityTeam::Neutral,
    }
}

/// `aTeams[]` (g_team.c).
pub(in crate::vehicles) const fn team_display_name(team: EntityTeam) -> &'static str {
    match team {
        EntityTeam::Axis => "^1Axis^7",
        EntityTeam::Allies => "^$Allies^7",
        EntityTeam::Neutral => "^2Spectators^7",
    }
}

/// Worldspawn `egw_defending_team` / `egw_win_objectives` and the first
/// `info_player_intermission` (`FindIntermissionPoint`, `angles` or `angle`).
pub(in crate::vehicles) fn parse_round_map_rules(entity_string: &str) -> RoundMapRules {
    let mut rules = RoundMapRules::default();
    for block in parse_entity_blocks(entity_string) {
        let Some(classname) = block.get("classname") else {
            continue;
        };
        if classname.eq_ignore_ascii_case("worldspawn") {
            rules.defending_team = block
                .get("egw_defending_team")
                .map(String::as_str)
                .map(parse_team)
                .filter(|t| *t != EntityTeam::Neutral);
            if let Some(raw) = block.get("egw_win_objectives") {
                rules.win_objectives = raw
                    .split([';', ',', ' ', '\t'])
                    .map(str::trim)
                    .filter(|id| !id.is_empty() && id.len() <= 64)
                    .take(MAX_WIN_OBJECTIVES)
                    .map(str::to_owned)
                    .collect();
            }
        } else if classname.eq_ignore_ascii_case("info_player_intermission")
            && rules.intermission_point.is_none()
            && let Some(origin) = block.get("origin").map(String::as_str).and_then(parse_vec3)
        {
            let angles = block
                .get("angles")
                .map(String::as_str)
                .and_then(parse_vec3)
                .or_else(|| {
                    block
                        .get("angle")
                        .and_then(|a| a.trim().parse::<f32>().ok())
                        .filter(|y| y.is_finite())
                        .map(|yaw| Vec3::new(0.0, yaw, 0.0))
                })
                .unwrap_or(Vec3::ZERO);
            rules.intermission_point = Some((origin, angles));
        }
    }
    rules
}

/// g_team.c:G_checkReady over the non-spectator players `(is_bot, ready)`; `voting_clients` is
/// `level.voteInfo.numVotingClients` (playing humans).
fn check_ready(
    do_warmup: bool,
    min_players: i32,
    ready_percent: i32,
    players: &[(bool, bool)],
    voting_clients: usize,
) -> bool {
    if !do_warmup {
        return true;
    }
    let mut ready = 0i32;
    let mut not_ready = min_players;
    if i32::try_from(players.len()).unwrap_or(i32::MAX) >= min_players && voting_clients > 0 {
        not_ready = 0;
        for &(bot, is_ready) in players {
            if is_ready || bot {
                ready += 1;
            } else {
                not_ready += 1;
            }
        }
    }
    if not_ready <= 0 && ready <= 0 {
        not_ready = min_players;
    }
    ready + not_ready > 0 && 100 * ready / (ready + not_ready) >= ready_percent
}

/// What `CheckWolfMP` does this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WarmupAction {
    None,
    /// `GS_WARMUP_COUNTDOWN` until `warmup_time_ms` (`CS_WARMUP`).
    StartCountdown {
        warmup_time_ms: i32,
    },
    /// `G_readyMatchState`: not ready any more, `map_restart 0 GS_WARMUP`.
    StopCountdown,
    /// The countdown ran out: `map_restart 0` into `GS_PLAYING`.
    RestartMatch,
}

/// g_main.c:CheckWolfMP (`GS_WARMUP` / `GS_WARMUP_COUNTDOWN`).
#[allow(clippy::too_many_arguments)]
fn warmup_action(
    gamestate: i32,
    now: i32,
    warmup_time_ms: i32,
    last_restart_ms: i32,
    do_warmup: bool,
    playing: i32,
    min_players: i32,
    ready: bool,
    warmup_secs: i32,
) -> WarmupAction {
    let restart_settled = last_restart_ms.saturating_add(1_000) < now;
    let countdown = || {
        // `delay = MAX(1, g_warmup + 1)` seconds.
        let delay = warmup_secs.clamp(0, 3_600).saturating_add(1).max(1);
        WarmupAction::StartCountdown {
            warmup_time_ms: now.saturating_add(delay.saturating_mul(1_000)),
        }
    };
    match gamestate {
        GS_WARMUP => {
            if !do_warmup || (playing >= min_players && restart_settled && ready) {
                countdown()
            } else {
                WarmupAction::None
            }
        }
        GS_WARMUP_COUNTDOWN => {
            if do_warmup && !ready && restart_settled {
                WarmupAction::StopCountdown
            } else if warmup_time_ms == 0 {
                // A countdown without a deadline (set from outside the host): start one.
                countdown()
            } else if now > warmup_time_ms {
                WarmupAction::RestartMatch
            } else {
                WarmupAction::None
            }
        }
        _ => WarmupAction::None,
    }
}

/// `CheckExitRules` timelimit: `(timeCurrent - startTime) >= timelimit * 60000`.
fn timelimit_hit(now: i32, level_start_ms: i32, timelimit_min: f32) -> bool {
    timelimit_min > 0.0
        && f64::from(now.saturating_sub(level_start_ms)) >= f64::from(timelimit_min) * 60_000.0
}

/// `BeginIntermission`: `CS_INTERMISSION_START_TIME` is shifted so the client's fixed 60 s
/// debriefing countdown ends with `g_intermissionTime`.
fn intermission_start_time(now: i32, intermission_secs: i32) -> i32 {
    if intermission_secs > 0 {
        now.saturating_sub(60_000i32.saturating_sub(intermission_secs.saturating_mul(1_000)))
    } else {
        now
    }
}

/// g_main.c:CheckIntermissionExit: an empty server rotates at once; otherwise enough ready
/// playing humans (`g_intermissionReadyPercent`) or `g_intermissionTime` running out.
fn intermission_exit_due(
    now: i32,
    intermission_ms: i32,
    intermission_secs: i32,
    connected: usize,
    ready_voters: usize,
    ready: usize,
    ready_percent: f32,
) -> bool {
    if connected == 0 {
        return true;
    }
    if ready_voters > 0 && 100.0 * (ready as f32 / ready_voters as f32) >= ready_percent {
        return true;
    }
    now >= intermission_ms.saturating_add(intermission_secs.max(0).saturating_mul(1_000))
}

/// `G_teamJoinCheck` (`team_maxplayers`) and `SetTeam`'s `g_teamForceBalance` (a spread of one)
/// for a client joining `team`; `axis` / `allies` exclude the client. Returns the refusal prints.
fn team_join_refusal(
    team: EntityTeam,
    axis: usize,
    allies: usize,
    force_balance: bool,
    team_maxplayers: i32,
) -> Option<Vec<String>> {
    let count = match team {
        EntityTeam::Axis => axis,
        EntityTeam::Allies => allies,
        EntityTeam::Neutral => return None,
    };
    if team_maxplayers > 0 && usize::try_from(team_maxplayers).is_ok_and(|max| max <= count) {
        // `G_printFull`.
        let msg = format!("The {} team is full!", team_display_name(team));
        return Some(vec![
            format!("print \"{msg}\n\""),
            format!("cp \"{msg}\n\""),
        ]);
    }
    if force_balance {
        if team == EntityTeam::Axis && axis > allies {
            return Some(vec!["cp \"The Axis has too many players.\n\"".to_owned()]);
        }
        if team == EntityTeam::Allies && allies > axis {
            return Some(vec![
                "cp \"The Allies have too many players.\n\"".to_owned(),
            ]);
        }
    }
    None
}

/// `wm_setwinner` + `wm_endround` for `.egw` maps: once every `egw_win_objectives` entry is
/// complete (a destructible destroyed, a constructible built) the attackers win. They are the
/// enemies of `egw_defending_team`, else the team the objectives were built by / built against.
/// `None` (keep playing) while any objective is unknown, incomplete or the attackers disagree.
fn objective_round_winner(
    defending: Option<EntityTeam>,
    objectives: &[Option<(ObjectiveKind, ObjectiveState, ObjectiveTeamRule, EntityTeam)>],
) -> Option<EntityTeam> {
    if objectives.is_empty() {
        return None;
    }
    let mut winner: Option<EntityTeam> = None;
    for entry in objectives {
        let (kind, state, rule, built_for) = (*entry)?;
        let complete = match kind {
            ObjectiveKind::Destructible => state == ObjectiveState::Destroyed,
            ObjectiveKind::Constructible => state == ObjectiveState::Built,
        };
        if !complete {
            return None;
        }
        let attacker = match (defending, kind, rule) {
            (Some(def), ..) => enemy_of(def),
            (None, ObjectiveKind::Constructible, _) => built_for,
            (None, ObjectiveKind::Destructible, ObjectiveTeamRule::Fixed(owner)) => enemy_of(owner),
            (None, ObjectiveKind::Destructible, ObjectiveTeamRule::RegionOwner) => {
                EntityTeam::Neutral
            }
        };
        if attacker == EntityTeam::Neutral || winner.is_some_and(|w| w != attacker) {
            return None;
        }
        winner = Some(attacker);
    }
    winner
}

/// Validate and normalize a map stem for `immaplist` / `map <winner>`, rejecting path traversal,
/// whitespace, quotes, or command separators.
fn sanitize_map_candidate(raw: &str) -> Option<String> {
    let normalized = raw.trim().replace('\\', "/").to_ascii_lowercase();
    let stripped = normalized.strip_prefix("maps/").unwrap_or(&normalized);
    let stem = stripped
        .strip_suffix(".egw")
        .or_else(|| stripped.strip_suffix(".bsp"))
        .unwrap_or(stripped);
    if stem.is_empty()
        || stem.len() > 64
        || stem.contains("..")
        || !stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return None;
    }
    Some(stem.to_owned())
}

/// Parse ET:Legacy `g_excludedMaps` (`:map1:map2:` or space/comma/semicolon separated).
fn parse_excluded_maps(raw: &str) -> HashSet<String> {
    raw.split([':', ' ', ',', ';', '\t', '\r', '\n'])
        .filter_map(sanitize_map_candidate)
        .collect()
}

/// Discover post-match map vote candidates: prefers configured `sv_mapRotation` (preserving order),
/// falling back to VFS map listings (`maps/*.egw` + `maps/*.bsp`, sorted) and filtering
/// `g_excludedMaps`.
fn collect_map_vote_candidates(
    rotation_cvar: &str,
    egw_files: &[String],
    bsp_files: &[String],
    excluded_cvar: &str,
) -> Vec<String> {
    let excluded = parse_excluded_maps(excluded_cvar);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for token in rotation_cvar.split([' ', ',', ';', '\t', '\r', '\n']) {
        if let Some(stem) = sanitize_map_candidate(token)
            && !excluded.contains(&stem)
            && seen.insert(stem.clone())
        {
            out.push(stem);
            if out.len() >= MAX_MAP_VOTE_CANDIDATES {
                return out;
            }
        }
    }
    if !out.is_empty() {
        return out;
    }
    for file in egw_files.iter().chain(bsp_files.iter()) {
        if let Some(stem) = sanitize_map_candidate(file)
            && !excluded.contains(&stem)
            && seen.insert(stem.clone())
        {
            out.push(stem);
        }
    }
    out.sort();
    out.truncate(MAX_MAP_VOTE_CANDIDATES);
    out
}

/// `(last_played, times_played)` for `map` from `history` (`0` = never played, `1` = most recent).
fn map_history_stats(map: &str, history: &[String]) -> (i32, i32) {
    let times = history
        .iter()
        .filter(|m| m.eq_ignore_ascii_case(map))
        .count();
    let last = history
        .iter()
        .rev()
        .position(|m| m.eq_ignore_ascii_case(map))
        .map_or(0, |pos| pos.saturating_add(1));
    (
        i32::try_from(last).unwrap_or(i32::MAX),
        i32::try_from(times).unwrap_or(i32::MAX),
    )
}

/// Format `immaplist 0 (<bsp> <id> <last> <times>)*` matching client `parse_immaplist`, capping to
/// stay under the reliable command size limit and returning `(command, included_count)`.
fn build_immaplist_command(candidates: &[String], history: &[String]) -> (String, usize) {
    let mut out = String::from("immaplist 0");
    let mut included = 0usize;
    for (idx, bsp) in candidates.iter().enumerate() {
        let (last_played, times_played) = map_history_stats(bsp, history);
        let entry = format!(" {bsp} {idx} {last_played} {times_played}");
        if out.len() + entry.len() > MAX_IMMAPLIST_CMD_BYTES {
            break;
        }
        out.push_str(&entry);
        included += 1;
    }
    (out, included)
}

/// Format `immaphistory <candidate_idx...>` for client map popularity graphs.
fn build_immaphistory_command(candidates: &[String], history: &[String]) -> String {
    let mut out = String::from("immaphistory");
    for map in history.iter().rev().take(32).rev() {
        if let Some(idx) = candidates.iter().position(|c| c.eq_ignore_ascii_case(map)) {
            let _ = write!(out, " {idx}");
        }
    }
    out
}

/// Per-candidate vote counts indexed `0..num_candidates`.
fn tally_map_votes(num_candidates: usize, votes: &HashMap<i32, usize>) -> Vec<usize> {
    let mut counts = vec![0usize; num_candidates];
    for &idx in votes.values() {
        if let Some(slot) = counts.get_mut(idx) {
            *slot += 1;
        }
    }
    counts
}

/// Format `imvotetally <voters> <players> <minage> <c0> <c1> ...` matching client
/// `parse_imvotetally`.
fn build_imvotetally_command(voters: usize, eligible_players: usize, counts: &[usize]) -> String {
    let players = eligible_players.max(voters);
    let mut out = format!("imvotetally {voters} {players} 0");
    for &c in counts {
        let _ = write!(out, " {c}");
    }
    out
}

/// Pick the winning voted map, or `None` when no votes were cast (caller falls back to `nextmap`).
/// Ties break deterministically in favor of the lowest candidate index.
fn winning_map_vote<'a>(candidates: &'a [String], votes: &HashMap<i32, usize>) -> Option<&'a str> {
    if candidates.is_empty() || votes.is_empty() {
        return None;
    }
    let counts = tally_map_votes(candidates.len(), votes);
    let mut best_idx = None;
    let mut best_count = 0usize;
    for (idx, &count) in counts.iter().enumerate() {
        if count > best_count {
            best_count = count;
            best_idx = Some(idx);
        }
    }
    best_idx.and_then(|idx| candidates.get(idx).map(String::as_str))
}

impl NativeVehicleGameHost {
    /// `G_InitGame` part of the round flow: register the cvars, read the map rules, pick the
    /// game state (`SV_Map_f` resets it so a fresh map starts in `GS_WARMUP`; a `map_restart`
    /// keeps `GS_PLAYING` after the countdown) and reset `CS_WARMUP` (`SP_worldspawn`),
    /// `CS_INTERMISSION*` and `CS_MULTI_MAPWINNER` (the defending team, `wm_setwinner`).
    pub(super) fn round_init(
        &mut self,
        restart: bool,
        entity_string: &str,
        engine: &mut dyn GameEngineBridge,
    ) {
        let archive = CvarFlags::ARCHIVE.bits();
        for (name, default, flags) in [
            ("gamestate", "-1", CvarFlags::WOLFINFO.bits()),
            ("g_doWarmup", "0", archive),
            ("g_warmup", "60", archive),
            ("match_minplayers", MATCH_MINPLAYERS, 0),
            ("match_readypercent", "100", 0),
            ("g_intermissionTime", "60", 0),
            ("g_intermissionReadyPercent", "100", 0),
            ("g_teamForceBalance", "0", archive),
            ("team_maxplayers", "0", 0),
            ("g_excludedMaps", "", archive),
            ("g_intermissionVotedMap", "", 0),
        ] {
            let _ = engine.cvar_register(name, default, flags);
        }
        engine.cvar_set("g_intermissionVotedMap", "");
        self.votes.init_native_vote_cvars(engine);
        let sessions = std::mem::take(&mut self.round.sessions);
        let mut map_history = std::mem::take(&mut self.round.map_history);
        if !restart && let Some(cur) = sanitize_map_candidate(&engine.cvar_string("mapname")) {
            map_history.push(cur);
            if map_history.len() > MAX_MAP_HISTORY {
                let excess = map_history.len() - MAX_MAP_HISTORY;
                map_history.drain(..excess);
            }
        }
        self.round = RoundState {
            sessions,
            map_history,
            map: parse_round_map_rules(entity_string),
            ..RoundState::default()
        };
        let gamestate = match read_gamestate(engine) {
            Some(GS_PLAYING) if restart => GS_PLAYING,
            _ => GS_WARMUP,
        };
        set_gamestate(engine, gamestate);
        engine.set_configstring(CS_WARMUP, "");
        engine.set_configstring(CS_INTERMISSION, "0");
        engine.set_configstring(CS_INTERMISSION_START_TIME, "0");
        set_map_winner(engine, self.round.map.defending_team);
    }

    /// `G_WriteSessionData` (`G_ShutdownGame`): preserve team and loadout only across the warmup
    /// countdown restart into `GS_PLAYING` (or countdown abort back to `GS_WARMUP`). Fresh rounds
    /// (new map load, post-intermission restart, or manual/vote `map_restart`) clear sessions so
    /// every human starts unassigned and goes through team/loadout onboarding.
    pub(super) fn round_write_sessions(&mut self, restart: bool) {
        self.round.sessions.clear();
        if restart && self.round.preserve_sessions_next_restart {
            for (&cid, p) in &self.players {
                self.round.sessions.insert(cid, SessionData::write(p));
            }
        }
        self.round.preserve_sessions_next_restart = false;
    }

    /// `ClientConnect`: a first-time connection starts a fresh session (`G_InitSessionData`).
    pub(super) fn round_client_connect(&mut self, client_num: i32, first_time: bool) {
        if first_time {
            self.round.sessions.remove(&client_num);
        }
        self.round.ready.remove(&client_num);
        self.round.frozen.remove(&client_num);
        self.round.follow.remove(&client_num);
        self.round.map_vote.votes.remove(&client_num);
        self.round.map_vote.sent_list_to.remove(&client_num);
    }

    /// `ClientDisconnect`: drop the session; followers re-target in `follow_end_frame`.
    pub(super) fn round_client_disconnect(&mut self, client_num: i32) {
        self.round_client_connect(client_num, true);
    }

    /// Start of `run_frame`: `BeginIntermission` after a queued `G_LogExit`, then, while
    /// `GS_INTERMISSION` (ours or the territory bridge's), keep every client in
    /// `PM_INTERMISSION` and run `CheckIntermissionExit`. Returns `true` while the world is
    /// frozen (the caller skips the gameplay simulation).
    pub(super) fn round_intermission_frame(
        &mut self,
        now: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        let Some(mut gamestate) = read_gamestate(engine) else {
            self.round.in_intermission = false;
            return false;
        };
        if std::mem::take(&mut self.round.intermission_queued) && gamestate != GS_INTERMISSION {
            self.begin_intermission(now, engine);
            gamestate = GS_INTERMISSION;
        }
        if gamestate != GS_INTERMISSION {
            self.round.in_intermission = false;
            self.round.frozen.clear();
            return false;
        }
        if !self.round.in_intermission {
            self.round.in_intermission = true;
            if self.round.intermission_ms.is_none() {
                self.round.intermission_ms = Some(now);
            }
            // `G_LogExit` -> `G_MakeUnready`: `imready` starts from scratch.
            self.round.ready.clear();
            self.enter_intermission_stats(engine);
            self.begin_intermission_map_vote(engine);
        }
        self.votes.sync_native_vote_flags(engine);
        self.move_clients_to_intermission(engine.collision_world());
        self.sync_intermission_map_vote(engine);
        if !territory_active(engine) {
            self.check_intermission_exit(now, engine);
        }
        true
    }

    /// Eligible human voters for post-match map voting (all connected non-bot clients).
    fn map_vote_eligible_humans(&self) -> usize {
        self.players
            .keys()
            .filter(|&&cid| !self.votes.is_bot_client(cid))
            .count()
    }

    /// Initialize post-match map vote candidates and broadcast `immaplist` + initial `imvotetally`
    /// when intermission begins.
    fn begin_intermission_map_vote(&mut self, engine: &mut dyn GameEngineBridge) {
        let rotation = engine.cvar_string("sv_mapRotation");
        let excluded = engine.cvar_string("g_excludedMaps");
        let (egw_files, bsp_files) = if rotation.trim().is_empty() {
            (
                engine.fs_get_file_list("maps", "egw"),
                engine.fs_get_file_list("maps", "bsp"),
            )
        } else {
            (Vec::new(), Vec::new())
        };
        let mut candidates =
            collect_map_vote_candidates(&rotation, &egw_files, &bsp_files, &excluded);
        self.round.map_vote = IntermissionMapVote::default();
        engine.cvar_set("g_intermissionVotedMap", "");
        if candidates.is_empty() {
            return;
        }
        let (immaplist_cmd, included) =
            build_immaplist_command(&candidates, &self.round.map_history);
        candidates.truncate(included);
        if candidates.is_empty() {
            return;
        }
        self.round.map_vote.candidates = candidates;
        engine.send_server_command(-1, &immaplist_cmd);
        let ids: Vec<i32> = self.players.keys().copied().collect();
        self.round.map_vote.sent_list_to.extend(ids);
        self.broadcast_intermission_map_vote_tally(engine);
    }

    /// Format `immaplist` for the active intermission candidates.
    fn format_immaplist(&self) -> String {
        build_immaplist_command(&self.round.map_vote.candidates, &self.round.map_history).0
    }

    /// Current per-candidate vote counts for the active intermission.
    fn map_vote_counts(&self) -> Vec<usize> {
        tally_map_votes(
            self.round.map_vote.candidates.len(),
            &self.round.map_vote.votes,
        )
    }

    /// Format `immaphistory` for the active intermission candidates.
    fn format_immaphistory(&self) -> String {
        build_immaphistory_command(&self.round.map_vote.candidates, &self.round.map_history)
    }

    /// Deliver `immaplist` / `imvotetally` to clients joining mid-intermission and re-broadcast
    /// `imvotetally` if the tally or eligible voter count changed (e.g. after a disconnect).
    fn sync_intermission_map_vote(&mut self, engine: &mut dyn GameEngineBridge) {
        if self.round.map_vote.candidates.is_empty() {
            return;
        }
        let mut pending_clients: Vec<i32> = self
            .players
            .keys()
            .copied()
            .filter(|cid| !self.round.map_vote.sent_list_to.contains(cid))
            .collect();
        if !pending_clients.is_empty() {
            pending_clients.sort_unstable();
            let immaplist_cmd = self.format_immaplist();
            let counts = self.map_vote_counts();
            let voters = self.round.map_vote.votes.len();
            let eligible = self.map_vote_eligible_humans();
            let tally_cmd = build_imvotetally_command(voters, eligible, &counts);
            for cid in pending_clients {
                engine.send_server_command(cid, &immaplist_cmd);
                engine.send_server_command(cid, &tally_cmd);
                self.round.map_vote.sent_list_to.insert(cid);
            }
        }
        let counts = self.map_vote_counts();
        let key = (
            self.round.map_vote.votes.len(),
            self.map_vote_eligible_humans(),
            counts,
        );
        if self.round.map_vote.last_tally.as_ref() != Some(&key) {
            self.broadcast_intermission_map_vote_tally(engine);
        }
    }

    /// Broadcast `imvotetally` to all clients and mirror the current winning map to
    /// `g_intermissionVotedMap`.
    fn broadcast_intermission_map_vote_tally(&mut self, engine: &mut dyn GameEngineBridge) {
        if self.round.map_vote.candidates.is_empty() {
            return;
        }
        let counts = self.map_vote_counts();
        let voters = self.round.map_vote.votes.len();
        let eligible = self.map_vote_eligible_humans();
        let cmd = build_imvotetally_command(voters, eligible, &counts);
        self.round.map_vote.last_tally = Some((voters, eligible, counts));
        engine.send_server_command(-1, &cmd);
        let winner = winning_map_vote(&self.round.map_vote.candidates, &self.round.map_vote.votes)
            .unwrap_or("");
        engine.cvar_set("g_intermissionVotedMap", winner);
    }

    /// g_main.c:BeginIntermission.
    fn begin_intermission(&mut self, now: i32, engine: &mut dyn GameEngineBridge) {
        self.round.intermission_ms = Some(now);
        let secs = cvar_int(engine, "g_intermissionTime", 60);
        engine.set_configstring(
            CS_INTERMISSION_START_TIME,
            &intermission_start_time(now, secs).to_string(),
        );
        set_gamestate(engine, GS_INTERMISSION);
    }

    /// g_main.c:MoveClientToIntermission (once per client: leave the vehicle, stop following,
    /// go to the intermission spot) and `ClientIntermissionThink` (`PM_INTERMISSION`, no
    /// `EF_TALK` / `EF_FIRING`) every frame, so a team switch cannot thaw anyone.
    fn move_clients_to_intermission(&mut self, world: &dyn CollisionWorld) {
        let point = self.round.map.intermission_point;
        let mut ids: Vec<i32> = self.players.keys().copied().collect();
        ids.sort_unstable();
        for cid in ids {
            if self.round.frozen.insert(cid) {
                self.round.follow.remove(&cid);
                self.exit_vehicle(cid, world);
                if let Some(p) = self.players.get_mut(&cid) {
                    if let Some((origin, angles)) = point {
                        p.pm_ps.origin = origin;
                        p.wire_ps.origin = origin;
                        p.pm_ps.view_angles = angles;
                        p.wire_ps.viewangles = angles;
                    }
                    p.pm_ps.velocity = Vec3::ZERO;
                    p.wire_ps.velocity = Vec3::ZERO;
                }
            }
            if let Some(p) = self.players.get_mut(&cid) {
                p.pm_ps.pm_type = PmType::Intermission;
                p.wire_ps.pm_type = PmType::Intermission as i32;
                p.pm_ps
                    .eflags
                    .remove(EntityFlags::TALK | EntityFlags::FIRING);
                p.wire_ps.e_flags &= !((EntityFlags::TALK | EntityFlags::FIRING).bits() as i32);
            }
        }
    }

    /// g_main.c:CheckIntermissionExit + ExitLevel, and the `CheckExitRules` fallback when
    /// `ExitLevel` did not load a map.
    fn check_intermission_exit(&mut self, now: i32, engine: &mut dyn GameEngineBridge) {
        if let Some(exit_ms) = self.round.exit_level_ms {
            let retry_due = self
                .round
                .exit_fallback_ms
                .is_none_or(|t| now.saturating_sub(t) >= EXIT_LEVEL_RETRY_MS);
            if now.saturating_sub(exit_ms) >= EXIT_LEVEL_GRACE_MS && retry_due {
                tracing::warn!("failed to load the next map; restarting the level");
                engine.send_console_command(EXEC_APPEND, "map_restart 0");
                self.round.exit_fallback_ms = Some(now);
            }
            return;
        }
        let Some(start) = self.round.intermission_ms else {
            return;
        };
        let (mut voters, mut ready) = (0usize, 0usize);
        for (&cid, p) in &self.players {
            if p.spectator || self.votes.is_bot_client(cid) {
                continue;
            }
            voters += 1;
            if self.round.ready.contains(&cid) {
                ready += 1;
            }
        }
        let secs = cvar_int(engine, "g_intermissionTime", 60);
        let percent = cvar_float(engine, "g_intermissionReadyPercent", 100.0);
        if intermission_exit_due(now, start, secs, self.players.len(), voters, ready, percent) {
            if let Some(winner) =
                winning_map_vote(&self.round.map_vote.candidates, &self.round.map_vote.votes)
            {
                let winner = winner.to_owned();
                tracing::info!(map = %winner, "intermission over: loading voted map");
                engine.send_console_command(EXEC_APPEND, &format!("map {winner}"));
            } else {
                // `ExitLevel`: `vstr nextmap`. The server's `nextmap` runs the cvar, else the
                // configured map rotation.
                tracing::info!("intermission over: loading the next map");
                engine.send_console_command(EXEC_APPEND, "nextmap");
            }
            self.round.exit_level_ms = Some(now);
        }
    }

    /// End of `run_frame`: follow-cam upkeep, `voteFlags` sync, then `CheckWolfMP` (warmup) or
    /// `CheckExitRules`.
    pub(super) fn round_frame(&mut self, now: i32, engine: &mut dyn GameEngineBridge) {
        self.follow_end_frame(engine.collision_world());
        self.votes.sync_native_vote_flags(engine);
        let Some(gamestate) = read_gamestate(engine) else {
            return;
        };
        match gamestate {
            GS_WARMUP | GS_WARMUP_COUNTDOWN => self.check_wolf_mp(gamestate, now, engine),
            GS_PLAYING => self.check_exit_rules(now, engine),
            _ => {}
        }
    }

    /// Non-spectator players as `(is_bot, ready)`.
    fn playing_clients(&self) -> Vec<(bool, bool)> {
        self.players
            .iter()
            .filter(|(_, p)| !p.spectator)
            .map(|(&cid, _)| {
                (
                    self.votes.is_bot_client(cid),
                    self.round.ready.contains(&cid),
                )
            })
            .collect()
    }

    /// g_main.c:CheckWolfMP with g_team.c:G_readyMatchState.
    fn check_wolf_mp(&mut self, gamestate: i32, now: i32, engine: &mut dyn GameEngineBridge) {
        let do_warmup = cvar_int(engine, "g_doWarmup", 0) != 0;
        let min_players = cvar_int(engine, "match_minplayers", 4);
        let ready_percent = cvar_int(engine, "match_readypercent", 100);
        let warmup_secs = cvar_int(engine, "g_warmup", 60);
        let players = self.playing_clients();
        let ready = check_ready(
            do_warmup,
            min_players,
            ready_percent,
            &players,
            self.voting_clients(),
        );
        let action = warmup_action(
            gamestate,
            now,
            self.round.warmup_time_ms,
            self.round.last_restart_ms,
            do_warmup,
            i32::try_from(players.len()).unwrap_or(i32::MAX),
            min_players,
            ready,
            warmup_secs,
        );
        match action {
            WarmupAction::None => {}
            WarmupAction::StartCountdown { warmup_time_ms } => {
                self.round.warmup_time_ms = warmup_time_ms;
                set_gamestate(engine, GS_WARMUP_COUNTDOWN);
                engine.set_configstring(CS_WARMUP, &warmup_time_ms.to_string());
            }
            WarmupAction::StopCountdown => {
                engine
                    .send_server_command(-1, "cp \"^1COUNTDOWN STOPPED!^7  Back to warmup...\n\"");
                self.round.last_restart_ms = now;
                self.round.preserve_sessions_next_restart = true;
                engine.send_console_command(EXEC_APPEND, &format!("map_restart 0 {GS_WARMUP}"));
            }
            WarmupAction::RestartMatch => {
                // `level.warmupTime += 10000`: retry if the restart does not happen.
                self.round.warmup_time_ms = self.round.warmup_time_ms.saturating_add(10_000);
                self.round.preserve_sessions_next_restart = true;
                engine.send_console_command(EXEC_APPEND, "map_restart 0");
            }
        }
    }

    /// g_main.c:CheckExitRules in `GS_PLAYING` on maps without territories: the authored win
    /// objectives (`wm_endround`), then the timelimit. A timelimit with no winner set
    /// (`ScoreIsTied`) ends in a draw instead of ET's sudden death, which on a `.egw` map
    /// without scripts would never end.
    fn check_exit_rules(&mut self, now: i32, engine: &mut dyn GameEngineBridge) {
        if self.round.intermission_queued || territory_active(engine) {
            return;
        }
        if let Some(winner) = self.authored_round_winner() {
            set_map_winner(engine, Some(winner));
            self.log_exit("Wolf EndRound.", engine);
            return;
        }
        let mut timelimit = cvar_float(engine, "timelimit", 0.0);
        if !(0.0..=(i32::MAX / 60_000) as f32).contains(&timelimit) {
            tracing::warn!(timelimit, "timelimit out of range, defaulting to 0");
            engine.cvar_set("timelimit", "0");
            timelimit = 0.0;
        }
        if self.round.warmup_time_ms == 0
            && timelimit_hit(now, self.reinforce.level_start_ms, timelimit)
        {
            engine.send_server_command(-1, "print \"Timelimit hit.\n\"");
            self.log_exit("Timelimit hit.", engine);
        }
    }

    /// `egw_win_objectives` against the live objective states.
    fn authored_round_winner(&self) -> Option<EntityTeam> {
        let rules = &self.round.map;
        if rules.win_objectives.is_empty() {
            return None;
        }
        let states: Vec<_> = rules
            .win_objectives
            .iter()
            .map(|id| {
                self.objectives
                    .get(id)
                    .map(|o| (o.def.kind, o.state, o.def.team, o.built_for))
            })
            .collect();
        objective_round_winner(rules.defending_team, &states)
    }

    /// g_main.c:G_LogExit: only from `GS_PLAYING`, once; `CS_INTERMISSION` goes up at once
    /// (no more voice chats) and everyone is unready; `BeginIntermission` follows next frame.
    fn log_exit(&mut self, reason: &str, engine: &mut dyn GameEngineBridge) {
        if read_gamestate(engine) != Some(GS_PLAYING) || self.round.intermission_queued {
            return;
        }
        tracing::info!(reason, "Exit");
        self.round.intermission_queued = true;
        engine.set_configstring(CS_INTERMISSION, "1");
        self.round.ready.clear();
    }

    /// `ClientThink_real` during intermission (`ClientIntermissionThink`: no movement, no
    /// `EF_TALK` / `EF_FIRING`), else the spectator / limbo follow controls. `true` when the
    /// usercmd was fully handled.
    pub(super) fn round_client_think(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        if self.round.in_intermission {
            if let Some(p) = self.players.get_mut(&client_num) {
                p.pm_ps
                    .eflags
                    .remove(EntityFlags::TALK | EntityFlags::FIRING);
                p.wire_ps.e_flags &= !((EntityFlags::TALK | EntityFlags::FIRING).bits() as i32);
            }
            return true;
        }
        self.follow_client_think(client_num, engine)
    }

    /// Round-flow client commands: `ready` / `notready` / `unready`, `imready`, `follow`,
    /// `follownext`, `followprev`, the `team` join checks and the intermission command filter.
    /// `true` when the command was consumed.
    pub(super) fn round_client_command(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        let cmd = engine.argv(0).to_ascii_lowercase();
        if let Some(name) = UNSUPPORTED_NATIVE_COMMANDS.iter().find(|c| **c == cmd) {
            engine.send_server_command(
                client_num,
                &format!("print \"^3{name}^7 is not supported on Native servers.\n\""),
            );
            return true;
        }
        if self.round.in_intermission
            && let Some(name) = NO_INTERMISSION_COMMANDS.iter().find(|c| **c == cmd)
        {
            engine.send_server_command(
                client_num,
                &format!("print \"^3{name}^7 not allowed during intermission.\n\""),
            );
            return true;
        }
        match cmd.as_str() {
            "ready" => self.cmd_ready(client_num, true, engine),
            "notready" | "unready" => self.cmd_ready(client_num, false, engine),
            "imready" => {
                // `Cmd_IntermissionReady_f` (`CMD_USAGE_INTERMISSION_ONLY`).
                if self.round.in_intermission {
                    self.round.ready.insert(client_num);
                    if let Some(p) = self.players.get_mut(&client_num) {
                        p.wire_ps.e_flags |= EF_READY;
                    }
                } else {
                    engine.send_server_command(
                        client_num,
                        "print \"^3imready^7 not allowed outside intermission.\n\"",
                    );
                }
            }
            "mapvote" | "immapvote" => self.cmd_map_vote(client_num, &cmd, engine),
            "immaplist" => {
                if self.round.in_intermission && !self.round.map_vote.candidates.is_empty() {
                    let reply = self.format_immaplist();
                    engine.send_server_command(client_num, &reply);
                    self.round.map_vote.sent_list_to.insert(client_num);
                }
            }
            "imvotetally" => {
                if self.round.in_intermission && !self.round.map_vote.candidates.is_empty() {
                    let counts = self.map_vote_counts();
                    let reply = build_imvotetally_command(
                        self.round.map_vote.votes.len(),
                        self.map_vote_eligible_humans(),
                        &counts,
                    );
                    engine.send_server_command(client_num, &reply);
                }
            }
            "immaphistory" => {
                if self.round.in_intermission && !self.round.map_vote.candidates.is_empty() {
                    let reply = self.format_immaphistory();
                    engine.send_server_command(client_num, &reply);
                }
            }
            "follow" => self.cmd_follow(client_num, engine),
            "follownext" => self.cmd_follow_cycle(client_num, 1),
            "followprev" => self.cmd_follow_cycle(client_num, -1),
            "team" => return self.team_join_refused(client_num, engine),
            _ => return false,
        }
        true
    }

    /// Handle client `mapvote <index>` / `immapvote <index>` during intermission (#193).
    fn cmd_map_vote(&mut self, client_num: i32, cmd: &str, engine: &mut dyn GameEngineBridge) {
        if !self.round.in_intermission {
            engine.send_server_command(
                client_num,
                &format!("print \"^3{cmd}^7 not allowed outside intermission.\n\""),
            );
            return;
        }
        if self.votes.is_bot_client(client_num) || !self.players.contains_key(&client_num) {
            return;
        }
        if self.round.map_vote.candidates.is_empty() {
            engine.send_server_command(client_num, "cpm \"Map voting is not active.\"");
            return;
        }
        let parsed = if engine.argc() >= 2 {
            engine.argv(1).trim().parse::<usize>().ok()
        } else {
            None
        };
        let Some(idx) = parsed.filter(|&i| i < self.round.map_vote.candidates.len()) else {
            engine.send_server_command(client_num, "cpm \"Invalid map vote selection.\"");
            return;
        };
        let changed = self.round.map_vote.votes.insert(client_num, idx) != Some(idx);
        if let Some(p) = self.players.get_mut(&client_num) {
            p.wire_ps.e_flags |= EF_VOTED;
        }
        if changed {
            self.broadcast_intermission_map_vote_tally(engine);
        }
    }

    /// g_cmds_ext.c:G_ready_cmd.
    fn cmd_ready(&mut self, client_num: i32, ready: bool, engine: &mut dyn GameEngineBridge) {
        let gamestate = read_gamestate(engine).unwrap_or(GS_PLAYING);
        if gamestate == GS_PLAYING || gamestate == GS_INTERMISSION {
            engine.send_server_command(client_num, "cpm \"Match is already in progress!\n\"");
            return;
        }
        if !ready && gamestate == GS_WARMUP_COUNTDOWN {
            engine.send_server_command(
                client_num,
                "cpm \"Countdown started.... ^3notready^7 ignored!\n\"",
            );
            return;
        }
        let Some(p) = self.players.get(&client_num) else {
            return;
        };
        if p.spectator {
            engine.send_server_command(
                client_num,
                "cpm \"You must be in the game to be ^3ready^7!\n\"",
            );
            return;
        }
        let playing = self.players.values().filter(|p| !p.spectator).count();
        let min_players = cvar_int(engine, "match_minplayers", 4);
        if i32::try_from(playing).unwrap_or(i32::MAX) < min_players {
            engine.send_server_command(client_num, "cpm \"Not enough players to start match!\n\"");
            return;
        }
        let status = if ready { "" } else { " NOT" };
        if self.round.ready.contains(&client_num) == ready {
            engine.send_server_command(
                client_num,
                &format!("print \"You are already{status} ready!\n\""),
            );
            return;
        }
        if ready {
            self.round.ready.insert(client_num);
        } else {
            self.round.ready.remove(&client_num);
        }
        let name = sanitized_player_name(engine, client_num);
        engine.send_server_command(-1, &format!("print \"{name}^7 is{status} ready!\n\""));
        engine.send_server_command(-1, &format!("cp \"\n{name}\n^3is{status} ready!\n\""));
    }

    /// `team r|b`: `G_teamJoinCheck` (`team_maxplayers`) and `g_teamForceBalance`. Bots are
    /// exempt (the bot manager balances its own roster). `true` when the join was refused.
    fn team_join_refused(&mut self, client_num: i32, engine: &mut dyn GameEngineBridge) -> bool {
        if engine.argc() < 2 || self.votes.is_bot_client(client_num) {
            return false;
        }
        let Some(TeamChoice::Team(team)) = parse_team_command(&engine.argv(1)) else {
            return false;
        };
        let Some(p) = self.players.get(&client_num) else {
            return false;
        };
        if !p.spectator && p.team == team {
            // A class change on the own team.
            return false;
        }
        let (mut axis, mut allies) = (0usize, 0usize);
        for (&cid, q) in &self.players {
            if cid == client_num || q.spectator {
                continue;
            }
            match q.team {
                EntityTeam::Axis => axis += 1,
                EntityTeam::Allies => allies += 1,
                EntityTeam::Neutral => {}
            }
        }
        let force_balance = cvar_int(engine, "g_teamForceBalance", 0) != 0;
        let max_players = cvar_int(engine, "team_maxplayers", 0);
        let Some(prints) = team_join_refusal(team, axis, allies, force_balance, max_players) else {
            return false;
        };
        for text in prints {
            engine.send_server_command(client_num, &text);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_ready_follows_g_check_ready() {
        // `g_doWarmup 0`: always ready.
        assert!(check_ready(false, 4, 100, &[], 0));
        // Too few players: `notReady = match_minplayers`.
        assert!(!check_ready(true, 4, 100, &[(false, true); 3], 3));
        // No human (voting) players: nobody counts.
        assert!(!check_ready(true, 2, 100, &[(true, false); 4], 0));
        // Bots count as ready; one unready human blocks 100 %.
        let players = [(true, false), (true, false), (false, true), (false, false)];
        assert!(!check_ready(true, 4, 100, &players, 2));
        assert!(check_ready(true, 4, 75, &players, 2));
        let all = [(true, false), (false, true), (false, true), (false, true)];
        assert!(check_ready(true, 4, 100, &all, 3));
    }

    #[test]
    fn warmup_counts_down_then_restarts() {
        // `g_doWarmup 0`: the countdown starts at once, `g_warmup + 1` seconds.
        assert_eq!(
            warmup_action(GS_WARMUP, 5_000, 0, 0, false, 0, 4, true, 60),
            WarmupAction::StartCountdown {
                warmup_time_ms: 66_000
            }
        );
        // `MAX(1, g_warmup + 1)`.
        assert_eq!(
            warmup_action(GS_WARMUP, 5_000, 0, 0, false, 0, 4, true, -5),
            WarmupAction::StartCountdown {
                warmup_time_ms: 6_000
            }
        );
        // `g_doWarmup 1`: waits for `match_minplayers`, the restart settle and readiness.
        assert_eq!(
            warmup_action(GS_WARMUP, 5_000, 0, 0, true, 3, 4, true, 10),
            WarmupAction::None
        );
        assert_eq!(
            warmup_action(GS_WARMUP, 5_000, 0, 4_500, true, 4, 4, true, 10),
            WarmupAction::None
        );
        assert_eq!(
            warmup_action(GS_WARMUP, 5_000, 0, 0, true, 4, 4, false, 10),
            WarmupAction::None
        );
        assert_eq!(
            warmup_action(GS_WARMUP, 5_000, 0, 0, true, 4, 4, true, 10),
            WarmupAction::StartCountdown {
                warmup_time_ms: 16_000
            }
        );
        // Countdown: restart strictly after `warmupTime`.
        assert_eq!(
            warmup_action(
                GS_WARMUP_COUNTDOWN,
                16_000,
                16_000,
                0,
                false,
                0,
                4,
                true,
                10
            ),
            WarmupAction::None
        );
        assert_eq!(
            warmup_action(
                GS_WARMUP_COUNTDOWN,
                16_050,
                16_000,
                0,
                false,
                0,
                4,
                true,
                10
            ),
            WarmupAction::RestartMatch
        );
        // Readiness lost while counting down (`g_doWarmup 1`).
        assert_eq!(
            warmup_action(GS_WARMUP_COUNTDOWN, 9_000, 16_000, 0, true, 3, 4, false, 10),
            WarmupAction::StopCountdown
        );
        assert_eq!(
            warmup_action(GS_PLAYING, 9_000, 0, 0, false, 8, 4, true, 10),
            WarmupAction::None
        );
    }

    #[test]
    fn timelimit_and_intermission_timing() {
        assert!(!timelimit_hit(600_000, 0, 0.0));
        assert!(!timelimit_hit(599_999, 0, 10.0));
        assert!(timelimit_hit(600_000, 0, 10.0));
        assert!(timelimit_hit(31_000, 1_000, 0.5));
        // `itime -= 60000 - g_intermissionTime * 1000`.
        assert_eq!(intermission_start_time(100_000, 60), 100_000);
        assert_eq!(intermission_start_time(100_000, 30), 70_000);
        assert_eq!(intermission_start_time(100_000, 0), 100_000);
        // Empty server: rotate at once.
        assert!(intermission_exit_due(1_000, 1_000, 60, 0, 0, 0, 100.0));
        // Everyone ready.
        assert!(intermission_exit_due(1_000, 1_000, 60, 3, 2, 2, 100.0));
        assert!(!intermission_exit_due(1_000, 1_000, 60, 3, 2, 1, 100.0));
        assert!(intermission_exit_due(1_000, 1_000, 60, 3, 2, 1, 50.0));
        // Only bots / spectators: wait for `g_intermissionTime`.
        assert!(!intermission_exit_due(60_999, 1_000, 60, 3, 0, 0, 100.0));
        assert!(intermission_exit_due(61_000, 1_000, 60, 3, 0, 0, 100.0));
    }

    #[test]
    fn team_joins_respect_maxplayers_and_force_balance() {
        assert_eq!(team_join_refusal(EntityTeam::Axis, 3, 3, true, 0), None);
        assert_eq!(team_join_refusal(EntityTeam::Axis, 3, 4, true, 0), None);
        let refused = team_join_refusal(EntityTeam::Axis, 4, 3, true, 0).expect("bigger team");
        assert_eq!(
            refused,
            vec!["cp \"The Axis has too many players.\n\"".to_owned()]
        );
        let refused = team_join_refusal(EntityTeam::Allies, 3, 4, true, 0).expect("bigger team");
        assert_eq!(
            refused,
            vec!["cp \"The Allies have too many players.\n\"".to_owned()]
        );
        // `g_teamForceBalance 0`: stacking is allowed.
        assert_eq!(team_join_refusal(EntityTeam::Axis, 6, 1, false, 0), None);
        // `team_maxplayers`.
        let full = team_join_refusal(EntityTeam::Allies, 0, 5, false, 5).expect("full");
        assert_eq!(full[1], "cp \"The ^$Allies^7 team is full!\n\"");
        assert_eq!(team_join_refusal(EntityTeam::Allies, 0, 4, false, 5), None);
    }

    #[test]
    fn win_objectives_pick_the_attackers() {
        use ObjectiveKind::{Constructible, Destructible};
        use ObjectiveState::{Built, Destroyed, Unbuilt};
        let axis_built = ObjectiveTeamRule::Fixed(EntityTeam::Axis);
        let dyna = Some((Destructible, Destroyed, axis_built, EntityTeam::Axis));
        let intact = Some((Destructible, Built, axis_built, EntityTeam::Axis));
        let bridge = Some((
            Constructible,
            Built,
            ObjectiveTeamRule::Fixed(EntityTeam::Allies),
            EntityTeam::Allies,
        ));
        assert_eq!(objective_round_winner(None, &[]), None);
        assert_eq!(
            objective_round_winner(None, &[dyna]),
            Some(EntityTeam::Allies)
        );
        assert_eq!(
            objective_round_winner(None, &[dyna, bridge]),
            Some(EntityTeam::Allies)
        );
        assert_eq!(objective_round_winner(None, &[dyna, intact]), None);
        assert_eq!(objective_round_winner(None, &[dyna, None]), None);
        let unbuilt = Some((
            Constructible,
            Unbuilt,
            ObjectiveTeamRule::RegionOwner,
            EntityTeam::Neutral,
        ));
        assert_eq!(objective_round_winner(None, &[unbuilt]), None);
        // `egw_defending_team` decides the attackers.
        assert_eq!(
            objective_round_winner(Some(EntityTeam::Allies), &[dyna]),
            Some(EntityTeam::Axis)
        );
    }

    #[test]
    fn map_rules_parse_worldspawn_and_intermission_point() {
        let ents = concat!(
            "{\n\"classname\" \"worldspawn\"\n\"egw_defending_team\" \"allies\"\n",
            "\"egw_win_objectives\" \"radar_dish; depot,bridge\"\n}\n",
            "{\n\"classname\" \"info_player_intermission\"\n\"origin\" \"10 20 30\"\n",
            "\"angle\" \"90\"\n}\n",
            "{\n\"classname\" \"info_player_intermission\"\n\"origin\" \"0 0 0\"\n}\n",
        );
        let rules = parse_round_map_rules(ents);
        assert_eq!(rules.defending_team, Some(EntityTeam::Allies));
        assert_eq!(rules.win_objectives, ["radar_dish", "depot", "bridge"]);
        assert_eq!(
            rules.intermission_point,
            Some((Vec3::new(10.0, 20.0, 30.0), Vec3::new(0.0, 90.0, 0.0)))
        );
        let none = parse_round_map_rules("{\n\"classname\" \"worldspawn\"\n}\n");
        assert_eq!(none, RoundMapRules::default());
    }

    #[test]
    fn map_vote_candidate_discovery_rotation_fallback_and_exclusions() {
        // Configured `sv_mapRotation` preserves order, sanitizes paths/extensions, deduplicates,
        // and honors `g_excludedMaps`.
        let rot = collect_map_vote_candidates(
            "maps/Iron_Valley.egw, desert_outpost, ../evil, iron_valley, alpine.bsp",
            &["ignored.egw".to_owned()],
            &["ignored.bsp".to_owned()],
            ":desert_outpost:",
        );
        assert_eq!(rot, vec!["iron_valley", "alpine"]);

        // Empty `sv_mapRotation` falls back to sorted, deduplicated VFS `.egw` + `.bsp` listings.
        let vfs = collect_map_vote_candidates(
            "",
            &["iron_valley.egw".to_owned(), "alpine.egw".to_owned()],
            &["iron_valley.bsp".to_owned(), "oasis.bsp".to_owned()],
            "oasis",
        );
        assert_eq!(vfs, vec!["alpine", "iron_valley"]);
    }

    #[test]
    fn immaplist_imvotetally_wire_format_and_winning_map_tiebreak() {
        let candidates = vec![
            "iron_valley".to_owned(),
            "desert_outpost".to_owned(),
            "alpine".to_owned(),
        ];
        let history = vec![
            "desert_outpost".to_owned(),
            "iron_valley".to_owned(),
            "desert_outpost".to_owned(),
        ];
        let (list_cmd, included) = build_immaplist_command(&candidates, &history);
        assert_eq!(included, 3);
        // `immaplist <multi> (<bsp> <id> <last> <times>)*`:
        // desert_outpost was played 1 map ago (twice); iron_valley 2 maps ago (once); alpine never.
        assert_eq!(
            list_cmd,
            "immaplist 0 iron_valley 0 2 1 desert_outpost 1 1 2 alpine 2 0 0"
        );

        let mut votes = HashMap::new();
        assert_eq!(winning_map_vote(&candidates, &votes), None);

        votes.insert(0, 1);
        votes.insert(1, 2);
        // Tie between index 1 and 2 breaks deterministically to lowest index (1 = desert_outpost).
        assert_eq!(winning_map_vote(&candidates, &votes), Some("desert_outpost"));

        votes.insert(2, 2);
        // Index 2 now leads 2-1 -> alpine wins.
        assert_eq!(winning_map_vote(&candidates, &votes), Some("alpine"));
        let counts = tally_map_votes(candidates.len(), &votes);
        assert_eq!(counts, vec![0, 1, 2]);
        assert_eq!(
            build_imvotetally_command(votes.len(), 4, &counts),
            "imvotetally 3 4 0 0 1 2"
        );
    }

    struct MockRoundBridge {
        argv: Vec<String>,
        cvars: HashMap<String, String>,
        configstrings: HashMap<u16, String>,
        egw_files: Vec<String>,
        bsp_files: Vec<String>,
        console_cmds: Vec<String>,
        server_cmds: Vec<(i32, String)>,
        world: etgold_physics::IbspCollisionWorld,
    }

    impl MockRoundBridge {
        fn new() -> Self {
            Self {
                argv: Vec::new(),
                cvars: HashMap::new(),
                configstrings: HashMap::new(),
                egw_files: Vec::new(),
                bsp_files: Vec::new(),
                console_cmds: Vec::new(),
                server_cmds: Vec::new(),
                world: etgold_physics::IbspCollisionWorld::empty(),
            }
        }

        fn set_cmd(&mut self, tokens: &[&str]) {
            self.argv = tokens.iter().map(|s| (*s).to_owned()).collect();
        }
    }

    impl GameEngineBridge for MockRoundBridge {
        fn print(&mut self, _text: &str) {}
        fn error(&mut self, _text: &str) {}
        fn milliseconds(&self) -> i32 {
            1000
        }
        fn cvar_register(
            &mut self,
            name: &str,
            default_value: &str,
            _flags: u32,
        ) -> (i32, i32, f32, i32, String) {
            let val = self
                .cvars
                .entry(name.to_ascii_lowercase())
                .or_insert_with(|| default_value.to_owned())
                .clone();
            (1, 0, 0.0, 0, val)
        }
        fn cvar_update(&self, _handle: i32) -> Option<(i32, f32, i32, String)> {
            None
        }
        fn cvar_set(&mut self, name: &str, value: &str) {
            self.cvars
                .insert(name.to_ascii_lowercase(), value.to_owned());
        }
        fn cvar_integer(&self, name: &str) -> i32 {
            self.cvar_string(name).trim().parse::<i32>().unwrap_or(0)
        }
        fn cvar_string(&self, name: &str) -> String {
            self.cvars
                .get(&name.to_ascii_lowercase())
                .cloned()
                .unwrap_or_default()
        }
        fn argc(&self) -> usize {
            self.argv.len()
        }
        fn argv(&self, index: usize) -> String {
            self.argv.get(index).cloned().unwrap_or_default()
        }
        fn send_console_command(&mut self, _exec_when: i32, text: &str) {
            self.console_cmds.push(text.to_owned());
        }
        fn drop_client(&mut self, _client_num: i32, _reason: &str) {}
        fn send_server_command(&mut self, client_num: i32, text: &str) {
            self.server_cmds.push((client_num, text.to_owned()));
        }
        fn set_configstring(&mut self, index: u16, value: &str) {
            if value.is_empty() {
                self.configstrings.remove(&index);
            } else {
                self.configstrings.insert(index, value.to_owned());
            }
        }
        fn get_configstring(&self, index: u16) -> String {
            self.configstrings.get(&index).cloned().unwrap_or_default()
        }
        fn get_userinfo(&self, _client_num: i32) -> String {
            String::new()
        }
        fn set_userinfo(&mut self, _client_num: i32, _value: &str) {}
        fn get_serverinfo(&self) -> String {
            String::new()
        }
        fn trace(
            &self,
            _start: Vec3,
            _end: Vec3,
            _mins: Vec3,
            _maxs: Vec3,
            _pass_entity_num: i32,
            _content_mask: u32,
            _capsule: bool,
        ) -> etgold_physics::TraceResult {
            etgold_physics::TraceResult::default()
        }
        fn point_contents(&self, _point: Vec3, _pass_entity_num: i32) -> u32 {
            0
        }
        fn in_pvs(&self, _p1: Vec3, _p2: Vec3) -> bool {
            true
        }
        fn in_pvs_ignore_portals(&self, _p1: Vec3, _p2: Vec3) -> bool {
            true
        }
        fn adjust_area_portal_state(&mut self, _area1: i32, _area2: i32, _open: bool) {}
        fn areas_connected(&self, _area1: i32, _area2: i32) -> bool {
            true
        }
        fn entities_in_box(&self, _mins: Vec3, _maxs: Vec3, _max_count: usize) -> Vec<i32> {
            Vec::new()
        }
        fn get_usercmd(&self, _client_num: i32) -> etgold_net::UserCmd {
            etgold_net::UserCmd::default()
        }
        fn next_entity_token(&mut self) -> Option<String> {
            None
        }
        fn fs_get_file_list(&self, dir: &str, ext: &str) -> Vec<String> {
            if dir.eq_ignore_ascii_case("maps") && ext.eq_ignore_ascii_case("egw") {
                self.egw_files.clone()
            } else if dir.eq_ignore_ascii_case("maps") && ext.eq_ignore_ascii_case("bsp") {
                self.bsp_files.clone()
            } else {
                Vec::new()
            }
        }
        fn fs_open_read(&mut self, _path: &str) -> Option<(i32, i32)> {
            None
        }
        fn fs_open_write(&mut self, _path: &str, _append: bool, _sync: bool) -> Option<i32> {
            None
        }
        fn fs_read(&mut self, _handle: i32, _len: usize) -> Vec<u8> {
            Vec::new()
        }
        fn fs_write(&mut self, _handle: i32, _data: &[u8]) -> usize {
            0
        }
        fn fs_rename(&mut self, _from: &str, _to: &str) -> bool {
            false
        }
        fn fs_seek(&mut self, _handle: i32, _offset: i64, _origin: i32) -> i32 {
            -1
        }
        fn fs_tell(&mut self, _handle: i32) -> i32 {
            -1
        }
        fn fs_close(&mut self, _handle: i32) {}
        fn set_brush_model(
            &mut self,
            _entity_num: i32,
            _model_name: &str,
        ) -> Option<(i32, Vec3, Vec3)> {
            None
        }
        fn link_entity(&mut self, _entity: etgold_physics::LinkedEntity) {}
        fn unlink_entity(&mut self, _entity_num: i32) {}
        fn collision_world(&self) -> &dyn CollisionWorld {
            &self.world
        }
        fn fatal_error(&self) -> Option<&str> {
            None
        }
    }

    #[test]
    fn intermission_map_vote_broadcasts_list_tallies_and_rotates_to_winner() {
        use crate::game_abi::GameHost;

        let mut host = NativeVehicleGameHost::new();
        let mut bridge = MockRoundBridge::new();
        bridge.cvar_set("gamestate", &GS_PLAYING.to_string());
        bridge.cvar_set("mapname", "iron_valley");
        bridge.cvar_set("sv_mapRotation", "iron_valley desert_outpost alpine");
        bridge.cvar_set("g_intermissionTime", "30");
        host.init(1_000, 7, true, &mut bridge).unwrap();

        // Connect two humans (slots 0, 1) and one bot (slot 2).
        for (cid, is_bot) in [(0, false), (1, false), (2, true)] {
            host.client_connect(cid, true, is_bot, &mut bridge).unwrap();
            host.client_begin(cid, &mut bridge).unwrap();
        }

        // `immapvote` outside intermission is rejected.
        bridge.set_cmd(&["immapvote", "1"]);
        host.client_command(0, &mut bridge).unwrap();
        assert!(host.round.map_vote.votes.is_empty());

        // Enter intermission: broadcasts `immaplist` and initial `imvotetally`.
        let has_bcast = |b: &MockRoundBridge, expected: &str| {
            b.server_cmds
                .iter()
                .any(|(to, cmd)| *to == -1 && cmd == expected)
        };
        bridge.server_cmds.clear();
        host.log_exit("Timelimit hit.", &mut bridge);
        host.run_frame(2_000, &mut bridge).unwrap();
        assert!(host.round.in_intermission);
        assert!(has_bcast(
            &bridge,
            "immaplist 0 iron_valley 0 0 0 desert_outpost 1 0 0 alpine 2 0 0",
        ));
        assert!(has_bcast(&bridge, "imvotetally 0 2 0 0 0 0"));

        // Bots and out-of-range indices are rejected without changing the tally.
        bridge.server_cmds.clear();
        bridge.set_cmd(&["immapvote", "1"]);
        host.client_command(2, &mut bridge).unwrap();
        bridge.set_cmd(&["immapvote", "99"]);
        host.client_command(0, &mut bridge).unwrap();
        bridge.set_cmd(&["immapvote", "-1"]);
        host.client_command(0, &mut bridge).unwrap();
        assert!(host.round.map_vote.votes.is_empty());
        let any_tally = bridge
            .server_cmds
            .iter()
            .any(|(_, cmd)| cmd.starts_with("imvotetally"));
        assert!(!any_tally);

        // Human 0 votes via `immapvote 1`, human 1 votes via `mapvote 1` (client UI wire cmd).
        bridge.set_cmd(&["immapvote", "1"]);
        host.client_command(0, &mut bridge).unwrap();
        assert!(has_bcast(&bridge, "imvotetally 1 2 0 0 1 0"));
        assert_ne!(host.client_player_state(0).e_flags & EF_VOTED, 0);

        bridge.server_cmds.clear();
        bridge.set_cmd(&["mapvote", "1"]);
        host.client_command(1, &mut bridge).unwrap();
        assert!(has_bcast(&bridge, "imvotetally 2 2 0 0 2 0"));
        assert_eq!(
            bridge.cvar_string("g_intermissionVotedMap"),
            "desert_outpost"
        );

        // Intermission expires -> server rotates to the winning voted map!
        bridge.console_cmds.clear();
        host.run_frame(32_000, &mut bridge).unwrap();
        assert_eq!(bridge.console_cmds, vec!["map desert_outpost".to_owned()]);
    }

    #[test]
    fn intermission_falls_back_to_nextmap_when_no_map_votes_cast() {
        use crate::game_abi::GameHost;

        let mut host = NativeVehicleGameHost::new();
        let mut bridge = MockRoundBridge::new();
        bridge.cvar_set("gamestate", &GS_PLAYING.to_string());
        bridge.cvar_set("sv_mapRotation", "iron_valley desert_outpost");
        bridge.cvar_set("g_intermissionTime", "10");
        host.init(1_000, 7, true, &mut bridge).unwrap();
        host.client_connect(0, true, false, &mut bridge).unwrap();
        host.client_begin(0, &mut bridge).unwrap();

        host.log_exit("Timelimit hit.", &mut bridge);
        host.run_frame(2_000, &mut bridge).unwrap();
        bridge.console_cmds.clear();
        host.run_frame(12_000, &mut bridge).unwrap();
        assert_eq!(bridge.console_cmds, vec!["nextmap".to_owned()]);
    }
}
