//! End-of-round debriefing & map vote (ET:Legacy `cg_debriefing.c`).
//!
//! At intermission the client requests `impt`, `impkd`, `imwa`, `imws <cid>` (and on map-vote
//! servers `immaplist`, `immaphistory`, `imvotetally`) one per second like
//! `CG_Debriefing_InfoRequests`, parses the replies and `CS_ENDGAME_STATS` awards, and shows a
//! debriefing window: team result & campaign progress, the player list (XP, kills, deaths,
//! accuracy, time), per-player weapon stats, awards, and the map vote (`mapvote <id>` /
//! `mapvote <a> <b> <c>`). `cg_autoAction & 4` requests a `statsdump` once per intermission.

mod map_vote;
mod panels;
mod parsers;
#[cfg(test)]
mod tests;
mod widgets;

use std::collections::BTreeMap;

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cgame::entity_const::{EF_READY, EF_VOTED};
use etgold_cgame::objectives::CS_MODINFO;
use etgold_cgame::{CS_SERVERINFO, CS_WOLFINFO, GameStateKind, SK_NUM_SKILLS, Team as CgTeam};
use etgold_cvar::{CmdArgs, InfoString, c_atoi as atoi};
use etgold_vfs::Vfs;

use crate::audio::{MusicCommand, intermission_music_command};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::cmd::{ForwardToServerCommand, LocalCommandEvent};
use crate::input::InputState;
use crate::ui::chat::{IncomingChat, format_chat_line, hidden_by_team_chats_only};
use crate::ui::fireteam::FireteamUiState;
use crate::ui::state::{ChatChannel, ChatSubmitEvent, CvarStore, UiScreen};
use crate::ui::stats::{PlayerStats, StatsState, UiServerCommand, request_statsdump};
use crate::ui::vfs_assets::{UiVfsImages, egui_texture, ensure_levelshot_loaded};

pub use etgold_cgame::objectives::{CS_ENDGAME_STATS, GT_WOLF_LMS};
pub use parsers::{
    AwardEntry, AwardRow, CampaignDef, CampaignInfo, DbWeaponStats, KillStats, MapVoteEntry,
    SkillXpBar, campaign_map_rows, detect_immaplist_rating, locate_campaign, mapvote_command,
    parse_campaign, parse_endgame_awards, parse_immaphistory, parse_immaplist,
    parse_immaplist_biases, parse_impkd, parse_impt, parse_imvotetally, parse_imwa, parse_imws,
    select_awards, skill_xp_bar, team_skill_xp, win_string,
};
pub use widgets::{
    DebriefIcons, format_map_bias, gametype_label, intermission_time_left_secs,
    local_round_outcome, map_popularity_fraction,
};

use map_vote::render_map_vote_panel;
use panels::{render_awards_panel, render_scoreboard_panel, render_stats_panel};
use parsers::read_script;
use widgets::{
    chat_panel, db_panel_window, render_panels_nav, render_reopen_hint, render_title_bar,
};
#[cfg(test)]
use widgets::{fmt_time, take_debrief_chat};

/// `GT_WOLF_CAMPAIGN`.
pub const GT_WOLF_CAMPAIGN: i32 = 4;
/// `GT_WOLF_MAPVOTE`.
pub const GT_WOLF_MAPVOTE: i32 = 6;
/// `MAX_MAPS_PER_CAMPAIGN`.
pub const MAX_MAPS_PER_CAMPAIGN: usize = 10;
/// `sgstats` requests per selected player before the debriefing gives up on its skill XP.
const MAX_GSTATS_REQUESTS: u8 = 3;
/// `immaphistory` requests before moving on (mods without map history never answer it).
const MAX_HISTORY_REQUESTS: u8 = 2;
/// `PM_INTERMISSION` (`pmtype_t`).
const PM_INTERMISSION: i32 = 5;
/// `NEW_MAP_PLAYED_COUNT_THRESOLD` (`cg_debriefing.c`): maps played at most this often show `NEW`.
const NEW_MAP_PLAYED_THRESHOLD: i32 = 3;
/// Short skill headers of the team XP table (`skillPics` order).
const SKILL_SHORT: [&str; SK_NUM_SKILLS] = ["BS", "EN", "FA", "SI", "LW", "HW", "CO"];
/// `cg_autoAction` bit: dump stats at intermission (`AA_STATSDUMP`).
pub const AA_STATSDUMP: i32 = 4;

/// `awardNames[]` (ET:Legacy, `FEATURE_RATING` build: 22 entries).
pub const AWARD_NAMES: [&str; 22] = [
    "Highest Ranking Officer",
    "Highest Skill Rating",
    "Highest Experience Points",
    "Most Highly Decorated",
    "Highest Fragger",
    "Most Assists",
    "Most Kills per Minute",
    "Most Deaths per Minute",
    "Highest Kill/Death Ratio",
    "Highest Accuracy",
    "Most Headshots",
    "Most Headshot Accuracy",
    "Most Damage Given",
    "Most Damage Received",
    "Most Team Damage Given",
    "Most Team Damage Received",
    "Most Team Kills",
    "Most Self Kills",
    "Most Gibs",
    "Most Revives",
    "Most Objectives Completed",
    "Most Skill Rating Gained",
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DebriefPanel {
    /// `dbMode == 0`: full Axis vs Allies end-of-round scoreboard.
    #[default]
    Scoreboard,
    /// `dbMode == 1`: mission/campaign outcome + `ROLL OF HONOR` + `MISSION STATS`.
    Awards,
    /// `dbMode == 2`: `PLAYER STATS` (skills, hit regions, weapons) + `PLAYERS` table.
    Stats,
    /// `dbMode == 3`: `MAP VOTE` list, popularity, history, levelshot & description.
    MapVote,
}

impl DebriefPanel {
    /// Cycles panels like `CG_Debriefing_NextButton_KeyDown`, skipping [`Self::MapVote`] unless
    /// map voting is active.
    #[must_use]
    pub const fn next(self, mapvote_enabled: bool) -> Self {
        match self {
            Self::Scoreboard => Self::Awards,
            Self::Awards => Self::Stats,
            Self::Stats if mapvote_enabled => Self::MapVote,
            Self::Stats | Self::MapVote => Self::Scoreboard,
        }
    }
}

/// Map vote state.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MapVoteState {
    /// Multi-vote (up to three picks).
    pub multi: bool,
    /// Candidate maps.
    pub maps: Vec<MapVoteEntry>,
    /// Resolved `.arena` long names keyed by BSP name (`CG_parseMapVoteListInfo`).
    pub display_names: BTreeMap<String, String>,
    /// Resolved `.arena` briefings keyed by BSP name (`CG_parseMapVoteListInfo`).
    pub descriptions: BTreeMap<String, String>,
    /// Per-map Axis win-probability bias (`g_skillRating > 0`, same order as `maps`).
    pub biases: Vec<Option<f32>>,
    /// Map history indices from `immaphistory` (`cgs.dbMapsHistory`).
    pub history: Vec<i32>,
    /// Minimum map age from `imvotetally` (`cgs.dbMapMinAge`).
    pub min_age: i32,
    /// Currently highlighted map index in the `MAP VOTE` preview pane (`cgs.dbSelectedMap`).
    pub selected_map: Option<usize>,
    /// Votes per map (same order).
    pub votes: Vec<i32>,
    /// Voters / players.
    pub voters: (i32, i32),
    /// Picked map ids (in order).
    pub picks: Vec<i32>,
    /// Last vote sent.
    pub sent: Option<String>,
}

/// Debriefing data for the current intermission.
#[derive(Resource, Debug, Default)]
pub struct DebriefingState {
    /// Intermission active.
    pub intermission: bool,
    /// Window shown (re-opened at each intermission).
    pub show: bool,
    /// Active debriefing panel (`cgs.dbMode`: Scoreboard / Awards / Stats / MapVote).
    pub active_panel: DebriefPanel,
    /// Whether the player has clicked READY in this intermission.
    pub ready_sent: bool,
    /// `imwa` per client.
    pub accuracies: BTreeMap<i32, (f32, f32)>,
    /// `impt` per client.
    pub times: BTreeMap<i32, (i32, i32, i32)>,
    /// `impkd` per client.
    pub kills: BTreeMap<i32, KillStats>,
    /// `imws` for [`Self::selected_client`].
    pub weapon_stats: Option<DbWeaponStats>,
    /// Player whose weapon stats are shown.
    pub selected_client: i32,
    /// Raw `CS_ENDGAME_STATS`.
    pub endgame: String,
    /// Raw `CS_SERVERINFO` (map vote / rating flags).
    pub serverinfo: String,
    /// Raw `CS_WOLFINFO` (`g_currentCampaign` / `g_currentCampaignMap`, `CG_ParseWolfinfo`).
    pub wolfinfo: String,
    /// Raw `CS_MODINFO` (`R` = `g_skillRating`, `CG_ParseModInfo`).
    pub modinfo: String,
    /// Map vote.
    pub map_vote: MapVoteState,
    /// Chat received during this intermission (formatted, Quake colours), oldest first.
    pub chat: Vec<(ChatChannel, String)>,
    /// Debriefing chat input line.
    pub chat_draft: String,
    /// Channel the debriefing chat input sends on (`say` / `say_team` / `say_buddy`).
    pub chat_channel: ChatChannel,
    /// Local skill levels when the map started, for the promotions column.
    pub map_start_skills: Option<[u8; SK_NUM_SKILLS]>,
    /// Per-skill XP by client (`gstats` replies to `sgstats <cid>`).
    pub skill_points: BTreeMap<i32, [i32; SK_NUM_SKILLS]>,
    /// Campaign located for `g_currentCampaign` (campaign gametype only).
    pub campaign: Option<CampaignInfo>,
    /// `gstats` uses the ET:Legacy `G_createStats` layout (else vanilla `etmain`).
    pub legacy_stats: bool,
    /// Whether intermission victory/defeat music was triggered for this round (#317).
    pub intermission_music_started: bool,
    gstats_requests: u8,
    history_requests: u8,
    got_maplist: bool,
    got_history: bool,
    got_tally: bool,
    got_times: bool,
    got_kd: bool,
    got_acc: bool,
    got_ws: bool,
    got_score: bool,
    next_request: f64,
    gamestate_key: Option<(i32, i32)>,
}

impl DebriefingState {
    fn reset_round(&mut self, local: i32) {
        let (endgame, serverinfo, wolfinfo, modinfo, key, start_skills, campaign) = (
            std::mem::take(&mut self.endgame),
            std::mem::take(&mut self.serverinfo),
            std::mem::take(&mut self.wolfinfo),
            std::mem::take(&mut self.modinfo),
            self.gamestate_key,
            self.map_start_skills,
            self.campaign.take(),
        );
        *self = Self {
            endgame,
            serverinfo,
            wolfinfo,
            modinfo,
            gamestate_key: key,
            map_start_skills: start_skills,
            campaign,
            legacy_stats: self.legacy_stats,
            selected_client: local,
            ..Self::default()
        };
    }

    /// Shows `client`'s weapon stats and skill XP, returning the requests to send.
    pub fn select_client(&mut self, client: i32) -> Vec<String> {
        if self.selected_client == client {
            return Vec::new();
        }
        self.selected_client = client;
        self.weapon_stats = None;
        self.gstats_requests = 0;
        let mut out = vec![format!("imws {client}")];
        if !self.skill_points.contains_key(&client) {
            self.gstats_requests = 1;
            out.push(format!("sgstats {client}"));
        }
        out
    }

    /// Server `g_skillRating > 0` hint: ET:Legacy transmits it in `CS_MODINFO` (`R`,
    /// `CG_ParseModInfo`), while some mods expose `g_skillRating` in `CS_SERVERINFO`.
    fn skill_rating_hint(&self) -> Option<bool> {
        if let Some(v) = InfoString::parse(&self.modinfo).get("R") {
            return Some(atoi(v) > 0);
        }
        InfoString::parse(&self.serverinfo)
            .get("g_skillRating")
            .map(|v| atoi(v) > 0)
    }

    /// `(g_currentCampaign, g_currentCampaignMap)` from `CS_WOLFINFO`.
    #[must_use]
    pub fn campaign_progress(&self) -> (String, i32) {
        let info = InfoString::parse(&self.wolfinfo);
        (
            info.get("g_currentCampaign")
                .map_or("", str::trim)
                .to_owned(),
            info.get("g_currentCampaignMap").map_or(0, atoi),
        )
    }

    /// Next `CG_Debriefing_InfoRequests` command, if any data is still missing.
    #[must_use]
    pub fn next_info_request(&self, gametype: i32) -> Option<String> {
        let mapvote = gametype == GT_WOLF_MAPVOTE;
        Some(if mapvote && !self.got_maplist {
            "immaplist".to_owned()
        } else if mapvote && !self.got_tally {
            "imvotetally".to_owned()
        } else if mapvote && !self.got_history && self.history_requests < MAX_HISTORY_REQUESTS {
            "immaphistory".to_owned()
        } else if !self.got_times {
            "impt".to_owned()
        } else if !self.got_kd {
            "impkd".to_owned()
        } else if !self.got_acc {
            "imwa".to_owned()
        } else if !self.got_ws {
            format!("imws {}", self.selected_client)
        } else if !self.got_score {
            // `cgs.dbLastScoreReceived`: with nothing else pending, ask for the final scores.
            "score".to_owned()
        } else if !self.skill_points.contains_key(&self.selected_client)
            && self.gstats_requests < MAX_GSTATS_REQUESTS
        {
            // Skill XP bars: `sgstats` (answered by `gstats`), retried a few times at most.
            format!("sgstats {}", self.selected_client)
        } else {
            return None;
        })
    }

    /// Records that `cmd` (from [`Self::next_info_request`]) was sent.
    pub fn note_request(&mut self, cmd: &str) {
        if cmd.starts_with("sgstats ") {
            self.gstats_requests = self.gstats_requests.saturating_add(1);
        } else if cmd == "immaphistory" {
            self.history_requests = self.history_requests.saturating_add(1);
        }
    }

    /// Applies one server command.
    pub fn apply_server_command(&mut self, args: &CmdArgs) {
        match args.argv(0) {
            "cs" => match args.argv(1).parse::<u16>() {
                Ok(CS_ENDGAME_STATS) => self.endgame = args.args_from(2),
                Ok(CS_SERVERINFO) => self.serverinfo = args.args_from(2),
                Ok(CS_WOLFINFO) => self.wolfinfo = args.args_from(2),
                Ok(CS_MODINFO) => self.modinfo = args.args_from(2),
                _ => {}
            },
            "imwa" => {
                self.accuracies.extend(parse_imwa(args));
                self.got_acc = true;
            }
            "impt" => {
                self.times.extend(parse_impt(args));
                self.got_times = true;
            }
            "impkd0" => self.kills.extend(parse_impkd(args, false)),
            "impkd1" => {
                self.kills.extend(parse_impkd(args, true));
                self.got_kd = true;
            }
            "imws" => {
                self.weapon_stats = Some(parse_imws(args));
                self.got_ws = true;
            }
            // `CG_ParseScore` during the intermission sets `cgs.dbLastScoreReceived`.
            "sc0" | "sc1" if self.intermission => self.got_score = true,
            "immaplist" => {
                let rating = detect_immaplist_rating(args, self.skill_rating_hint());
                let (multi, maps) = parse_immaplist(args, rating);
                self.map_vote.multi = multi;
                self.map_vote.biases = parse_immaplist_biases(args, rating);
                if !self.got_tally || self.map_vote.votes.len() != maps.len() {
                    self.map_vote.votes = vec![0; maps.len()];
                }
                self.map_vote.display_names.clear();
                self.map_vote.descriptions.clear();
                self.map_vote.selected_map = (!maps.is_empty()).then_some(0);
                self.map_vote.maps = maps;
                self.got_maplist = true;
            }
            "gstats" => {
                let stats = PlayerStats::parse_for(args, 1, self.legacy_stats);
                let mut points = [0; SK_NUM_SKILLS];
                for &(skill, xp) in &stats.skills {
                    if let Some(slot) = points.get_mut(skill) {
                        *slot = xp;
                    }
                }
                self.skill_points.insert(stats.client, points);
            }
            "immaphistory" => {
                self.map_vote.history = parse_immaphistory(args);
                self.got_history = true;
            }
            "imvotetally" => {
                let (voters, players, votes) = parse_imvotetally(args);
                self.map_vote.voters = (voters, players);
                self.map_vote.min_age = atoi(args.argv(3));
                self.map_vote.votes = votes;
                self.got_tally = true;
            }
            _ => {}
        }
    }
}

/// Tracks intermission, triggers end-of-round music (#317), issues info requests, parses replies
/// and runs `cg_autoAction & 4`.
#[allow(clippy::too_many_arguments)]
pub fn update_debriefing_system(
    mut reader: MessageReader<UiServerCommand>,
    time: Res<Time<Real>>,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    mut db: ResMut<DebriefingState>,
    mut stats: ResMut<StatsState>,
    mut forward: MessageWriter<ForwardToServerCommand>,
    mut music: Option<MessageWriter<MusicCommand>>,
) {
    let now = time.elapsed_secs_f64();
    let state = &session.cgame.state;
    let gs = session.net.as_ref().and_then(|n| n.gamestate());
    let key = gs.map(|g| (g.checksum_feed, g.server_command_sequence));
    if key != db.gamestate_key {
        db.gamestate_key = key;
        // New map: promotions count from its first known skill levels.
        db.map_start_skills = None;
        if let Some(gs) = gs {
            db.endgame = gs
                .configstrings
                .get(&CS_ENDGAME_STATS)
                .cloned()
                .unwrap_or_default();
            db.serverinfo = gs
                .configstrings
                .get(&CS_SERVERINFO)
                .cloned()
                .unwrap_or_default();
            db.wolfinfo = gs
                .configstrings
                .get(&CS_WOLFINFO)
                .cloned()
                .unwrap_or_default();
            db.modinfo = gs
                .configstrings
                .get(&CS_MODINFO)
                .cloned()
                .unwrap_or_default();
        }
    }
    db.legacy_stats = state.game_profile.is_legacy();
    let mut pending_cmds = Vec::new();
    for UiServerCommand(text) in reader.read() {
        let args = CmdArgs::tokenize(text);
        if args.argv(0) == "cs" {
            db.apply_server_command(&args);
        } else {
            pending_cmds.push(args);
        }
    }

    let snap_intermission = session
        .cgame
        .interpolator
        .snap()
        .is_some_and(|s| s.player_state.pm_type == PM_INTERMISSION);
    let intermission = session.is_connected()
        && (state.match_info.game_state == GameStateKind::Intermission || snap_intermission);
    if !intermission && db.map_start_skills.is_none() {
        db.map_start_skills = state.local_player().map(|p| p.skill_levels);
    }
    if intermission && !db.intermission {
        db.reset_round(state.local_client_num);
        db.intermission = true;
        db.show = true;
        refresh_campaign(&mut db, state.match_info.gametype, session.vfs.as_deref());
        if cvars.0.get_i32("cg_autoAction").unwrap_or(0) & AA_STATSDUMP != 0 {
            request_statsdump(&mut stats, now, &mut forward);
        }
    } else if !intermission && db.intermission {
        db.intermission = false;
        db.show = false;
        if db.intermission_music_started {
            db.intermission_music_started = false;
            if let Some(music) = music.as_mut() {
                music.write(MusicCommand::Stop { fade_out_ms: 500 });
            }
        }
    }
    for args in &pending_cmds {
        db.apply_server_command(args);
    }
    if db.map_vote.display_names.len() < db.map_vote.maps.len()
        && let Some(vfs) = session.vfs.as_deref()
    {
        resolve_map_vote_names(&mut db.map_vote, vfs);
    }
    // Start W:ET victory/defeat music once `CS_MULTI_MAPWINNER` is known for this intermission
    // (the configstring can arrive on the same frame as `GS_INTERMISSION` or a tick later).
    if db.intermission
        && !db.intermission_music_started
        && let Some(winner) = state.match_info.winner
    {
        let local_team = state.local_player().map(|p| p.team);
        let vfs = session.vfs.as_deref();
        if let Some(cmd) = intermission_music_command(winner, local_team, |path| {
            vfs.is_some_and(|v| v.exists(path))
        }) {
            if let Some(music) = music.as_mut() {
                music.write(cmd);
            }
            db.intermission_music_started = true;
        }
    }
    if db.intermission && now >= db.next_request {
        db.next_request = now + 1.0;
        if let Some(cmd) = db.next_info_request(state.match_info.gametype) {
            db.note_request(&cmd);
            forward.write(ForwardToServerCommand(cmd));
        }
    }
}

/// `CG_LocateCampaign` for the debriefing's campaign map list (campaign gametype only; kept
/// while `g_currentCampaign` is unchanged).
fn refresh_campaign(db: &mut DebriefingState, gametype: i32, vfs: Option<&Vfs>) {
    if gametype != GT_WOLF_CAMPAIGN {
        db.campaign = None;
        return;
    }
    let (shortname, _) = db.campaign_progress();
    let shortname = shortname.as_str();
    if shortname.is_empty() {
        db.campaign = None;
        return;
    }
    if db
        .campaign
        .as_ref()
        .is_some_and(|c| c.shortname.eq_ignore_ascii_case(shortname))
    {
        return;
    }
    db.campaign = vfs.and_then(|vfs| locate_campaign(vfs, shortname));
}

/// Resolves `.arena` long names and descriptions for each map in `mv.maps`
/// (`CG_parseMapVoteListInfo`).
fn resolve_map_vote_names(mv: &mut MapVoteState, vfs: &Vfs) {
    let mut all_arenas: Option<Vec<String>> = None;
    for entry in &mv.maps {
        if mv.display_names.contains_key(&entry.bsp) {
            continue;
        }
        let parsed = read_script(vfs, &format!("scripts/{}.arena", entry.bsp))
            .and_then(|text| crate::bridge::lifecycle::parse_arena(&text, &entry.bsp))
            .or_else(|| {
                let arenas = all_arenas.get_or_insert_with(|| {
                    vfs.list_files("scripts", Some("arena"))
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|path| read_script(vfs, path))
                        .collect()
                });
                arenas
                    .iter()
                    .find_map(|text| crate::bridge::lifecycle::parse_arena(text, &entry.bsp))
            });
        let (longname, description) = match parsed {
            Some((long, desc)) => (
                if long.trim().is_empty() {
                    entry.bsp.clone()
                } else {
                    long
                },
                desc.trim().to_owned(),
            ),
            None => (entry.bsp.clone(), String::new()),
        };
        mv.display_names.insert(entry.bsp.clone(), longname);
        if !description.is_empty() {
            mv.descriptions.insert(entry.bsp.clone(), description);
        }
    }
}

/// Longest intermission chat history kept.
const MAX_DEBRIEF_CHAT: usize = 64;

/// Collects chat during intermission for the debriefing's chat log (the HUD chat is hidden
/// while the debriefing is up), formatted like the HUD (`CG_AddToTeamChat`).
pub fn collect_intermission_chat_system(
    frame: Option<Res<LiveFrame>>,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    mut db: ResMut<DebriefingState>,
) {
    let Some(frame) = frame else {
        return;
    };
    if !db.intermission || frame.output.chat.is_empty() {
        return;
    }
    let state = &session.cgame.state;
    let local = state.local_client_num;
    let local_player = state.local_player();
    let local_name = local_player.map_or("", |p| p.name.as_str());
    let spectator = local_player.is_none_or(|p| matches!(p.team, CgTeam::Spectator | CgTeam::Free));
    let reg = &cvars.0;
    let mention = reg.get_i32("cg_teamChatMention").unwrap_or(1) != 0;
    let team_only = reg.get_i32("cg_teamChatsOnly").unwrap_or(0) != 0;
    for chat in &frame.output.chat {
        let sender = chat.client_num.and_then(|c| state.players.get(&c));
        let line = format_chat_line(
            &IncomingChat {
                text: chat.text.trim_end(),
                client_num: chat.client_num,
                team_only: chat.team_only,
                sender_name: sender.map_or("console", |p| p.name.as_str()),
                location: chat.location.as_deref(),
            },
            local,
            local_name,
            mention,
        );
        if hidden_by_team_chats_only(line.channel, team_only, spectator) {
            continue;
        }
        db.chat.push((line.channel, line.text));
    }
    let excess = db.chat.len().saturating_sub(MAX_DEBRIEF_CHAT);
    db.chat.drain(..excess);
}

/// `+scores` / `openlimbomenu` reopen a closed debriefing during intermission (the keys work
/// again once the window is closed and gameplay input is captured).
pub fn reopen_debriefing_system(
    mut reader: MessageReader<LocalCommandEvent>,
    mut db: ResMut<DebriefingState>,
) {
    for ev in reader.read() {
        if db.intermission && !db.show && matches!(ev.name().as_str(), "+scores" | "openlimbomenu")
        {
            db.show = true;
        }
    }
}

/// Releases the mouse for the debriefing and the fireteam menu (runs after the UI's
/// `sync_gameplay_input_capture_system`).
pub fn release_cursor_for_panels_system(
    screen: Res<State<UiScreen>>,
    db: Res<DebriefingState>,
    ft: Res<FireteamUiState>,
    mut input: ResMut<InputState>,
) {
    let panel = (db.intermission && db.show) || ft.show_menu;
    if panel && *screen.get() == UiScreen::InGame && input.capture_gameplay_input {
        input.capture_gameplay_input = false;
    }
}

/// Cached egui texture for the currently previewed debriefing / map-vote levelshot.
#[derive(Debug, Default)]
pub struct DebriefLevelshotCache {
    map: Option<String>,
    texture: Option<(egui::TextureId, egui::Vec2)>,
}

/// Draws the original W:ET / ET:Legacy intermission debriefing screen (`cg_debriefing.c`):
/// top victory titlebar, 4 switchable main panels (`SCOREBOARD`, `AWARDS`, `STATS`, `MAP VOTE`),
/// and the fixed bottom `CHAT` + `PANELS` navigation row.
#[allow(clippy::too_many_arguments)]
pub fn render_debriefing_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    time: Res<Time<Real>>,
    session: Res<ClientGameSession>,
    mut ui_images: Option<ResMut<UiVfsImages>>,
    mut images: Option<ResMut<Assets<Image>>>,
    mut db: ResMut<DebriefingState>,
    mut forward: MessageWriter<ForwardToServerCommand>,
    mut chat_writer: MessageWriter<ChatSubmitEvent>,
    mut cached_icons: Local<Option<DebriefIcons>>,
    mut levelshot_cache: Local<DebriefLevelshotCache>,
) {
    let ui_images_changed = ui_images.as_ref().is_some_and(|u| u.is_changed());
    if ui_images_changed {
        *cached_icons = None;
        levelshot_cache.map = None;
        levelshot_cache.texture = None;
    }
    if *screen.get() != UiScreen::InGame || !db.intermission {
        return;
    }
    if !db.show {
        if let Ok(ctx) = contexts.ctx_mut() {
            render_reopen_hint(ctx);
        }
        return;
    }
    let state = &session.cgame.state;
    let show_map_vote =
        state.match_info.gametype == GT_WOLF_MAPVOTE || !db.map_vote.maps.is_empty();
    if db.active_panel == DebriefPanel::MapVote && !show_map_vote {
        db.active_panel = DebriefPanel::Scoreboard;
    }
    if db.map_vote.selected_map.is_none() && !db.map_vote.maps.is_empty() {
        db.map_vote.selected_map = Some(0);
    }

    // Register stock icons and lazily load the preview levelshot before borrowing `ctx_mut()`.
    let icons = *cached_icons.get_or_insert_with(|| {
        ui_images
            .as_deref()
            .map(|imgs| DebriefIcons::register(&mut contexts, imgs))
            .unwrap_or_default()
    });
    let preview_map = match db.active_panel {
        DebriefPanel::MapVote => db
            .map_vote
            .selected_map
            .and_then(|i| db.map_vote.maps.get(i))
            .or_else(|| db.map_vote.maps.first())
            .map(|m| m.bsp.clone()),
        DebriefPanel::Awards if db.campaign.is_none() => {
            let m = state.match_info.map_name.trim();
            (!m.is_empty()).then(|| m.to_owned())
        }
        _ => None,
    };
    if levelshot_cache.map != preview_map {
        levelshot_cache.map = preview_map.clone();
        levelshot_cache.texture = preview_map.as_deref().and_then(|map_name| {
            let vfs = session.vfs.as_deref()?;
            let imgs = images.as_deref_mut()?;
            let ui_imgs = ui_images.as_deref_mut()?;
            let key = ensure_levelshot_loaded(vfs, map_name, imgs, ui_imgs)?;
            egui_texture(&mut contexts, ui_imgs, &key)
        });
    }
    let preview_levelshot = levelshot_cache.texture;

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let snap_flags = session
        .cgame
        .interpolator
        .snap()
        .map_or(0, |s| s.player_state.e_flags);
    let voted = (snap_flags & EF_VOTED != 0) || db.map_vote.sent.is_some();
    let ready = (snap_flags & EF_READY != 0) || db.ready_sent;
    let pulse_secs = time.elapsed_secs();

    let mut chat_out: Vec<ChatSubmitEvent> = Vec::new();
    let mut sends: Vec<String> = Vec::new();
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let db = &mut *db;

    let viewport = ctx.content_rect().size();
    let win_w = (viewport.x - 48.0).clamp(720.0, 1020.0);
    let win_h = (viewport.y - 48.0).clamp(480.0, 660.0);

    // Translucent outer shell over the intermission camera (individual W:ET panels draw their own
    // dark bordered frames just like `cg_debriefing.c`).
    let outer_frame = egui::Frame::new()
        .fill(egui::Color32::from_rgba_premultiplied(0, 0, 0, 72))
        .stroke(egui::Stroke::NONE)
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::same(6));

    egui::Window::new("DEBRIEFING")
        .id(egui::Id::new("etgold_debriefing"))
        .title_bar(false)
        .frame(outer_frame)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .fixed_size([win_w, win_h])
        .show(ctx, |ui| {
            let inner_w = (win_w - 12.0).max(700.0);
            const TITLE_H: f32 = 28.0;
            const GAP: f32 = 6.0;
            const BOTTOM_H: f32 = 152.0;
            let main_h = (win_h - 12.0 - TITLE_H - BOTTOM_H - GAP * 2.0).max(260.0);

            // 1. Top banner (`debriefTitleWindow`: x=10, y=4, w=620, h=22).
            render_title_bar(
                ui,
                state,
                db,
                inner_w,
                TITLE_H,
                show_map_vote,
                voted,
                &mut close,
            );
            ui.add_space(GAP);

            // 2. Active main panel (`y=30..356`, ~68% height).
            match db.active_panel {
                DebriefPanel::Scoreboard => {
                    render_scoreboard_panel(ui, state, db, &icons, inner_w, main_h, &mut sends);
                }
                DebriefPanel::Awards => {
                    render_awards_panel(ui, state, db, &icons, preview_levelshot, inner_w, main_h);
                }
                DebriefPanel::Stats => {
                    render_stats_panel(ui, state, db, &icons, inner_w, main_h, &mut sends);
                }
                DebriefPanel::MapVote => {
                    render_map_vote_panel(
                        ui,
                        db,
                        voted,
                        preview_levelshot,
                        inner_w,
                        main_h,
                        &mut sends,
                    );
                }
            }
            ui.add_space(GAP);

            // 3. Bottom row (`CHAT` ~79% width + `PANELS` ~21% width, exact `cg_debriefing.c`).
            const BOTTOM_GAP: f32 = 6.0;
            let panels_w = (inner_w * 0.205).clamp(146.0, 210.0).floor();
            let chat_w = (inner_w - BOTTOM_GAP - panels_w).max(400.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = BOTTOM_GAP;
                db_panel_window(ui, "CHAT", egui::vec2(chat_w, BOTTOM_H), |ui, body_h| {
                    chat_panel(ui, state, db, ready, body_h, &mut chat_out, &mut sends);
                });
                db_panel_window(
                    ui,
                    "PANELS",
                    egui::vec2(panels_w, BOTTOM_H),
                    |ui, body_h| {
                        render_panels_nav(ui, db, show_map_vote, voted, pulse_secs, body_h);
                    },
                );
            });
        });
    if close {
        db.show = false;
    }
    for s in sends {
        forward.write(ForwardToServerCommand(s));
    }
    for event in chat_out {
        chat_writer.write(event);
    }
}

/// Bevy plugin for the debriefing.
pub struct DebriefingPlugin;

impl Plugin for DebriefingPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<DebriefingState>()
            .add_systems(
                Update,
                (
                    update_debriefing_system,
                    collect_intermission_chat_system,
                    reopen_debriefing_system,
                ),
            )
            .add_systems(EguiPrimaryContextPass, render_debriefing_system);
    }
}
