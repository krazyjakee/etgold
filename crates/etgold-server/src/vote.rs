//! Built-in W:ET / ET:Legacy `callvote` and `vote` state machine for pure-Rust game hosts
//! ([`crate::NativeVehicleGameHost`] and [`crate::BuiltinClassicGameHost`]) and
//! [`crate::DedicatedServer`] scaled vote-kick integration (#81).
//!
//! Uses the standard `CS_VOTE_*` configstrings (`6..=9`) so clients display the native vote HUD
//! and players can vote with `F1` (`vote yes`) / `F2` (`vote no`) or call map/kick votes while on
//! an ETGold World (`.egw`) map or without an external `qagame` module.

use std::collections::{HashMap, HashSet};

use etgold_cvar::{CvarFlags, InfoString};

use crate::anticheat::suspicion_scaled_votekick_threshold;
use crate::game_abi::GameEngineBridge;

/// `CS_VOTE_TIME` (`6`): server timestamp (ms) when the active vote started.
pub const CS_VOTE_TIME: u16 = 6;
/// `CS_VOTE_STRING` (`7`): human-readable vote prompt displayed on the HUD.
pub const CS_VOTE_STRING: u16 = 7;
/// `CS_VOTE_YES` (`8`): current "yes" ballot count.
pub const CS_VOTE_YES: u16 = 8;
/// `CS_VOTE_NO` (`9`): current "no" ballot count.
pub const CS_VOTE_NO: u16 = 9;

/// Standard W:ET callvote duration (30 seconds).
pub const VOTE_DURATION_MS: i32 = 30_000;

/// ET:Legacy `vote_limit` default (`g_cvars.c`): votes a client may call per map. `<= 0` disables
/// the limit.
pub const VOTE_LIMIT_DEFAULT: i32 = 5;

/// ET:Legacy `vote_percent` default: a standard vote passes once `yes > vote_percent% × voters`.
const VOTE_PERCENT: usize = 50;

/// `CV_SVF_KICK` (`vote_allow_kick == 0`).
pub const VOTE_FLAG_KICK: u32 = 1 << 2;
/// `CV_SVF_MAP` (`vote_allow_map == 0`).
pub const VOTE_FLAG_MAP: u32 = 1 << 3;
/// `CV_SVF_NEXTMAP` (`vote_allow_nextmap == 0`).
pub const VOTE_FLAG_NEXTMAP: u32 = 1 << 6;
/// `CV_SVF_MAPRESTART` (`vote_allow_maprestart == 0`).
pub const VOTE_FLAG_MAPRESTART: u32 = 1 << 21;
/// All 23 `CV_SVF_*` vote bits (`etmain/ui/menudef.h`, `0..=22`).
pub const VOTE_FLAGS_ALL: u32 = (1 << 23) - 1;
/// Vote kinds implemented by [`CallVoteManager`] on the Native server.
pub const NATIVE_SUPPORTED_VOTE_FLAGS: u32 =
    VOTE_FLAG_KICK | VOTE_FLAG_MAP | VOTE_FLAG_NEXTMAP | VOTE_FLAG_MAPRESTART;
/// Vote bits that are unsupported on the Native server and therefore always disabled in
/// `CS_SERVERINFO` `voteFlags` so the client vote menu greys them out accurately.
pub const NATIVE_UNSUPPORTED_VOTE_FLAGS: u32 = VOTE_FLAGS_ALL & !NATIVE_SUPPORTED_VOTE_FLAGS;

/// `(cvar_name, CV_SVF_* disabled bit)` pairs supported on the Native host.
const NATIVE_VOTE_ALLOW_CVARS: &[(&str, u32)] = &[
    ("vote_allow_kick", VOTE_FLAG_KICK),
    ("vote_allow_map", VOTE_FLAG_MAP),
    ("vote_allow_nextmap", VOTE_FLAG_NEXTMAP),
    ("vote_allow_maprestart", VOTE_FLAG_MAPRESTART),
];

#[derive(Debug, Clone, Copy, PartialEq)]
enum VoteKind {
    Standard,
    Kick {
        target_client: i32,
        threshold_override: Option<usize>,
        target_suspicion: f32,
    },
}

/// Active callvote state tracked by a built-in [`crate::GameHost`] or [`crate::DedicatedServer`].
#[derive(Debug, Clone)]
struct ActiveCallVote {
    start_time_ms: i32,
    prompt: String,
    action_cmd: String,
    kind: VoteKind,
    ballots: HashMap<i32, bool>,
}

/// Manages `callvote` (`map`, `maprestart`, `nextmap`, `kick`) and `vote` (`yes`/`no`) for
/// built-in pure-Rust game hosts and scaled vote-kicks (#81).
#[derive(Debug, Default)]
pub struct CallVoteManager {
    active: Option<ActiveCallVote>,
    last_level_time_ms: i32,
    /// Client slots connected as bots (`SVF_BOT`); they never vote nor count as voters.
    bot_clients: HashSet<i32>,
    /// Votes called per client this map (`pers.voteCount`), checked against `vote_limit`.
    votes_called: HashMap<i32, i32>,
    /// Last `voteFlags` bitmask published to `CS_SERVERINFO` by the Native host.
    published_vote_flags: Option<u32>,
}

impl CallVoteManager {
    /// Returns `true` if a vote is currently in progress.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Return the target client slot if the active vote is a kick vote.
    #[must_use]
    pub const fn active_kick_target(&self) -> Option<i32> {
        match self.active {
            Some(ActiveCallVote {
                kind: VoteKind::Kick { target_client, .. },
                ..
            }) => Some(target_client),
            _ => None,
        }
    }

    /// Compute the required "yes" vote count for the currently active vote given `active_players`.
    #[must_use]
    pub fn required_yes_votes(&self, active_players: usize) -> Option<usize> {
        let vote = self.active.as_ref()?;
        let voters = active_players.max(vote.ballots.len()).max(1);
        Some(match vote.kind {
            VoteKind::Standard => voters / 2 + 1,
            VoteKind::Kick {
                threshold_override,
                target_suspicion,
                ..
            } => threshold_override
                .unwrap_or_else(|| suspicion_scaled_votekick_threshold(voters, target_suspicion))
                .clamp(1, voters),
        })
    }

    /// Reset any active vote (e.g. on map init or shutdown). Per-map `vote_limit` counters reset
    /// too (ET keeps them in `client->pers`, cleared on every level load).
    pub fn reset(&mut self, engine: &mut dyn GameEngineBridge) {
        if self.active.take().is_some() {
            clear_vote_configstrings(engine);
        }
        self.last_level_time_ms = 0;
        self.votes_called.clear();
    }

    /// Clear vote state without touching engine configstrings (used during shutdown).
    pub fn clear_local(&mut self) {
        self.active = None;
        self.last_level_time_ms = 0;
        self.votes_called.clear();
        self.bot_clients.clear();
        self.published_vote_flags = None;
    }

    /// Register the Native server's `g_allowVote`, `vote_limit`, `vote_allow_*`, and
    /// `CVAR_SERVERINFO` `voteFlags` cvars and publish the initial disabled-vote bitmask.
    pub fn init_native_vote_cvars(&mut self, engine: &mut dyn GameEngineBridge) {
        let archive = CvarFlags::ARCHIVE.bits();
        let _ = engine.cvar_register("g_allowVote", "1", archive);
        let _ = engine.cvar_register("vote_limit", &VOTE_LIMIT_DEFAULT.to_string(), archive);
        for &(name, _) in NATIVE_VOTE_ALLOW_CVARS {
            let _ = engine.cvar_register(name, "1", archive);
        }
        let flags = compute_native_vote_flags(engine);
        let flags_str = flags.to_string();
        let _ = engine.cvar_register("voteFlags", &flags_str, CvarFlags::SERVERINFO.bits());
        engine.cvar_set("voteFlags", &flags_str);
        self.published_vote_flags = Some(flags);
    }

    /// Recompute `voteFlags` from `g_allowVote` / `vote_allow_*` and update `CS_SERVERINFO` when
    /// any toggle changed.
    pub fn sync_native_vote_flags(&mut self, engine: &mut dyn GameEngineBridge) {
        let flags = compute_native_vote_flags(engine);
        if self.published_vote_flags != Some(flags) {
            engine.cvar_set("voteFlags", &flags.to_string());
            self.published_vote_flags = Some(flags);
        }
    }

    /// Record whether `client_num` connected as a bot (`GAME_CLIENT_CONNECT` `isBot`). Bots are
    /// excluded from the electorate like ET's `numVotingClients` (`CalculateRanks` skips
    /// `SVF_BOT`) and their ballots are ignored.
    pub fn set_bot_client(&mut self, client_num: i32, is_bot: bool) {
        if is_bot {
            self.bot_clients.insert(client_num);
        } else {
            self.bot_clients.remove(&client_num);
        }
    }

    /// Returns `true` if `client_num` was registered as a bot via [`Self::set_bot_client`].
    #[must_use]
    pub fn is_bot_client(&self, client_num: i32) -> bool {
        self.bot_clients.contains(&client_num)
    }

    /// Remove a disconnecting player's ballot and refresh tallies. If the disconnecting player was
    /// the target of an active kick vote, cancel the vote so a new player reusing that slot can
    /// never be kicked (#81).
    pub fn client_disconnected(
        &mut self,
        client_num: i32,
        active_players: usize,
        engine: &mut dyn GameEngineBridge,
    ) {
        self.bot_clients.remove(&client_num);
        self.votes_called.remove(&client_num);
        if self.active_kick_target() == Some(client_num) {
            self.active = None;
            clear_vote_configstrings(engine);
            engine.send_server_command(-1, "cpm \"Vote cancelled: target disconnected.\"");
            return;
        }
        if let Some(vote) = self.active.as_mut()
            && vote.ballots.remove(&client_num).is_some()
        {
            sync_vote_counts(vote, engine);
            self.evaluate(self.last_level_time_ms, active_players, engine);
        }
    }

    /// Start a scaled vote-kick against `target_client` using [`crate::scaled_votekick_threshold`]
    /// / [`suspicion_scaled_votekick_threshold`] (or an explicit `threshold_override`).
    ///
    /// Returns `true` if the vote was started (or resolved immediately). On passage, queues
    /// `clientkick <target_client> "Voted off the server"` for [`crate::DedicatedServer`].
    #[allow(clippy::too_many_arguments)]
    pub fn start_kick_vote(
        &mut self,
        caller_client: i32,
        target_client: i32,
        target_name: &str,
        target_suspicion: f32,
        threshold_override: Option<usize>,
        active_players: usize,
        level_time_ms: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        self.last_level_time_ms = level_time_ms;
        if self.active.is_some() {
            engine.send_server_command(caller_client, "cpm \"A vote is already in progress.\"");
            return false;
        }
        if !vote_cvar_enabled(engine, "g_allowVote") {
            engine.send_server_command(caller_client, "cpm \"Voting is disabled on this server.\"");
            return false;
        }
        if !vote_cvar_enabled(engine, "vote_allow_kick") {
            engine.send_server_command(
                caller_client,
                "cpm \"Voting for kick is disabled on this server.\"",
            );
            return false;
        }
        if !(0..256).contains(&target_client) {
            engine.send_server_command(caller_client, "cpm \"Invalid kick target.\"");
            return false;
        }
        if target_client == caller_client {
            engine
                .send_server_command(caller_client, "cpm \"You cannot call a kick on yourself.\"");
            return false;
        }

        let safe_name = sanitize_display_name(target_name);
        let voters = active_players.max(1);
        let required = threshold_override
            .unwrap_or_else(|| suspicion_scaled_votekick_threshold(voters, target_suspicion))
            .clamp(1, voters);
        let prompt = format!("Kick {safe_name} (slot {target_client})");
        let action_cmd = format!("clientkick {target_client} \"Voted off the server\"");

        let mut ballots = HashMap::new();
        ballots.insert(caller_client, true);
        let vote = ActiveCallVote {
            start_time_ms: level_time_ms.max(1),
            prompt,
            action_cmd,
            kind: VoteKind::Kick {
                target_client,
                threshold_override,
                target_suspicion,
            },
            ballots,
        };
        engine.set_configstring(CS_VOTE_TIME, &vote.start_time_ms.to_string());
        engine.set_configstring(CS_VOTE_STRING, &vote.prompt);
        sync_vote_counts(&vote, engine);
        engine.send_server_command(
            -1,
            &format!("cpm \"Vote called: {} (need {required} yes)\"", vote.prompt),
        );
        self.active = Some(vote);
        self.evaluate(level_time_ms, active_players, engine);
        true
    }

    /// Handle a client command if it is `callvote` (`cv`) or `vote`.
    ///
    /// Returns `true` if the command was consumed.
    pub fn handle_client_command(
        &mut self,
        client_num: i32,
        active_players: usize,
        level_time_ms: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        self.last_level_time_ms = level_time_ms;
        let cmd = engine.argv(0);
        if cmd.eq_ignore_ascii_case("callvote") || cmd.eq_ignore_ascii_case("cv") {
            self.handle_callvote(client_num, active_players, level_time_ms, engine);
            return true;
        }
        if cmd.eq_ignore_ascii_case("vote") {
            self.handle_vote(client_num, active_players, level_time_ms, engine);
            return true;
        }
        false
    }

    /// Advance active vote timer and check majority/quorum/timeout resolution.
    pub fn tick(
        &mut self,
        level_time_ms: i32,
        active_players: usize,
        engine: &mut dyn GameEngineBridge,
    ) {
        self.last_level_time_ms = level_time_ms;
        self.evaluate(level_time_ms, active_players, engine);
    }

    fn handle_callvote(
        &mut self,
        client_num: i32,
        active_players: usize,
        level_time_ms: i32,
        engine: &mut dyn GameEngineBridge,
    ) {
        if self.bot_clients.contains(&client_num) {
            return;
        }
        if self.active.is_some() {
            engine.send_server_command(client_num, "cpm \"A vote is already in progress.\"");
            return;
        }
        if !vote_cvar_enabled(engine, "g_allowVote") {
            engine.send_server_command(client_num, "cpm \"Voting is disabled on this server.\"");
            return;
        }
        // g_cmds.c:Cmd_CallVote_f: `vote_limit` votes per client per map (default 5).
        let limit = vote_limit(engine);
        if limit > 0 && self.votes_called.get(&client_num).copied().unwrap_or(0) >= limit {
            engine.send_server_command(
                client_num,
                &format!("cp \"You have already called the maximum number of votes ({limit}).\""),
            );
            return;
        }
        if engine.argc() < 2 {
            engine.send_server_command(
                client_num,
                "print \"Usage: callvote <map <name> | maprestart | nextmap | kick <slot>>\n\"",
            );
            return;
        }

        let sub = engine.argv(1);
        if sub.eq_ignore_ascii_case("kick") || sub.eq_ignore_ascii_case("clientkick") {
            if engine.argc() < 3 {
                engine.send_server_command(client_num, "cpm \"Usage: callvote kick <slot>\"");
                return;
            }
            let raw_target = engine.argv(2);
            let Ok(target_slot) = raw_target.trim().parse::<i32>() else {
                engine.send_server_command(client_num, "cpm \"Usage: callvote kick <slot>\"");
                return;
            };
            if !(0..256).contains(&target_slot) {
                engine.send_server_command(client_num, "cpm \"Invalid kick target.\"");
                return;
            }
            let userinfo = engine.get_userinfo(target_slot);
            if userinfo.is_empty() {
                engine.send_server_command(client_num, "cpm \"Player not found.\"");
                return;
            }
            let parsed = InfoString::parse(&userinfo);
            let name = parsed.get("name").unwrap_or("player");
            if self.start_kick_vote(
                client_num,
                target_slot,
                name,
                0.0,
                None,
                active_players,
                level_time_ms,
                engine,
            ) {
                *self.votes_called.entry(client_num).or_insert(0) += 1;
            }
            return;
        }

        let (prompt, action_cmd) = if sub.eq_ignore_ascii_case("map") {
            if !vote_cvar_enabled(engine, "vote_allow_map") {
                engine.send_server_command(
                    client_num,
                    "cpm \"Voting for map is disabled on this server.\"",
                );
                return;
            }
            if engine.argc() < 3 {
                engine.send_server_command(client_num, "cpm \"Usage: callvote map <mapname>\"");
                return;
            }
            let raw_map = engine.argv(2);
            let Some(map_name) = sanitize_map_stem(&raw_map) else {
                engine.send_server_command(client_num, "cpm \"Invalid map name.\"");
                return;
            };
            let probe = format!("maps/{map_name}.bsp");
            if let Some((handle, _len)) = engine.fs_open_read(&probe) {
                engine.fs_close(handle);
            } else {
                engine.send_server_command(
                    client_num,
                    &format!("cpm \"Can't find map '{map_name}' on server.\""),
                );
                return;
            }
            (
                format!("Change map to {map_name}"),
                format!("map {map_name}"),
            )
        } else if sub.eq_ignore_ascii_case("maprestart") {
            if !vote_cvar_enabled(engine, "vote_allow_maprestart") {
                engine.send_server_command(
                    client_num,
                    "cpm \"Voting for maprestart is disabled on this server.\"",
                );
                return;
            }
            ("Restart map".to_owned(), "map_restart 0".to_owned())
        } else if sub.eq_ignore_ascii_case("nextmap") {
            if !vote_cvar_enabled(engine, "vote_allow_nextmap") {
                engine.send_server_command(
                    client_num,
                    "cpm \"Voting for nextmap is disabled on this server.\"",
                );
                return;
            }
            ("Next map".to_owned(), "nextmap".to_owned())
        } else {
            engine.send_server_command(
                client_num,
                "cpm \"Unsupported vote (available: map, maprestart, nextmap, kick).\"",
            );
            return;
        };

        let mut ballots = HashMap::new();
        ballots.insert(client_num, true);
        let vote = ActiveCallVote {
            start_time_ms: level_time_ms.max(1),
            prompt,
            action_cmd,
            kind: VoteKind::Standard,
            ballots,
        };
        engine.set_configstring(CS_VOTE_TIME, &vote.start_time_ms.to_string());
        engine.set_configstring(CS_VOTE_STRING, &vote.prompt);
        sync_vote_counts(&vote, engine);
        engine.send_server_command(-1, &format!("cpm \"Vote called: {}\"", vote.prompt));
        self.active = Some(vote);
        *self.votes_called.entry(client_num).or_insert(0) += 1;
        self.evaluate(level_time_ms, active_players, engine);
    }

    fn handle_vote(
        &mut self,
        client_num: i32,
        active_players: usize,
        level_time_ms: i32,
        engine: &mut dyn GameEngineBridge,
    ) {
        if self.bot_clients.contains(&client_num) {
            return;
        }
        let Some(vote) = self.active.as_mut() else {
            engine.send_server_command(client_num, "cpm \"No vote in progress.\"");
            return;
        };
        let choice = engine.argv(1);
        let yes = if choice.eq_ignore_ascii_case("yes")
            || choice.eq_ignore_ascii_case("y")
            || choice == "1"
        {
            true
        } else if choice.eq_ignore_ascii_case("no")
            || choice.eq_ignore_ascii_case("n")
            || choice == "0"
        {
            false
        } else {
            return;
        };

        if vote.ballots.insert(client_num, yes) == Some(yes) {
            return;
        }
        sync_vote_counts(vote, engine);
        self.evaluate(level_time_ms, active_players, engine);
    }

    fn evaluate(
        &mut self,
        level_time_ms: i32,
        active_players: usize,
        engine: &mut dyn GameEngineBridge,
    ) {
        let Some(vote) = self.active.as_ref() else {
            return;
        };
        let (yes, no) = tally(vote);
        let voters = active_players.max(vote.ballots.len()).max(1);
        let timed_out = level_time_ms.saturating_sub(vote.start_time_ms) >= VOTE_DURATION_MS;

        let (passed, failed) = match vote.kind {
            // g_main.c:G_CheckVoteInfo: pass on `yes > vote_percent% × numVotingClients`; fail
            // early on `no > 1 && no >= threshold`; a vote still short of a majority when
            // `VOTE_TIME` runs out FAILS ("Not enough voters to pass vote").
            VoteKind::Standard => {
                let threshold = VOTE_PERCENT * voters / 100;
                let passed = yes > threshold;
                let failed = !passed && ((no > 1 && no >= threshold) || timed_out);
                (passed, failed)
            }
            VoteKind::Kick {
                threshold_override,
                target_suspicion,
                ..
            } => {
                let required = threshold_override
                    .unwrap_or_else(|| {
                        suspicion_scaled_votekick_threshold(voters, target_suspicion)
                    })
                    .clamp(1, voters);
                let remaining = voters.saturating_sub(yes + no);
                let passed = yes >= required && yes > no;
                let impossible = yes + remaining < required || no >= yes + remaining;
                let failed = !passed && (impossible || timed_out);
                (passed, failed)
            }
        };

        if !passed && !failed {
            return;
        }

        let Some(finished) = self.active.take() else {
            return;
        };
        clear_vote_configstrings(engine);
        if passed {
            engine.send_server_command(-1, "cpm \"^5Vote passed.\"");
            engine.send_console_command(0, &finished.action_cmd);
        } else if timed_out {
            engine.send_server_command(
                -1,
                "cpm \"^1Vote TIMEOUT! Not enough voters to pass vote.\"",
            );
        } else {
            engine.send_server_command(-1, "cpm \"^1Vote failed.\"");
        }
    }
}

/// Compute the `CS_SERVERINFO` `voteFlags` disabled-vote bitmask (`G_voteFlags`) for the Native
/// server: every unsupported vote bit is set (disabled), plus any supported `vote_allow_*` cvar
/// set to `0` (or all bits when `g_allowVote` is `0`).
#[must_use]
pub fn compute_native_vote_flags(engine: &dyn GameEngineBridge) -> u32 {
    if !vote_cvar_enabled(engine, "g_allowVote") {
        return VOTE_FLAGS_ALL;
    }
    let mut flags = NATIVE_UNSUPPORTED_VOTE_FLAGS;
    for &(name, bit) in NATIVE_VOTE_ALLOW_CVARS {
        if !vote_cvar_enabled(engine, name) {
            flags |= bit;
        }
    }
    flags
}

/// Whether a boolean vote cvar (`g_allowVote` / `vote_allow_*`) permits voting. Unset or empty
/// defaults to allowed (`true`); `"0"` disables it.
fn vote_cvar_enabled(engine: &dyn GameEngineBridge, name: &str) -> bool {
    let raw = engine.cvar_string(name);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    trimmed.parse::<i32>().unwrap_or(1) != 0
}

/// Current `vote_limit` (ET:Legacy default [`VOTE_LIMIT_DEFAULT`] when unset or unparsable).
fn vote_limit(engine: &dyn GameEngineBridge) -> i32 {
    engine
        .cvar_string("vote_limit")
        .trim()
        .parse::<i32>()
        .unwrap_or(VOTE_LIMIT_DEFAULT)
}

fn tally(vote: &ActiveCallVote) -> (usize, usize) {
    let mut yes = 0usize;
    let mut no = 0usize;
    for &ballot in vote.ballots.values() {
        if ballot {
            yes += 1;
        } else {
            no += 1;
        }
    }
    (yes, no)
}

fn sync_vote_counts(vote: &ActiveCallVote, engine: &mut dyn GameEngineBridge) {
    let (yes, no) = tally(vote);
    engine.set_configstring(CS_VOTE_YES, &yes.to_string());
    engine.set_configstring(CS_VOTE_NO, &no.to_string());
}

fn clear_vote_configstrings(engine: &mut dyn GameEngineBridge) {
    engine.set_configstring(CS_VOTE_TIME, "");
    engine.set_configstring(CS_VOTE_STRING, "");
    engine.set_configstring(CS_VOTE_YES, "");
    engine.set_configstring(CS_VOTE_NO, "");
}

fn sanitize_display_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| !c.is_control() && !matches!(c, '"' | ';' | '\\'))
        .take(36)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "player".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Validate and normalize a user-supplied map name for `callvote map <name>`, rejecting path
/// traversal, quotes, whitespace, or command separators.
fn sanitize_map_stem(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let stripped = lower.strip_prefix("maps/").unwrap_or(&lower);
    let stem = stripped
        .strip_suffix(".bsp")
        .or_else(|| stripped.strip_suffix(".egw"))
        .unwrap_or(stripped);
    if stem.is_empty()
        || stem.len() > 64
        || !stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        || stem.contains("..")
    {
        return None;
    }
    Some(stem.to_owned())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashSet};

    use etgold_net::UserCmd;
    use etgold_physics::{CollisionWorld, IbspCollisionWorld, LinkedEntity, TraceResult};
    use glam::Vec3;

    use super::*;

    struct MockBridge {
        argv: Vec<String>,
        existing_files: HashSet<String>,
        userinfos: HashMap<i32, String>,
        cvars: HashMap<String, (String, u32)>,
        configstrings: BTreeMap<u16, String>,
        console_cmds: Vec<String>,
        server_cmds: Vec<(i32, String)>,
        world: IbspCollisionWorld,
    }

    impl MockBridge {
        fn new(files: &[&str]) -> Self {
            Self {
                argv: Vec::new(),
                existing_files: files.iter().map(|s| (*s).to_owned()).collect(),
                userinfos: HashMap::new(),
                cvars: HashMap::new(),
                configstrings: BTreeMap::new(),
                console_cmds: Vec::new(),
                server_cmds: Vec::new(),
                world: IbspCollisionWorld::empty(),
            }
        }

        fn set_cmd(&mut self, tokens: &[&str]) {
            self.argv = tokens.iter().map(|s| (*s).to_owned()).collect();
        }
    }

    impl GameEngineBridge for MockBridge {
        fn print(&mut self, _text: &str) {}
        fn error(&mut self, _text: &str) {}
        fn milliseconds(&self) -> i32 {
            1000
        }
        fn cvar_register(
            &mut self,
            name: &str,
            default_value: &str,
            flags: u32,
        ) -> (i32, i32, f32, i32, String) {
            let key = name.to_ascii_lowercase();
            let entry = self
                .cvars
                .entry(key)
                .or_insert_with(|| (default_value.to_owned(), flags));
            entry.1 |= flags;
            let val = entry.0.clone();
            let f = val.trim().parse::<f32>().unwrap_or(0.0);
            let i = val.trim().parse::<i32>().unwrap_or(f as i32);
            (1, 0, f, i, val)
        }
        fn cvar_update(&self, _handle: i32) -> Option<(i32, f32, i32, String)> {
            None
        }
        fn cvar_set(&mut self, name: &str, value: &str) {
            let key = name.to_ascii_lowercase();
            self.cvars
                .entry(key)
                .and_modify(|e| e.0 = value.to_owned())
                .or_insert_with(|| (value.to_owned(), 0));
        }
        fn cvar_integer(&self, name: &str) -> i32 {
            self.cvar_string(name).trim().parse::<i32>().unwrap_or(0)
        }
        fn cvar_string(&self, name: &str) -> String {
            self.cvars
                .get(&name.to_ascii_lowercase())
                .map(|(v, _)| v.clone())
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
        fn get_userinfo(&self, client_num: i32) -> String {
            self.userinfos.get(&client_num).cloned().unwrap_or_default()
        }
        fn set_userinfo(&mut self, client_num: i32, value: &str) {
            self.userinfos.insert(client_num, value.to_owned());
        }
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
        ) -> TraceResult {
            TraceResult::default()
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
        fn get_usercmd(&self, _client_num: i32) -> UserCmd {
            UserCmd::default()
        }
        fn next_entity_token(&mut self) -> Option<String> {
            None
        }
        fn fs_get_file_list(&self, _dir: &str, _ext: &str) -> Vec<String> {
            Vec::new()
        }
        fn fs_open_read(&mut self, path: &str) -> Option<(i32, i32)> {
            self.existing_files.contains(path).then_some((1, 16))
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
        fn link_entity(&mut self, _entity: LinkedEntity) {}
        fn unlink_entity(&mut self, _entity_num: i32) {}
        fn collision_world(&self) -> &dyn CollisionWorld {
            &self.world
        }
        fn fatal_error(&self) -> Option<&str> {
            None
        }
    }

    #[test]
    fn callvote_map_passes_on_majority_and_rejects_unknown_or_traversal_maps() {
        let mut mgr = CallVoteManager::default();
        let mut bridge = MockBridge::new(&["maps/iron_valley.bsp", "maps/oasis.bsp"]);

        // Traversal attempt is rejected.
        bridge.set_cmd(&["callvote", "map", "../secret"]);
        assert!(mgr.handle_client_command(0, 2, 1000, &mut bridge));
        assert!(bridge.console_cmds.is_empty());
        assert!(!bridge.configstrings.contains_key(&CS_VOTE_TIME));

        // Missing map is rejected.
        bridge.set_cmd(&["callvote", "map", "nonexistent"]);
        assert!(mgr.handle_client_command(0, 2, 1000, &mut bridge));
        assert!(bridge.console_cmds.is_empty());

        // Valid map starts a vote; with 2 players, 1 yes is not yet a majority.
        bridge.set_cmd(&["callvote", "map", "iron_valley"]);
        assert!(mgr.handle_client_command(0, 2, 1000, &mut bridge));
        assert_eq!(
            bridge.configstrings.get(&CS_VOTE_TIME).map(String::as_str),
            Some("1000")
        );
        assert_eq!(
            bridge
                .configstrings
                .get(&CS_VOTE_STRING)
                .map(String::as_str),
            Some("Change map to iron_valley")
        );
        assert_eq!(
            bridge.configstrings.get(&CS_VOTE_YES).map(String::as_str),
            Some("1")
        );
        assert!(bridge.console_cmds.is_empty());

        // Second player votes yes -> majority passes and queues `map iron_valley`.
        bridge.set_cmd(&["vote", "yes"]);
        assert!(mgr.handle_client_command(1, 2, 1500, &mut bridge));
        assert_eq!(bridge.console_cmds, vec!["map iron_valley".to_owned()]);
        assert!(!bridge.configstrings.contains_key(&CS_VOTE_TIME));
    }

    #[test]
    fn scaled_votekick_enforces_player_and_suspicion_scaled_quorum_and_cancels_on_disconnect() {
        let mut mgr = CallVoteManager::default();
        let mut bridge = MockBridge::new(&[]);
        bridge.set_userinfo(5, "\\name\\Suspect\\rate\\25000");

        // 64-player match with standard (0.0 suspicion) kick requires 23 yes votes.
        bridge.set_cmd(&["callvote", "kick", "5"]);
        assert!(mgr.handle_client_command(0, 64, 1000, &mut bridge));
        assert_eq!(mgr.active_kick_target(), Some(5));
        assert_eq!(mgr.required_yes_votes(64), Some(23));

        // 21 more yes votes (22 total) must NOT pass yet.
        bridge.set_cmd(&["vote", "yes"]);
        for voter in 1..22 {
            assert!(mgr.handle_client_command(voter, 64, 1500, &mut bridge));
        }
        assert!(bridge.console_cmds.is_empty());

        // 23rd yes vote passes and queues `clientkick 5`.
        assert!(mgr.handle_client_command(22, 64, 1600, &mut bridge));
        assert_eq!(
            bridge.console_cmds,
            vec!["clientkick 5 \"Voted off the server\"".to_owned()]
        );
        assert!(!mgr.is_active());
        bridge.console_cmds.clear();

        // High-suspicion target (score = 100.0) in 32-player match lowers quorum from 18 to 14.
        assert!(mgr.start_kick_vote(0, 5, "AimBot", 100.0, None, 32, 5000, &mut bridge));
        assert_eq!(mgr.required_yes_votes(32), Some(14));
        bridge.set_cmd(&["vote", "yes"]);
        for voter in 1..14 {
            assert!(mgr.handle_client_command(voter, 32, 5500, &mut bridge));
        }
        assert_eq!(
            bridge.console_cmds,
            vec!["clientkick 5 \"Voted off the server\"".to_owned()]
        );
        bridge.console_cmds.clear();

        // Target disconnecting cancels an active kick vote cleanly.
        assert!(mgr.start_kick_vote(0, 5, "Suspect", 0.0, None, 16, 10_000, &mut bridge));
        assert_eq!(mgr.active_kick_target(), Some(5));
        mgr.client_disconnected(5, 15, &mut bridge);
        assert!(!mgr.is_active());
        assert!(bridge.console_cmds.is_empty());
        assert!(!bridge.configstrings.contains_key(&CS_VOTE_TIME));
    }

    #[test]
    fn unopposed_vote_fails_on_timeout_like_g_check_vote_info() {
        let mut mgr = CallVoteManager::default();
        let mut bridge = MockBridge::new(&["maps/oasis.bsp"]);

        // 3 voters: the caller's automatic yes (1) is not > threshold (3 * 50 / 100 = 1).
        bridge.set_cmd(&["callvote", "maprestart"]);
        assert!(mgr.handle_client_command(0, 3, 1000, &mut bridge));
        assert!(mgr.is_active());

        // Still unresolved just before the 30 s limit.
        mgr.tick(1000 + VOTE_DURATION_MS - 1, 3, &mut bridge);
        assert!(mgr.is_active());

        // Timing out with 1 yes / 0 no FAILS (old behaviour passed `yes > no`).
        mgr.tick(1000 + VOTE_DURATION_MS, 3, &mut bridge);
        assert!(!mgr.is_active());
        assert!(bridge.console_cmds.is_empty());
        assert!(!bridge.configstrings.contains_key(&CS_VOTE_TIME));
    }

    #[test]
    fn single_no_does_not_fail_early_but_two_no_votes_do() {
        let mut mgr = CallVoteManager::default();
        let mut bridge = MockBridge::new(&[]);

        // 4 voters, threshold 2: a single no keeps the vote open (`voteNo > 1` rule).
        bridge.set_cmd(&["callvote", "nextmap"]);
        assert!(mgr.handle_client_command(0, 4, 1000, &mut bridge));
        bridge.set_cmd(&["vote", "no"]);
        assert!(mgr.handle_client_command(1, 4, 1200, &mut bridge));
        assert!(mgr.is_active());
        assert!(mgr.handle_client_command(2, 4, 1300, &mut bridge));
        assert!(!mgr.is_active());
        assert!(bridge.console_cmds.is_empty());
    }

    #[test]
    fn bots_are_ignored_as_voters_and_vote_limit_caps_calls_per_map() {
        let mut mgr = CallVoteManager::default();
        let mut bridge = MockBridge::new(&[]);
        mgr.set_bot_client(7, true);
        assert!(mgr.is_bot_client(7));

        // Bot callvote / vote commands are consumed but ignored.
        bridge.set_cmd(&["callvote", "maprestart"]);
        assert!(mgr.handle_client_command(7, 2, 1000, &mut bridge));
        assert!(!mgr.is_active());
        assert!(mgr.handle_client_command(0, 2, 1000, &mut bridge));
        bridge.set_cmd(&["vote", "yes"]);
        assert!(mgr.handle_client_command(7, 2, 1100, &mut bridge));
        assert!(mgr.is_active());
        assert!(bridge.console_cmds.is_empty());

        // Human second voter passes it; this was client 0's first called vote.
        assert!(mgr.handle_client_command(1, 2, 1200, &mut bridge));
        assert_eq!(bridge.console_cmds, vec!["map_restart 0".to_owned()]);

        // Calls 2..=5 are allowed (each times out), the 6th is refused (`vote_limit` 5).
        for n in 1..VOTE_LIMIT_DEFAULT {
            let start = 10_000 * (n + 1);
            bridge.set_cmd(&["callvote", "maprestart"]);
            assert!(mgr.handle_client_command(0, 2, start, &mut bridge));
            assert!(mgr.is_active());
            mgr.tick(start + VOTE_DURATION_MS, 2, &mut bridge);
            assert!(!mgr.is_active());
        }
        bridge.set_cmd(&["callvote", "maprestart"]);
        assert!(mgr.handle_client_command(0, 2, 200_000, &mut bridge));
        assert!(!mgr.is_active());

        // Another client still has its own budget; a new map resets everyone's.
        assert!(mgr.handle_client_command(1, 2, 200_000, &mut bridge));
        assert!(mgr.is_active());
        mgr.reset(&mut bridge);
        bridge.set_cmd(&["callvote", "maprestart"]);
        assert!(mgr.handle_client_command(0, 2, 1000, &mut bridge));
        assert!(mgr.is_active());

        // Disconnect forgets the bot flag.
        mgr.client_disconnected(7, 2, &mut bridge);
        assert!(!mgr.is_bot_client(7));
    }

    #[test]
    fn native_vote_flags_publish_supported_and_unsupported_bits_and_sync_changes() {
        let mut mgr = CallVoteManager::default();
        let mut bridge = MockBridge::new(&[]);

        mgr.init_native_vote_cvars(&mut bridge);
        let (val, flags) = bridge
            .cvars
            .get("voteflags")
            .expect("voteFlags cvar registered");
        assert_ne!(
            flags & CvarFlags::SERVERINFO.bits(),
            0,
            "voteFlags must carry CVAR_SERVERINFO"
        );
        let published: u32 = val.parse().expect("numeric voteFlags");
        assert_eq!(published, NATIVE_UNSUPPORTED_VOTE_FLAGS);
        // Supported votes are enabled (0 bits); unsupported votes are disabled (1 bits).
        assert_eq!(published & VOTE_FLAG_KICK, 0);
        assert_eq!(published & VOTE_FLAG_MAP, 0);
        assert_eq!(published & VOTE_FLAG_NEXTMAP, 0);
        assert_eq!(published & VOTE_FLAG_MAPRESTART, 0);
        assert_ne!(published & 128, 0, "referee vote disabled on Native");
        assert_ne!(published & 65536, 0, "muting vote disabled on Native");
        assert_ne!(published & 1_048_576, 0, "poll vote disabled on Native");

        // Disabling `vote_allow_kick` and `vote_allow_map` flips their bits in `voteFlags`.
        bridge.cvar_set("vote_allow_kick", "0");
        bridge.cvar_set("vote_allow_map", "0");
        mgr.sync_native_vote_flags(&mut bridge);
        let updated: u32 = bridge.cvar_string("voteFlags").parse().unwrap();
        assert_eq!(
            updated,
            NATIVE_UNSUPPORTED_VOTE_FLAGS | VOTE_FLAG_KICK | VOTE_FLAG_MAP
        );

        // `g_allowVote 0` disables every vote bit.
        bridge.cvar_set("g_allowVote", "0");
        mgr.sync_native_vote_flags(&mut bridge);
        assert_eq!(
            bridge.cvar_string("voteFlags").parse::<u32>().unwrap(),
            VOTE_FLAGS_ALL
        );
    }

    #[test]
    fn vote_allow_cvars_block_disabled_callvotes() {
        let mut mgr = CallVoteManager::default();
        let mut bridge = MockBridge::new(&["maps/iron_valley.bsp"]);
        bridge.set_userinfo(5, "\\name\\Target");
        mgr.init_native_vote_cvars(&mut bridge);

        bridge.cvar_set("vote_allow_map", "0");
        bridge.set_cmd(&["callvote", "map", "iron_valley"]);
        assert!(mgr.handle_client_command(0, 2, 1000, &mut bridge));
        assert!(!mgr.is_active());

        bridge.cvar_set("vote_allow_nextmap", "0");
        bridge.set_cmd(&["callvote", "nextmap"]);
        assert!(mgr.handle_client_command(0, 2, 1000, &mut bridge));
        assert!(!mgr.is_active());

        bridge.cvar_set("vote_allow_maprestart", "0");
        bridge.set_cmd(&["callvote", "maprestart"]);
        assert!(mgr.handle_client_command(0, 2, 1000, &mut bridge));
        assert!(!mgr.is_active());

        bridge.cvar_set("vote_allow_kick", "0");
        assert!(!mgr.start_kick_vote(0, 5, "Target", 0.0, None, 2, 1000, &mut bridge));
        assert!(!mgr.is_active());

        // Re-enabling kick allows it, while `g_allowVote 0` blocks everything again.
        bridge.cvar_set("vote_allow_kick", "1");
        bridge.cvar_set("g_allowVote", "0");
        assert!(!mgr.start_kick_vote(0, 5, "Target", 0.0, None, 2, 1000, &mut bridge));
        assert!(!mgr.is_active());
    }
}
