//! Post-match intermission map voting (`immaplist`, `immaphistory`, `imvotetally`, `mapvote`).

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use crate::game_abi::GameEngineBridge;
use crate::vehicles::NativeVehicleGameHost;

/// `EF_VOTED` (`playerState_t::eFlags`): client cast a post-match map vote this intermission.
pub(super) const EF_VOTED: i32 = 0x0000_4000;
/// Maximum candidate maps advertised in `immaplist`.
const MAX_MAP_VOTE_CANDIDATES: usize = 32;
/// Maximum recent maps retained in session map history for `last_played` / `times_played`.
pub(super) const MAX_MAP_HISTORY: usize = 64;
/// Reliable server command byte cap for `immaplist` (safely under `MAX_STRING_CHARS = 1024`).
const MAX_IMMAPLIST_CMD_BYTES: usize = 950;

/// Post-match map vote state (`immaplist`, `mapvote` / `immapvote`, `imvotetally`).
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

/// Validate and normalize a map stem for `immaplist` / `map <winner>`, rejecting path traversal,
/// whitespace, quotes, or command separators.
pub(super) fn sanitize_map_candidate(raw: &str) -> Option<String> {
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
pub(super) fn collect_map_vote_candidates(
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
pub(super) fn build_immaplist_command(
    candidates: &[String],
    history: &[String],
) -> (String, usize) {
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
pub(super) fn tally_map_votes(num_candidates: usize, votes: &HashMap<i32, usize>) -> Vec<usize> {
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
pub(super) fn build_imvotetally_command(
    voters: usize,
    eligible_players: usize,
    counts: &[usize],
) -> String {
    let players = eligible_players.max(voters);
    let mut out = format!("imvotetally {voters} {players} 0");
    for &c in counts {
        let _ = write!(out, " {c}");
    }
    out
}

/// Pick the winning voted map, or `None` when no votes were cast (caller falls back to `nextmap`).
/// Ties break deterministically in favor of the lowest candidate index.
pub(super) fn winning_map_vote<'a>(
    candidates: &'a [String],
    votes: &HashMap<i32, usize>,
) -> Option<&'a str> {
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
    /// Eligible human voters for post-match map voting (all connected non-bot clients).
    pub(super) fn map_vote_eligible_humans(&self) -> usize {
        self.players
            .keys()
            .filter(|&&cid| !self.votes.is_bot_client(cid))
            .count()
    }

    /// Initialize post-match map vote candidates and broadcast `immaplist` + initial `imvotetally`
    /// when intermission begins.
    pub(super) fn begin_intermission_map_vote(&mut self, engine: &mut dyn GameEngineBridge) {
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
    pub(super) fn format_immaplist(&self) -> String {
        build_immaplist_command(&self.round.map_vote.candidates, &self.round.map_history).0
    }

    /// Current per-candidate vote counts for the active intermission.
    pub(super) fn map_vote_counts(&self) -> Vec<usize> {
        tally_map_votes(
            self.round.map_vote.candidates.len(),
            &self.round.map_vote.votes,
        )
    }

    /// Format `immaphistory` for the active intermission candidates.
    pub(super) fn format_immaphistory(&self) -> String {
        build_immaphistory_command(&self.round.map_vote.candidates, &self.round.map_history)
    }

    /// Deliver `immaplist` / `imvotetally` to clients joining mid-intermission and re-broadcast
    /// `imvotetally` if the tally or eligible voter count changed (e.g. after a disconnect).
    pub(super) fn sync_intermission_map_vote(&mut self, engine: &mut dyn GameEngineBridge) {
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

    /// Handle client `mapvote <index>` / `immapvote <index>` during intermission.
    pub(super) fn cmd_map_vote(
        &mut self,
        client_num: i32,
        cmd: &str,
        engine: &mut dyn GameEngineBridge,
    ) {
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
}
