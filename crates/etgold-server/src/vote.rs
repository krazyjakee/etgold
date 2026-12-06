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
mod tests;
