//! End-of-round debriefing & map vote (ET:Legacy `cg_debriefing.c`).
//!
//! At intermission the client requests `impt`, `impkd`, `imwa`, `imws <cid>` (and on map-vote
//! servers `immaplist`, `immaphistory`, `imvotetally`) one per second like
//! `CG_Debriefing_InfoRequests`, parses the replies and `CS_ENDGAME_STATS` awards, and shows a
//! debriefing window: team result & campaign progress, the player list (XP, kills, deaths,
//! accuracy, time), per-player weapon stats, awards, and the map vote (`mapvote <id>` /
//! `mapvote <a> <b> <c>`). `cg_autoAction & 4` requests a `statsdump` once per intermission.
//!
//! Skill XP: the selected player's per-skill points come from the `gstats` reply to
//! `sgstats <cid>` (`ci->skillpoints`, `CG_parseWeaponStats_cmd`), drawn as bars towards the
//! next `CS_UPGRADERANGE` level; team XP per skill comes from `CS_AXIS_MAPS_XP` /
//! `CS_ALLIED_MAPS_XP` (`CG_Debriefing_TeamSkillXP_Draw`). In campaign mode the map list is
//! the `scripts/*.campaign` entry named by `g_currentCampaign` with `.arena` long names and
//! each played map's winner (`CG_LocateCampaign`, `CG_Debriefing_Maps_Draw`).

use std::collections::BTreeMap;

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cgame::objectives::{CS_ENDGAME_STATS, CS_MODINFO};
use etgold_cgame::territory::TerritoryMapOverlayRef;
use etgold_cgame::{
    CGameState, CS_SERVERINFO, CS_WOLFINFO, GT_WOLF_CONQUEST, GT_WOLF_FRONTLINE, GT_WOLF_LMS,
    GT_WOLF_TERRITORY, SK_NUM_SKILLS, SKILL_XP_THRESHOLDS, SkillLevelTable, Team as CgTeam,
    TerritoryPreset, rank_title,
};
use etgold_cvar::{CmdArgs, InfoString, atof, atoi};
use etgold_net::systeminfo::AA_STATSDUMP;
use etgold_vfs::Vfs;

use crate::audio::{MusicCommand, intermission_music_command};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::viewmodels::ui_class;
use crate::cmd::{ForwardToServerCommand, LocalCommandEvent};
use crate::i18n::{tr, tr_fmt, tr_n, tr_noop};
use crate::input::InputState;
use crate::ui::chat::{IncomingChat, format_chat_line, hidden_by_team_chats_only};
use crate::ui::fireteam::FireteamUiState;
use crate::ui::scoreboard::{format_kd_ratio, format_skill_rating, kd_ratio_color, rank_short};
use crate::ui::state::{
    ChatChannel, ChatSubmitEvent, CvarStore, PlayerClass, Team, UiOverlays, UiScreen,
};
use crate::ui::stats::{
    PlayerStats, SKILL_NAMES, StatsState, UiServerCommand, WEAPON_STATS_INFO, request_statsdump,
};
use crate::ui::theme::{
    egui_colors, et_box_frame, et_button, et_close_x_button, et_parchment_frame, et_primary_button,
    et_progress_bar, et_tab_button, label_quake_colored, paint_et_titlebar_bg,
    quake_colored_layout_job,
};
use crate::ui::vfs_assets::{
    UiVfsImages, class_icon_path, egui_texture, ensure_levelshot_loaded, rank_icon_path,
    skill_medal_path, team_flag_path, team_win_flag_path, team_win_text_path,
};

mod map_vote;
mod pages;
mod panels;
mod parse;
mod progress;
mod stats_page;
mod window;

pub use parse::{
    KillStats, MapVoteEntry, format_skill_rating_delta, parse_endgame_awards, parse_imsr,
    select_awards,
};
pub use window::{
    TerritoryDebriefSummary, TerritoryWinReason, gametype_label, infer_territory_win_reason,
    territory_debrief_summary,
};

use map_vote::*;
use pages::*;
use panels::*;
use parse::*;
use progress::*;
use stats_page::*;
use window::*;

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
/// `imsr` requests before moving on (in case a custom mod advertises `R` without answering `imsr`).
const MAX_SR_REQUESTS: u8 = 3;
/// `EF_READY` (`playerState_t::eFlags`): player is ready to advance from intermission.
const EF_READY: i32 = 0x0000_0008;
/// `EF_VOTED` (`playerState_t::eFlags`): player already cast a map vote this intermission.
const EF_VOTED: i32 = 0x0000_4000;
/// `NEW_MAP_PLAYED_COUNT_THRESOLD` (`cg_debriefing.c`): maps played at most this often show `NEW`.
const NEW_MAP_PLAYED_THRESHOLD: i32 = 3;
/// Short skill headers of the team XP table (`skillPics` order).
const SKILL_SHORT: [&str; SK_NUM_SKILLS] = ["BS", "EN", "FA", "SI", "LW", "HW", "CO"];

/// `awardNames[]` (ET:Legacy, `FEATURE_RATING` build: 22 entries).
pub const AWARD_NAMES: [&str; 22] = [
    "Highest Ranking Officer",
    "Highest Skill Rating",
    "Highest Experience Points",
    "Most Highly Decorated",
    "Highest Fragger",
    "Most Assists",
    "Highest Battle Sense",
    "Best Engineer",
    "Best Medic",
    "Best Field Ops",
    "Highest Light Weapons",
    "Best Soldier",
    "Best Covert Ops",
    "Highest Accuracy",
    "Highest Headshots Percentage",
    "Best Survivor",
    "Most Damage Given",
    "Most Gibs",
    "Most Selfkills",
    "Most Deaths",
    "I Ain't Got No Friends Award",
    "Welcome Newbie! Award",
];

/// Active panel in the original W:ET / ET:Legacy debriefing (`cgs.dbMode`: `0..=3`).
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
    /// `imsr` per client: `(rating, delta_rating)`.
    pub skill_ratings: BTreeMap<i32, (f32, f32)>,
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
    /// Whether intermission victory/defeat music was triggered for this round.
    pub intermission_music_started: bool,
    gstats_requests: u8,
    history_requests: u8,
    sr_requests: u8,
    native_vote: bool,
    vote_requests: u8,
    got_maplist: bool,
    got_history: bool,
    got_tally: bool,
    got_times: bool,
    got_skill_rating: bool,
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

    /// Server `cgs.skillRating` (`CS_MODINFO` `R`): `0` when absent or disabled.
    #[must_use]
    pub fn skill_rating_mode(&self) -> i32 {
        InfoString::parse(&self.modinfo).get("R").map_or(0, atoi)
    }

    /// Whether skill ratings are active on this server (`CS_MODINFO` `R != 0`).
    #[must_use]
    pub fn skill_rating_enabled(&self) -> bool {
        self.skill_rating_mode() != 0
    }

    /// Server `g_skillRating > 0` hint: ET:Legacy transmits it in `CS_MODINFO` (`R`,
    /// `CG_ParseModInfo`), while some mods expose `g_skillRating` in `CS_SERVERINFO`.
    fn skill_rating_hint(&self) -> Option<bool> {
        if let Some(v) = InfoString::parse(&self.modinfo).get("R") {
            return Some(atoi(v) != 0);
        }
        InfoString::parse(&self.serverinfo)
            .get("g_skillRating")
            .map(|v| atoi(v) != 0)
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
        // Native hosts offer a ballot independently of gametype. The push can arrive
        // before the first intermission snapshot and be cleared by reset_round.
        // Bound retries so a host with no candidates still gets its stats requests.
        let mapvote = gametype == GT_WOLF_MAPVOTE;
        let request_vote = mapvote || (self.native_vote && self.vote_requests < 3);
        Some(if request_vote && !self.got_maplist {
            "immaplist".to_owned()
        } else if request_vote && !self.got_tally {
            "imvotetally".to_owned()
        } else if mapvote && !self.got_history && self.history_requests < MAX_HISTORY_REQUESTS {
            "immaphistory".to_owned()
        } else if !self.got_times {
            "impt".to_owned()
        } else if self.skill_rating_enabled()
            && !self.got_skill_rating
            && self.sr_requests < MAX_SR_REQUESTS
        {
            "imsr".to_owned()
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
        } else if matches!(cmd, "immaplist" | "imvotetally") {
            self.vote_requests = self.vote_requests.saturating_add(1);
        } else if cmd == "immaphistory" {
            self.history_requests = self.history_requests.saturating_add(1);
        } else if cmd == "imsr" {
            self.sr_requests = self.sr_requests.saturating_add(1);
        }
    }

    /// Applies one server command.
    pub fn apply_server_command(&mut self, args: &CmdArgs) {
        match args.argv(0) {
            "cs" => match args.argv(1).parse::<u16>() {
                Ok(CS_ENDGAME_STATS) => self.endgame = args.args_from(2),
                Ok(CS_SERVERINFO) => self.serverinfo = args.args_from(2),
                Ok(CS_WOLFINFO) => self.wolfinfo = args.args_from(2),
                Ok(CS_MODINFO) => {
                    self.modinfo = args.args_from(2);
                    if !self.skill_rating_enabled() {
                        self.skill_ratings.clear();
                        self.got_skill_rating = false;
                        self.sr_requests = 0;
                    }
                }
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
            "imsr" => {
                if self.skill_rating_enabled() {
                    self.skill_ratings.clear();
                    self.skill_ratings.extend(parse_imsr(args));
                    self.got_skill_rating = true;
                }
            }
            "impkd0" => self.kills.extend(parse_impkd(args, false)),
            "impkd1" => {
                self.kills.extend(parse_impkd(args, true));
                self.got_kd = true;
            }
            "impkd2" => self.kills.extend(parse_impkd_with_base(args, 64)),
            "impkd3" => self.kills.extend(parse_impkd_with_base(args, 96)),
            "imws" => {
                self.weapon_stats = Some(parse_imws(args));
                self.got_ws = true;
            }
            // `CG_ParseScore` during the intermission sets `cgs.dbLastScoreReceived`.
            "sc0" | "sc1" if self.intermission => self.got_score = true,
            "immaplist" => {
                let rating =
                    !self.native_vote && detect_immaplist_rating(args, self.skill_rating_hint());
                let (multi, maps) = parse_immaplist(args, rating);
                if self.native_vote && self.map_vote.maps.is_empty() && !maps.is_empty() {
                    self.active_panel = DebriefPanel::MapVote;
                }
                self.map_vote.multi = multi;
                self.map_vote.biases = parse_immaplist_biases(args, rating);
                if !self.got_tally || self.map_vote.votes.len() != maps.len() {
                    self.map_vote.votes = vec![0; maps.len()];
                }
                // A retry can race the original push. Preserve the player's selection
                // and cached preview when the same ballot arrives twice.
                if self.map_vote.maps != maps {
                    self.map_vote.display_names.clear();
                    self.map_vote.descriptions.clear();
                    self.map_vote.selected_map = (!maps.is_empty()).then_some(0);
                    self.map_vote.maps = maps;
                }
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

/// Tracks intermission, triggers end-of-round music, issues info requests, parses replies
/// and runs `cg_autoAction & 4`.
#[allow(clippy::too_many_arguments)]
pub fn update_debriefing_system(
    mut reader: MessageReader<UiServerCommand>,
    time: Res<Time<Real>>,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    mut db: ResMut<DebriefingState>,
    mut stats: ResMut<StatsState>,
    mut overlays: Option<ResMut<UiOverlays>>,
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
        db.skill_ratings.clear();
        db.got_skill_rating = false;
        db.sr_requests = 0;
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

    let intermission = session.is_connected() && session.ready_for_debriefing();
    if !intermission && db.map_start_skills.is_none() {
        db.map_start_skills = state.local_player().map(|p| p.skill_levels);
    }
    if intermission && !db.intermission {
        db.reset_round(state.local_client_num);
        db.native_vote = state.server_etgold_native;
        db.intermission = true;
        db.show = true;
        if let Some(ov) = overlays.as_deref_mut() {
            ov.show_limbo = false;
            ov.show_scoreboard = false;
        }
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
        mv.display_names.insert(
            entry.bsp.clone(),
            crate::ui::map_label(&longname).to_owned(),
        );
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

/// Remaining intermission countdown seconds (`CG_Debriefing_ReadyButton_Draw`: 60s window from
/// `CS_INTERMISSION_START_TIME`), or `None` when the server sent no intermission start time.
#[must_use]
pub fn intermission_time_left_secs(state: &CGameState) -> Option<i32> {
    let start = state.objective_cs.intermission_start_time_ms;
    if start <= 0 {
        return None;
    }
    let elapsed = (state.server_time_ms - start).max(0) / 1000;
    Some((60 - elapsed).max(0))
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

#[cfg(test)]
mod tests;
