use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};

use bevy::prelude::*;
use bevy_egui::egui;
use etgold_cgame::territory::TerritoryMapOverlayRef;
use etgold_cgame::{
    CGameState, FireteamInfo, Team as CgTeam, TerritoryPreset, map_bias_percent, rank_title,
};

use crate::bridge::ClientGameSession;
use crate::bridge::viewmodels::ui_class;
use crate::cmd::{ForwardToServerCommand, LocalCommandEvent};
use crate::ui::debriefing::{parse_endgame_awards, select_awards};
use crate::ui::state::{PlayerClass, ScoreboardViewModel, UiScreen};
use crate::ui::theme::egui_colors;

/// `CG_ScoresDown_f`: `score` is re-sent once the scores are older than this (seconds).
pub const SCORE_REQUEST_INTERVAL_SECS: f64 = 2.0;

/// `+scores` held state and `cg.scoresRequestTime`.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct ScoreRequestTimer {
    held: bool,
    last_request: Option<f64>,
}

impl ScoreRequestTimer {
    /// `+scores`: returns whether to send `score` now (scores more than 2 s old).
    pub fn press(&mut self, now: f64) -> bool {
        self.held = true;
        self.poll(now)
    }

    /// `-scores`.
    pub fn release(&mut self) {
        self.held = false;
    }

    /// While held: returns whether to re-send `score` (every [`SCORE_REQUEST_INTERVAL_SECS`]).
    pub fn poll(&mut self, now: f64) -> bool {
        let stale = match self.last_request {
            Some(t) => now > t + SCORE_REQUEST_INTERVAL_SECS,
            None => true,
        };
        if !self.held || !stale {
            return false;
        }
        self.last_request = Some(now);
        true
    }
}

/// `CG_ScoresDown_f`: the server only sends `sc0` / `sc1` to clients that asked with `score`
/// (`Cmd_Score_f` sets `wantsscore`), so `+scores` sends it and re-sends it every
/// [`SCORE_REQUEST_INTERVAL_SECS`] while held (it is flood-exempt on the server).
pub fn request_scores_system(
    mut commands: MessageReader<LocalCommandEvent>,
    time: Res<Time<Real>>,
    screen: Option<Res<State<UiScreen>>>,
    session: Option<Res<ClientGameSession>>,
    mut timer: Local<ScoreRequestTimer>,
    mut forward: MessageWriter<ForwardToServerCommand>,
) {
    let now = time.elapsed_secs_f64();
    let in_game = screen.is_none_or(|s| *s.get() == UiScreen::InGame);
    let mut send = false;
    for ev in commands.read() {
        match ev.name().as_str() {
            "+scores" if in_game => send |= timer.press(now),
            "-scores" => timer.release(),
            _ => {}
        }
    }
    if !in_game {
        timer.release();
    }
    send |= timer.poll(now);
    // Demo playback and offline play have no server to ask.
    if send
        && session
            .as_deref()
            .is_some_and(ClientGameSession::is_connected)
    {
        forward.write(ForwardToServerCommand("score".to_owned()));
    }
}

/// One scoreboard row (`score_t` + `clientInfo_t`).
#[derive(Debug, Clone, PartialEq)]
pub struct ScoreRow {
    /// Client slot.
    pub client: i32,
    /// Name (color codes).
    pub name: String,
    /// Team.
    pub team: CgTeam,
    /// Class.
    pub class: PlayerClass,
    /// Rank index.
    pub rank: u8,
    /// Fireteam initial (teammates only).
    pub fireteam: Option<char>,
    /// XP / score.
    pub xp: i32,
    /// Match enemy kills.
    pub kills: i32,
    /// Match deaths.
    pub deaths: i32,
    /// ET:Legacy skill rating (`mu - 3*sigma`) when `CS_MODINFO` `R != 0`.
    pub rating: Option<f32>,
    /// Minutes played.
    pub time_min: i32,
    /// Lives left (`None` = unlimited, shown as `-`).
    pub lives: Option<i32>,
    /// Ping text (`BOT`, `CONN` or milliseconds).
    pub ping: String,
    /// Ping in ms for colouring (`0` for bots).
    pub ping_ms: i32,
    /// Ready (`scoreflags & 1`, warmup only).
    pub ready: bool,
    /// In limbo / dead (`respawnsLeft == -2`).
    pub dead: bool,
}

/// Team win probabilities and optional map bias shown on the scoreboard when `R != 0`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ScoreboardRating {
    pub(super) axis_prob: f32,
    pub(super) allies_prob: f32,
    pub(super) map_prob: Option<f32>,
}

impl ScoreboardRating {
    pub(super) fn team_prob(self, team: CgTeam) -> f32 {
        match team {
            CgTeam::Axis => self.axis_prob,
            CgTeam::Allies => self.allies_prob,
            CgTeam::Spectator | CgTeam::Free => 0.0,
        }
    }
}

/// Formats a player K/D ratio (`%.2f`), treating 0 deaths as divisor 1 (`5/0` → `"5.00"`,
/// `0/0` → `"0.00"`).
#[must_use]
pub fn format_kd_ratio(kills: i32, deaths: i32) -> String {
    let k = kills.max(0) as f32;
    let d = deaths.max(1) as f32;
    format!("{:.2}", k / d)
}

/// Colour accent for a K/D ratio cell (`>= 1.0` green when kills > 0, `0/0` muted, else parchment).
#[must_use]
pub fn kd_ratio_color(kills: i32, deaths: i32) -> egui::Color32 {
    if kills <= 0 && deaths <= 0 {
        egui_colors::TEXT_MUTED
    } else if kills > 0 && kills >= deaths {
        egui_colors::ACCENT_COMPATIBLE
    } else {
        egui_colors::TEXT_PARCHMENT
    }
}

/// Formats a player skill rating (`%.2f`, normalizing `-0.00` to `0.00`), or `"-"` when absent.
#[must_use]
pub fn format_skill_rating(rating: Option<f32>) -> String {
    match rating {
        Some(r) if r.is_finite() => {
            let rounded = (r * 100.0).round() / 100.0;
            let clean = if rounded == 0.0 { 0.0 } else { rounded };
            format!("{clean:.2}")
        }
        _ => "-".to_owned(),
    }
}

/// Formats ET:Legacy scoreboard map bias (`CG_FormatMapBias`: `+X.X%` green, `-X.X%` red,
/// `0.0%` gold) for `team` from `CS_MODINFO` `M`.
#[must_use]
pub fn format_scoreboard_map_bias(map_prob: f32, team: CgTeam) -> (String, egui::Color32) {
    let raw = map_bias_percent(map_prob, team);
    let rounded = (raw * 10.0).round() / 10.0;
    if rounded > 0.0 {
        (format!("+{rounded:.1}%"), egui_colors::ACCENT_COMPATIBLE)
    } else if rounded < 0.0 {
        (format!("{rounded:.1}%"), egui_colors::ACCENT_CRIMSON)
    } else {
        ("0.0%".to_owned(), egui_colors::ACCENT_GOLD)
    }
}

/// Revision signature of all inputs read by [`build_score_rows`], so holding `Tab` does not
/// rebuild rows, clone names, or re-format pings every frame.
#[must_use]
pub fn scoreboard_signature(state: &CGameState, fireteams: &BTreeMap<u8, FireteamInfo>) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    state.local_client_num.hash(&mut h);
    state.scores.len().hash(&mut h);
    for s in &state.scores {
        s.client_num.hash(&mut h);
        s.score.hash(&mut h);
        s.ping.hash(&mut h);
        s.time_min.hash(&mut h);
        s.score_flags.hash(&mut h);
        s.respawns_left.hash(&mut h);
    }
    state.players.len().hash(&mut h);
    for (&client, p) in &state.players {
        client.hash(&mut h);
        p.name.hash(&mut h);
        p.team.hash(&mut h);
        p.class.hash(&mut h);
        p.rank.hash(&mut h);
        p.score.hash(&mut h);
        p.kills.hash(&mut h);
        p.deaths.hash(&mut h);
        p.ping.hash(&mut h);
    }
    fireteams.len().hash(&mut h);
    for (&id, ft) in fireteams {
        id.hash(&mut h);
        ft.name.hash(&mut h);
        ft.members.hash(&mut h);
    }
    state.skill_rating.enabled.hash(&mut h);
    if state.skill_rating.is_enabled() {
        state.skill_rating.client_ratings.len().hash(&mut h);
        for (&client, &rating) in &state.skill_rating.client_ratings {
            client.hash(&mut h);
            rating.to_bits().hash(&mut h);
        }
    }
    h.finish()
}

fn awards_player_names_signature(state: &CGameState) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    state.players.len().hash(&mut h);
    for (&client, p) in &state.players {
        client.hash(&mut h);
        p.name.hash(&mut h);
    }
    h.finish()
}

/// Builds the rows in server score order (`cg.scores`), appending players the last `sc0` /
/// `sc1` did not cover. Fireteam initials are shown for the viewer's team only.
#[must_use]
pub fn build_score_rows(
    state: &CGameState,
    fireteams: &BTreeMap<u8, FireteamInfo>,
) -> Vec<ScoreRow> {
    let viewer_team = state.local_player().map_or(CgTeam::Spectator, |p| p.team);
    let mut fireteam_initials: HashMap<i32, char> = HashMap::new();
    if !fireteams.is_empty() {
        for ft in fireteams.values() {
            if let Some(initial) = ft.name.chars().next() {
                for &member in &ft.members {
                    fireteam_initials.entry(member).or_insert(initial);
                }
            }
        }
    }
    let mut seen: HashSet<i32> = HashSet::with_capacity(state.players.len());
    let mut rows = Vec::with_capacity(state.players.len());
    let push = |rows: &mut Vec<ScoreRow>, client: i32, score: Option<&etgold_cgame::ScoreEntry>| {
        let Some(p) = state.players.get(&client) else {
            return;
        };
        let fireteam = (viewer_team == CgTeam::Spectator || p.team == viewer_team)
            .then(|| fireteam_initials.get(&client).copied())
            .flatten();
        let (ping, ping_ms) = match score {
            Some(s) if s.score_flags & 2 != 0 => ("BOT".to_owned(), 0),
            Some(s) if s.ping < 0 => ("CONN".to_owned(), 0),
            Some(s) => (s.ping.to_string(), s.ping),
            None => (p.ping.max(0).to_string(), p.ping.max(0)),
        };
        rows.push(ScoreRow {
            client,
            name: p.name.clone(),
            team: p.team,
            class: ui_class(p.class),
            rank: p.rank,
            fireteam,
            xp: score.map_or(p.score, |s| s.score),
            kills: p.kills,
            deaths: p.deaths,
            rating: state.skill_rating.client_rating(client),
            time_min: score.map_or(0, |s| s.time_min),
            lives: score.and_then(|s| (s.respawns_left >= 0).then_some(s.respawns_left)),
            ping,
            ping_ms,
            ready: score.is_some_and(|s| s.score_flags & 1 != 0),
            dead: score.is_some_and(|s| s.respawns_left == -2),
        });
    };
    for s in &state.scores {
        if seen.insert(s.client_num) {
            push(&mut rows, s.client_num, Some(s));
        }
    }
    if state.players.keys().any(|client| !seen.contains(client)) {
        for p in state.scoreboard_sorted() {
            if seen.insert(p.client_num) {
                push(&mut rows, p.client_num, None);
            }
        }
    }
    rows
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CachedRowsKey {
    Live(u64),
    Offline,
}

/// Per-frame scoreboard cache so holding `Tab` (or viewing intermission) reuses built rows,
/// header metadata and parsed endgame awards until their underlying inputs change.
#[derive(Debug, Default)]
pub struct ScoreboardCache {
    pub(super) rows_key: Option<CachedRowsKey>,
    pub(super) rows: Vec<ScoreRow>,
    pub(super) axis_indices: Vec<usize>,
    pub(super) allies_indices: Vec<usize>,
    pub(super) spectator_indices: Vec<usize>,
    pub(super) axis_avg_ping: i32,
    pub(super) allies_avg_ping: i32,
    header_key: Option<(i32, CgTeam, Option<TerritoryPreset>, String)>,
    pub(super) header: (String, String),
    awards_key: Option<(String, u64)>,
    pub(super) awards: Vec<(String, String, String)>,
    #[cfg(test)]
    pub(super) rows_rebuilds: u64,
    #[cfg(test)]
    pub(super) awards_rebuilds: u64,
}

impl ScoreboardCache {
    fn rebuild_partitions(&mut self) {
        self.axis_indices.clear();
        self.allies_indices.clear();
        self.spectator_indices.clear();
        let (mut axis_sum, mut axis_cnt) = (0i32, 0i32);
        let (mut allies_sum, mut allies_cnt) = (0i32, 0i32);
        for (idx, row) in self.rows.iter().enumerate() {
            match row.team {
                CgTeam::Axis => {
                    self.axis_indices.push(idx);
                    if row.ping_ms > 0 {
                        axis_sum += row.ping_ms;
                        axis_cnt += 1;
                    }
                }
                CgTeam::Allies => {
                    self.allies_indices.push(idx);
                    if row.ping_ms > 0 {
                        allies_sum += row.ping_ms;
                        allies_cnt += 1;
                    }
                }
                CgTeam::Spectator | CgTeam::Free => {
                    self.spectator_indices.push(idx);
                }
            }
        }
        self.axis_avg_ping = if axis_cnt > 0 { axis_sum / axis_cnt } else { 0 };
        self.allies_avg_ping = if allies_cnt > 0 {
            allies_sum / allies_cnt
        } else {
            0
        };
    }

    pub(super) fn refresh_live_rows(
        &mut self,
        state: &CGameState,
        fireteams: &BTreeMap<u8, FireteamInfo>,
    ) {
        let sig = scoreboard_signature(state, fireteams);
        if self.rows_key != Some(CachedRowsKey::Live(sig)) {
            self.rows = build_score_rows(state, fireteams);
            self.rebuild_partitions();
            self.rows_key = Some(CachedRowsKey::Live(sig));
            #[cfg(test)]
            {
                self.rows_rebuilds += 1;
            }
        }
    }

    pub(super) fn refresh_offline_rows(&mut self, sb: &ScoreboardViewModel) {
        if self.rows_key != Some(CachedRowsKey::Offline) {
            self.rows = offline_rows(sb);
            self.rebuild_partitions();
            self.rows_key = Some(CachedRowsKey::Offline);
            #[cfg(test)]
            {
                self.rows_rebuilds += 1;
            }
        }
    }

    pub(super) fn refresh_live_header(&mut self, state: &CGameState, serverinfo: &str) {
        let gametype = state.match_info.gametype;
        let defender = state.match_info.defender_team;
        let territory_mode = state.territory.is_active().then(|| state.territory.mode());
        let valid = self.header_key.as_ref().is_some_and(|(g, d, tm, s)| {
            *g == gametype && *d == defender && *tm == territory_mode && s == serverinfo
        });
        if !valid {
            self.header = live_header(state, serverinfo);
            self.header_key = Some((gametype, defender, territory_mode, serverinfo.to_owned()));
        }
    }

    pub(super) fn refresh_awards(&mut self, endgame: &str, state: &CGameState) {
        let names_sig = awards_player_names_signature(state);
        let valid = self
            .awards_key
            .as_ref()
            .is_some_and(|(raw, sig)| *sig == names_sig && raw == endgame);
        if !valid {
            self.awards = select_awards(&parse_endgame_awards(endgame), state)
                .into_iter()
                .map(|a| (a.title.to_owned(), a.winner, a.detail))
                .collect();
            self.awards_key = Some((endgame.to_owned(), names_sig));
            #[cfg(test)]
            {
                self.awards_rebuilds += 1;
            }
        }
    }
}

fn offline_rows(sb: &ScoreboardViewModel) -> Vec<ScoreRow> {
    let row = |team: CgTeam, p: &crate::ui::state::ScoreboardPlayer| ScoreRow {
        client: -1,
        name: p.name.clone(),
        team,
        class: p.class,
        rank: 0,
        fireteam: None,
        xp: p.xp,
        kills: p.kills,
        deaths: p.deaths,
        rating: None,
        time_min: 0,
        lives: None,
        ping: if p.is_bot {
            "BOT".to_owned()
        } else {
            p.ping_ms.to_string()
        },
        ping_ms: p.ping_ms as i32,
        ready: p.ready,
        dead: false,
    };
    sb.axis_players
        .iter()
        .map(|p| row(CgTeam::Axis, p))
        .chain(sb.allies_players.iter().map(|p| row(CgTeam::Allies, p)))
        .chain(sb.spectators.iter().map(|name| ScoreRow {
            client: -1,
            name: name.clone(),
            team: CgTeam::Spectator,
            class: PlayerClass::Soldier,
            rank: 0,
            fireteam: None,
            xp: 0,
            kills: 0,
            deaths: 0,
            rating: None,
            time_min: 0,
            lives: None,
            ping: String::new(),
            ping_ms: 0,
            ready: false,
            dead: false,
        }))
        .collect()
}

/// `CG_DrawScoreboard` header metadata from `CS_SERVERINFO`: the campaign and map number
/// (`g_currentCampaign` / `g_currentCampaignMap`) and the gametype, with the Stopwatch round
/// (`g_currentRound`) and defending team.
#[must_use]
pub fn live_header(state: &CGameState, serverinfo: &str) -> (String, String) {
    use crate::ui::debriefing::GT_WOLF_CAMPAIGN;
    const GT_WOLF_STOPWATCH: i32 = 3;
    let info = etgold_cvar::InfoString::parse(serverinfo);
    let int = |key: &str| info.get(key).and_then(|v| v.trim().parse::<i32>().ok());
    let gametype = state.match_info.gametype;
    let campaign = if gametype == GT_WOLF_CAMPAIGN {
        let map = int("g_currentCampaignMap").unwrap_or(0) + 1;
        match info
            .get("g_currentCampaign")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(name) => format!("Campaign {name} (Map {map})"),
            None => format!("Campaign Map {map}"),
        }
    } else {
        String::new()
    };
    let name = if state.territory.is_active() {
        state.territory.mode().display_name()
    } else {
        usize::try_from(gametype)
            .ok()
            .and_then(|g| crate::ui::browser::GAMETYPES.get(g))
            .map_or("", |(name, _)| *name)
    };
    let mut label = name.to_owned();
    if gametype == GT_WOLF_STOPWATCH {
        let round = int("g_currentRound").unwrap_or(0).clamp(0, 1) + 1;
        label.push_str(&format!(" - Round {round}/2"));
        if matches!(
            state.match_info.defender_team,
            CgTeam::Axis | CgTeam::Allies
        ) {
            label.push_str(&format!(
                " - {} defending",
                state.match_info.defender_team.display_name()
            ));
        }
    }
    (campaign, label)
}

/// Territory / Frontline / Conquest match metrics surfaced on the Tab scoreboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScoreboardTerritoryInfo {
    /// Active territory mode preset (`Territory`, `Frontline`, `Conquest`).
    pub mode: TerritoryPreset,
    /// Non-HQ sectors controlled by Axis.
    pub axis_sectors: usize,
    /// Non-HQ sectors controlled by Allies.
    pub allies_sectors: usize,
    /// Total non-HQ sectors (falls back to all regions if every region is an HQ).
    pub total_sectors: usize,
    /// Remaining Axis Conquest tickets (`0` outside Conquest).
    pub axis_tickets: u32,
    /// Remaining Allies Conquest tickets (`0` outside Conquest).
    pub allies_tickets: u32,
    /// Axis territory score.
    pub axis_score: u32,
    /// Allies territory score.
    pub allies_score: u32,
    /// Subtle cut-off note for isolated friendly sectors (or any team when spectating).
    pub cut_off_note: Option<String>,
}

/// Extracts Territory / Frontline / Conquest scoreboard metrics from `overlay` for `viewer_team`
///.
#[must_use]
pub fn scoreboard_territory_info(
    overlay: TerritoryMapOverlayRef<'_>,
    viewer_team: CgTeam,
) -> ScoreboardTerritoryInfo {
    let has_non_hq = overlay
        .regions
        .iter()
        .any(|r| r.is_hq_team.is_none() && !r.inactive);
    let active_team = matches!(viewer_team, CgTeam::Axis | CgTeam::Allies);
    let mut axis_sectors = 0usize;
    let mut allies_sectors = 0usize;
    let mut total_sectors = 0usize;
    let mut cut_off_names: Vec<&str> = Vec::new();

    for r in overlay.regions {
        // Inactive regions (small-population layout) are out of play this round.
        if r.inactive || (has_non_hq && r.is_hq_team.is_some()) {
            continue;
        }
        total_sectors += 1;
        match r.owner {
            CgTeam::Axis => axis_sectors += 1,
            CgTeam::Allies => allies_sectors += 1,
            CgTeam::Free | CgTeam::Spectator => {}
        }
        let relevant = if active_team {
            r.owner == viewer_team
        } else {
            matches!(r.owner, CgTeam::Axis | CgTeam::Allies)
        };
        if r.cut_off && relevant {
            cut_off_names.push(r.name.trim());
        }
    }

    let cut_off_note = match cut_off_names.as_slice() {
        [] => None,
        [only] => Some(format!("CUT OFF: {only}")),
        many => Some(format!("CUT OFF ({}): {}", many.len(), many.join(", "))),
    };

    ScoreboardTerritoryInfo {
        mode: overlay.mode,
        axis_sectors,
        allies_sectors,
        total_sectors,
        axis_tickets: overlay.axis_tickets,
        allies_tickets: overlay.allies_tickets,
        axis_score: overlay.axis_score,
        allies_score: overlay.allies_score,
        cut_off_note,
    }
}

/// Compact territory metrics string for the top olive scoreboard banner.
#[must_use]
pub fn format_scoreboard_banner_territory(info: &ScoreboardTerritoryInfo) -> String {
    if info.mode == TerritoryPreset::Conquest {
        format!(
            "SECTORS: {}–{} / {}  •  TICKETS: {}–{}",
            info.axis_sectors,
            info.allies_sectors,
            info.total_sectors,
            info.axis_tickets,
            info.allies_tickets,
        )
    } else {
        format!(
            "SECTORS: {}–{} / {}",
            info.axis_sectors, info.allies_sectors, info.total_sectors,
        )
    }
}

/// Compact per-team territory metrics string for the Axis / Allies scoreboard header strip.
#[must_use]
pub fn format_scoreboard_team_territory(info: &ScoreboardTerritoryInfo, team: CgTeam) -> String {
    let owned = match team {
        CgTeam::Axis => info.axis_sectors,
        CgTeam::Allies => info.allies_sectors,
        CgTeam::Spectator | CgTeam::Free => 0,
    };
    if info.mode == TerritoryPreset::Conquest {
        let tickets = if team == CgTeam::Axis {
            info.axis_tickets
        } else {
            info.allies_tickets
        };
        format!("SECTORS: {owned}/{}  •  TKT: {tickets}", info.total_sectors)
    } else {
        format!("SECTORS: {owned}/{}", info.total_sectors)
    }
}

/// Rank abbreviation from the full title (initials, e.g. `Private First Class` → `PFC`).
#[must_use]
pub fn rank_short(team: CgTeam, rank: u8) -> String {
    rank_title(team, rank)
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .collect()
}
