//! End-of-round debriefing & map vote (#97, ET:Legacy `cg_debriefing.c`).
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
use etgold_cgame::{
    CGameState, CS_SERVERINFO, CS_WOLFINFO, GameStateKind, SK_NUM_SKILLS, SKILL_XP_THRESHOLDS,
    SkillLevelTable, Team as CgTeam, rank_title,
};
use etgold_cvar::{CmdArgs, InfoString};
use etgold_vfs::Vfs;

use crate::audio::{MusicCommand, intermission_music_command};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::viewmodels::ui_class;
use crate::cmd::{ForwardToServerCommand, LocalCommandEvent};
use crate::input::InputState;
use crate::ui::chat::{IncomingChat, format_chat_line, hidden_by_team_chats_only};
use crate::ui::fireteam::FireteamUiState;
use crate::ui::state::{ChatChannel, ChatSubmitEvent, CvarStore, PlayerClass, Team, UiScreen};
use crate::ui::stats::{
    PlayerStats, SKILL_NAMES, StatsState, UiServerCommand, WEAPON_STATS_INFO, request_statsdump,
};
use crate::ui::vfs_assets::{
    UiVfsImages, class_icon_path, egui_texture, rank_icon_path, skill_medal_path, team_flag_path,
    team_win_flag_path, team_win_text_path,
};
use crate::ui::theme::{
    egui_colors, et_close_x_button, et_ingame_frame, et_primary_button, et_progress_bar,
    et_subwindow, et_titlebar, label_quake_colored,
};

/// `CS_ENDGAME_STATS`.
pub const CS_ENDGAME_STATS: u16 = 37;
/// `GT_WOLF_CAMPAIGN`.
pub const GT_WOLF_CAMPAIGN: i32 = 4;
/// `GT_WOLF_LMS` (no team skill XP).
pub const GT_WOLF_LMS: i32 = 5;
/// `GT_WOLF_MAPVOTE`.
pub const GT_WOLF_MAPVOTE: i32 = 6;
/// `MAX_MAPS_PER_CAMPAIGN`.
pub const MAX_MAPS_PER_CAMPAIGN: usize = 10;
/// `sgstats` requests per selected player before the debriefing gives up on its skill XP.
const MAX_GSTATS_REQUESTS: u8 = 3;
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

fn atoi(s: &str) -> i32 {
    etgold_cgame::objectives::c_atoi(s)
}

fn atof(s: &str) -> f32 {
    s.trim().parse().unwrap_or_else(|_| atoi(s) as f32)
}

/// One `CS_ENDGAME_STATS` award: `<client> <value> <team>`.
#[derive(Debug, Clone, PartialEq)]
pub struct AwardEntry {
    /// Award title.
    pub title: &'static str,
    /// Winner slot (`-1` = nobody).
    pub client: i32,
    /// Award value.
    pub value: f32,
    /// Winner team.
    pub team: CgTeam,
}

/// `CG_Debriefing_ParseAwards`: triples in award order. 22 triples = rating build, else the
/// "Highest Skill Rating" award is absent.
#[must_use]
pub fn parse_endgame_awards(cs: &str) -> Vec<AwardEntry> {
    let toks: Vec<&str> = cs.split_whitespace().collect();
    let count = toks.len() / 3;
    let names: Vec<&'static str> = if count >= AWARD_NAMES.len() {
        AWARD_NAMES.to_vec()
    } else {
        AWARD_NAMES
            .iter()
            .copied()
            .filter(|n| *n != "Highest Skill Rating")
            .collect()
    };
    toks.as_chunks::<3>()
        .0
        .iter()
        .zip(names)
        .map(|(t, title)| AwardEntry {
            title,
            client: atoi(t[0]),
            value: atof(t[1]),
            team: CgTeam::from_i32(atoi(t[2])),
        })
        .collect()
}

/// Award row ready for display.
#[derive(Debug, Clone, PartialEq)]
pub struct AwardRow {
    /// Award title.
    pub title: &'static str,
    /// Winner name (color codes).
    pub winner: String,
    /// `(value)` text, empty when the value is not positive.
    pub detail: String,
    /// Winner team.
    pub team: CgTeam,
}

/// Awards that have a winner, with `CG_Debriefing_ParseAwards` value formatting.
#[must_use]
pub fn select_awards(entries: &[AwardEntry], state: &CGameState) -> Vec<AwardRow> {
    entries
        .iter()
        .filter(|a| a.client >= 0)
        .filter_map(|a| {
            let winner = state.players.get(&a.client)?.name.clone();
            let detail = if a.value <= 0.0 {
                String::new()
            } else if a.value.fract() == 0.0 {
                format!("({})", a.value as i64)
            } else {
                format!("({:.2})", a.value)
            };
            Some(AwardRow {
                title: a.title,
                winner,
                detail,
                team: a.team,
            })
        })
        .collect()
}

/// `impkd0` / `impkd1` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KillStats {
    /// Kills.
    pub kills: i32,
    /// Kill assists.
    pub assists: i32,
    /// Deaths.
    pub deaths: i32,
    /// Gibs.
    pub gibs: i32,
    /// Self kills.
    pub self_kills: i32,
    /// Team kills.
    pub team_kills: i32,
    /// Team gibs.
    pub team_gibs: i32,
}

/// `imwa`: `(accuracy, headshot %)` per client slot.
#[must_use]
pub fn parse_imwa(args: &CmdArgs) -> Vec<(i32, (f32, f32))> {
    let n = args.argc().saturating_sub(1) / 2;
    (0..n)
        .map(|i| {
            (
                i as i32,
                (atof(args.argv(i * 2 + 1)), atof(args.argv(i * 2 + 2))),
            )
        })
        .collect()
}

/// `impt`: `(time axis, time allies, time played)` per client slot.
#[must_use]
pub fn parse_impt(args: &CmdArgs) -> Vec<(i32, (i32, i32, i32))> {
    let n = args.argc().saturating_sub(1) / 3;
    (0..n)
        .map(|i| {
            let v = |k: usize| atoi(args.argv(i * 3 + k));
            (i as i32, (v(1), v(2), v(3)))
        })
        .collect()
}

/// `impkd0` (first half of the slots) / `impkd1` (second half): 7 values per slot.
#[must_use]
pub fn parse_impkd(args: &CmdArgs, second_half: bool) -> Vec<(i32, KillStats)> {
    let n = args.argc().saturating_sub(1) / 7;
    let base = if second_half { n } else { 0 };
    (0..n)
        .map(|j| {
            let v = |k: usize| atoi(args.argv(j * 7 + k));
            (
                (base + j) as i32,
                KillStats {
                    kills: v(1),
                    assists: v(2),
                    deaths: v(3),
                    gibs: v(4),
                    self_kills: v(5),
                    team_kills: v(6),
                    team_gibs: v(7),
                },
            )
        })
        .collect()
}

/// `imws`: hit regions and per-weapon `(shots, hits, kills)` for the selected player.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DbWeaponStats {
    /// Head, arms, body, legs hits.
    pub hit_regions: [i32; 4],
    /// `(weapon index, shots, hits, kills)` for weapons with activity.
    pub weapons: Vec<(usize, i32, i32, i32)>,
}

/// Parses `imws`.
#[must_use]
pub fn parse_imws(args: &CmdArgs) -> DbWeaponStats {
    let v = |i: usize| atoi(args.argv(i));
    DbWeaponStats {
        hit_regions: [v(1), v(2), v(3), v(4)],
        weapons: (0..WEAPON_STATS_INFO.len())
            .map(|w| (w, v(w * 3 + 5), v(w * 3 + 6), v(w * 3 + 7)))
            .filter(|&(_, s, h, k)| s != 0 || h != 0 || k != 0)
            .collect(),
    }
}

/// One `immaplist` map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapVoteEntry {
    /// BSP name.
    pub bsp: String,
    /// Server map id for `mapvote`.
    pub id: i32,
    /// Maps since last played (`0` = never).
    pub last_played: i32,
    /// Times played.
    pub times_played: i32,
}

/// `CG_parseMapVoteListInfo`: `immaplist <multi> (<bsp> <id> <last> <times> [<bias>])*`.
#[must_use]
pub fn parse_immaplist(args: &CmdArgs, rating: bool) -> (bool, Vec<MapVoteEntry>) {
    let per = if rating { 5 } else { 4 };
    let n = args.argc().saturating_sub(2) / per;
    let maps = (0..n)
        .map(|i| MapVoteEntry {
            bsp: args.argv(i * per + 2).to_owned(),
            id: atoi(args.argv(i * per + 3)),
            last_played: atoi(args.argv(i * per + 4)),
            times_played: atoi(args.argv(i * per + 5)),
        })
        .collect();
    (atoi(args.argv(1)) != 0, maps)
}

/// `CG_parseMapVoteTally`: `imvotetally <voters> <players> <minage> <votes per map...>`.
#[must_use]
pub fn parse_imvotetally(args: &CmdArgs) -> (i32, i32, Vec<i32>) {
    let votes = (4..args.argc()).map(|i| atoi(args.argv(i))).collect();
    (atoi(args.argv(1)), atoi(args.argv(2)), votes)
}

/// `CG_MapVote_VoteSend_KeyDown`: `mapvote <id>` or, in multi-vote mode, three ids (`-1` pad).
#[must_use]
pub fn mapvote_command(multi: bool, picks: &[i32]) -> Option<String> {
    let first = *picks.first()?;
    if !multi {
        return Some(format!("mapvote {first}"));
    }
    let ids: Vec<String> = (0..3)
        .map(|i| picks.get(i).copied().unwrap_or(-1).to_string())
        .collect();
    Some(format!("mapvote {}", ids.join(" ")))
}

/// `COM_Parse`-style tokens of a `.campaign` script: quoted strings, `{` / `}`, bare words,
/// with `//` and `/* */` comments skipped.
fn script_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {}
            '/' if chars.peek() == Some(&'/') => {
                chars.by_ref().find(|&c| c == '\n');
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = '\0';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    prev = c;
                }
            }
            '"' => out.push(chars.by_ref().take_while(|&c| c != '"').collect()),
            '{' | '}' => out.push(c.to_string()),
            c => {
                let mut word = c.to_string();
                while let Some(&n) = chars.peek() {
                    if n.is_whitespace() || matches!(n, '"' | '{' | '}') {
                        break;
                    }
                    word.push(n);
                    chars.next();
                }
                out.push(word);
            }
        }
    }
    out
}

/// One `.campaign` entry (`cg_campaignInfo_t`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CampaignDef {
    /// `name`.
    pub name: String,
    /// `maps` (`;`-separated BSP names, at most [`MAX_MAPS_PER_CAMPAIGN`]).
    pub maps: Vec<String>,
}

/// `CG_FindCampaignInFile`: the block of `text` whose `shortname` is `shortname`.
#[must_use]
pub fn parse_campaign(text: &str, shortname: &str) -> Option<CampaignDef> {
    let tokens = script_tokens(text);
    let mut iter = tokens.iter().map(String::as_str);
    let mut def = CampaignDef::default();
    let mut found = false;
    while let Some(tok) = iter.next() {
        match tok.to_ascii_lowercase().as_str() {
            "}" => {
                if found {
                    return Some(def);
                }
                def = CampaignDef::default();
            }
            "shortname" => found |= iter.next()?.eq_ignore_ascii_case(shortname),
            "name" => iter.next()?.clone_into(&mut def.name),
            "maps" => {
                def.maps = iter
                    .next()?
                    .split(';')
                    .filter(|m| !m.is_empty())
                    .take(MAX_MAPS_PER_CAMPAIGN)
                    .map(str::to_owned)
                    .collect();
            }
            "maptc" => {
                iter.next()?;
                iter.next()?;
            }
            "description" | "next" | "image" => {
                iter.next()?;
            }
            _ => {}
        }
    }
    None
}

/// A located campaign: its name and `(bsp, .arena longname)` per map.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CampaignInfo {
    /// `g_currentCampaign` it was located for.
    pub shortname: String,
    /// Campaign `name`.
    pub name: String,
    /// `(bsp, longname)` per map (`longname` falls back to the BSP name).
    pub maps: Vec<(String, String)>,
}

/// A script file as text; stock `.arena` files carry stray Latin-1 bytes (`oasis.arena`), so
/// invalid UTF-8 is replaced rather than rejected.
fn read_script(vfs: &Vfs, path: &str) -> Option<String> {
    vfs.read_bytes(path)
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// `CG_LocateCampaign`: the `scripts/*.campaign` entry named `shortname`, with each map's
/// `scripts/<map>.arena` long name.
#[must_use]
pub fn locate_campaign(vfs: &Vfs, shortname: &str) -> Option<CampaignInfo> {
    let def = vfs
        .list_files("scripts", Some("campaign"))
        .ok()?
        .iter()
        .filter_map(|path| read_script(vfs, path))
        .find_map(|text| parse_campaign(&text, shortname))?;
    let maps = def
        .maps
        .into_iter()
        .map(|bsp| {
            let longname = read_script(vfs, &format!("scripts/{bsp}.arena"))
                .and_then(|text| crate::bridge::lifecycle::parse_arena(&text, &bsp))
                .map(|(longname, _)| longname)
                .filter(|l| !l.trim().is_empty())
                .unwrap_or_else(|| bsp.clone());
            (bsp, longname)
        })
        .collect();
    Some(CampaignInfo {
        shortname: shortname.to_owned(),
        name: def.name,
        maps,
    })
}

/// `CG_Debriefing_WinStringForTeam`.
#[must_use]
pub const fn win_string(team: Option<CgTeam>) -> &'static str {
    match team {
        Some(CgTeam::Allies) => "ALLIES WIN!",
        Some(CgTeam::Axis) => "AXIS WIN!",
        _ => "IT'S A TIE!",
    }
}

/// `CG_Debriefing_Maps_Draw` rows: `(longname, result)` per campaign map, the result only for
/// maps up to `g_currentCampaignMap`.
#[must_use]
pub fn campaign_map_rows(
    campaign: &CampaignInfo,
    current_map: i32,
    state: &CGameState,
) -> Vec<(String, Option<&'static str>)> {
    campaign
        .maps
        .iter()
        .enumerate()
        .map(|(i, (_, longname))| {
            let played = i32::try_from(i).is_ok_and(|i| i <= current_map);
            let result = played.then(|| win_string(state.objective_cs.campaign_map_winner(i)));
            (longname.clone(), result)
        })
        .collect()
}

/// `CG_TeamDebriefing_CalcXP` over every map (`tdbSelectedMap == 0`): per-skill team XP plus
/// the total, from `CS_AXIS_MAPS_XP` / `CS_ALLIED_MAPS_XP` (campaigns sum their maps, other
/// gametypes use map `0`).
#[must_use]
pub fn team_skill_xp(state: &CGameState, team: CgTeam, gametype: i32) -> [i32; SK_NUM_SKILLS + 1] {
    let cs = &state.objective_cs;
    let per_skill = if gametype == GT_WOLF_CAMPAIGN {
        cs.team_campaign_xp(team)
    } else if team == CgTeam::Allies {
        cs.allied_maps_xp[0]
    } else {
        cs.axis_maps_xp[0]
    };
    let mut out = [0; SK_NUM_SKILLS + 1];
    out[..SK_NUM_SKILLS].copy_from_slice(&per_skill);
    out[SK_NUM_SKILLS] = per_skill.iter().fold(0_i32, |a, &b| a.saturating_add(b));
    out
}

/// One skill's XP bar: points, the next level's threshold (`None` at the top level or when
/// the server disables it) and the fill fraction within the current level.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkillXpBar {
    /// Skill points.
    pub xp: i32,
    /// XP needed for the next level.
    pub next: Option<i32>,
    /// Bar fill (`0..=1`).
    pub fraction: f32,
}

/// XP bar of a skill at `level` with `xp` points against `CS_UPGRADERANGE` thresholds
/// (`skillLevels[level + 1]`, stock `20/50/90/140` when the server sent none).
#[must_use]
pub fn skill_xp_bar(
    skill: usize,
    level: u8,
    xp: i32,
    table: Option<&SkillLevelTable>,
) -> SkillXpBar {
    let thresholds = table
        .and_then(|t| t.get(skill))
        .copied()
        .unwrap_or(SKILL_XP_THRESHOLDS);
    let level = usize::from(level.min(4));
    let prev = level.checked_sub(1).map_or(0, |l| thresholds[l].max(0));
    let next = thresholds.get(level).copied().filter(|&n| n > 0);
    let fraction = match next {
        Some(n) if n > prev => ((xp - prev) as f32 / (n - prev) as f32).clamp(0.0, 1.0),
        Some(_) => 0.0,
        None => 1.0,
    };
    SkillXpBar { xp, next, fraction }
}

/// Map vote state.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MapVoteState {
    /// Multi-vote (up to three picks).
    pub multi: bool,
    /// Candidate maps.
    pub maps: Vec<MapVoteEntry>,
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
        let (endgame, serverinfo, wolfinfo, key, start_skills, campaign) = (
            std::mem::take(&mut self.endgame),
            std::mem::take(&mut self.serverinfo),
            std::mem::take(&mut self.wolfinfo),
            self.gamestate_key,
            self.map_start_skills,
            self.campaign.take(),
        );
        *self = Self {
            endgame,
            serverinfo,
            wolfinfo,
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

    fn serverinfo_i32(&self, key: &str) -> i32 {
        InfoString::parse(&self.serverinfo).get(key).map_or(0, atoi)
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
        } else if mapvote && !self.got_history {
            "immaphistory".to_owned()
        } else if mapvote && !self.got_tally {
            "imvotetally".to_owned()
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
        }
    }

    /// Applies one server command.
    pub fn apply_server_command(&mut self, args: &CmdArgs) {
        match args.argv(0) {
            "cs" => match args.argv(1).parse::<u16>() {
                Ok(CS_ENDGAME_STATS) => self.endgame = args.args_from(2),
                Ok(CS_SERVERINFO) => self.serverinfo = args.args_from(2),
                Ok(CS_WOLFINFO) => self.wolfinfo = args.args_from(2),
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
                let rating = self.serverinfo_i32("g_skillRating") > 0;
                let (multi, maps) = parse_immaplist(args, rating);
                self.map_vote.multi = multi;
                self.map_vote.votes = vec![0; maps.len()];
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
            "immaphistory" => self.got_history = true,
            "imvotetally" => {
                let (voters, players, votes) = parse_imvotetally(args);
                self.map_vote.voters = (voters, players);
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
        }
    }
    db.legacy_stats = state.game_profile.is_legacy();
    for UiServerCommand(text) in reader.read() {
        db.apply_server_command(&CmdArgs::tokenize(text));
    }

    let intermission =
        session.is_connected() && state.match_info.game_state == GameStateKind::Intermission;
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

/// Compact icon-oriented reopen hint while a closed debriefing can be reopened (#322).
fn render_reopen_hint(ctx: &egui::Context) {
    egui::Area::new(egui::Id::new("etgold_debriefing_reopen"))
        .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 48.0))
        .interactable(false)
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(egui::Color32::from_black_alpha(165))
                .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
                .inner_margin(egui::Margin::symmetric(10, 4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("INTERMISSION")
                                .size(12.0)
                                .strong()
                                .color(egui_colors::ACCENT_GOLD),
                        );
                        ui.separator();
                        crate::ui::input_hints::render_input_hint_row(
                            ui,
                            &[("TAB", "Debriefing"), ("L", "Limbo")],
                            12.0,
                        );
                    });
                });
        });
}

/// Intermission chat log + input (`say` / `say_team` / `say_buddy`).
fn chat_panel(ui: &mut egui::Ui, db: &mut DebriefingState, chat_out: &mut Vec<ChatSubmitEvent>) {
    ui.set_width(ui.available_width());
    egui::ScrollArea::vertical()
        .id_salt("db_chat")
        .max_height(110.0)
        .stick_to_bottom(true)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if db.chat.is_empty() {
                ui.label(egui::RichText::new("No messages yet.").color(egui_colors::TEXT_MUTED));
            }
            for (_, line) in &db.chat {
                label_quake_colored(ui, line);
            }
        });
    ui.horizontal(|ui| {
        for channel in [
            ChatChannel::Global,
            ChatChannel::Team,
            ChatChannel::Fireteam,
        ] {
            ui.selectable_value(&mut db.chat_channel, channel, channel.label());
        }
        let edit = ui.add(
            egui::TextEdit::singleline(&mut db.chat_draft)
                .char_limit(crate::ui::chat::MAX_CHAT_INPUT_CHARS)
                .desired_width((ui.available_width() - 70.0).max(80.0))
                .hint_text("Chat..."),
        );
        let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if (et_primary_button(ui, "SEND", egui::vec2(60.0, 20.0)).clicked() || enter)
            && let Some(event) = take_debrief_chat(db)
        {
            chat_out.push(event);
            if enter {
                edit.request_focus();
            }
        }
    });
}

/// The chat event for the debriefing's draft (cleared), if it holds text.
fn take_debrief_chat(db: &mut DebriefingState) -> Option<ChatSubmitEvent> {
    let text = std::mem::take(&mut db.chat_draft);
    let text = text.trim();
    (!text.is_empty()).then(|| ChatSubmitEvent {
        channel: db.chat_channel,
        text: text.to_owned(),
    })
}

/// Allocates a fixed-width, horizontally clipped table cell so debriefing tables fill 100% of
/// their parent subwindow without overflowing into neighbouring columns.
fn fixed_cell(ui: &mut egui::Ui, width: f32, height: f32, add: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, height),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            let rect = ui.max_rect();
            ui.set_max_width(width);
            let mut clip = ui.clip_rect();
            clip.max.x = clip.max.x.min(rect.left() + width);
            ui.set_clip_rect(clip);
            add(ui);
        },
    );
}

/// `CG_Debriefing_PlayerSkills_Draw`: the selected player's 7 skills with stock W:ET medal
/// icons (`gfx/limbo/medals00..06`), level stars (levels the server's `CS_UPGRADERANGE` disables
/// are dimmed red), XP progress bars, and, for the local player, the levels gained this map.
fn skills_panel(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &DebriefingState,
    icons: &DebriefIcons,
) {
    let avail_w = ui.available_width().max(260.0);
    ui.set_width(avail_w);
    let Some(p) = state.players.get(&db.selected_client) else {
        return;
    };
    let promoted = (p.client_num == state.local_client_num)
        .then_some(db.map_start_skills)
        .flatten();
    let points = db.skill_points.get(&p.client_num);
    const COL_SPACING_X: f32 = 6.0;
    const MEDAL_W: f32 = 18.0;
    const NAME_W: f32 = 104.0;
    const STARS_W: f32 = 52.0;
    const LVL_W: f32 = 76.0;
    let bar_w = (avail_w - (MEDAL_W + NAME_W + STARS_W + LVL_W) - COL_SPACING_X * 4.0 - 4.0)
        .max(84.0);
    egui::Grid::new("db_skills_grid")
        .num_columns(5)
        .min_col_width(16.0)
        .spacing([COL_SPACING_X, 3.0])
        .show(ui, |ui| {
            for (i, name) in SKILL_NAMES.iter().enumerate() {
                let level = p.skill_levels.get(i).copied().unwrap_or(0);
                fixed_cell(ui, MEDAL_W, 16.0, |ui| {
                    if let Some(medal) = icons.medal(i) {
                        let _ = draw_icon(ui, medal, egui::vec2(16.0, 16.0));
                    } else {
                        ui.label(
                            egui::RichText::new(SKILL_SHORT[i])
                                .size(10.0)
                                .monospace()
                                .color(egui_colors::ACCENT_GOLD),
                        );
                    }
                });
                fixed_cell(ui, NAME_W, 16.0, |ui| {
                    ui.label(
                        egui::RichText::new(*name)
                            .size(11.0)
                            .color(egui_colors::TEXT_PARCHMENT),
                    );
                });
                fixed_cell(ui, STARS_W, 16.0, |ui| {
                    ui.spacing_mut().item_spacing.x = 1.0;
                    for star in 1..=4u8 {
                        let disabled = state
                            .skill_levels
                            .as_ref()
                            .is_some_and(|t| t[i][usize::from(star - 1)] < 0);
                        let color = if disabled {
                            egui::Color32::from_rgba_unmultiplied(255, 0, 0, 60)
                        } else if level >= star {
                            egui_colors::ACCENT_GOLD
                        } else {
                            egui_colors::TEXT_MUTED.gamma_multiply(0.4)
                        };
                        ui.label(egui::RichText::new("★").size(12.0).color(color));
                    }
                });
                skill_xp_cell(ui, i, level, points, state.skill_levels.as_ref(), bar_w);
                let gained = promoted.map_or(0, |start| level.saturating_sub(start[i]));
                fixed_cell(ui, LVL_W, 16.0, |ui| {
                    ui.label(if gained > 0 {
                        egui::RichText::new(format!("PROMOTED +{gained}"))
                            .size(10.5)
                            .strong()
                            .color(egui_colors::ACCENT_GOLD)
                    } else {
                        egui::RichText::new(format!("Lvl {level}"))
                            .size(10.5)
                            .color(egui_colors::TEXT_MUTED)
                    });
                });
                ui.end_row();
            }
        });
}

/// One skill's XP bar (`skillpoints` towards the next level), or a dash before `gstats`.
fn skill_xp_cell(
    ui: &mut egui::Ui,
    skill: usize,
    level: u8,
    points: Option<&[i32; SK_NUM_SKILLS]>,
    table: Option<&SkillLevelTable>,
    bar_w: f32,
) {
    let Some(&xp) = points.and_then(|p| p.get(skill)) else {
        fixed_cell(ui, bar_w, 14.0, |ui| {
            ui.label(
                egui::RichText::new("-")
                    .size(10.5)
                    .color(egui_colors::TEXT_MUTED),
            );
        });
        return;
    };
    let bar = skill_xp_bar(skill, level, xp, table);
    let text = match bar.next {
        Some(next) => format!("{}/{next} XP", bar.xp),
        None => format!("{} XP", bar.xp),
    };
    ui.allocate_ui(egui::vec2(bar_w, 13.0), |ui| {
        et_progress_bar(ui, bar.fraction, 13.0, egui::RichText::new(text).size(10.0));
    });
}

/// `CG_Debriefing_TeamSkillXP_Draw`: per-skill XP of both teams (winner first) with faction
/// flags and the total.
fn team_xp_panel(ui: &mut egui::Ui, state: &CGameState, icons: &DebriefIcons) {
    let avail_w = ui.available_width().max(260.0);
    ui.set_width(avail_w);
    let gametype = state.match_info.gametype;
    let winner = state.match_info.winner;
    let order = if winner == Some(CgTeam::Allies) {
        [CgTeam::Allies, CgTeam::Axis]
    } else {
        [CgTeam::Axis, CgTeam::Allies]
    };
    const COL_SPACING_X: f32 = 4.0;
    const TEAM_W: f32 = 76.0;
    const TOTAL_W: f32 = 44.0;
    let skill_w = ((avail_w - TEAM_W - TOTAL_W - COL_SPACING_X * 8.0 - 4.0) / 7.0).max(24.0);
    egui::Grid::new("db_team_xp_grid")
        .num_columns(9)
        .striped(true)
        .min_col_width(20.0)
        .spacing([COL_SPACING_X, 3.0])
        .show(ui, |ui| {
            fixed_cell(ui, TEAM_W, 14.0, |ui| {
                ui.label(
                    egui::RichText::new("TEAM")
                        .size(10.5)
                        .strong()
                        .color(egui_colors::TEXT_MUTED),
                );
            });
            for h in SKILL_SHORT {
                fixed_cell(ui, skill_w, 14.0, |ui| {
                    ui.label(
                        egui::RichText::new(h)
                            .size(10.5)
                            .strong()
                            .color(egui_colors::TEXT_MUTED),
                    );
                });
            }
            fixed_cell(ui, TOTAL_W, 14.0, |ui| {
                ui.label(
                    egui::RichText::new("TOTAL")
                        .size(10.5)
                        .strong()
                        .color(egui_colors::TEXT_MUTED),
                );
            });
            ui.end_row();
            for team in order {
                let (name, color) = team_label(team);
                let is_winner = winner == Some(team);
                let size = if is_winner { 11.5 } else { 11.0 };
                fixed_cell(ui, TEAM_W, 16.0, |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if let Some(flag) = icons.flag(team) {
                        let _ = draw_icon(ui, flag, egui::vec2(20.0, 11.0));
                    }
                    ui.label(
                        egui::RichText::new(name.to_ascii_uppercase())
                            .size(size)
                            .strong()
                            .color(color),
                    );
                });
                for (col_idx, xp) in team_skill_xp(state, team, gametype).into_iter().enumerate() {
                    let col_w = if col_idx == SK_NUM_SKILLS {
                        TOTAL_W
                    } else {
                        skill_w
                    };
                    fixed_cell(ui, col_w, 16.0, |ui| {
                        let rt = egui::RichText::new(xp.to_string()).monospace().size(size);
                        ui.label(if col_idx == SK_NUM_SKILLS && is_winner {
                            rt.strong().color(egui_colors::ACCENT_GOLD)
                        } else if col_idx == SK_NUM_SKILLS {
                            rt.strong().color(egui_colors::TEXT_PARCHMENT)
                        } else {
                            rt
                        });
                    });
                }
                ui.end_row();
            }
        });
}

/// `CG_Debriefing_Maps_Draw`: the campaign's maps with each played map's faction flag & result.
fn campaign_panel(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &DebriefingState,
    icons: &DebriefIcons,
) {
    let avail_w = ui.available_width().max(240.0);
    ui.set_width(avail_w);
    let Some(campaign) = &db.campaign else {
        return;
    };
    let (_, current) = db.campaign_progress();
    ui.label(
        egui::RichText::new(campaign.name.to_ascii_uppercase())
            .size(11.5)
            .strong()
            .color(egui_colors::ACCENT_GOLD),
    );
    ui.add_space(2.0);
    const COL_SPACING_X: f32 = 6.0;
    const IDX_W: f32 = 28.0;
    const RES_W: f32 = 104.0;
    let map_w = (avail_w - IDX_W - RES_W - COL_SPACING_X * 2.0 - 4.0).max(80.0);
    egui::Grid::new("db_campaign_grid")
        .num_columns(3)
        .striped(true)
        .min_col_width(24.0)
        .spacing([COL_SPACING_X, 2.0])
        .show(ui, |ui| {
            for (i, (name, result)) in campaign_map_rows(campaign, current, state)
                .into_iter()
                .enumerate()
            {
                let is_current = i32::try_from(i).is_ok_and(|i| i == current);
                let map_winner = state.objective_cs.campaign_map_winner(i);
                let marker = if is_current { "▶" } else { " " };
                fixed_cell(ui, IDX_W, 16.0, |ui| {
                    ui.label(
                        egui::RichText::new(format!("{marker} {}", i + 1))
                            .size(11.0)
                            .monospace()
                            .color(if is_current {
                                egui_colors::ACCENT_GOLD
                            } else {
                                egui_colors::TEXT_MUTED
                            }),
                    );
                });
                fixed_cell(ui, map_w, 16.0, |ui| {
                    label_quake_colored(ui, &name);
                });
                fixed_cell(ui, RES_W, 16.0, |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if let Some(winner_team) = map_winner
                        && let Some(flag) = icons.flag(winner_team)
                    {
                        let _ = draw_icon(ui, flag, egui::vec2(20.0, 11.0));
                    }
                    let color = match map_winner {
                        Some(t) => team_label(t).1,
                        None if is_current => egui_colors::ACCENT_GOLD,
                        None => egui_colors::TEXT_MUTED,
                    };
                    ui.label(
                        egui::RichText::new(result.unwrap_or("UPCOMING"))
                            .size(10.5)
                            .strong()
                            .color(color),
                    );
                });
                ui.end_row();
            }
        });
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

fn team_label(team: CgTeam) -> (&'static str, egui::Color32) {
    (
        team.display_name(),
        crate::ui::command_map::team_color(team),
    )
}

/// Formats an `impt` play duration in milliseconds (`client->sess.time_played`) as `MM:SS`.
fn fmt_time(ms: i32) -> String {
    let secs = ms.max(0) / 1000;
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// Human-readable W:ET gametype label for the debriefing banner (`cg_debriefing.c`).
#[must_use]
pub fn gametype_label(gametype: i32) -> &'static str {
    match gametype {
        2 => "OBJECTIVE",
        3 => "STOPWATCH",
        GT_WOLF_CAMPAIGN => "CAMPAIGN",
        GT_WOLF_LMS => "LAST MAN STANDING",
        GT_WOLF_MAPVOTE => "MAP VOTING",
        _ => "MATCH",
    }
}

/// Local player's personal round outcome badge (`VICTORY` / `DEFEAT`) when playing on Axis/Allies.
#[must_use]
pub fn local_round_outcome(
    winner: Option<CgTeam>,
    local_team: Option<CgTeam>,
) -> Option<(&'static str, egui::Color32)> {
    let winner = winner.filter(|t| matches!(t, CgTeam::Axis | CgTeam::Allies))?;
    let local = local_team.filter(|t| matches!(t, CgTeam::Axis | CgTeam::Allies))?;
    if winner == local {
        Some(("VICTORY", egui_colors::ACCENT_COMPATIBLE))
    } else {
        Some(("DEFEAT", egui_colors::ACCENT_CRIMSON))
    }
}

/// Stock W:ET VFS textures registered with egui for the debriefing screen (#317).
#[derive(Debug, Clone, Copy, Default)]
struct DebriefIcons {
    axis_win_flag: Option<(egui::TextureId, egui::Vec2)>,
    allies_win_flag: Option<(egui::TextureId, egui::Vec2)>,
    axis_flag: Option<(egui::TextureId, egui::Vec2)>,
    allies_flag: Option<(egui::TextureId, egui::Vec2)>,
    text_axis: Option<(egui::TextureId, egui::Vec2)>,
    text_allies: Option<(egui::TextureId, egui::Vec2)>,
    text_win: Option<(egui::TextureId, egui::Vec2)>,
    classes: [Option<(egui::TextureId, egui::Vec2)>; 5],
    ranks: [Option<(egui::TextureId, egui::Vec2)>; 10],
    medals: [Option<(egui::TextureId, egui::Vec2)>; SK_NUM_SKILLS],
}

impl DebriefIcons {
    fn register(contexts: &mut EguiContexts, ui_images: &UiVfsImages) -> Self {
        let mut out = Self::default();
        if ui_images.is_empty() {
            return out;
        }
        out.axis_win_flag =
            team_win_flag_path(Team::Axis).and_then(|p| egui_texture(contexts, ui_images, p));
        out.allies_win_flag =
            team_win_flag_path(Team::Allies).and_then(|p| egui_texture(contexts, ui_images, p));
        out.axis_flag =
            team_flag_path(Team::Axis).and_then(|p| egui_texture(contexts, ui_images, p));
        out.allies_flag =
            team_flag_path(Team::Allies).and_then(|p| egui_texture(contexts, ui_images, p));
        out.text_axis =
            team_win_text_path(Team::Axis).and_then(|p| egui_texture(contexts, ui_images, p));
        out.text_allies =
            team_win_text_path(Team::Allies).and_then(|p| egui_texture(contexts, ui_images, p));
        out.text_win = egui_texture(contexts, ui_images, "ui/assets/portraits/text_win");
        for (slot, class) in out.classes.iter_mut().zip(PlayerClass::ALL) {
            *slot = egui_texture(contexts, ui_images, class_icon_path(class));
        }
        for (idx, slot) in out.ranks.iter_mut().enumerate() {
            let rank = (idx + 1) as u8;
            *slot = rank_icon_path(rank).and_then(|p| egui_texture(contexts, ui_images, &p));
        }
        for (idx, slot) in out.medals.iter_mut().enumerate() {
            *slot = skill_medal_path(idx).and_then(|p| egui_texture(contexts, ui_images, p));
        }
        out
    }

    fn win_flag(&self, team: CgTeam) -> Option<(egui::TextureId, egui::Vec2)> {
        match team {
            CgTeam::Axis => self.axis_win_flag.or(self.axis_flag),
            CgTeam::Allies => self.allies_win_flag.or(self.allies_flag),
            _ => None,
        }
    }

    fn flag(&self, team: CgTeam) -> Option<(egui::TextureId, egui::Vec2)> {
        match team {
            CgTeam::Axis => self.axis_flag,
            CgTeam::Allies => self.allies_flag,
            _ => None,
        }
    }

    fn win_text(&self, team: CgTeam) -> Option<(egui::TextureId, egui::Vec2)> {
        match team {
            CgTeam::Axis => self.text_axis,
            CgTeam::Allies => self.text_allies,
            _ => None,
        }
    }

    fn class(&self, class: PlayerClass) -> Option<(egui::TextureId, egui::Vec2)> {
        let idx = PlayerClass::ALL.iter().position(|c| *c == class)?;
        self.classes[idx]
    }

    fn rank(&self, rank: u8) -> Option<(egui::TextureId, egui::Vec2)> {
        let idx = usize::from(rank.checked_sub(1)?);
        self.ranks.get(idx).copied().flatten()
    }

    fn medal(&self, skill: usize) -> Option<(egui::TextureId, egui::Vec2)> {
        self.medals.get(skill).copied().flatten()
    }
}

fn draw_icon(
    ui: &mut egui::Ui,
    (id, natural): (egui::TextureId, egui::Vec2),
    max_box: egui::Vec2,
) -> egui::Response {
    let size = if natural.x > 0.0 && natural.y > 0.0 {
        let scale = (max_box.x / natural.x).min(max_box.y / natural.y);
        egui::vec2((natural.x * scale).max(1.0), (natural.y * scale).max(1.0))
    } else {
        max_box
    };
    ui.add(egui::Image::new(egui::load::SizedTexture::new(id, size)))
}

/// Draws the debriefing window at intermission (`cg_debriefing.c` layout & stock W:ET banners).
#[allow(clippy::too_many_arguments)]
pub fn render_debriefing_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    session: Res<ClientGameSession>,
    ui_images: Option<Res<UiVfsImages>>,
    mut db: ResMut<DebriefingState>,
    mut forward: MessageWriter<ForwardToServerCommand>,
    mut chat_writer: MessageWriter<ChatSubmitEvent>,
    mut cached_icons: Local<Option<DebriefIcons>>,
) {
    if ui_images.as_ref().is_some_and(|u| u.is_changed()) {
        *cached_icons = None;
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
    let icons = *cached_icons.get_or_insert_with(|| {
        ui_images
            .as_deref()
            .map(|imgs| DebriefIcons::register(&mut contexts, imgs))
            .unwrap_or_default()
    });
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let mut chat_out: Vec<ChatSubmitEvent> = Vec::new();
    let state = &session.cgame.state;
    let viewport = ctx.content_rect().size();
    let win_w = (viewport.x - 32.0).clamp(720.0, 1180.0);
    let win_h = (viewport.y - 40.0).clamp(480.0, 760.0);
    let mut sends: Vec<String> = Vec::new();
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let db = &mut *db;
    let title = if state.match_info.map_name.trim().is_empty() {
        "DEBRIEFING".to_owned()
    } else {
        format!(
            "DEBRIEFING — {} ({})",
            state.match_info.map_name.trim().to_ascii_uppercase(),
            gametype_label(state.match_info.gametype)
        )
    };
    egui::Window::new("DEBRIEFING")
        .id(egui::Id::new("etgold_debriefing"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .default_size([win_w, win_h])
        .min_width(win_w)
        .max_size([win_w, win_h])
        .show(ctx, |ui| {
            et_titlebar(ui, &title, |ui| {
                if et_close_x_button(ui).clicked() {
                    close = true;
                }
            });
            ui.add_space(6.0);
            // Stock W:ET Victory Banner: team flag portrait, victory title & READY button.
            render_victory_banner(ui, state, db, &icons, &mut sends);
            ui.add_space(6.0);

            let body_w = ui.available_width().max(640.0);
            const COL_GAP: f32 = 8.0;
            let left_w = ((body_w - COL_GAP) * 0.54).floor();
            let right_w = (body_w - COL_GAP - left_w).max(260.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = COL_GAP;
                ui.allocate_ui_with_layout(
                    egui::vec2(left_w, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        let rect = ui.max_rect();
                        ui.set_width(left_w);
                        ui.set_max_width(left_w);
                        let mut clip = ui.clip_rect();
                        clip.max.x = clip.max.x.min(rect.left() + left_w + 1.0);
                        ui.set_clip_rect(clip);
                        et_subwindow(ui, "PLAYERS", |ui| {
                            player_list(ui, state, db, &icons, &mut sends);
                        });
                        ui.add_space(6.0);
                        et_subwindow(ui, "SKILLS & MEDALS", |ui| {
                            skills_panel(ui, state, db, &icons);
                        });
                    },
                );
                ui.allocate_ui_with_layout(
                    egui::vec2(right_w, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        let rect = ui.max_rect();
                        ui.set_width(right_w);
                        ui.set_max_width(right_w);
                        let mut clip = ui.clip_rect();
                        clip.max.x = clip.max.x.min(rect.left() + right_w + 1.0);
                        ui.set_clip_rect(clip);
                        if db.campaign.is_some() {
                            et_subwindow(ui, "CAMPAIGN PROGRESS", |ui| {
                                campaign_panel(ui, state, db, &icons);
                            });
                            ui.add_space(6.0);
                        }
                        if state.match_info.gametype != GT_WOLF_LMS {
                            et_subwindow(ui, "TEAM SKILL XP", |ui| {
                                team_xp_panel(ui, state, &icons);
                            });
                            ui.add_space(6.0);
                        }
                        et_subwindow(ui, "MATCH AWARDS", |ui| {
                            awards_panel(ui, state, db, &icons);
                        });
                        if !db.map_vote.maps.is_empty() {
                            ui.add_space(6.0);
                            let mv_title = format!(
                                "MAP VOTE ({}/{} VOTED){}",
                                db.map_vote.voters.0,
                                db.map_vote.voters.1,
                                if db.map_vote.multi {
                                    " - PICK UP TO 3"
                                } else {
                                    ""
                                }
                            );
                            et_subwindow(ui, &mv_title, |ui| {
                                map_vote_panel(ui, db, &mut sends);
                            });
                        }
                    },
                );
            });
            ui.add_space(6.0);
            et_subwindow(ui, "INTERMISSION CHAT", |ui| {
                chat_panel(ui, db, &mut chat_out);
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

/// Stock W:ET intermission victory header banner (`axis_win_flag` / `allies_win_flag`,
/// `text_axis` / `text_allies` + `text_win`, campaign progress, and `READY` action).
fn render_victory_banner(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &mut DebriefingState,
    icons: &DebriefIcons,
    sends: &mut Vec<String>,
) {
    let winner = state.match_info.winner;
    let accent = winner
        .filter(|t| matches!(t, CgTeam::Axis | CgTeam::Allies))
        .map_or(egui_colors::ACCENT_GOLD, |t| team_label(t).1);
    let local_team = state.local_player().map(|p| p.team);
    egui::Frame::new()
        .fill(egui_colors::ET_HEADER_OLIVE)
        .stroke(egui::Stroke::new(1.5, accent))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                if let Some(win_team) = winner
                    && let Some(flag_tex) = icons.win_flag(win_team)
                {
                    egui::Frame::new()
                        .fill(egui_colors::BG_DARK)
                        .stroke(egui::Stroke::new(1.0, accent))
                        .corner_radius(egui::CornerRadius::ZERO)
                        .inner_margin(egui::Margin::same(2))
                        .show(ui, |ui| {
                            let _ = draw_icon(ui, flag_tex, egui::vec2(84.0, 52.0));
                        });
                    ui.add_space(6.0);
                }

                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.horizontal(|ui| {
                        let used_stock_wordmark = winner.is_some_and(|t| {
                            if let (Some(team_tex), Some(win_tex)) =
                                (icons.win_text(t), icons.text_win)
                            {
                                let _ = draw_icon(ui, team_tex, egui::vec2(96.0, 26.0));
                                let _ = draw_icon(ui, win_tex, egui::vec2(64.0, 26.0));
                                true
                            } else {
                                false
                            }
                        });
                        if !used_stock_wordmark {
                            let headline = match winner {
                                Some(t @ (CgTeam::Axis | CgTeam::Allies)) => {
                                    format!("{} WIN!", t.display_name().to_ascii_uppercase())
                                }
                                _ => "ROUND OVER".to_owned(),
                            };
                            ui.label(
                                egui::RichText::new(headline)
                                    .strong()
                                    .size(22.0)
                                    .color(accent),
                            );
                        }
                        if let Some((badge, badge_color)) =
                            local_round_outcome(winner, local_team)
                        {
                            ui.add_space(6.0);
                            egui::Frame::new()
                                .fill(egui_colors::BG_DARK)
                                .stroke(egui::Stroke::new(1.0, badge_color))
                                .corner_radius(egui::CornerRadius::ZERO)
                                .inner_margin(egui::Margin::symmetric(6, 2))
                                .show(ui, |ui| {
                                    ui.label(
                                        egui::RichText::new(badge)
                                            .strong()
                                            .size(11.0)
                                            .color(badge_color),
                                    );
                                });
                        }
                    });
                    if state.match_info.gametype == GT_WOLF_CAMPAIGN {
                        let (shortname, map) = db.campaign_progress();
                        let name = db
                            .campaign
                            .as_ref()
                            .map_or(shortname.as_str(), |c| c.name.as_str());
                        let total = db.campaign.as_ref().map_or(0, |c| c.maps.len());
                        let map_num = map + 1;
                        let summary = if name.is_empty() {
                            format!("CAMPAIGN — MAP {map_num}")
                        } else if total > 0 {
                            format!(
                                "CAMPAIGN: {} — MAP {map_num}/{total}",
                                name.to_ascii_uppercase()
                            )
                        } else {
                            format!("CAMPAIGN: {} — MAP {map_num}", name.to_ascii_uppercase())
                        };
                        ui.label(
                            egui::RichText::new(summary)
                                .size(11.0)
                                .color(egui_colors::TEXT_PARCHMENT),
                        );
                    } else if !state.match_info.map_name.trim().is_empty() {
                        ui.label(
                            egui::RichText::new(format!(
                                "MAP: {}  •  {}",
                                state.match_info.map_name.trim().to_ascii_uppercase(),
                                gametype_label(state.match_info.gametype)
                            ))
                            .size(11.0)
                            .color(egui_colors::TEXT_MUTED),
                        );
                    }
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let ready_label = if db.ready_sent {
                        "READY ✔"
                    } else {
                        "NEXT MAP / READY"
                    };
                    if et_primary_button(ui, ready_label, egui::vec2(132.0, 28.0)).clicked() {
                        db.ready_sent = true;
                        sends.push("imready".to_owned());
                    }
                });
            });
        });
}

fn player_list(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &mut DebriefingState,
    icons: &DebriefIcons,
    sends: &mut Vec<String>,
) {
    let avail_w = ui.available_width().max(260.0);
    ui.set_width(avail_w);
    let mut players: Vec<_> = state
        .players
        .values()
        .filter(|p| matches!(p.team, CgTeam::Axis | CgTeam::Allies))
        .collect();
    players.sort_by(|a, b| b.score.cmp(&a.score).then(a.client_num.cmp(&b.client_num)));

    // Distribute full container width across all 9 columns so striped rows span the subwindow
    // and the flexible PLAYER column absorbs remaining space without overflowing.
    const COL_SPACING_X: f32 = 5.0;
    const TEAM_W: f32 = 24.0;
    const CLS_W: f32 = 20.0;
    const RNK_W: f32 = 20.0;
    const XP_W: f32 = 38.0;
    const K_W: f32 = 26.0;
    const D_W: f32 = 26.0;
    const ACC_W: f32 = 44.0;
    const TIME_W: f32 = 42.0;
    const FIXED_SUM: f32 = TEAM_W + CLS_W + RNK_W + XP_W + K_W + D_W + ACC_W + TIME_W;
    let inner_w = (avail_w - 10.0).max(260.0);
    let player_w = (inner_w - FIXED_SUM - COL_SPACING_X * 8.0).max(80.0);

    let hdr = |ui: &mut egui::Ui, width: f32, label: &str| {
        fixed_cell(ui, width, 14.0, |ui| {
            ui.label(
                egui::RichText::new(label)
                    .size(10.5)
                    .strong()
                    .color(egui_colors::TEXT_MUTED),
            );
        });
    };

    egui::ScrollArea::vertical()
        .id_salt("db_players")
        .max_height(260.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.set_width(inner_w);
            egui::Grid::new("db_players_grid")
                .num_columns(9)
                .striped(true)
                .min_col_width(18.0)
                .spacing([COL_SPACING_X, 3.0])
                .show(ui, |ui| {
                    hdr(ui, TEAM_W, "TEAM");
                    hdr(ui, player_w, "PLAYER");
                    hdr(ui, CLS_W, "CLS");
                    hdr(ui, RNK_W, "RNK");
                    hdr(ui, XP_W, "XP");
                    hdr(ui, K_W, "K");
                    hdr(ui, D_W, "D");
                    hdr(ui, ACC_W, "ACC");
                    hdr(ui, TIME_W, "TIME");
                    ui.end_row();
                    for p in players {
                        let selected = db.selected_client == p.client_num;
                        fixed_cell(ui, TEAM_W, 16.0, |ui| {
                            if let Some(flag) = icons.flag(p.team) {
                                let _ = draw_icon(ui, flag, egui::vec2(20.0, 11.0));
                            } else {
                                let (tname, tcolor) = team_label(p.team);
                                ui.label(
                                    egui::RichText::new(&tname[..2.min(tname.len())])
                                        .size(10.5)
                                        .strong()
                                        .color(tcolor),
                                );
                            }
                        });
                        let name = if selected {
                            format!("^3> ^7{}", p.name)
                        } else {
                            p.name.clone()
                        };
                        fixed_cell(ui, player_w, 16.0, |ui| {
                            if label_quake_colored(ui, &name)
                                .interact(egui::Sense::click())
                                .clicked()
                                && !selected
                            {
                                sends.extend(db.select_client(p.client_num));
                            }
                        });
                        let cls = ui_class(p.class);
                        fixed_cell(ui, CLS_W, 16.0, |ui| {
                            if let Some(cls_tex) = icons.class(cls) {
                                let _ = draw_icon(ui, cls_tex, egui::vec2(15.0, 15.0));
                            } else {
                                ui.label(
                                    egui::RichText::new(cls.short_code())
                                        .size(10.5)
                                        .monospace()
                                        .color(egui_colors::ACCENT_GOLD),
                                );
                            }
                        });
                        fixed_cell(ui, RNK_W, 16.0, |ui| {
                            if let Some(rank_tex) = icons.rank(p.rank) {
                                draw_icon(ui, rank_tex, egui::vec2(15.0, 15.0))
                                    .on_hover_text(rank_title(p.team, p.rank));
                            } else {
                                ui.label(
                                    egui::RichText::new(rank_title(p.team, p.rank))
                                        .size(10.5)
                                        .color(team_label(p.team).1),
                                );
                            }
                        });
                        fixed_cell(ui, XP_W, 16.0, |ui| {
                            ui.label(egui::RichText::new(p.score.to_string()).monospace());
                        });
                        let kd = db.kills.get(&p.client_num).copied().unwrap_or_default();
                        fixed_cell(ui, K_W, 16.0, |ui| {
                            ui.label(egui::RichText::new(kd.kills.to_string()).monospace());
                        });
                        fixed_cell(ui, D_W, 16.0, |ui| {
                            ui.label(egui::RichText::new(kd.deaths.to_string()).monospace());
                        });
                        fixed_cell(ui, ACC_W, 16.0, |ui| {
                            ui.label(
                                egui::RichText::new(
                                    db.accuracies
                                        .get(&p.client_num)
                                        .map_or_else(|| "-".to_owned(), |(a, _)| format!("{a:.1}%")),
                                )
                                .monospace(),
                            );
                        });
                        fixed_cell(ui, TIME_W, 16.0, |ui| {
                            ui.label(
                                egui::RichText::new(
                                    db.times
                                        .get(&p.client_num)
                                        .map_or_else(|| "-".to_owned(), |t| fmt_time(t.2)),
                                )
                                .monospace(),
                            );
                        });
                        ui.end_row();
                    }
                });
        });
    if let Some(ws) = &db.weapon_stats {
        ui.separator();
        ui.label(
            egui::RichText::new(format!(
                "HIT REGIONS — Head: {}  Arms: {}  Body: {}  Legs: {}",
                ws.hit_regions[0], ws.hit_regions[1], ws.hit_regions[2], ws.hit_regions[3]
            ))
            .size(11.0)
            .color(egui_colors::TEXT_PARCHMENT),
        );
        const W_SPACING_X: f32 = 6.0;
        const SHOTS_W: f32 = 48.0;
        const HITS_W: f32 = 44.0;
        const W_ACC_W: f32 = 48.0;
        const KILLS_W: f32 = 44.0;
        let weap_w = (inner_w - (SHOTS_W + HITS_W + W_ACC_W + KILLS_W) - W_SPACING_X * 4.0)
            .max(80.0);
        egui::ScrollArea::vertical()
            .id_salt("db_weapons_scroll")
            .max_height(130.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.set_width(inner_w);
                egui::Grid::new("db_weapons")
                    .num_columns(5)
                    .striped(true)
                    .min_col_width(24.0)
                    .spacing([W_SPACING_X, 3.0])
                    .show(ui, |ui| {
                        hdr(ui, weap_w, "WEAPON");
                        hdr(ui, SHOTS_W, "SHOTS");
                        hdr(ui, HITS_W, "HITS");
                        hdr(ui, W_ACC_W, "ACC");
                        hdr(ui, KILLS_W, "KILLS");
                        ui.end_row();
                        for &(w, shots, hits, kills) in &ws.weapons {
                            fixed_cell(ui, weap_w, 16.0, |ui| {
                                ui.label(WEAPON_STATS_INFO[w].1);
                            });
                            fixed_cell(ui, SHOTS_W, 16.0, |ui| {
                                ui.label(egui::RichText::new(shots.to_string()).monospace());
                            });
                            fixed_cell(ui, HITS_W, 16.0, |ui| {
                                ui.label(egui::RichText::new(hits.to_string()).monospace());
                            });
                            fixed_cell(ui, W_ACC_W, 16.0, |ui| {
                                ui.label(
                                    egui::RichText::new(if shots > 0 {
                                        format!("{:.1}%", hits as f32 * 100.0 / shots as f32)
                                    } else {
                                        "-".to_owned()
                                    })
                                    .monospace(),
                                );
                            });
                            fixed_cell(ui, KILLS_W, 16.0, |ui| {
                                ui.label(egui::RichText::new(kills.to_string()).monospace());
                            });
                            ui.end_row();
                        }
                    });
            });
    }
}

fn awards_panel(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &DebriefingState,
    icons: &DebriefIcons,
) {
    let avail_w = ui.available_width().max(240.0);
    ui.set_width(avail_w);
    let rows = select_awards(&parse_endgame_awards(&db.endgame), state);
    if rows.is_empty() {
        ui.label(egui::RichText::new("Awards pending...").color(egui_colors::TEXT_MUTED));
        return;
    }
    const COL_SPACING_X: f32 = 6.0;
    const FLAG_W: f32 = 22.0;
    let inner_w = (avail_w - 10.0).max(220.0);
    let rest = (inner_w - FLAG_W - COL_SPACING_X * 2.0).max(160.0);
    let title_w = (rest * 0.54).floor();
    let winner_w = (rest - title_w).max(70.0);
    egui::ScrollArea::vertical()
        .id_salt("db_awards")
        .max_height(210.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.set_width(inner_w);
            egui::Grid::new("db_awards_grid")
                .num_columns(3)
                .striped(true)
                .min_col_width(20.0)
                .spacing([COL_SPACING_X, 3.0])
                .show(ui, |ui| {
                    for row in rows {
                        fixed_cell(ui, FLAG_W, 16.0, |ui| {
                            if let Some(flag) = icons.flag(row.team) {
                                let _ = draw_icon(ui, flag, egui::vec2(20.0, 11.0));
                            } else {
                                ui.label(
                                    egui::RichText::new("★")
                                        .size(11.0)
                                        .color(team_label(row.team).1),
                                );
                            }
                        });
                        fixed_cell(ui, title_w, 16.0, |ui| {
                            ui.label(
                                egui::RichText::new(row.title)
                                    .size(11.0)
                                    .strong()
                                    .color(team_label(row.team).1),
                            );
                        });
                        fixed_cell(ui, winner_w, 16.0, |ui| {
                            label_quake_colored(ui, &row.winner);
                            if !row.detail.is_empty() {
                                ui.label(
                                    egui::RichText::new(row.detail)
                                        .size(10.5)
                                        .monospace()
                                        .color(egui_colors::ACCENT_GOLD),
                                );
                            }
                        });
                        ui.end_row();
                    }
                });
        });
}

fn map_vote_panel(ui: &mut egui::Ui, db: &mut DebriefingState, sends: &mut Vec<String>) {
    let avail_w = ui.available_width().max(220.0);
    ui.set_width(avail_w);
    let mv = &mut db.map_vote;
    let mut clicked = None;
    egui::ScrollArea::vertical()
        .id_salt("db_map_vote_scroll")
        .max_height(180.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.set_width((avail_w - 10.0).max(200.0));
            for (i, m) in mv.maps.iter().enumerate() {
                let votes = mv.votes.get(i).copied().unwrap_or(0);
                let rank = mv.picks.iter().position(|&p| p == m.id);
                let label = format!(
                    "{}{}  ({} vote{}){}",
                    rank.map_or(String::new(), |r| format!("[{}] ", r + 1)),
                    m.bsp,
                    votes,
                    if votes == 1 { "" } else { "s" },
                    if m.last_played > 0 {
                        format!("  - played {} maps ago", m.last_played)
                    } else {
                        String::new()
                    }
                );
                if ui.selectable_label(rank.is_some(), label).clicked() {
                    clicked = Some(m.id);
                }
            }
        });
    if let Some(id) = clicked {
        if mv.multi {
            if let Some(pos) = mv.picks.iter().position(|&p| p == id) {
                mv.picks.remove(pos);
            } else if mv.picks.len() < 3 {
                mv.picks.push(id);
            }
        } else {
            mv.picks = vec![id];
            if let Some(cmd) = mapvote_command(false, &mv.picks) {
                mv.sent = Some(cmd.clone());
                sends.push(cmd);
            }
        }
    }
    if mv.multi
        && ui
            .add_enabled_ui(!mv.picks.is_empty(), |ui| {
                et_primary_button(ui, "SUBMIT VOTE", egui::vec2(120.0, 24.0))
            })
            .inner
            .clicked()
        && let Some(cmd) = mapvote_command(true, &mv.picks)
    {
        mv.sent = Some(cmd.clone());
        sends.push(cmd);
    }
    if let Some(sent) = &mv.sent {
        ui.label(
            egui::RichText::new(format!("Sent: {sent}"))
                .size(11.0)
                .color(egui_colors::TEXT_MUTED),
        );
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
mod tests {
    use etgold_cgame::CS_PLAYERS;

    use super::*;

    fn tok(s: &str) -> CmdArgs {
        CmdArgs::tokenize(s)
    }

    #[test]
    fn endgame_awards_parse_and_select_winners() {
        let mut state = CGameState::new();
        state.apply_configstring(CS_PLAYERS + 3, "n\\^1Bob\\t\\1\\c\\0");
        state.apply_configstring(CS_PLAYERS + 4, "n\\Alice\\t\\2\\c\\1");
        // 21 triples: non-rating build.
        let mut cs = String::from("3 5 1 4 1234 2 3 0 1 4 42 2");
        for _ in 4..21 {
            cs.push_str(" -1 0 0");
        }
        let awards = parse_endgame_awards(&cs);
        assert_eq!(awards.len(), 21);
        assert_eq!(awards[0].title, "Highest Ranking Officer");
        assert_eq!(awards[1].title, "Highest Experience Points");
        assert_eq!(awards[3].title, "Highest Fragger");
        let rows = select_awards(&awards, &state);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].winner, "^1Bob");
        assert_eq!(rows[0].detail, "(5)");
        assert_eq!(rows[1].detail, "(1234)");
        assert_eq!(rows[2].detail, "", "zero value shows no detail");
        assert_eq!(rows[3].title, "Highest Fragger");
        assert_eq!(rows[3].team, CgTeam::Allies);
        // Rating build: 22 triples, fractional values.
        let mut cs = String::from("3 5 1 4 23.456 2");
        for _ in 2..22 {
            cs.push_str(" -1 0 0");
        }
        let awards = parse_endgame_awards(&cs);
        assert_eq!(awards[1].title, "Highest Skill Rating");
        assert_eq!(select_awards(&awards, &state)[1].detail, "(23.46)");
    }

    #[test]
    fn debriefing_stat_commands_parse() {
        let acc = parse_imwa(&tok("imwa 25.5 10 0 0 33.3 50"));
        assert_eq!(
            acc,
            vec![(0, (25.5, 10.0)), (1, (0.0, 0.0)), (2, (33.3, 50.0))]
        );
        let t = parse_impt(&tok("impt 100 0 95 0 200 180"));
        assert_eq!(t, vec![(0, (100, 0, 95)), (1, (0, 200, 180))]);
        let kd = parse_impkd(&tok("impkd1 5 1 3 2 0 0 0 9 0 8 1 1 1 0"), true);
        assert_eq!(
            kd[0].0, 2,
            "second half starts after the first half's count"
        );
        assert_eq!(kd[0].1.kills, 5);
        assert_eq!(kd[1].1.deaths, 8);
        let mut line = String::from("imws 4 3 10 2");
        for w in 0..WEAPON_STATS_INFO.len() {
            line.push_str(if w == 4 { " 100 25 3" } else { " 0 0 0" });
        }
        let ws = parse_imws(&tok(&line));
        assert_eq!(ws.hit_regions, [4, 3, 10, 2]);
        assert_eq!(ws.weapons, vec![(4, 100, 25, 3)]);
    }

    #[test]
    fn map_vote_lists_tally_and_command() {
        let (multi, maps) = parse_immaplist(&tok("immaplist 0 oasis 3 2 5 goldrush 7 0 1"), false);
        assert!(!multi);
        assert_eq!(maps.len(), 2);
        assert_eq!(maps[1].bsp, "goldrush");
        assert_eq!(maps[1].id, 7);
        let (_, rated) = parse_immaplist(&tok("immaplist 1 oasis 3 2 5 0.5"), true);
        assert_eq!(rated.len(), 1);
        let (voters, players, votes) = parse_imvotetally(&tok("imvotetally 3 8 2 1 2"));
        assert_eq!((voters, players, votes), (3, 8, vec![1, 2]));
        assert_eq!(mapvote_command(false, &[7]), Some("mapvote 7".into()));
        assert_eq!(
            mapvote_command(true, &[7, 3]),
            Some("mapvote 7 3 -1".into())
        );
        assert_eq!(mapvote_command(true, &[]), None);
    }

    #[test]
    fn info_requests_follow_cg_debriefing_order() {
        let mut db = DebriefingState {
            selected_client: 2,
            ..Default::default()
        };
        assert_eq!(
            db.next_info_request(GT_WOLF_MAPVOTE).as_deref(),
            Some("immaplist")
        );
        assert_eq!(db.next_info_request(2).as_deref(), Some("impt"));
        db.apply_server_command(&tok("impt 1 2 3"));
        db.apply_server_command(&tok("impkd0 1 2 3 4 5 6 7"));
        assert_eq!(db.next_info_request(2).as_deref(), Some("impkd"));
        db.apply_server_command(&tok("impkd1 1 2 3 4 5 6 7"));
        db.apply_server_command(&tok("imwa 10 5"));
        assert_eq!(db.next_info_request(2).as_deref(), Some("imws 2"));
        db.apply_server_command(&tok("imws 0 0 0 0"));
        // The debriefing ends with a `score` request, answered by `sc0` / `sc1`.
        assert_eq!(db.next_info_request(2).as_deref(), Some("score"));
        db.apply_server_command(&tok("sc0 1 0 0"));
        assert_eq!(
            db.next_info_request(2).as_deref(),
            Some("score"),
            "scores from before the intermission do not count"
        );
        db.intermission = true;
        db.apply_server_command(&tok("sc0 1 0 0"));
        // Then the selected player's skill XP (`sgstats` -> `gstats`).
        assert_eq!(db.next_info_request(2).as_deref(), Some("sgstats 2"));
        db.apply_server_command(&tok("gstats 2 1 0 0"));
        assert_eq!(db.next_info_request(2), None);
        db.apply_server_command(&tok("cs 37 1 2 3"));
        assert_eq!(db.endgame, "1 2 3");
        db.apply_server_command(&tok(
            r"cs 21 \gamestate\3\g_currentCampaign\cmpgn_northafrica\g_currentCampaignMap\1",
        ));
        assert_eq!(
            db.campaign_progress(),
            ("cmpgn_northafrica".to_owned(), 1),
            "campaign progress comes from CS_WOLFINFO"
        );
    }

    #[test]
    fn closed_debriefing_reopens_on_scores_or_limbo_during_intermission() {
        let mut app = App::new();
        app.init_resource::<DebriefingState>()
            .add_message::<LocalCommandEvent>()
            .add_systems(Update, reopen_debriefing_system);
        let send = |app: &mut App, cmd: &str| {
            app.world_mut()
                .write_message(LocalCommandEvent(CmdArgs::tokenize(cmd)));
            app.update();
            app.world().resource::<DebriefingState>().show
        };
        // Outside intermission nothing opens.
        assert!(!send(&mut app, "+scores \"TAB\""));
        app.world_mut()
            .resource_mut::<DebriefingState>()
            .intermission = true;
        assert!(send(&mut app, "+scores \"TAB\""));
        app.world_mut().resource_mut::<DebriefingState>().show = false;
        assert!(send(&mut app, "openlimbomenu"));
    }

    #[test]
    fn campaign_script_and_map_results() {
        let text = r#"
// stock campaigns
{
    name "Central Europe"
    shortname "cmpgn_centraleurope"
    description "x"
    maps "fueldump;radar;railgun"
    maptc 357 251
    type "wolfmp"
}
/* second */
{
    name "North Africa"
    shortname "cmpgn_northafrica"
    maps "oasis;battery;goldrush"
    maptc 0 0
}
"#;
        let def = parse_campaign(text, "CMPGN_NORTHAFRICA").expect("found");
        assert_eq!(def.name, "North Africa");
        assert_eq!(def.maps, vec!["oasis", "battery", "goldrush"]);
        assert_eq!(
            parse_campaign(text, "cmpgn_centraleurope").map(|d| d.maps.len()),
            Some(3)
        );
        assert_eq!(parse_campaign(text, "missing"), None);

        let mut state = CGameState::new();
        // `CS_ROUNDSCORES1` (Axis won map 0), `CS_ROUNDSCORES2` (Allies won map 1).
        state.apply_configstring(etgold_cgame::objectives::CS_ROUNDSCORES1, "1");
        state.apply_configstring(etgold_cgame::objectives::CS_ROUNDSCORES2, "2");
        let campaign = CampaignInfo {
            shortname: "cmpgn_northafrica".into(),
            name: def.name,
            maps: def
                .maps
                .iter()
                .map(|m| (m.clone(), m.to_ascii_uppercase()))
                .collect(),
        };
        let rows = campaign_map_rows(&campaign, 1, &state);
        assert_eq!(
            rows,
            vec![
                ("OASIS".to_owned(), Some("AXIS WIN!")),
                ("BATTERY".to_owned(), Some("ALLIES WIN!")),
                ("GOLDRUSH".to_owned(), None),
            ],
            "maps after g_currentCampaignMap have no result yet"
        );
    }

    #[test]
    fn locate_campaign_reads_scripts_with_latin1_bytes() {
        let root = std::env::temp_dir().join(format!("etgold_db_campaign_{}", std::process::id()));
        let scripts = root.join("etmain").join("scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(
            scripts.join("na.campaign"),
            "{\n name \"North Africa\"\n shortname \"cmpgn_na\"\n maps \"oasis;battery\"\n}\n",
        )
        .unwrap();
        // Stock `oasis.arena` has a stray Windows-1252 apostrophe (0x92).
        let mut arena =
            b"{\n map \"oasis\"\n longname \"Siwa Oasis\"\n alliedwintext \"High Command".to_vec();
        arena.extend_from_slice(b"\x92s\"\n}\n");
        std::fs::write(scripts.join("oasis.arena"), arena).unwrap();
        let vfs = Vfs::mount(etgold_vfs::VfsConfig::new(&root, &root, "etmain")).unwrap();
        let campaign = locate_campaign(&vfs, "cmpgn_na").expect("campaign");
        assert_eq!(campaign.name, "North Africa");
        assert_eq!(
            campaign.maps,
            vec![
                ("oasis".to_owned(), "Siwa Oasis".to_owned()),
                ("battery".to_owned(), "battery".to_owned()),
            ],
            "a missing .arena falls back to the BSP name"
        );
        assert_eq!(locate_campaign(&vfs, "nope"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn team_and_skill_xp_follow_cg_debriefing() {
        let mut state = CGameState::new();
        state.apply_configstring(
            etgold_cgame::objectives::CS_AXIS_MAPS_XP,
            "1 2 3 4 5 6 7 10 0 0 0 0 0 0",
        );
        state.apply_configstring(etgold_cgame::objectives::CS_ALLIED_MAPS_XP, "8 0 0 0 0 0 1");
        // Campaigns sum every map; other gametypes use map 0.
        assert_eq!(
            team_skill_xp(&state, CgTeam::Axis, GT_WOLF_CAMPAIGN),
            [11, 2, 3, 4, 5, 6, 7, 38]
        );
        assert_eq!(
            team_skill_xp(&state, CgTeam::Axis, 2),
            [1, 2, 3, 4, 5, 6, 7, 28]
        );
        assert_eq!(team_skill_xp(&state, CgTeam::Allies, 2)[7], 9);

        // Level 1 (20 XP) with 35 XP: half way to level 2 (50 XP).
        let bar = skill_xp_bar(0, 1, 35, None);
        assert_eq!(bar.next, Some(50));
        assert!((bar.fraction - 0.5).abs() < 1e-6);
        // Top level: full bar, no next threshold.
        let top = skill_xp_bar(4, 4, 999, None);
        assert_eq!((top.next, top.fraction), (None, 1.0));
        // `CS_UPGRADERANGE` thresholds win; a disabled next level (`-1`) ends the bar.
        let mut table = [[20, 50, 90, 140]; SK_NUM_SKILLS];
        table[2] = [10, -1, -1, -1];
        let capped = skill_xp_bar(2, 1, 12, Some(&table));
        assert_eq!((capped.next, capped.fraction), (None, 1.0));
        assert_eq!(skill_xp_bar(1, 0, 5, Some(&table)).next, Some(20));
    }

    #[test]
    fn gstats_fills_skill_xp_and_selection_requests_it() {
        let mut db = DebriefingState {
            legacy_stats: true,
            got_times: true,
            got_kd: true,
            got_acc: true,
            got_ws: true,
            got_score: true,
            ..DebriefingState::default()
        };
        // Nothing else pending: the selected player's skill XP is requested a few times.
        for _ in 0..MAX_GSTATS_REQUESTS {
            let cmd = db.next_info_request(2).expect("sgstats");
            assert_eq!(cmd, "sgstats 0");
            db.note_request(&cmd);
        }
        assert_eq!(db.next_info_request(2), None, "gives up after the retries");
        // `gstats <client> <rounds> <weaponmask=0> <skillmask> <xp...>` (no weapons).
        db.apply_server_command(&tok("gstats 3 1 0 17 12 30"));
        assert_eq!(db.skill_points.get(&3), Some(&[12, 0, 0, 0, 30, 0, 0]));
        // Selecting a player asks for weapon stats and, when unknown, skill XP.
        assert_eq!(db.select_client(5), vec!["imws 5", "sgstats 5"]);
        assert_eq!(db.select_client(3), vec!["imws 3"]);
        assert!(db.select_client(3).is_empty());
    }

    #[test]
    fn debriefing_chat_sends_on_the_picked_channel_and_keeps_start_skills() {
        let mut db = DebriefingState {
            chat_draft: "  gg  ".to_owned(),
            chat_channel: ChatChannel::Team,
            map_start_skills: Some([1, 0, 0, 0, 0, 0, 0]),
            ..DebriefingState::default()
        };
        let ev = take_debrief_chat(&mut db).expect("text");
        assert_eq!((ev.channel, ev.text.as_str()), (ChatChannel::Team, "gg"));
        assert!(db.chat_draft.is_empty());
        assert!(
            take_debrief_chat(&mut db).is_none(),
            "empty drafts are not sent"
        );
        // A new intermission keeps the map's starting skill levels for promotions.
        db.reset_round(0);
        assert_eq!(db.map_start_skills, Some([1, 0, 0, 0, 0, 0, 0]));
    }

    #[test]
    fn round_outcome_and_gametype_labels_match_stock_et() {
        assert_eq!(gametype_label(2), "OBJECTIVE");
        assert_eq!(gametype_label(3), "STOPWATCH");
        assert_eq!(gametype_label(GT_WOLF_CAMPAIGN), "CAMPAIGN");
        assert_eq!(gametype_label(GT_WOLF_LMS), "LAST MAN STANDING");
        assert_eq!(gametype_label(GT_WOLF_MAPVOTE), "MAP VOTING");

        assert_eq!(
            local_round_outcome(Some(CgTeam::Axis), Some(CgTeam::Axis)).map(|(s, _)| s),
            Some("VICTORY")
        );
        assert_eq!(
            local_round_outcome(Some(CgTeam::Axis), Some(CgTeam::Allies)).map(|(s, _)| s),
            Some("DEFEAT")
        );
        assert_eq!(
            local_round_outcome(Some(CgTeam::Axis), Some(CgTeam::Spectator)),
            None
        );
        assert_eq!(local_round_outcome(None, Some(CgTeam::Axis)), None);
    }

    #[test]
    fn impt_play_time_formats_milliseconds_as_mm_ss() {
        assert_eq!(fmt_time(-500), "0:00");
        assert_eq!(fmt_time(0), "0:00");
        assert_eq!(fmt_time(494_200), "8:14");
        assert_eq!(fmt_time(2_915_550), "48:35");
    }
}
