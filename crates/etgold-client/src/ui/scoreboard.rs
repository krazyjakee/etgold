//! Match Scoreboard (`Tab`) and end-of-round awards.
//!
//! Layout follows the classic W:ET scoreboard: two Axis / Allies header cards with the stock
//! faction flags (`gfx/limbo/flag_*`) and class icons (`gfx/limbo/ic_*`) loaded from the VFS.
//! While connected, rows come straight from the cgame `sc0` / `sc1` scores (`CG_DrawPlayer_*`
//! columns: fireteam, rank, XP, time, lives, ping / BOT, ready); offline the
//! [`ScoreboardViewModel`] is shown. At intermission the `CS_ENDGAME_STATS` awards from the
//! [`crate::ui::debriefing`] are listed. The fireteam overlay lives in [`crate::ui::fireteam`].
//! Holding `+scores` asks the server for fresh `sc0` / `sc1` with `score`
//! ([`request_scores_system`]).

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_cgame::territory::TerritoryMapOverlayRef;
use etgold_cgame::{
    CGameState, FireteamInfo, Team as CgTeam, TerritoryPreset, map_bias_percent, rank_title,
};

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::viewmodels::ui_class;
use crate::cmd::{ForwardToServerCommand, LocalCommandEvent};
use crate::ui::debriefing::{DebriefingState, parse_endgame_awards, select_awards};
use crate::ui::fireteam::FireteamTable;
use crate::ui::limbo::fit_image_size;
use crate::ui::state::{PlayerClass, ScoreboardViewModel, Team, UiOverlays, UiScreen};
use crate::ui::theme::{
    egui_colors, et_subwindow, et_subwindow_frame, label_quake_colored, quake_colored_layout_job,
};
use crate::ui::vfs_assets::{
    UiVfsImages, class_icon_path, egui_texture, rank_icon_path, team_flag_path,
};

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
struct ScoreboardRating {
    axis_prob: f32,
    allies_prob: f32,
    map_prob: Option<f32>,
}

impl ScoreboardRating {
    fn team_prob(self, team: CgTeam) -> f32 {
        match team {
            CgTeam::Axis => self.axis_prob,
            CgTeam::Allies => self.allies_prob,
            CgTeam::Spectator | CgTeam::Free => 0.0,
        }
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
enum CachedRowsKey {
    Live(u64),
    Offline,
}

/// Per-frame scoreboard cache so holding `Tab` (or viewing intermission) reuses built rows,
/// header metadata and parsed endgame awards until their underlying inputs change.
#[derive(Debug, Default)]
pub struct ScoreboardCache {
    rows_key: Option<CachedRowsKey>,
    rows: Vec<ScoreRow>,
    axis_indices: Vec<usize>,
    allies_indices: Vec<usize>,
    spectator_indices: Vec<usize>,
    axis_avg_ping: i32,
    allies_avg_ping: i32,
    header_key: Option<(i32, CgTeam, Option<TerritoryPreset>, String)>,
    header: (String, String),
    awards_key: Option<(String, u64)>,
    awards: Vec<(String, String, String)>,
    #[cfg(test)]
    rows_rebuilds: u64,
    #[cfg(test)]
    awards_rebuilds: u64,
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

    fn refresh_live_rows(&mut self, state: &CGameState, fireteams: &BTreeMap<u8, FireteamInfo>) {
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

    fn refresh_offline_rows(&mut self, sb: &ScoreboardViewModel) {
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

    fn refresh_live_header(&mut self, state: &CGameState, serverinfo: &str) {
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

    fn refresh_awards(&mut self, endgame: &str, state: &CGameState) {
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

/// egui textures (with natural dimensions) for stock VFS art used by the scoreboard.
#[derive(Debug, Clone, Copy, Default)]
pub struct SbIcons {
    axis_flag: Option<(egui::TextureId, egui::Vec2)>,
    allies_flag: Option<(egui::TextureId, egui::Vec2)>,
    classes: [Option<(egui::TextureId, egui::Vec2)>; 5],
    ranks: [Option<(egui::TextureId, egui::Vec2)>; 10],
}

impl SbIcons {
    fn register(contexts: &mut EguiContexts, ui_images: &UiVfsImages) -> Self {
        let mut out = Self::default();
        if ui_images.is_empty() {
            return out;
        }
        out.axis_flag =
            team_flag_path(Team::Axis).and_then(|p| egui_texture(contexts, ui_images, p));
        out.allies_flag =
            team_flag_path(Team::Allies).and_then(|p| egui_texture(contexts, ui_images, p));
        for (slot, class) in out.classes.iter_mut().zip(PlayerClass::ALL) {
            *slot = egui_texture(contexts, ui_images, class_icon_path(class));
        }
        for (idx, slot) in out.ranks.iter_mut().enumerate() {
            let rank = (idx + 1) as u8;
            *slot = rank_icon_path(rank).and_then(|p| egui_texture(contexts, ui_images, &p));
        }
        out
    }

    fn flag(&self, team: Team) -> Option<(egui::TextureId, egui::Vec2)> {
        match team {
            Team::Axis => self.axis_flag,
            Team::Allies => self.allies_flag,
            Team::Spectator => None,
        }
    }

    fn class(&self, class: PlayerClass) -> Option<(egui::TextureId, egui::Vec2)> {
        let idx = match class {
            PlayerClass::Soldier => 0,
            PlayerClass::Medic => 1,
            PlayerClass::Engineer => 2,
            PlayerClass::FieldOps => 3,
            PlayerClass::CovertOps => 4,
        };
        self.classes[idx]
    }

    fn rank(&self, rank: u8) -> Option<(egui::TextureId, egui::Vec2)> {
        (1..=10)
            .contains(&rank)
            .then(|| self.ranks[(rank - 1) as usize])
            .flatten()
    }
}

fn icon(
    ui: &mut egui::Ui,
    tex: (egui::TextureId, egui::Vec2),
    max_box: egui::Vec2,
) -> egui::Response {
    let size = fit_image_size(tex.1, max_box);
    ui.add(egui::Image::new(egui::load::SizedTexture::new(tex.0, size)))
}

/// Renders the match Scoreboard (`Tab`) in `UiScreen::InGame`.
#[allow(clippy::too_many_arguments)]
pub fn render_scoreboard_and_fireteam_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    scoreboard: Res<ScoreboardViewModel>,
    ui_images: Res<UiVfsImages>,
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    fireteams: Res<FireteamTable>,
    debriefing: Res<DebriefingState>,
    mut icons_cache: Local<Option<SbIcons>>,
    mut sb_cache: Local<ScoreboardCache>,
) {
    // Re-register only when the VFS art changes (checked before the early-out so a remount
    // while the scoreboard is closed is not missed).
    if ui_images.is_changed() {
        *icons_cache = None;
    }
    if scoreboard.is_changed() && sb_cache.rows_key == Some(CachedRowsKey::Offline) {
        sb_cache.rows_key = None;
    }
    if *screen.get() != UiScreen::InGame || !overlays.show_scoreboard || debriefing.intermission {
        return;
    }
    let state = &session.cgame.state;
    let cache = &mut *sb_cache;
    if frame.active {
        let fts = fireteams.fireteams(state);
        cache.refresh_live_rows(state, &fts);
        cache.refresh_live_header(state, &debriefing.serverinfo);
        if debriefing.intermission {
            cache.refresh_awards(&debriefing.endgame, state);
        }
    } else {
        cache.refresh_offline_rows(&scoreboard);
    }

    let icons = match *icons_cache {
        Some(icons) => icons,
        None => {
            let icons = SbIcons::register(&mut contexts, &ui_images);
            *icons_cache = Some(icons);
            icons
        }
    };

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let awards: &[(String, String, String)] = if frame.active && debriefing.intermission {
        &cache.awards
    } else {
        &[]
    };
    let territory_info = (frame.active && state.territory.is_active()).then(|| {
        let viewer_team = state.local_player().map_or(CgTeam::Spectator, |p| p.team);
        scoreboard_territory_info(state.territory.map_overlay_ref(), viewer_team)
    });
    let (axis_score, allies_score) = if let Some(ref t) = territory_info {
        (t.axis_score as i32, t.allies_score as i32)
    } else if frame.active {
        (state.team_scores[0], state.team_scores[1])
    } else {
        (scoreboard.axis_score, scoreboard.allies_score)
    };
    let header: (&str, &str) = if frame.active {
        (&cache.header.0, &cache.header.1)
    } else {
        (&scoreboard.campaign_name, &scoreboard.gametype)
    };
    let local_client = frame.active.then_some(state.local_client_num);
    let rating_info = if frame.active && state.skill_rating.is_enabled() {
        Some(ScoreboardRating {
            axis_prob: state.skill_rating.axis_prob,
            allies_prob: state.skill_rating.allies_prob,
            map_prob: (state.skill_rating.enabled > 1 && state.skill_rating.map_prob != 0.0)
                .then_some(state.skill_rating.map_prob),
        })
    } else {
        None
    };
    render_scoreboard_window(
        ctx,
        &scoreboard,
        header,
        cache,
        local_client,
        (axis_score, allies_score),
        rating_info,
        territory_info.as_ref(),
        awards,
        &icons,
    );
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

/// Territory / Frontline / Conquest match metrics surfaced on the Tab scoreboard (#166).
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
/// (#166).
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

/// Compact territory metrics string for the top olive scoreboard banner (#166).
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

/// Compact per-team territory metrics string for the Axis / Allies scoreboard header strip (#166).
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

#[allow(clippy::too_many_arguments)]
fn render_scoreboard_window(
    ctx: &egui::Context,
    sb: &ScoreboardViewModel,
    (campaign, gametype): (&str, &str),
    cache: &ScoreboardCache,
    local_client: Option<i32>,
    scores: (i32, i32),
    rating_info: Option<ScoreboardRating>,
    territory_info: Option<&ScoreboardTerritoryInfo>,
    awards: &[(String, String, String)],
    icons: &SbIcons,
) {
    let viewport = ctx.content_rect().size();
    let win_w = (viewport.x - 32.0).clamp(520.0, 980.0);
    let win_h = (viewport.y - 64.0).clamp(340.0, 560.0);
    let map_upper = sb.map_name.trim().to_ascii_uppercase();

    // Translucent classic W:ET / ET:Legacy scoreboard overlay (`15_tab_scoreboard.png`).
    let sb_frame = egui::Frame::new()
        .fill(egui::Color32::from_rgba_premultiplied(0, 0, 0, 76))
        .stroke(egui::Stroke::NONE)
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::same(6));

    egui::Window::new("SCOREBOARD")
        .id(egui::Id::new("etgold_scoreboard"))
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .frame(sb_frame)
        .default_size([win_w, win_h])
        .max_size([win_w, win_h])
        .show(ctx, |ui| {
            // Top translucent olive banner (`#39423b` with 1px neutral border).
            egui::Frame::new()
                .fill(egui_colors::ET_SCOREBOARD_BANNER)
                .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
                .corner_radius(egui::CornerRadius::ZERO)
                .inner_margin(egui::Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let left_meta = if !gametype.trim().is_empty() {
                            gametype.trim().to_ascii_uppercase()
                        } else {
                            "SCOREBOARD".to_owned()
                        };
                        ui.label(
                            egui::RichText::new(left_meta)
                                .size(13.0)
                                .strong()
                                .color(egui_colors::ET_TEXT_HOVER),
                        );
                        if !campaign.trim().is_empty() {
                            ui.label(
                                egui::RichText::new(format!("  •  {}", campaign.trim()))
                                    .monospace()
                                    .size(11.0)
                                    .color(egui_colors::ET_TEXT_BUTTON),
                            );
                        }
                        if let Some(t) = territory_info {
                            ui.label(
                                egui::RichText::new(format!(
                                    "  •  {}",
                                    format_scoreboard_banner_territory(t)
                                ))
                                .monospace()
                                .size(11.0)
                                .color(egui_colors::TEXT_PARCHMENT),
                            );
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !map_upper.is_empty() {
                                ui.label(
                                    egui::RichText::new(format!("MAP: {map_upper}"))
                                        .size(13.0)
                                        .strong()
                                        .color(egui_colors::ET_TEXT_HOVER),
                                );
                            }
                        });
                    });
                    let cut_off = territory_info.and_then(|t| t.cut_off_note.as_deref());
                    if !sb.server_name.trim().is_empty() || cut_off.is_some() {
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            if !sb.server_name.trim().is_empty() {
                                ui.label(quake_colored_layout_job(
                                    sb.server_name.trim(),
                                    egui::FontId::monospace(11.0),
                                    egui_colors::ET_TEXT_BUTTON,
                                ));
                            }
                            if let Some(note) = cut_off {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            egui::RichText::new(note)
                                                .monospace()
                                                .size(10.5)
                                                .color(egui::Color32::from_rgb(0xe8, 0x5c, 0x3f)),
                                        );
                                    },
                                );
                            }
                        });
                    }
                });
            ui.add_space(6.0);

            ui.columns(2, |cols| {
                for (col, team, name, score, avg_ping, indices, grid) in [
                    (
                        0,
                        CgTeam::Axis,
                        "AXIS",
                        scores.0,
                        cache.axis_avg_ping,
                        cache.axis_indices.as_slice(),
                        "sb_axis_grid",
                    ),
                    (
                        1,
                        CgTeam::Allies,
                        "ALLIES",
                        scores.1,
                        cache.allies_avg_ping,
                        cache.allies_indices.as_slice(),
                        "sb_allies_grid",
                    ),
                ] {
                    render_team_column(
                        &mut cols[col],
                        team,
                        name,
                        score,
                        avg_ping,
                        rating_info,
                        territory_info,
                        local_client,
                        &cache.rows,
                        indices,
                        grid,
                        icons,
                    );
                }
            });

            if !cache.spectator_indices.is_empty() {
                ui.add_space(6.0);
                et_subwindow(ui, "SPECTATORS", |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for (idx, &row_idx) in cache.spectator_indices.iter().enumerate() {
                            if idx > 0 {
                                ui.label(egui::RichText::new("•").color(egui_colors::TEXT_MUTED));
                            }
                            label_quake_colored(ui, &cache.rows[row_idx].name);
                        }
                    });
                });
            }

            if !awards.is_empty() {
                ui.add_space(6.0);
                et_subwindow(ui, "END-OF-ROUND COMMENDATIONS", |ui| {
                    egui::Grid::new("round_awards_grid")
                        .num_columns(3)
                        .spacing([18.0, 4.0])
                        .show(ui, |ui| {
                            for (title, winner, detail) in awards {
                                ui.label(
                                    egui::RichText::new(title)
                                        .monospace()
                                        .strong()
                                        .color(egui_colors::ET_TEXT_HOVER),
                                );
                                label_quake_colored(ui, winner);
                                ui.label(
                                    egui::RichText::new(detail)
                                        .monospace()
                                        .color(egui_colors::TEXT_MUTED),
                                );
                                ui.end_row();
                            }
                        });
                });
            }
        });
}

fn paint_scoreboard_cell(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    clip: egui::Rect,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    let mut cell = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    cell.set_clip_rect(rect.intersect(clip));
    add_contents(&mut cell);
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn render_team_column(
    ui: &mut egui::Ui,
    team: CgTeam,
    name: &str,
    score: i32,
    avg_ping: i32,
    rating_info: Option<ScoreboardRating>,
    territory_info: Option<&ScoreboardTerritoryInfo>,
    local_client: Option<i32>,
    all_rows: &[ScoreRow],
    row_indices: &[usize],
    grid_id: &str,
    icons: &SbIcons,
) {
    // Muted sage team header strip (`#545b56`) matching `15_tab_scoreboard.png`.
    egui::Frame::new()
        .fill(egui_colors::ET_SCOREBOARD_TEAM_HDR)
        .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::symmetric(6, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let ui_team = crate::bridge::viewmodels::ui_team(team);
                if let Some(flag) = icons.flag(ui_team) {
                    let _ = icon(ui, flag, egui::vec2(38.0, 19.0));
                }
                ui.label(
                    egui::RichText::new(format!(
                        "{name} [{score}] ({} PLAYERS)",
                        row_indices.len()
                    ))
                    .strong()
                    .size(13.5)
                    .color(egui_colors::ET_TEXT_HOVER),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(format!("AVG PING: {avg_ping}ms"))
                            .monospace()
                            .size(10.5)
                            .color(egui_colors::ET_TEXT_BUTTON),
                    );
                    if let Some(t) = territory_info {
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(format_scoreboard_team_territory(t, team))
                                .monospace()
                                .size(10.5)
                                .color(egui_colors::TEXT_PARCHMENT),
                        );
                    }
                    if let Some(sr) = rating_info {
                        if let Some(map_prob) = sr.map_prob {
                            let (bias_text, bias_color) =
                                format_scoreboard_map_bias(map_prob, team);
                            ui.add_space(6.0);
                            ui.label(
                                egui::RichText::new(format!("BIAS: {bias_text}"))
                                    .monospace()
                                    .size(10.5)
                                    .color(bias_color),
                            );
                        }
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(format!("WIN: {:.1}%", sr.team_prob(team)))
                                .monospace()
                                .strong()
                                .size(10.5)
                                .color(egui_colors::ACCENT_GOLD),
                        );
                    }
                });
            });
        });

    ui.add_space(2.0);
    let header_label = |ui: &mut egui::Ui, text: &str| {
        ui.label(
            egui::RichText::new(text)
                .monospace()
                .strong()
                .size(11.0)
                .color(egui_colors::ET_TEXT_HOVER),
        );
    };
    et_subwindow_frame().show(ui, |ui| {
        let avail_w = ui.available_width().max(260.0);
        ui.set_width(avail_w);
        // Distribute full container width cleanly across all columns so the flexible PLAYER
        // column expands to fill the team panel.
        let show_rating = rating_info.is_some();
        const COL_SPACING_X: f32 = 6.0;
        const W_FT: f32 = 18.0;
        const W_CLASS: f32 = 24.0;
        const W_RANK: f32 = 24.0;
        const W_XP: f32 = 34.0;
        const W_SR: f32 = 40.0;
        const W_TIME: f32 = 32.0;
        const W_LIVES: f32 = 24.0;
        const W_PING: f32 = 36.0;
        const W_RDY: f32 = 22.0;
        const FIXED_COLS_W: f32 =
            W_FT + W_CLASS + W_RANK + W_XP + W_TIME + W_LIVES + W_PING + W_RDY;
        const ROW_H: f32 = 19.0;
        let fixed_w = FIXED_COLS_W + if show_rating { W_SR } else { 0.0 };
        let num_cols = if show_rating { 10 } else { 9 };
        let player_col_w =
            (avail_w - fixed_w - COL_SPACING_X * (num_cols - 1) as f32 - 8.0).max(80.0);
        let local_row_idx = local_client.filter(|&c| c >= 0).and_then(|c| {
            row_indices
                .iter()
                .position(|&idx| all_rows[idx].client == c)
        });

        // Pinned column header strip above the virtualized scroll viewport.
        let (hdr_rect, _) =
            ui.allocate_exact_size(egui::vec2(avail_w, ROW_H), egui::Sense::hover());
        ui.painter()
            .rect_filled(hdr_rect, egui::CornerRadius::ZERO, egui_colors::ET_ROW_DARK);
        let hdr_clip = ui.clip_rect();
        let mut hx = hdr_rect.left() + 4.0;
        let mut draw_hdr = |title: &str, width: f32| {
            let rect = egui::Rect::from_min_max(
                egui::pos2(hx, hdr_rect.top()),
                egui::pos2(hx + width, hdr_rect.bottom()),
            );
            paint_scoreboard_cell(ui, rect, hdr_clip, |ui| header_label(ui, title));
            hx += width + COL_SPACING_X;
        };
        draw_hdr("FT", W_FT);
        draw_hdr("Name", player_col_w);
        draw_hdr("C", W_CLASS);
        draw_hdr("R", W_RANK);
        draw_hdr("XP", W_XP);
        if show_rating {
            draw_hdr("SR", W_SR);
        }
        draw_hdr("Time", W_TIME);
        draw_hdr("Liv", W_LIVES);
        draw_hdr("Ping", W_PING);
        draw_hdr("Rdy", W_RDY);

        egui::ScrollArea::vertical()
            .id_salt(grid_id)
            .max_height(320.0)
            .auto_shrink([false, true])
            .show_rows(ui, ROW_H, row_indices.len(), |ui, row_range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let scroll_clip = ui.clip_rect();
                for row_idx in row_range {
                    let r = &all_rows[row_indices[row_idx]];
                    let (row_rect, _) =
                        ui.allocate_exact_size(egui::vec2(avail_w, ROW_H), egui::Sense::hover());
                    let bg = if local_row_idx == Some(row_idx) {
                        egui_colors::ET_SCOREBOARD_SELF_ROW
                    } else if row_idx % 2 == 1 {
                        egui_colors::ET_ROW_ALT
                    } else {
                        egui_colors::ET_ROW_DARK
                    };
                    ui.painter()
                        .rect_filled(row_rect, egui::CornerRadius::ZERO, bg);

                    let mut x = row_rect.left() + 4.0;
                    let cell_rect = |left: f32, width: f32| {
                        egui::Rect::from_min_max(
                            egui::pos2(left, row_rect.top()),
                            egui::pos2(left + width, row_rect.bottom()),
                        )
                    };

                    // FT
                    if let Some(ft) = r.fireteam {
                        let mut buf = [0u8; 4];
                        let s = ft.encode_utf8(&mut buf);
                        paint_scoreboard_cell(ui, cell_rect(x, W_FT), scroll_clip, |ui| {
                            ui.label(
                                egui::RichText::new(s)
                                    .monospace()
                                    .color(egui_colors::ET_TEXT_HOVER),
                            );
                        });
                    }
                    x += W_FT + COL_SPACING_X;

                    // Name
                    let name: Cow<'_, str> = if r.dead {
                        Cow::Owned(format!("^9{}", etgold_cvar::strip_colors(&r.name)))
                    } else {
                        Cow::Borrowed(&r.name)
                    };
                    paint_scoreboard_cell(ui, cell_rect(x, player_col_w), scroll_clip, |ui| {
                        ui.label(quake_colored_layout_job(
                            &name,
                            egui::FontId::monospace(12.0),
                            egui_colors::ET_TEXT_HOVER,
                        ));
                    });
                    x += player_col_w + COL_SPACING_X;

                    // Class
                    paint_scoreboard_cell(ui, cell_rect(x, W_CLASS), scroll_clip, |ui| {
                        if let Some(tex) = icons.class(r.class) {
                            let _ = icon(ui, tex, egui::vec2(16.0, 16.0));
                        } else {
                            ui.label(
                                egui::RichText::new(r.class.short_code())
                                    .monospace()
                                    .color(egui_colors::ET_TEXT_BUTTON),
                            );
                        }
                    });
                    x += W_CLASS + COL_SPACING_X;

                    // Rank
                    paint_scoreboard_cell(ui, cell_rect(x, W_RANK), scroll_clip, |ui| {
                        if let Some(tex) = icons.rank(r.rank) {
                            icon(ui, tex, egui::vec2(16.0, 16.0))
                                .on_hover_text(rank_title(r.team, r.rank));
                        } else {
                            ui.label(
                                egui::RichText::new(rank_short(r.team, r.rank))
                                    .monospace()
                                    .size(11.0),
                            );
                        }
                    });
                    x += W_RANK + COL_SPACING_X;

                    // XP
                    paint_scoreboard_cell(ui, cell_rect(x, W_XP), scroll_clip, |ui| {
                        ui.label(egui::RichText::new(r.xp.to_string()).monospace());
                    });
                    x += W_XP + COL_SPACING_X;

                    // SR (optional)
                    if show_rating {
                        paint_scoreboard_cell(ui, cell_rect(x, W_SR), scroll_clip, |ui| {
                            ui.label(
                                egui::RichText::new(format_skill_rating(r.rating))
                                    .monospace()
                                    .color(egui_colors::ET_TEXT_HOVER),
                            );
                        });
                        x += W_SR + COL_SPACING_X;
                    }

                    // Time
                    paint_scoreboard_cell(ui, cell_rect(x, W_TIME), scroll_clip, |ui| {
                        ui.label(egui::RichText::new(r.time_min.to_string()).monospace());
                    });
                    x += W_TIME + COL_SPACING_X;

                    // Lives
                    paint_scoreboard_cell(ui, cell_rect(x, W_LIVES), scroll_clip, |ui| {
                        ui.label(
                            egui::RichText::new(
                                r.lives.map_or_else(|| "-".to_owned(), |l| l.to_string()),
                            )
                            .monospace(),
                        );
                    });
                    x += W_LIVES + COL_SPACING_X;

                    // Ping
                    let ping_color = if r.ping_ms <= 0 {
                        egui_colors::TEXT_MUTED
                    } else if r.ping_ms < 60 {
                        egui_colors::ACCENT_COMPATIBLE
                    } else if r.ping_ms < 130 {
                        egui_colors::ACCENT_GOLD
                    } else {
                        egui_colors::ACCENT_CRIMSON
                    };
                    paint_scoreboard_cell(ui, cell_rect(x, W_PING), scroll_clip, |ui| {
                        ui.label(egui::RichText::new(&r.ping).monospace().color(ping_color));
                    });
                    x += W_PING + COL_SPACING_X;

                    // Ready
                    paint_scoreboard_cell(ui, cell_rect(x, W_RDY), scroll_clip, |ui| {
                        ui.label(egui::RichText::new(if r.ready { "✔" } else { "·" }).color(
                            if r.ready {
                                egui_colors::ACCENT_COMPATIBLE
                            } else {
                                egui_colors::TEXT_MUTED
                            },
                        ));
                    });
                }
            });
    });
}

/// Rank abbreviation from the full title (initials, e.g. `Private First Class` → `PFC`).
#[must_use]
pub fn rank_short(team: CgTeam, rank: u8) -> String {
    rank_title(team, rank)
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .collect()
}

#[cfg(test)]
mod tests {
    use etgold_cgame::{CGameOutput, CS_PLAYERS};
    use etgold_cvar::CmdArgs;

    use super::*;

    #[test]
    fn score_rows_use_full_sc0_fields() {
        let mut s = CGameState::new();
        s.local_client_num = 1;
        s.apply_configstring(CS_PLAYERS + 1, "n\\Me\\t\\2\\c\\1\\r\\3");
        s.apply_configstring(CS_PLAYERS + 4, "n\\Bot\\t\\2\\c\\0");
        s.apply_configstring(CS_PLAYERS + 6, "n\\Enemy\\t\\1\\c\\2");
        // sc0 <axis> <allies> <n> (client score ping time powerups flags lives)*
        s.apply_server_command(
            "sc0 2 5 3 6 30 80 12 0 0 -1 1 120 45 20 0 1 3 4 10 0 5 0 2 -2",
            &mut CGameOutput::new(),
        );
        let mut fts = BTreeMap::new();
        fts.insert(
            0,
            FireteamInfo {
                id: 0,
                name: "Able".into(),
                team: CgTeam::Allies,
                leader_client_num: 1,
                members: vec![1, 4],
                private: false,
            },
        );
        let rows = build_score_rows(&s, &fts);
        assert_eq!(rows.len(), 3);
        let me = rows.iter().find(|r| r.client == 1).unwrap();
        assert_eq!(
            (me.xp, me.time_min, me.lives, me.ready),
            (120, 20, Some(3), true)
        );
        assert_eq!(me.fireteam, Some('A'));
        let bot = rows.iter().find(|r| r.client == 4).unwrap();
        assert_eq!(bot.ping, "BOT");
        assert!(bot.dead);
        assert_eq!(bot.lives, None);
        let enemy = rows.iter().find(|r| r.client == 6).unwrap();
        assert_eq!(enemy.fireteam, None);
        assert_eq!(enemy.ping, "80");
        assert_eq!(rank_short(CgTeam::Allies, 1), "PFC");
    }

    #[test]
    fn held_scores_request_score_at_most_every_two_seconds() {
        let mut t = ScoreRequestTimer::default();
        assert!(!t.poll(0.0), "nothing is sent until +scores");
        assert!(t.press(10.0), "the first press asks at once");
        assert!(!t.poll(10.5));
        assert!(!t.poll(12.0));
        assert!(t.poll(12.1), "re-sent while held");
        t.release();
        assert!(!t.poll(20.0), "released: no polling");
        // A quick re-press within 2 s shows the cached scores without asking again.
        assert!(t.press(20.0));
        t.release();
        assert!(!t.press(21.0));
        t.release();
        assert!(t.press(22.5));
    }

    #[test]
    fn plus_scores_sends_score_only_while_connected() {
        #[derive(Resource, Default)]
        struct Sent(Vec<String>);

        fn collect(mut reader: MessageReader<ForwardToServerCommand>, mut out: ResMut<Sent>) {
            out.0.extend(reader.read().map(|c| c.0.clone()));
        }

        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<ClientGameSession>()
            .init_resource::<Sent>()
            .add_message::<LocalCommandEvent>()
            .add_message::<ForwardToServerCommand>()
            .add_systems(Update, (request_scores_system, collect).chain());
        let press = LocalCommandEvent(CmdArgs::tokenize("+scores \"TAB\""));
        app.world_mut().write_message(press);
        app.update();
        // No live `NetClient`: nothing goes out.
        assert!(app.world().resource::<Sent>().0.is_empty());
    }

    #[test]
    fn scoreboard_flag_preserves_2_to_1_natural_aspect_ratio() {
        // Stock `gfx/limbo/flag_axis` / `flag_allied` are 2:1 (e.g. 256x128 or 128x64).
        let flag = fit_image_size(egui::vec2(256.0, 128.0), egui::vec2(48.0, 24.0));
        assert!((flag.x - 48.0).abs() < 1e-3);
        assert!((flag.y - 24.0).abs() < 1e-3);
        assert!((flag.x / flag.y - 2.0).abs() < 1e-3);

        // Even inside a square max box, a 2:1 flag keeps its 2:1 ratio instead of squashing.
        let flag_in_sq = fit_image_size(egui::vec2(128.0, 64.0), egui::vec2(28.0, 28.0));
        assert!((flag_in_sq.x / flag_in_sq.y - 2.0).abs() < 1e-3);
        assert!((flag_in_sq.x - 28.0).abs() < 1e-3);
        assert!((flag_in_sq.y - 14.0).abs() < 1e-3);

        // 1:1 class/rank icons stay 1:1.
        let cls = fit_image_size(egui::vec2(64.0, 64.0), egui::vec2(16.0, 16.0));
        assert_eq!(cls, egui::vec2(16.0, 16.0));
    }

    #[test]
    fn live_header_shows_campaign_and_stopwatch_round() {
        let mut state = CGameState::default();
        state.match_info.gametype = 4;
        let (campaign, gametype) = live_header(
            &state,
            "\\g_currentCampaign\\cmpgn_northafrica\\g_currentCampaignMap\\1",
        );
        assert_eq!(campaign, "Campaign cmpgn_northafrica (Map 2)");
        assert_eq!(gametype, "Campaign");

        state.match_info.gametype = 3;
        state.match_info.defender_team = CgTeam::Axis;
        let (campaign, gametype) = live_header(&state, "\\g_currentRound\\1");
        assert!(campaign.is_empty());
        assert_eq!(gametype, "Stopwatch - Round 2/2 - Axis defending");
    }

    #[test]
    fn score_rows_include_skill_rating_only_when_enabled() {
        let mut s = CGameState::new();
        let mut out = CGameOutput::new();
        s.apply_configstring(CS_PLAYERS + 2, r"\n\AxisAce\t\1\c\0");
        s.apply_configstring(CS_PLAYERS + 5, r"\n\AlliesMed\t\2\c\1");

        // Vanilla / `R == 0`: `sra` is ignored and rows carry no rating.
        s.apply_server_command("sra 54.0 46.0 24.5 19.25", &mut out);
        s.apply_server_command("sc0 1 0 2 2 100 30 10 0 0 -1 5 80 40 9 0 0 -1", &mut out);
        let rows = build_score_rows(&s, &BTreeMap::new());
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.rating.is_none()));

        // Enable `R = 2` via `CS_MODINFO`: ratings map in `sc0` sorted order.
        s.apply_server_command(r"cs 40 \R\2\M\0.535", &mut out);
        s.apply_server_command("sra 54.0 46.0 24.5 19.25", &mut out);
        s.apply_server_command("sc0 1 0 2 2 100 30 10 0 0 -1 5 80 40 9 0 0 -1", &mut out);
        let rows = build_score_rows(&s, &BTreeMap::new());
        let axis = rows.iter().find(|r| r.client == 2).unwrap();
        let allies = rows.iter().find(|r| r.client == 5).unwrap();
        assert_eq!(axis.rating, Some(24.5));
        assert_eq!(allies.rating, Some(19.25));
    }

    #[test]
    fn skill_rating_and_map_bias_formatting_matches_etlegacy() {
        assert_eq!(format_skill_rating(Some(23.456)), "23.46");
        assert_eq!(format_skill_rating(Some(-0.001)), "0.00");
        assert_eq!(format_skill_rating(Some(-3.5)), "-3.50");
        assert_eq!(format_skill_rating(Some(f32::NAN)), "-");
        assert_eq!(format_skill_rating(None), "-");

        let (axis_txt, axis_col) = format_scoreboard_map_bias(0.54, CgTeam::Axis);
        assert_eq!(axis_txt, "+4.0%");
        assert_eq!(axis_col, egui_colors::ACCENT_COMPATIBLE);

        let (allies_txt, allies_col) = format_scoreboard_map_bias(0.54, CgTeam::Allies);
        assert_eq!(allies_txt, "-4.0%");
        assert_eq!(allies_col, egui_colors::ACCENT_CRIMSON);

        let (even_txt, even_col) = format_scoreboard_map_bias(0.50, CgTeam::Axis);
        assert_eq!(even_txt, "0.0%");
        assert_eq!(even_col, egui_colors::ACCENT_GOLD);
    }

    #[test]
    fn scoreboard_cache_reuses_rows_and_awards_until_inputs_change() {
        let mut s = CGameState::new();
        let mut out = CGameOutput::new();
        s.local_client_num = 1;
        s.apply_configstring(CS_PLAYERS + 1, r"\n\^2Hero\t\2\c\1");
        s.apply_configstring(CS_PLAYERS + 2, r"\n\^1Foe\t\1\c\0");
        s.apply_server_command("sc0 0 1 2 1 120 45 10 0 0 -1 2 80 60 10 0 0 -1", &mut out);
        let fts = BTreeMap::new();
        let mut cache = ScoreboardCache::default();

        cache.refresh_live_rows(&s, &fts);
        assert_eq!(cache.rows_rebuilds, 1);
        assert_eq!(cache.rows.len(), 2);

        // Unchanged inputs hit the cache without rebuilding.
        cache.refresh_live_rows(&s, &fts);
        assert_eq!(cache.rows_rebuilds, 1);

        // Score update invalidates the row cache.
        s.apply_server_command("sc0 0 2 2 1 150 40 11 0 0 -1 2 80 60 11 0 0 -1", &mut out);
        cache.refresh_live_rows(&s, &fts);
        assert_eq!(cache.rows_rebuilds, 2);
        assert_eq!(cache.rows.iter().find(|r| r.client == 1).unwrap().xp, 150);

        // Endgame awards cache hits while configstring + player names are unchanged.
        let endgame_v1 = "1 20 2 -1 0 0";
        cache.refresh_awards(endgame_v1, &s);
        assert_eq!(cache.awards_rebuilds, 1);
        assert_eq!(cache.awards.len(), 1);
        assert_eq!(cache.awards[0].1, "^2Hero");

        cache.refresh_awards(endgame_v1, &s);
        assert_eq!(cache.awards_rebuilds, 1);

        // New endgame configstring invalidates awards cache.
        let endgame_v2 = "2 35 1 -1 0 0";
        cache.refresh_awards(endgame_v2, &s);
        assert_eq!(cache.awards_rebuilds, 2);
        assert_eq!(cache.awards[0].1, "^1Foe");

        // Player rename invalidates awards cache even if raw endgame text is unchanged.
        s.apply_configstring(CS_PLAYERS + 2, r"\n\^1RenamedFoe\t\1\c\0");
        cache.refresh_awards(endgame_v2, &s);
        assert_eq!(cache.awards_rebuilds, 3);
        assert_eq!(cache.awards[0].1, "^1RenamedFoe");
    }

    #[test]
    fn scoreboard_cache_partitions_128_players_and_renders_virtualized_rows() {
        let mut sb = ScoreboardViewModel {
            server_name: "^3Large Scale Test".to_owned(),
            map_name: "iron_valley".to_owned(),
            gametype: "Territory".to_owned(),
            ..Default::default()
        };
        for i in 0..64 {
            sb.axis_players.push(crate::ui::state::ScoreboardPlayer {
                name: format!("Axis{i}"),
                class: PlayerClass::Soldier,
                xp: 100 + i,
                ping_ms: 40,
                is_bot: false,
                ready: true,
            });
            sb.allies_players.push(crate::ui::state::ScoreboardPlayer {
                name: format!("Allies{i}"),
                class: PlayerClass::Medic,
                xp: 90 + i,
                ping_ms: 80,
                is_bot: false,
                ready: false,
            });
        }
        sb.spectators.push("Spec0".to_owned());

        let mut cache = ScoreboardCache::default();
        cache.refresh_offline_rows(&sb);
        assert_eq!(cache.axis_indices.len(), 64);
        assert_eq!(cache.allies_indices.len(), 64);
        assert_eq!(cache.spectator_indices.len(), 1);
        assert_eq!(cache.axis_avg_ping, 40);
        assert_eq!(cache.allies_avg_ping, 80);

        let ctx = egui::Context::default();
        let icons = SbIcons::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            render_scoreboard_window(
                ui.ctx(),
                &sb,
                ("", "Territory"),
                &cache,
                None,
                (10, 12),
                None,
                None,
                &[],
                &icons,
            );
        });
        output.textures_delta.clear();
        assert!(!output.shapes.is_empty());
    }

    #[test]
    fn scoreboard_territory_formatting_covers_all_presets_and_cutoffs() {
        use etgold_cgame::{TerritoryMapOverlay, TerritoryRegionView};
        use glam::Vec3;

        let mk_region = |index: usize, name: &str, owner: CgTeam, hq: Option<CgTeam>, cut: bool| {
            TerritoryRegionView {
                index,
                id: format!("r{index}"),
                name: name.to_owned(),
                owner,
                capturing_team: owner,
                progress_pct: 100,
                is_hq_team: hq,
                cut_off: cut,
                contested: false,
                has_forward_spawn: false,
                has_rally_point: false,
                attackable_by_axis: false,
                attackable_by_allies: false,
                center: Vec3::ZERO,
                half_extents_xy: [400.0, 400.0],
                points_axis: u8::from(owner == CgTeam::Axis),
                points_allies: u8::from(owner == CgTeam::Allies),
                points_total: 1,
                inactive: false,
            }
        };

        let base_regions = vec![
            mk_region(0, "Axis HQ", CgTeam::Axis, Some(CgTeam::Axis), false),
            mk_region(1, "Depot", CgTeam::Axis, None, true),
            mk_region(2, "Bridge", CgTeam::Axis, None, false),
            mk_region(3, "Town", CgTeam::Allies, None, false),
            mk_region(4, "Allies HQ", CgTeam::Allies, Some(CgTeam::Allies), false),
        ];

        // Territory preset
        let ter = TerritoryMapOverlay {
            mode: TerritoryPreset::Territory,
            regions: base_regions.clone(),
            axis_score: 45,
            allies_score: 20,
            ..Default::default()
        };
        let ter_info = scoreboard_territory_info(ter.as_overlay_ref(), CgTeam::Axis);
        assert_eq!(ter_info.axis_sectors, 2);
        assert_eq!(ter_info.allies_sectors, 1);
        assert_eq!(ter_info.total_sectors, 3);
        assert_eq!(ter_info.cut_off_note.as_deref(), Some("CUT OFF: Depot"));
        assert_eq!(
            format_scoreboard_banner_territory(&ter_info),
            "SECTORS: 2–1 / 3"
        );
        assert_eq!(
            format_scoreboard_team_territory(&ter_info, CgTeam::Axis),
            "SECTORS: 2/3"
        );

        // Allies viewer does not see Axis cut-off note.
        let allies_info = scoreboard_territory_info(ter.as_overlay_ref(), CgTeam::Allies);
        assert_eq!(allies_info.cut_off_note, None);

        // Frontline preset
        let fl = TerritoryMapOverlay {
            mode: TerritoryPreset::Frontline,
            regions: base_regions.clone(),
            axis_score: 60,
            allies_score: 30,
            ..Default::default()
        };
        let fl_info = scoreboard_territory_info(fl.as_overlay_ref(), CgTeam::Spectator);
        assert_eq!(fl_info.mode, TerritoryPreset::Frontline);
        assert_eq!(fl_info.cut_off_note.as_deref(), Some("CUT OFF: Depot"));
        assert_eq!(
            format_scoreboard_banner_territory(&fl_info),
            "SECTORS: 2–1 / 3"
        );

        // Conquest preset
        let conq = TerritoryMapOverlay {
            mode: TerritoryPreset::Conquest,
            regions: base_regions,
            axis_tickets: 310,
            allies_tickets: 245,
            axis_score: 120,
            allies_score: 95,
            ..Default::default()
        };
        let conq_info = scoreboard_territory_info(conq.as_overlay_ref(), CgTeam::Axis);
        assert_eq!(
            format_scoreboard_banner_territory(&conq_info),
            "SECTORS: 2–1 / 3  •  TICKETS: 310–245"
        );
        assert_eq!(
            format_scoreboard_team_territory(&conq_info, CgTeam::Allies),
            "SECTORS: 1/3  •  TKT: 245"
        );
    }
}
