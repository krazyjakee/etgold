//! Round flow on the Native host: the ET:Legacy qagame game-state machine `GS_WARMUP` ->
//! `GS_WARMUP_COUNTDOWN` -> `map_restart` -> `GS_PLAYING` -> `G_LogExit` -> `BeginIntermission`
//! (`GS_INTERMISSION`, `PM_INTERMISSION`) -> `CheckIntermissionExit` -> `ExitLevel` (`nextmap`).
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

mod map_vote;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use etgold_cvar::CvarFlags;
use etgold_net::CS_TERRITORY_META;
use etgold_physics::{CollisionWorld, EntityFlags, PmType};
use glam::Vec3;

pub(in crate::vehicles) use map_vote::IntermissionMapVote;
use map_vote::{MAX_MAP_HISTORY, build_imvotetally_command, winning_map_vote};

use super::NativeVehicleGameHost;
use super::follow::FollowState;
use crate::game_abi::{GameEngineBridge, sanitized_player_name};
use crate::interest::EntityTeam;
use crate::vehicles::player::{NativePlayer, TeamChoice, parse_team_command};
use crate::vehicles::{parse_entity_blocks, parse_team, parse_vec3};

pub(in crate::vehicles) const GS_PLAYING: i32 = 0;
pub(in crate::vehicles) const GS_WARMUP_COUNTDOWN: i32 = 1;
pub(in crate::vehicles) const GS_WARMUP: i32 = 2;
pub(in crate::vehicles) const GS_INTERMISSION: i32 = 3;

/// `CS_WARMUP` (`5`): level time the countdown restarts the map.
const CS_WARMUP: u16 = 5;
const CS_INTERMISSION: u16 = 12;
/// `CS_MULTI_MAPWINNER` (`14`): `\w\0` Axis, `\w\1` Allies, `\w\-1` none.
const CS_MULTI_MAPWINNER: u16 = 14;
/// `CS_WOLFINFO` (`21`): `\gamestate\N`.
const CS_WOLFINFO: u16 = 21;
const CS_INTERMISSION_START_TIME: u16 = 36;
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

/// Classic-only commands that do not exist on ETGold Native servers: handled as clean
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
    /// Post-match map vote candidates and ballots for the active intermission.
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
pub(super) fn set_map_winner(engine: &mut dyn GameEngineBridge, winner: Option<EntityTeam>) {
    let w = match winner {
        Some(EntityTeam::Axis) => "0",
        Some(EntityTeam::Allies) => "1",
        _ => "-1",
    };
    engine.set_configstring(CS_MULTI_MAPWINNER, &format!("\\w\\{w}"));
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
        if !restart && let Some(cur) = etgold_vfs::sanitize_map_stem(&engine.cvar_string("mapname"))
        {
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
        self.follow_end_frame(now, engine.collision_world());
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
        if self.world_ents.scenario_ending() {
            if let Some(winner) = self.world_ents.scenario_winner(now) {
                set_map_winner(engine, Some(winner));
                self.log_exit("Scenario EndRound.", engine);
            }
            return;
        }
        if let Some(winner) = self
            .world_ents
            .hold_winner()
            .or_else(|| self.authored_round_winner())
        {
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
            if let Some(team) = self.world_ents.scenario_timeout_winner() {
                set_map_winner(engine, Some(team));
            }
            self.log_exit("Timelimit hit.", engine);
        }
    }

    /// `egw_win_objectives` against the live objective states (including carryable dropoff zones).
    fn authored_round_winner(&self) -> Option<EntityTeam> {
        self.objectives.win_objective_winner(
            &self.round.map.win_objectives,
            self.round.map.defending_team,
        )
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
        if self.round.in_intermission || self.world_ents.scenario_ending() {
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
