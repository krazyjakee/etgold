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
use etgold_cgame::objectives::CS_MODINFO;
use etgold_cgame::{
    CGameState, CS_SERVERINFO, CS_WOLFINFO, GameStateKind, SK_NUM_SKILLS, SKILL_XP_THRESHOLDS,
    SkillLevelTable, Team as CgTeam, objectives::c_atoi as atoi, rank_title,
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
use crate::ui::scoreboard::rank_short;
use crate::ui::state::{ChatChannel, ChatSubmitEvent, CvarStore, PlayerClass, Team, UiScreen};
use crate::ui::stats::{
    PlayerStats, SKILL_NAMES, StatsState, UiServerCommand, WEAPON_STATS_INFO, request_statsdump,
};
use crate::ui::theme::{
    egui_colors, et_button, et_close_x_button, et_primary_button, et_progress_bar, et_tab_button,
    label_quake_colored, paint_et_titlebar_bg, quake_colored_layout_job,
};
use crate::ui::vfs_assets::{
    UiVfsImages, class_icon_path, egui_texture, ensure_levelshot_loaded, rank_icon_path,
    skill_medal_path, team_flag_path, team_win_flag_path, team_win_text_path,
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
/// `immaphistory` requests before moving on (mods without map history never answer it).
const MAX_HISTORY_REQUESTS: u8 = 2;
/// `PM_INTERMISSION` (`pmtype_t`).
const PM_INTERMISSION: i32 = 5;
/// `EF_READY` (`playerState_t::eFlags`): player is ready to advance from intermission.
const EF_READY: i32 = 0x0000_0008;
/// `EF_VOTED` (`playerState_t::eFlags`): player already cast a map vote this intermission.
const EF_VOTED: i32 = 0x0000_4000;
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

/// Determines whether an `immaplist` reply includes the 5th per-map `bias` float
/// (`g_skillRating > 0`, ET:Legacy `G_IntermissionMapList`).
#[must_use]
pub fn detect_immaplist_rating(args: &CmdArgs, hint: Option<bool>) -> bool {
    if let Some(explicit) = hint {
        return explicit;
    }
    let payload = args.argc().saturating_sub(2);
    payload >= 5
        && payload.is_multiple_of(5)
        && args.argv(6).contains('.')
        && args.argv(6).trim().parse::<f32>().is_ok()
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

/// Optional per-map skill-rating bias (`0.0..=1.0`, Axis win probability) from 5-arg `immaplist`.
#[must_use]
pub fn parse_immaplist_biases(args: &CmdArgs, rating: bool) -> Vec<Option<f32>> {
    let per = if rating { 5 } else { 4 };
    let n = args.argc().saturating_sub(2) / per;
    if !rating {
        return vec![None; n];
    }
    (0..n).map(|i| Some(atof(args.argv(i * 5 + 6)))).collect()
}

/// `CG_parseMapVoteHistory`: `immaphistory <mapIndex...>`.
#[must_use]
pub fn parse_immaphistory(args: &CmdArgs) -> Vec<i32> {
    (1..args.argc()).map(|i| atoi(args.argv(i))).collect()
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

/// A script file as text; stock `.arena` / `.campaign` files carry Windows-1252 bytes (`0x92` in
/// `oasis.arena`, `0xFC` in `radar.arena`), so decode UTF-8 with Windows-1252 fallback.
fn read_script(vfs: &Vfs, path: &str) -> Option<String> {
    vfs.read_text(path).ok()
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

/// Popularity fill fraction (`0.0..=1.0`) for candidate map `map_idx` (`CG_MapVoteList_Draw`),
/// using `immaphistory` + `g_minMapAge` when available and falling back to relative `times_played`.
#[must_use]
pub fn map_popularity_fraction(mv: &MapVoteState, map_idx: usize) -> f32 {
    if mv.min_age > 0 && !mv.history.is_empty() {
        let idx = map_idx as i32;
        let count = mv.history.iter().filter(|&&h| h == idx).count() as f32;
        let denom = (mv.history.len() as f32 / mv.min_age as f32).max(1.0);
        return (count / denom).clamp(0.0, 1.0);
    }
    let max_times = mv.maps.iter().map(|m| m.times_played).max().unwrap_or(0);
    if max_times > 0 {
        let times = mv.maps.get(map_idx).map_or(0, |m| m.times_played.max(0));
        (times as f32 / max_times as f32).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Formats an ET:Legacy `immaplist` skill-rating bias (`0.0..=1.0`, Axis win probability) as
/// `Axis XX.X%`, `Allies XX.X%`, or `Balanced (50.0%)`.
#[must_use]
pub fn format_map_bias(bias: f32) -> (String, egui::Color32) {
    let pct = (bias.clamp(0.0, 1.0) * 100.0 * 10.0).round() / 10.0;
    if (pct - 50.0).abs() < 0.05 {
        ("50.0% (Even)".to_owned(), egui_colors::TEXT_PARCHMENT)
    } else if pct > 50.0 {
        (format!("Axis {pct:.1}%"), egui_colors::ACCENT_CRIMSON)
    } else {
        (
            format!("Allies {:.1}%", 100.0 - pct),
            egui_colors::ACCENT_ALLIES,
        )
    }
}

/// Red → yellow → green popularity bar color matching `CG_MapVoteList_Draw`.
fn popularity_color(frac: f32) -> egui::Color32 {
    let f = frac.clamp(0.0, 1.0);
    if f <= 0.5 {
        egui::Color32::from_rgb(235, (f * 2.0 * 235.0) as u8, 24)
    } else {
        egui::Color32::from_rgb(((1.0 - (f - 0.5) * 2.0) * 235.0) as u8, 225, 40)
    }
}

/// Paints a crisp vector 5-point star (bundled Noto Sans lacks the `★` glyph).
fn paint_star(painter: &egui::Painter, center: egui::Pos2, outer_r: f32, color: egui::Color32) {
    let inner_r = outer_r * 0.42;
    let mut inner = Vec::with_capacity(5);
    let mut outer = Vec::with_capacity(5);
    for i in 0..5 {
        let a_out = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::TAU / 5.0;
        let a_in = a_out + std::f32::consts::PI / 5.0;
        outer.push(center + egui::vec2(a_out.cos() * outer_r, a_out.sin() * outer_r));
        inner.push(center + egui::vec2(a_in.cos() * inner_r, a_in.sin() * inner_r));
    }
    painter.add(egui::Shape::convex_polygon(
        inner.clone(),
        color,
        egui::Stroke::NONE,
    ));
    for i in 0..5 {
        let prev_in = inner[(i + 4) % 5];
        painter.add(egui::Shape::convex_polygon(
            vec![prev_in, outer[i], inner[i]],
            color,
            egui::Stroke::NONE,
        ));
    }
}

/// Paints a crisp vector checkbox with checkmark or multi-vote rank digit (bundled Noto Sans
/// lacks `✓` / `✔` glyphs, matching `CG_MapVoteList_Draw`'s `CHECKBOX_SIZE` box + tick).
fn paint_map_vote_checkbox(
    painter: &egui::Painter,
    rect: egui::Rect,
    multi: bool,
    pick_rank: Option<usize>,
) {
    let filled = pick_rank.is_some();
    let fill = if filled {
        egui::Color32::from_rgba_premultiplied(54, 68, 52, 230)
    } else {
        egui_colors::BG_DARK
    };
    let border = if filled {
        egui_colors::ACCENT_GOLD
    } else {
        egui_colors::ET_BORDER
    };
    painter.rect_filled(rect, egui::CornerRadius::ZERO, fill);
    painter.rect_stroke(
        rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.0, border),
        egui::StrokeKind::Inside,
    );
    match (multi, pick_rank) {
        (true, Some(r)) => {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                (r + 1).to_string(),
                egui::FontId::monospace(9.5),
                egui_colors::ACCENT_GOLD,
            );
        }
        (false, Some(_)) => {
            let w = rect.width();
            let h = rect.height();
            let p1 = egui::pos2(rect.left() + w * 0.22, rect.top() + h * 0.54);
            let p2 = egui::pos2(rect.left() + w * 0.44, rect.top() + h * 0.76);
            let p3 = egui::pos2(rect.left() + w * 0.80, rect.top() + h * 0.26);
            let stroke = egui::Stroke::new(1.8, egui_colors::ACCENT_COMPATIBLE);
            painter.line_segment([p1, p2], stroke);
            painter.line_segment([p2, p3], stroke);
        }
        (_, None) => {}
    }
}

/// Translucent dark W:ET debriefing window (`CG_PanelButtonsRender_Window`: dark translucent
/// fill, crisp 1px border, sage-olive header strip).
fn db_panel_window(
    ui: &mut egui::Ui,
    title: &str,
    size: egui::Vec2,
    add_body: impl FnOnce(&mut egui::Ui, f32),
) {
    ui.allocate_ui_with_layout(size, egui::Layout::top_down(egui::Align::Min), |ui| {
        ui.set_min_size(size);
        ui.set_max_size(size);
        let frame = egui::Frame::new()
            .fill(egui::Color32::from_rgba_premultiplied(8, 10, 9, 206))
            .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
            .corner_radius(egui::CornerRadius::ZERO)
            .inner_margin(egui::Margin::same(4));
        frame.show(ui, |ui| {
            let inner_w = (size.x - 10.0).max(80.0);
            let inner_h = (size.y - 10.0).max(40.0);
            ui.set_min_size(egui::vec2(inner_w, inner_h));
            ui.set_max_size(egui::vec2(inner_w, inner_h));
            let header_h = 18.0;
            let (hdr_rect, _) =
                ui.allocate_exact_size(egui::vec2(inner_w, header_h), egui::Sense::hover());
            paint_et_titlebar_bg(ui.painter(), hdr_rect, 0.72);
            ui.painter().rect_stroke(
                hdr_rect,
                egui::CornerRadius::ZERO,
                egui::Stroke::new(1.0, egui_colors::ET_TITLE_BORDER),
                egui::StrokeKind::Inside,
            );
            ui.painter().text(
                egui::pos2(hdr_rect.left() + 6.0, hdr_rect.center().y),
                egui::Align2::LEFT_CENTER,
                title,
                egui::FontId::proportional(11.0),
                egui_colors::ET_TEXT_HEADER,
            );
            ui.add_space(3.0);
            let body_h = (inner_h - header_h - 3.0).max(20.0);
            let mut clip = ui.clip_rect();
            let top = ui.cursor().top();
            clip.max.y = clip.max.y.min(top + body_h + 1.0);
            ui.set_clip_rect(clip);
            add_body(ui, body_h);
        });
    });
}

/// Intermission `CHAT` panel (`chatPanelWindow`: log + channel toggle + input + `READY` timer).
fn chat_panel(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &mut DebriefingState,
    ready: bool,
    body_h: f32,
    chat_out: &mut Vec<ChatSubmitEvent>,
    sends: &mut Vec<String>,
) {
    let avail_w = ui.available_width().max(260.0);
    ui.set_width(avail_w);
    let log_h = (body_h - 26.0).max(40.0);
    egui::ScrollArea::vertical()
        .id_salt("db_chat")
        .max_height(log_h)
        .min_scrolled_height(log_h)
        .stick_to_bottom(true)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width((avail_w - 8.0).max(200.0));
            if db.chat.is_empty() {
                ui.label(egui::RichText::new("No messages yet.").color(egui_colors::TEXT_MUTED));
            }
            for (_, line) in &db.chat {
                label_quake_colored(ui, line);
            }
        });
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        // `CG_Debriefing_ChatButton_Draw`: single button cycling Global -> Team -> Fireteam.
        let (chan_label, chan_color) = match db.chat_channel {
            ChatChannel::Global => ("TO GLOBAL", egui_colors::ACCENT_COMPATIBLE),
            ChatChannel::Team => ("TO TEAM", egui::Color32::from_rgb(90, 210, 235)),
            ChatChannel::Fireteam => ("TO FIRETEAM", egui_colors::ACCENT_GOLD),
        };
        let chan_btn = egui::Button::new(
            egui::RichText::new(chan_label)
                .size(10.5)
                .strong()
                .color(chan_color),
        )
        .min_size(egui::vec2(86.0, 20.0));
        if ui.add(chan_btn).clicked() {
            db.chat_channel = match db.chat_channel {
                ChatChannel::Global => ChatChannel::Team,
                ChatChannel::Team => ChatChannel::Fireteam,
                ChatChannel::Fireteam => ChatChannel::Global,
            };
        }

        // `CG_Debriefing_ReadyButton_Draw`: READY (M:SS) or (M:SS) when ready / mapvote.
        let mapvote = state.match_info.gametype == GT_WOLF_MAPVOTE;
        let timer_str =
            intermission_time_left_secs(state).map(|s| format!("({}:{:02})", s / 60, s % 60));
        let ready_w = 98.0;
        let send_w = 54.0;
        let edit_w = (avail_w - 86.0 - send_w - ready_w - 16.0).max(90.0);
        let edit = ui.add(
            egui::TextEdit::singleline(&mut db.chat_draft)
                .char_limit(crate::ui::chat::MAX_CHAT_INPUT_CHARS)
                .desired_width(edit_w)
                .hint_text("Type message..."),
        );
        let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if (et_button(ui, "SEND", egui::vec2(send_w, 20.0)).clicked() || enter)
            && let Some(event) = take_debrief_chat(db)
        {
            chat_out.push(event);
            if enter {
                edit.request_focus();
            }
        }
        let can_ready = !mapvote && !ready;
        let ready_label = match (can_ready, timer_str) {
            (true, Some(t)) => format!("READY {t}"),
            (true, None) => "READY".to_owned(),
            (false, Some(t)) => t,
            (false, None) if mapvote => "MAP VOTE".to_owned(),
            (false, None) => "READY".to_owned(),
        };
        if ui
            .add_enabled_ui(can_ready, |ui| {
                et_primary_button(ui, &ready_label, egui::vec2(ready_w, 20.0))
            })
            .inner
            .clicked()
        {
            db.ready_sent = true;
            sends.push("imready".to_owned());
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
            ui.set_min_size(egui::vec2(width, height));
            ui.set_max_size(egui::vec2(width, height));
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
fn skills_panel(ui: &mut egui::Ui, state: &CGameState, db: &DebriefingState, icons: &DebriefIcons) {
    let avail_w = ui.available_width().max(180.0);
    ui.set_width(avail_w);
    let Some(p) = state.players.get(&db.selected_client) else {
        return;
    };
    let promoted = (p.client_num == state.local_client_num)
        .then_some(db.map_start_skills)
        .flatten();
    let points = db.skill_points.get(&p.client_num);
    let compact = avail_w < 310.0;
    const COL_SPACING_X: f32 = 4.0;
    const MEDAL_W: f32 = 16.0;
    let name_w = if compact { 24.0 } else { 88.0 };
    const STARS_W: f32 = 46.0;
    let lvl_w = if compact { 32.0 } else { 52.0 };
    let bar_w =
        (avail_w - (MEDAL_W + name_w + STARS_W + lvl_w) - COL_SPACING_X * 4.0 - 4.0).max(48.0);
    egui::Grid::new("db_skills_grid")
        .num_columns(5)
        .min_col_width(14.0)
        .spacing([COL_SPACING_X, 2.0])
        .show(ui, |ui| {
            for (i, name) in SKILL_NAMES.iter().enumerate() {
                let level = p.skill_levels.get(i).copied().unwrap_or(0);
                fixed_cell(ui, MEDAL_W, 15.0, |ui| {
                    if let Some(medal) = icons.medal(i) {
                        let _ = draw_icon(ui, medal, egui::vec2(15.0, 15.0));
                    } else {
                        ui.label(
                            egui::RichText::new(SKILL_SHORT[i])
                                .size(9.5)
                                .monospace()
                                .color(egui_colors::ACCENT_GOLD),
                        );
                    }
                });
                fixed_cell(ui, name_w, 15.0, |ui| {
                    let text = if compact { SKILL_SHORT[i] } else { *name };
                    ui.label(
                        egui::RichText::new(text)
                            .size(10.5)
                            .color(egui_colors::TEXT_PARCHMENT),
                    );
                });
                fixed_cell(ui, STARS_W, 15.0, |ui| {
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
                        let (r, _) =
                            ui.allocate_exact_size(egui::vec2(10.0, 12.0), egui::Sense::hover());
                        paint_star(ui.painter(), r.center(), 4.5, color);
                    }
                });
                skill_xp_cell(ui, i, level, points, state.skill_levels.as_ref(), bar_w);
                let gained = promoted.map_or(0, |start| level.saturating_sub(start[i]));
                fixed_cell(ui, lvl_w, 15.0, |ui| {
                    ui.label(if gained > 0 {
                        egui::RichText::new(format!("+{gained}"))
                            .size(10.0)
                            .strong()
                            .color(egui_colors::ACCENT_GOLD)
                    } else {
                        egui::RichText::new(format!("L{level}"))
                            .size(10.0)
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
                let marker = if is_current { ">" } else { " " };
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
pub struct DebriefIcons {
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

/// Top mission outcome bar (`debriefTitleWindow`, `CG_Debriefing_MissionTitle_Draw`).
#[allow(clippy::too_many_arguments)]
fn render_title_bar(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &mut DebriefingState,
    width: f32,
    height: f32,
    show_map_vote: bool,
    voted: bool,
    close: &mut bool,
) {
    let winner = state.match_info.winner;
    let accent = winner
        .filter(|t| matches!(t, CgTeam::Axis | CgTeam::Allies))
        .map_or(egui_colors::ACCENT_GOLD, |t| team_label(t).1);
    let local_team = state.local_player().map(|p| p.team);
    let headline = match winner {
        Some(t @ (CgTeam::Axis | CgTeam::Allies)) => {
            format!("{} WIN!", t.display_name().to_ascii_uppercase())
        }
        _ => "IT'S A TIE!".to_owned(),
    };
    let map_upper = state.match_info.map_name.trim().to_ascii_uppercase();
    let meta = if map_upper.is_empty() {
        gametype_label(state.match_info.gametype).to_owned()
    } else {
        format!(
            "{map_upper}  •  {}",
            gametype_label(state.match_info.gametype)
        )
    };

    ui.allocate_ui_with_layout(
        egui::vec2(width, height),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_size(egui::vec2(width, height));
            ui.set_max_size(egui::vec2(width, height));
            egui::Frame::new()
                .fill(egui_colors::ET_HEADER_OLIVE)
                .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
                .corner_radius(egui::CornerRadius::ZERO)
                .inner_margin(egui::Margin::symmetric(8, 3))
                .show(ui, |ui| {
                    ui.set_width((width - 18.0).max(200.0));
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(&headline)
                                .strong()
                                .size(14.0)
                                .color(accent),
                        );
                        if let Some((badge, badge_color)) = local_round_outcome(winner, local_team)
                        {
                            egui::Frame::new()
                                .fill(egui_colors::BG_DARK)
                                .stroke(egui::Stroke::new(1.0, badge_color))
                                .corner_radius(egui::CornerRadius::ZERO)
                                .inner_margin(egui::Margin::symmetric(5, 1))
                                .show(ui, |ui| {
                                    ui.label(
                                        egui::RichText::new(badge)
                                            .strong()
                                            .size(10.0)
                                            .color(badge_color),
                                    );
                                });
                        }
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(meta)
                                .size(11.0)
                                .color(egui_colors::TEXT_PARCHMENT),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if et_close_x_button(ui).clicked() {
                                *close = true;
                            }
                            if show_map_vote && !voted && db.active_panel != DebriefPanel::MapVote {
                                ui.add_space(6.0);
                                let btn = egui::Button::new(
                                    egui::RichText::new("VOTE NOW")
                                        .size(10.5)
                                        .strong()
                                        .color(egui::Color32::from_rgb(255, 232, 64)),
                                )
                                .fill(egui::Color32::from_rgba_premultiplied(150, 32, 24, 210))
                                .stroke(egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD))
                                .corner_radius(egui::CornerRadius::ZERO)
                                .min_size(egui::vec2(78.0, 18.0));
                                if ui.add(btn).clicked() {
                                    db.active_panel = DebriefPanel::MapVote;
                                }
                            }
                        });
                    });
                });
        },
    );
}

/// Bottom-right `PANELS` navigation stack (`buttonPanelWindow`: `SCOREBOARD`, `AWARDS`, `STATS`,
/// pulsing `VOTE NOW` / `MAP VOTE`, and `NEXT`).
fn render_panels_nav(
    ui: &mut egui::Ui,
    db: &mut DebriefingState,
    show_map_vote: bool,
    voted: bool,
    pulse_secs: f32,
    body_h: f32,
) {
    let btn_w = ui.available_width().max(110.0);
    const GAP: f32 = 3.0;
    let btn_h = ((body_h - GAP * 4.0) / 5.0).clamp(18.0, 23.0);
    ui.spacing_mut().item_spacing.y = GAP;

    if et_tab_button(
        ui,
        "SCOREBOARD",
        db.active_panel == DebriefPanel::Scoreboard,
        egui::vec2(btn_w, btn_h),
    )
    .clicked()
    {
        db.active_panel = DebriefPanel::Scoreboard;
    }
    if et_tab_button(
        ui,
        "AWARDS",
        db.active_panel == DebriefPanel::Awards,
        egui::vec2(btn_w, btn_h),
    )
    .clicked()
    {
        db.active_panel = DebriefPanel::Awards;
    }
    if et_tab_button(
        ui,
        "STATS",
        db.active_panel == DebriefPanel::Stats,
        egui::vec2(btn_w, btn_h),
    )
    .clicked()
    {
        db.active_panel = DebriefPanel::Stats;
    }
    if show_map_vote {
        if !voted && db.active_panel != DebriefPanel::MapVote {
            // `CG_Debriefing_VoteButton_Draw`: flashing red/yellow highlight until voted.
            let pulse = (pulse_secs * 3.5).sin().abs();
            let fill = egui::Color32::from_rgba_unmultiplied(
                (110.0 + 135.0 * pulse) as u8,
                (38.0 + 28.0 * pulse) as u8,
                22,
                215,
            );
            let btn = egui::Button::new(
                egui::RichText::new("VOTE NOW")
                    .size(11.5)
                    .strong()
                    .color(egui::Color32::from_rgb(255, 235, 60)),
            )
            .fill(fill)
            .stroke(egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD))
            .corner_radius(egui::CornerRadius::ZERO)
            .min_size(egui::vec2(btn_w, btn_h));
            if ui.add(btn).clicked() {
                db.active_panel = DebriefPanel::MapVote;
            }
        } else {
            let label = if voted { "MAP VOTE" } else { "VOTE NOW" };
            if et_tab_button(
                ui,
                label,
                db.active_panel == DebriefPanel::MapVote,
                egui::vec2(btn_w, btn_h),
            )
            .clicked()
            {
                db.active_panel = DebriefPanel::MapVote;
            }
        }
    } else {
        ui.allocate_exact_size(egui::vec2(btn_w, btn_h), egui::Sense::hover());
    }
    if et_button(ui, "NEXT", egui::vec2(btn_w, btn_h)).clicked() {
        db.active_panel = db.active_panel.next(show_map_vote);
    }
}

/// Panel 0 (`dbMode == 0`): full-width classic W:ET Axis vs Allies intermission scoreboard.
#[allow(clippy::too_many_arguments)]
fn render_scoreboard_panel(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &mut DebriefingState,
    icons: &DebriefIcons,
    width: f32,
    height: f32,
    sends: &mut Vec<String>,
) {
    let mut axis: Vec<_> = state
        .players
        .values()
        .filter(|p| p.team == CgTeam::Axis)
        .collect();
    let mut allies: Vec<_> = state
        .players
        .values()
        .filter(|p| p.team == CgTeam::Allies)
        .collect();
    let specs: Vec<_> = state
        .players
        .values()
        .filter(|p| matches!(p.team, CgTeam::Spectator | CgTeam::Free))
        .collect();
    let cmp = |a: &&etgold_cgame::PlayerInfo, b: &&etgold_cgame::PlayerInfo| {
        b.score.cmp(&a.score).then(a.client_num.cmp(&b.client_num))
    };
    axis.sort_by(cmp);
    allies.sort_by(cmp);

    let spec_h = if specs.is_empty() { 0.0 } else { 26.0 };
    let teams_h = (height - spec_h - if specs.is_empty() { 0.0 } else { 4.0 }).max(180.0);
    const COL_GAP: f32 = 6.0;
    let half_w = ((width - COL_GAP) * 0.5).floor();
    let right_w = width - COL_GAP - half_w;

    let mut inspected_client: Option<i32> = None;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = COL_GAP;
        for (team, list, col_w, score) in [
            (CgTeam::Axis, &axis, half_w, state.team_scores[0]),
            (CgTeam::Allies, &allies, right_w, state.team_scores[1]),
        ] {
            let (tname, _) = team_label(team);
            let hdr_title = format!(
                "{}  —  {} PLAYER{}  •  SCORE {}",
                tname.to_ascii_uppercase(),
                list.len(),
                if list.len() == 1 { "" } else { "S" },
                score
            );
            db_panel_window(ui, &hdr_title, egui::vec2(col_w, teams_h), |ui, body_h| {
                if let Some(cid) = render_scoreboard_team_table(
                    ui,
                    team,
                    list,
                    state.local_client_num,
                    db,
                    icons,
                    body_h,
                ) {
                    inspected_client = Some(cid);
                }
            });
        }
    });
    if let Some(cid) = inspected_client {
        sends.extend(db.select_client(cid));
        db.active_panel = DebriefPanel::Stats;
    }

    if !specs.is_empty() {
        ui.add_space(4.0);
        egui::Frame::new()
            .fill(egui::Color32::from_rgba_premultiplied(8, 10, 9, 196))
            .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
            .corner_radius(egui::CornerRadius::ZERO)
            .inner_margin(egui::Margin::symmetric(8, 4))
            .show(ui, |ui| {
                ui.set_width((width - 18.0).max(200.0));
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new(format!("SPECTATORS ({}):", specs.len()))
                            .size(10.5)
                            .strong()
                            .color(egui_colors::TEXT_MUTED),
                    );
                    for p in &specs {
                        label_quake_colored(ui, &p.name);
                        ui.add_space(6.0);
                    }
                });
            });
    }
}

fn render_scoreboard_team_table(
    ui: &mut egui::Ui,
    team: CgTeam,
    players: &[&etgold_cgame::PlayerInfo],
    local_client: i32,
    db: &DebriefingState,
    icons: &DebriefIcons,
    body_h: f32,
) -> Option<i32> {
    let avail_w = ui.available_width().max(260.0);
    let inner_w = (avail_w - 8.0).max(240.0);
    const SP: f32 = 4.0;
    const RNK_W: f32 = 28.0;
    const CLS_W: f32 = 20.0;
    const XP_W: f32 = 42.0;
    const KD_W: f32 = 42.0;
    const PING_W: f32 = 34.0;
    let name_w = (inner_w - (RNK_W + CLS_W + XP_W + KD_W + PING_W) - SP * 5.0).max(80.0);
    let hdr = |ui: &mut egui::Ui, width: f32, label: &str| {
        fixed_cell(ui, width, 15.0, |ui| {
            ui.label(
                egui::RichText::new(label)
                    .size(10.5)
                    .strong()
                    .color(egui_colors::TEXT_MUTED),
            );
        });
    };

    let mut clicked = None;
    let salt = if team == CgTeam::Axis {
        "db_sb_axis"
    } else {
        "db_sb_allies"
    };
    egui::ScrollArea::vertical()
        .id_salt(salt)
        .max_height(body_h)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width(inner_w);
            egui::Grid::new(format!("{salt}_grid"))
                .num_columns(6)
                .striped(true)
                .min_col_width(16.0)
                .spacing([SP, 3.0])
                .show(ui, |ui| {
                    hdr(ui, RNK_W, "RNK");
                    hdr(ui, name_w, "NAME");
                    hdr(ui, CLS_W, "CLS");
                    hdr(ui, XP_W, "XP");
                    hdr(ui, KD_W, "K/D");
                    hdr(ui, PING_W, "PING");
                    ui.end_row();
                    for p in players {
                        let is_self = p.client_num == local_client;
                        fixed_cell(ui, RNK_W, 17.0, |ui| {
                            if let Some(rank_tex) = icons.rank(p.rank) {
                                draw_icon(ui, rank_tex, egui::vec2(14.0, 14.0))
                                    .on_hover_text(rank_title(p.team, p.rank));
                            } else {
                                ui.label(
                                    egui::RichText::new(rank_short(p.team, p.rank))
                                        .size(10.0)
                                        .color(team_label(p.team).1),
                                );
                            }
                        });
                        fixed_cell(ui, name_w, 17.0, |ui| {
                            let display = if is_self {
                                format!("^3* ^7{}", p.name)
                            } else {
                                p.name.clone()
                            };
                            if label_quake_colored(ui, &display)
                                .interact(egui::Sense::click())
                                .clicked()
                            {
                                clicked = Some(p.client_num);
                            }
                        });
                        let cls = ui_class(p.class);
                        fixed_cell(ui, CLS_W, 17.0, |ui| {
                            if let Some(cls_tex) = icons.class(cls) {
                                let _ = draw_icon(ui, cls_tex, egui::vec2(14.0, 14.0));
                            } else {
                                ui.label(
                                    egui::RichText::new(cls.short_code())
                                        .size(10.0)
                                        .monospace()
                                        .color(egui_colors::ACCENT_GOLD),
                                );
                            }
                        });
                        fixed_cell(ui, XP_W, 17.0, |ui| {
                            ui.label(
                                egui::RichText::new(p.score.to_string())
                                    .monospace()
                                    .size(11.0)
                                    .color(if is_self {
                                        egui_colors::ACCENT_GOLD
                                    } else {
                                        egui_colors::TEXT_PARCHMENT
                                    }),
                            );
                        });
                        let kd = db.kills.get(&p.client_num).copied().unwrap_or_default();
                        fixed_cell(ui, KD_W, 17.0, |ui| {
                            ui.label(
                                egui::RichText::new(format!("{}/{}", kd.kills, kd.deaths))
                                    .monospace()
                                    .size(10.5),
                            );
                        });
                        fixed_cell(ui, PING_W, 17.0, |ui| {
                            ui.label(
                                egui::RichText::new(p.ping.to_string())
                                    .monospace()
                                    .size(10.5)
                                    .color(egui_colors::TEXT_MUTED),
                            );
                        });
                        ui.end_row();
                    }
                });
        });
    clicked
}

/// Panel 1 (`dbMode == 1`, `teamDebriefPanelButtons`): Left 32% `MISSION` (victory flag portrait,
/// campaign maps / levelshot) + Right 68% `ROLL OF HONOR` (top) & `MISSION STATS` (bottom).
fn render_awards_panel(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &DebriefingState,
    icons: &DebriefIcons,
    preview_levelshot: Option<(egui::TextureId, egui::Vec2)>,
    width: f32,
    height: f32,
) {
    const COL_GAP: f32 = 6.0;
    let left_w = (width * 0.32).clamp(210.0, 340.0).floor();
    let right_w = (width - COL_GAP - left_w).max(360.0);

    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = COL_GAP;
        let mission_title = if db.campaign.is_some() {
            "CAMPAIGN"
        } else {
            "MISSION"
        };
        db_panel_window(
            ui,
            mission_title,
            egui::vec2(left_w, height),
            |ui, body_h| {
                render_mission_panel(ui, state, db, icons, preview_levelshot, body_h);
            },
        );

        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            let show_team_xp = state.match_info.gametype != GT_WOLF_LMS;
            let stats_h = if show_team_xp { 104.0 } else { 0.0 };
            let awards_h = (height - stats_h - if show_team_xp { 6.0 } else { 0.0 }).max(140.0);
            db_panel_window(
                ui,
                "ROLL OF HONOR",
                egui::vec2(right_w, awards_h),
                |ui, body_h| {
                    awards_panel(ui, state, db, icons, body_h);
                },
            );
            if show_team_xp {
                db_panel_window(
                    ui,
                    "MISSION STATS",
                    egui::vec2(right_w, stats_h),
                    |ui, _| {
                        team_xp_panel(ui, state, icons);
                    },
                );
            }
        });
    });
}

/// Left column of `AWARDS` (`debriefMissionTitleWindow` + `debriefMissionImage` +
/// `debriefMissionMaps`).
fn render_mission_panel(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &DebriefingState,
    icons: &DebriefIcons,
    preview_levelshot: Option<(egui::TextureId, egui::Vec2)>,
    body_h: f32,
) {
    let avail_w = ui.available_width().max(180.0);
    let winner = state.match_info.winner;
    let accent = winner
        .filter(|t| matches!(t, CgTeam::Axis | CgTeam::Allies))
        .map_or(egui_colors::ACCENT_GOLD, |t| team_label(t).1);

    egui::ScrollArea::vertical()
        .id_salt("db_mission_scroll")
        .max_height(body_h)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width((avail_w - 6.0).max(160.0));
            ui.vertical_centered(|ui| {
                if let Some(win_team) = winner
                    && let Some(flag_tex) = icons.win_flag(win_team)
                {
                    egui::Frame::new()
                        .fill(egui_colors::BG_DARK)
                        .stroke(egui::Stroke::new(1.0, accent))
                        .corner_radius(egui::CornerRadius::ZERO)
                        .inner_margin(egui::Margin::same(2))
                        .show(ui, |ui| {
                            let _ = draw_icon(ui, flag_tex, egui::vec2(avail_w - 24.0, 120.0));
                        });
                    ui.add_space(4.0);
                }
                let used_wordmark = winner.is_some_and(|t| {
                    if let (Some(team_tex), Some(win_tex)) = (icons.win_text(t), icons.text_win) {
                        ui.horizontal(|ui| {
                            let _ = draw_icon(ui, team_tex, egui::vec2(88.0, 24.0));
                            let _ = draw_icon(ui, win_tex, egui::vec2(58.0, 24.0));
                        });
                        true
                    } else {
                        false
                    }
                });
                if !used_wordmark {
                    ui.label(
                        egui::RichText::new(win_string(winner))
                            .strong()
                            .size(18.0)
                            .color(accent),
                    );
                }
            });
            ui.add_space(6.0);
            if db.campaign.is_some() {
                ui.separator();
                campaign_panel(ui, state, db, icons);
            } else if let Some(shot) = preview_levelshot {
                ui.separator();
                ui.vertical_centered(|ui| {
                    let _ = draw_icon(ui, shot, egui::vec2(avail_w - 16.0, 130.0));
                });
                if !state.match_info.map_name.trim().is_empty() {
                    ui.add_space(3.0);
                    ui.label(
                        egui::RichText::new(format!(
                            "Map: {} ({})",
                            state.match_info.map_name.trim(),
                            gametype_label(state.match_info.gametype)
                        ))
                        .size(10.5)
                        .color(egui_colors::TEXT_MUTED),
                    );
                }
            }
        });
}

/// Panel 2 (`dbMode == 2`, `debriefPanelButtons`): Left 32% `PLAYER STATS` (selected player info,
/// 7 skills, hit regions, weapon stats) + Right 68% `PLAYERS` (11-column clickable table).
fn render_stats_panel(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &mut DebriefingState,
    icons: &DebriefIcons,
    width: f32,
    height: f32,
    sends: &mut Vec<String>,
) {
    const COL_GAP: f32 = 6.0;
    let left_w = (width * 0.34).clamp(240.0, 380.0).floor();
    let right_w = (width - COL_GAP - left_w).max(360.0);

    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = COL_GAP;
        db_panel_window(
            ui,
            "PLAYER STATS",
            egui::vec2(left_w, height),
            |ui, body_h| {
                render_player_stats_card(ui, state, db, icons, body_h);
            },
        );
        db_panel_window(ui, "PLAYERS", egui::vec2(right_w, height), |ui, body_h| {
            player_list(ui, state, db, icons, body_h, sends);
        });
    });
}

/// Left column of `STATS` (`debriefPlayerInfoWindow`): player summary, 7 skills, hit regions, and
/// `Weapon Stats` table (`Name | Shots | Hits | Kills | Acc`).
fn render_player_stats_card(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &DebriefingState,
    icons: &DebriefIcons,
    body_h: f32,
) {
    let avail_w = ui.available_width().max(200.0);
    let inner_w = (avail_w - 8.0).max(180.0);
    egui::ScrollArea::vertical()
        .id_salt("db_player_stats_scroll")
        .max_height(body_h)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width(inner_w);
            let Some(p) = state.players.get(&db.selected_client) else {
                ui.label(
                    egui::RichText::new("Select a player to inspect stats.")
                        .color(egui_colors::TEXT_MUTED),
                );
                return;
            };
            ui.horizontal(|ui| {
                if let Some(flag) = icons.flag(p.team) {
                    let _ = draw_icon(ui, flag, egui::vec2(20.0, 11.0));
                }
                label_quake_colored(ui, &p.name);
            });
            ui.add_space(2.0);
            let time_str = db
                .times
                .get(&p.client_num)
                .map_or_else(|| "-".to_owned(), |t| fmt_time(t.2));
            let (acc_str, hs_str) = db.accuracies.get(&p.client_num).map_or_else(
                || ("-".to_owned(), "-".to_owned()),
                |(a, hs)| (format!("{a:.1}%"), format!("{hs:.1}%")),
            );
            egui::Grid::new("db_pinfo_meta")
                .num_columns(2)
                .spacing([8.0, 1.0])
                .show(ui, |ui| {
                    let row = |ui: &mut egui::Ui, k: &str, v: String| {
                        ui.label(
                            egui::RichText::new(k)
                                .size(10.5)
                                .color(egui_colors::TEXT_MUTED),
                        );
                        ui.label(
                            egui::RichText::new(v)
                                .size(10.5)
                                .monospace()
                                .color(egui_colors::TEXT_PARCHMENT),
                        );
                        ui.end_row();
                    };
                    row(ui, "Rank:", rank_title(p.team, p.rank).to_owned());
                    row(ui, "Time:", time_str);
                    row(ui, "XP:", p.score.to_string());
                    row(ui, "ACC / HS:", format!("{acc_str} / {hs_str}"));
                });

            ui.add_space(4.0);
            ui.separator();
            skills_panel(ui, state, db, icons);

            if let Some(ws) = &db.weapon_stats {
                ui.add_space(4.0);
                ui.separator();
                ui.label(
                    egui::RichText::new(format!(
                        "HIT REGIONS  H:{}  A:{}  B:{}  L:{}",
                        ws.hit_regions[0], ws.hit_regions[1], ws.hit_regions[2], ws.hit_regions[3]
                    ))
                    .size(10.5)
                    .monospace()
                    .color(egui_colors::TEXT_PARCHMENT),
                );
                ui.add_space(3.0);
                ui.label(
                    egui::RichText::new("WEAPON STATS")
                        .size(10.5)
                        .strong()
                        .color(egui_colors::ACCENT_GOLD),
                );
                const W_SP: f32 = 4.0;
                const SHOTS_W: f32 = 38.0;
                const HITS_W: f32 = 34.0;
                const KILLS_W: f32 = 32.0;
                const ACC_W: f32 = 40.0;
                let weap_w =
                    (inner_w - (SHOTS_W + HITS_W + KILLS_W + ACC_W) - W_SP * 4.0).max(60.0);
                let hdr = |ui: &mut egui::Ui, w: f32, lbl: &str| {
                    fixed_cell(ui, w, 14.0, |ui| {
                        ui.label(
                            egui::RichText::new(lbl)
                                .size(10.0)
                                .strong()
                                .color(egui_colors::TEXT_MUTED),
                        );
                    });
                };
                egui::Grid::new("db_weapons")
                    .num_columns(5)
                    .striped(true)
                    .min_col_width(20.0)
                    .spacing([W_SP, 2.0])
                    .show(ui, |ui| {
                        hdr(ui, weap_w, "Name");
                        hdr(ui, SHOTS_W, "Shots");
                        hdr(ui, HITS_W, "Hits");
                        hdr(ui, KILLS_W, "Kills");
                        hdr(ui, ACC_W, "Acc");
                        ui.end_row();
                        for &(w, shots, hits, kills) in &ws.weapons {
                            fixed_cell(ui, weap_w, 15.0, |ui| {
                                ui.label(egui::RichText::new(WEAPON_STATS_INFO[w].1).size(10.5));
                            });
                            fixed_cell(ui, SHOTS_W, 15.0, |ui| {
                                ui.label(
                                    egui::RichText::new(shots.to_string())
                                        .monospace()
                                        .size(10.5),
                                );
                            });
                            fixed_cell(ui, HITS_W, 15.0, |ui| {
                                ui.label(
                                    egui::RichText::new(hits.to_string()).monospace().size(10.5),
                                );
                            });
                            fixed_cell(ui, KILLS_W, 15.0, |ui| {
                                ui.label(
                                    egui::RichText::new(kills.to_string())
                                        .monospace()
                                        .size(10.5),
                                );
                            });
                            fixed_cell(ui, ACC_W, 15.0, |ui| {
                                ui.label(
                                    egui::RichText::new(if shots > 0 {
                                        format!("{:.0}%", hits as f32 * 100.0 / shots as f32)
                                    } else {
                                        "-".to_owned()
                                    })
                                    .monospace()
                                    .size(10.5),
                                );
                            });
                            ui.end_row();
                        }
                    });
            }
        });
}

/// Right column of `STATS` (`debriefPlayerListWindow`): 11-column original `cg_debriefing.c` table
/// (`Rank | Name | Time | K | A | D | G | SK | TK | TG | XP`).
fn player_list(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &mut DebriefingState,
    icons: &DebriefIcons,
    body_h: f32,
    sends: &mut Vec<String>,
) {
    let avail_w = ui.available_width().max(320.0);
    let inner_w = (avail_w - 10.0).max(300.0);
    let mut players: Vec<_> = state
        .players
        .values()
        .filter(|p| matches!(p.team, CgTeam::Axis | CgTeam::Allies))
        .collect();
    players.sort_by(|a, b| b.score.cmp(&a.score).then(a.client_num.cmp(&b.client_num)));

    const COL_SPACING_X: f32 = 4.0;
    const RNK_W: f32 = 24.0;
    const TIME_W: f32 = 38.0;
    const STAT_W: f32 = 24.0;
    const XP_W: f32 = 38.0;
    const FIXED_SUM: f32 = RNK_W + TIME_W + STAT_W * 7.0 + XP_W;
    let player_w = (inner_w - FIXED_SUM - COL_SPACING_X * 10.0).max(80.0);

    let hdr = |ui: &mut egui::Ui, width: f32, label: &str| {
        fixed_cell(ui, width, 15.0, |ui| {
            ui.label(
                egui::RichText::new(label)
                    .size(10.0)
                    .strong()
                    .color(egui_colors::TEXT_MUTED),
            );
        });
    };

    egui::ScrollArea::vertical()
        .id_salt("db_players")
        .max_height(body_h)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width(inner_w);
            egui::Grid::new("db_players_grid")
                .num_columns(11)
                .striped(true)
                .min_col_width(16.0)
                .spacing([COL_SPACING_X, 3.0])
                .show(ui, |ui| {
                    hdr(ui, RNK_W, "RNK");
                    hdr(ui, player_w, "NAME");
                    hdr(ui, TIME_W, "TIME");
                    hdr(ui, STAT_W, "K");
                    hdr(ui, STAT_W, "A");
                    hdr(ui, STAT_W, "D");
                    hdr(ui, STAT_W, "G");
                    hdr(ui, STAT_W, "SK");
                    hdr(ui, STAT_W, "TK");
                    hdr(ui, STAT_W, "TG");
                    hdr(ui, XP_W, "XP");
                    ui.end_row();
                    for p in players {
                        let selected = db.selected_client == p.client_num;
                        fixed_cell(ui, RNK_W, 16.0, |ui| {
                            if let Some(rank_tex) = icons.rank(p.rank) {
                                draw_icon(ui, rank_tex, egui::vec2(15.0, 15.0))
                                    .on_hover_text(rank_title(p.team, p.rank));
                            } else if let Some(flag) = icons.flag(p.team) {
                                let _ = draw_icon(ui, flag, egui::vec2(18.0, 10.0));
                            } else {
                                ui.label(
                                    egui::RichText::new(rank_short(p.team, p.rank))
                                        .size(10.0)
                                        .color(team_label(p.team).1),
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
                        fixed_cell(ui, TIME_W, 16.0, |ui| {
                            ui.label(
                                egui::RichText::new(
                                    db.times
                                        .get(&p.client_num)
                                        .map_or_else(|| "-".to_owned(), |t| fmt_time(t.2)),
                                )
                                .monospace()
                                .size(10.5),
                            );
                        });
                        let kd = db.kills.get(&p.client_num).copied().unwrap_or_default();
                        for val in [
                            kd.kills,
                            kd.assists,
                            kd.deaths,
                            kd.gibs,
                            kd.self_kills,
                            kd.team_kills,
                            kd.team_gibs,
                        ] {
                            fixed_cell(ui, STAT_W, 16.0, |ui| {
                                ui.label(
                                    egui::RichText::new(val.to_string()).monospace().size(10.5),
                                );
                            });
                        }
                        fixed_cell(ui, XP_W, 16.0, |ui| {
                            ui.label(
                                egui::RichText::new(p.score.to_string())
                                    .monospace()
                                    .size(10.5)
                                    .color(if selected {
                                        egui_colors::ACCENT_GOLD
                                    } else {
                                        egui_colors::TEXT_PARCHMENT
                                    }),
                            );
                        });
                        ui.end_row();
                    }
                });
        });
}

fn awards_panel(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &DebriefingState,
    icons: &DebriefIcons,
    max_height: f32,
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
        .max_height(max_height)
        .auto_shrink([false, false])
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
                                let (r, _) = ui.allocate_exact_size(
                                    egui::vec2(14.0, 14.0),
                                    egui::Sense::hover(),
                                );
                                paint_star(ui.painter(), r.center(), 5.0, team_label(row.team).1);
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

/// Panel 3 (`dbMode == 3`, `mapVoteButtons`): full-width `MAP VOTE` window with Left 62%
/// (`Map Name | Votes | Popularity` list + `SEND VOTE`) and Right 38% (Map Info + History graph +
/// Levelshot + `.arena` description).
fn render_map_vote_panel(
    ui: &mut egui::Ui,
    db: &mut DebriefingState,
    voted: bool,
    preview_levelshot: Option<(egui::TextureId, egui::Vec2)>,
    width: f32,
    height: f32,
    sends: &mut Vec<String>,
) {
    let mv_title = if db.map_vote.maps.is_empty() {
        "MAP VOTE".to_owned()
    } else {
        format!(
            "MAP VOTE  —  {}/{} VOTED{}",
            db.map_vote.voters.0,
            db.map_vote.voters.1,
            if db.map_vote.multi {
                "  (PICK UP TO 3)"
            } else {
                ""
            }
        )
    };
    db_panel_window(ui, &mv_title, egui::vec2(width, height), |ui, body_h| {
        if db.map_vote.maps.is_empty() {
            ui.add_space(12.0);
            ui.label(
                egui::RichText::new("Loading map vote list from server...")
                    .size(12.0)
                    .color(egui_colors::TEXT_MUTED),
            );
            return;
        }
        let avail_w = ui.available_width().max(540.0);
        const GAP: f32 = 8.0;
        let left_w = ((avail_w - GAP) * 0.62).floor();
        let right_w = (avail_w - GAP - left_w).max(200.0);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            render_map_vote_list_pane(ui, &mut db.map_vote, voted, left_w, body_h, sends);
            render_map_vote_info_pane(ui, &db.map_vote, preview_levelshot, right_w, body_h);
        });
    });
}

/// Left pane of `MAP VOTE` (`mapVoteBorder3` + `mapVoteNamesList` + `mapVoteSend`).
fn render_map_vote_list_pane(
    ui: &mut egui::Ui,
    mv: &mut MapVoteState,
    voted: bool,
    width: f32,
    height: f32,
    sends: &mut Vec<String>,
) {
    let total_votes: i32 = mv.votes.iter().copied().sum();
    // Rank top 3 voted maps for ET:Legacy's green highlight gradient (`dbSortedVotedMapsByTotal`).
    let mut ranked: Vec<(usize, i32)> = mv
        .votes
        .iter()
        .enumerate()
        .filter(|&(_, &v)| v > 0)
        .map(|(i, &v)| (i, v))
        .collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));

    // Most recently played map in the list (`cgs.dbMapLastPlayed`).
    let last_played_idx = mv
        .maps
        .iter()
        .enumerate()
        .filter(|(_, m)| m.last_played > 0)
        .min_by_key(|(_, m)| m.last_played)
        .map(|(i, _)| i);

    let pane_frame = egui::Frame::new()
        .fill(egui::Color32::from_rgba_premultiplied(0, 0, 0, 56))
        .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::same(5));

    ui.allocate_ui_with_layout(
        egui::vec2(width, height),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            ui.set_min_size(egui::vec2(width, height));
            ui.set_max_size(egui::vec2(width, height));
            pane_frame.show(ui, |ui| {
                let inner_w = (width - 12.0).max(260.0);
                let inner_h = (height - 12.0).max(160.0);
                ui.set_min_size(egui::vec2(inner_w, inner_h));
                ui.set_max_size(egui::vec2(inner_w, inner_h));

                const PAD_X: f32 = 6.0;
                const SP: f32 = 8.0;
                const CHK_W: f32 = 18.0;
                const VOTES_W: f32 = 72.0;
                const TAG_W: f32 = 36.0;
                const POP_W: f32 = 84.0;
                const HDR_H: f32 = 20.0;
                const FOOTER_H: f32 = 18.0;
                const SEND_H: f32 = 26.0;
                let row_w = (inner_w - 8.0).max(240.0);
                let name_w =
                    (row_w - PAD_X * 2.0 - CHK_W - VOTES_W - TAG_W - POP_W - SP * 4.0).max(90.0);
                let x_chk = PAD_X;
                let x_name = x_chk + CHK_W + SP;
                let x_votes = x_name + name_w + SP;
                let x_tag = x_votes + VOTES_W + SP;
                let x_pop = x_tag + TAG_W + SP;

                // Column headers painted at the exact same X coordinates as the map rows below.
                let (hdr_rect, _) =
                    ui.allocate_exact_size(egui::vec2(row_w, HDR_H), egui::Sense::hover());
                let hdr_painter = ui.painter();
                hdr_painter.rect_filled(hdr_rect, egui::CornerRadius::ZERO, egui_colors::ET_TAB_BG);
                hdr_painter.line_segment(
                    [hdr_rect.left_bottom(), hdr_rect.right_bottom()],
                    egui::Stroke::new(1.0, egui_colors::ET_BORDER),
                );
                let hdr_cy = hdr_rect.center().y;
                let hdr_left = hdr_rect.left();
                for (x, label) in [
                    (x_name, "MAP NAME"),
                    (x_votes, "VOTES"),
                    (x_pop, "POPULARITY"),
                ] {
                    hdr_painter.text(
                        egui::pos2(hdr_left + x, hdr_cy),
                        egui::Align2::LEFT_CENTER,
                        label,
                        egui::FontId::proportional(10.5),
                        egui_colors::TEXT_MUTED,
                    );
                }
                ui.add_space(3.0);

                let list_h = (inner_h - HDR_H - FOOTER_H - SEND_H - 14.0).max(90.0);
                let mut clicked_row: Option<(usize, i32)> = None;
                const ROW_H: f32 = 26.0;
                const CHK_BOX: f32 = 14.0;
                egui::ScrollArea::vertical()
                    .id_salt("db_map_vote_scroll")
                    .max_height(list_h)
                    .min_scrolled_height(list_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.set_width(row_w);
                        for (i, m) in mv.maps.iter().enumerate() {
                            let votes = mv.votes.get(i).copied().unwrap_or(0);
                            let pick_rank = mv.picks.iter().position(|&p| p == m.id);
                            let selected = mv.selected_map == Some(i);
                            let name = mv
                                .display_names
                                .get(&m.bsp)
                                .map_or(m.bsp.as_str(), String::as_str);
                            let top_rank = ranked.iter().take(3).position(|&(idx, _)| idx == i);
                            let vote_color = match top_rank {
                                Some(0) => egui::Color32::from_rgb(80, 235, 95),
                                Some(1) => egui::Color32::from_rgb(130, 200, 110),
                                Some(2) => egui::Color32::from_rgb(180, 195, 115),
                                _ => egui_colors::TEXT_PARCHMENT,
                            };
                            // Fixed-size row rect painted directly so hover/selection never shifts
                            // layout by a single pixel.
                            let (row_rect, row_resp) = ui.allocate_exact_size(
                                egui::vec2(row_w, ROW_H),
                                egui::Sense::click(),
                            );
                            let hovered = row_resp.hovered();
                            let row_bg = if selected {
                                egui::Color32::from_rgba_unmultiplied(92, 112, 92, 110)
                            } else if hovered {
                                egui_colors::BG_HOVER
                            } else if pick_rank.is_some() {
                                egui::Color32::from_rgba_unmultiplied(154, 128, 56, 52)
                            } else if i & 1 == 1 {
                                egui::Color32::from_rgba_unmultiplied(255, 255, 255, 11)
                            } else {
                                egui::Color32::TRANSPARENT
                            };
                            let name_color = if selected || hovered || pick_rank.is_some() {
                                egui_colors::ET_TEXT_HOVER
                            } else {
                                egui_colors::TEXT_PARCHMENT
                            };
                            let name_galley = ui.ctx().fonts_mut(|f| {
                                f.layout_job(quake_colored_layout_job(
                                    name,
                                    egui::FontId::proportional(12.0),
                                    name_color,
                                ))
                            });
                            let painter = ui.painter();
                            if row_bg != egui::Color32::TRANSPARENT {
                                painter.rect_filled(row_rect, egui::CornerRadius::ZERO, row_bg);
                            }
                            if pick_rank.is_some() {
                                let accent_rect = egui::Rect::from_min_size(
                                    row_rect.min,
                                    egui::vec2(2.0, row_rect.height()),
                                );
                                painter.rect_filled(
                                    accent_rect,
                                    egui::CornerRadius::ZERO,
                                    egui_colors::ACCENT_GOLD,
                                );
                            }
                            if selected || hovered {
                                let stroke_col = if selected {
                                    egui_colors::ET_BORDER_HOVER
                                } else {
                                    egui_colors::ET_BORDER
                                };
                                painter.rect_stroke(
                                    row_rect,
                                    egui::CornerRadius::ZERO,
                                    egui::Stroke::new(1.0, stroke_col),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            let cy = row_rect.center().y;
                            let left = row_rect.left();
                            let chk_rect = egui::Rect::from_center_size(
                                egui::pos2(left + x_chk + CHK_BOX * 0.5, cy),
                                egui::vec2(CHK_BOX, CHK_BOX),
                            );
                            paint_map_vote_checkbox(painter, chk_rect, mv.multi, pick_rank);

                            // Clip map name to its column so long names never bleed into VOTES.
                            let name_clip = egui::Rect::from_min_max(
                                egui::pos2(left + x_name, row_rect.top()),
                                egui::pos2(left + x_name + name_w, row_rect.bottom()),
                            );
                            let name_pos =
                                egui::pos2(left + x_name, cy - name_galley.size().y * 0.5);
                            painter.with_clip_rect(name_clip).galley(
                                name_pos,
                                name_galley,
                                name_color,
                            );

                            let pct = if total_votes > 0 {
                                (votes * 100) / total_votes
                            } else {
                                0
                            };
                            painter.text(
                                egui::pos2(left + x_votes, cy),
                                egui::Align2::LEFT_CENTER,
                                format!("{pct:>3}% ({votes})"),
                                egui::FontId::monospace(11.0),
                                vote_color,
                            );

                            if last_played_idx == Some(i) {
                                painter.text(
                                    egui::pos2(left + x_tag, cy),
                                    egui::Align2::LEFT_CENTER,
                                    "LAST",
                                    egui::FontId::proportional(10.0),
                                    egui_colors::ACCENT_GOLD,
                                );
                            } else if m.times_played <= NEW_MAP_PLAYED_THRESHOLD {
                                painter.text(
                                    egui::pos2(left + x_tag, cy),
                                    egui::Align2::LEFT_CENTER,
                                    "NEW",
                                    egui::FontId::proportional(10.0),
                                    egui::Color32::from_rgb(90, 215, 235),
                                );
                            }

                            let bar_rect = egui::Rect::from_min_size(
                                egui::pos2(left + x_pop, cy - 5.0),
                                egui::vec2(POP_W, 10.0),
                            );
                            painter.rect_filled(
                                bar_rect,
                                egui::CornerRadius::ZERO,
                                egui_colors::BG_DARK,
                            );
                            let frac = map_popularity_fraction(mv, i);
                            if frac > 0.0 {
                                let fill_w = (bar_rect.width() * frac).max(2.0);
                                let fill_rect = egui::Rect::from_min_size(
                                    bar_rect.min,
                                    egui::vec2(fill_w, bar_rect.height()),
                                );
                                painter.rect_filled(
                                    fill_rect,
                                    egui::CornerRadius::ZERO,
                                    popularity_color(frac),
                                );
                            }
                            painter.rect_stroke(
                                bar_rect,
                                egui::CornerRadius::ZERO,
                                egui::Stroke::new(1.0, egui_colors::ET_BORDER),
                                egui::StrokeKind::Inside,
                            );

                            if row_resp.clicked() {
                                clicked_row = Some((i, m.id));
                            }
                        }
                    });

                if let Some((idx, id)) = clicked_row {
                    mv.selected_map = Some(idx);
                    if !voted {
                        if mv.multi {
                            if let Some(pos) = mv.picks.iter().position(|&p| p == id) {
                                mv.picks.remove(pos);
                            } else if mv.picks.len() < 3 {
                                mv.picks.push(id);
                            }
                        } else {
                            mv.picks = vec![id];
                        }
                    }
                }

                // Compact status strip anchoring the bottom `SEND VOTE` button to the map list.
                ui.add_space(4.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(inner_w, FOOTER_H),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.set_min_size(egui::vec2(inner_w, FOOTER_H));
                        ui.set_max_size(egui::vec2(inner_w, FOOTER_H));
                        let map_count = mv.maps.len();
                        let count_str = if map_count == 1 {
                            "1 map".to_owned()
                        } else {
                            format!("{map_count} maps")
                        };
                        ui.label(
                            egui::RichText::new(count_str)
                                .size(10.5)
                                .color(egui_colors::TEXT_MUTED),
                        );
                        ui.label(
                            egui::RichText::new("•")
                                .size(10.5)
                                .color(egui_colors::TEXT_MUTED),
                        );
                        if voted {
                            ui.label(
                                egui::RichText::new("Vote submitted — waiting for next map")
                                    .size(10.5)
                                    .color(egui_colors::ACCENT_COMPATIBLE),
                            );
                        } else if mv.picks.is_empty() {
                            let hint = if mv.multi {
                                "Click up to 3 maps to pick your votes"
                            } else {
                                "Click a map to select your vote"
                            };
                            ui.label(
                                egui::RichText::new(hint)
                                    .size(10.5)
                                    .color(egui_colors::TEXT_MUTED),
                            );
                        } else {
                            let picked_names: Vec<&str> = mv
                                .picks
                                .iter()
                                .filter_map(|&pid| mv.maps.iter().find(|m| m.id == pid))
                                .map(|m| {
                                    mv.display_names
                                        .get(&m.bsp)
                                        .map_or(m.bsp.as_str(), String::as_str)
                                })
                                .collect();
                            let prefix = if mv.picks.len() > 1 {
                                "Picks: "
                            } else {
                                "Selected: "
                            };
                            ui.label(
                                egui::RichText::new(prefix)
                                    .size(10.5)
                                    .color(egui_colors::TEXT_MUTED),
                            );
                            let joined = picked_names.join(", ");
                            ui.add(
                                egui::Label::new(quake_colored_layout_job(
                                    &joined,
                                    egui::FontId::proportional(10.5),
                                    egui_colors::ACCENT_GOLD,
                                ))
                                .wrap_mode(egui::TextWrapMode::Truncate),
                            );
                        }
                    },
                );

                // Bottom full-width `SEND VOTE` button (`mapVoteSend`).
                ui.add_space(3.0);
                let send_label = if voted {
                    "VOTE CAST".to_owned()
                } else if mv.multi {
                    if mv.picks.is_empty() {
                        "SEND VOTE (PICK UP TO 3)".to_owned()
                    } else {
                        format!("SEND VOTE ({}/3)", mv.picks.len())
                    }
                } else if mv.picks.is_empty() {
                    "SELECT A MAP TO VOTE".to_owned()
                } else {
                    "SEND VOTE".to_owned()
                };
                let can_send = !voted && !mv.picks.is_empty();
                if ui
                    .add_enabled_ui(can_send, |ui| {
                        et_primary_button(ui, &send_label, egui::vec2(inner_w, SEND_H))
                    })
                    .inner
                    .clicked()
                    && let Some(cmd) = mapvote_command(mv.multi, &mv.picks)
                {
                    mv.sent = Some(cmd.clone());
                    sends.push(cmd);
                }
            });
        },
    );
}

/// Right pane of `MAP VOTE` (`mapVoteBorder1` info + history graph, `mapVoteBorder2` levelshot +
/// `.arena` description).
fn render_map_vote_info_pane(
    ui: &mut egui::Ui,
    mv: &MapVoteState,
    preview_levelshot: Option<(egui::TextureId, egui::Vec2)>,
    width: f32,
    height: f32,
) {
    let sel_idx = mv.selected_map.filter(|&i| i < mv.maps.len()).unwrap_or(0);
    let Some(entry) = mv.maps.get(sel_idx) else {
        return;
    };
    let display_name = mv
        .display_names
        .get(&entry.bsp)
        .map_or(entry.bsp.as_str(), String::as_str);
    let total_votes: i32 = mv.votes.iter().copied().sum();
    let votes = mv.votes.get(sel_idx).copied().unwrap_or(0);
    let pct = if total_votes > 0 {
        (votes * 100) / total_votes
    } else {
        0
    };
    let last_played_idx = mv
        .maps
        .iter()
        .enumerate()
        .filter(|(_, m)| m.last_played > 0)
        .min_by_key(|(_, m)| m.last_played)
        .map(|(i, _)| i);

    const BOX_GAP: f32 = 6.0;
    let box_frame = || {
        egui::Frame::new()
            .fill(egui::Color32::from_rgba_premultiplied(0, 0, 0, 56))
            .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
            .corner_radius(egui::CornerRadius::ZERO)
            .inner_margin(egui::Margin::same(6))
    };

    ui.allocate_ui_with_layout(
        egui::vec2(width, height),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            ui.set_min_size(egui::vec2(width, height));
            ui.set_max_size(egui::vec2(width, height));
            let iw = (width - 14.0).max(150.0);

            // Top info box (`mapVoteBorder1`): sized tightly to content so there is no dead void.
            box_frame().show(ui, |ui| {
                ui.set_width(iw);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Label::new(quake_colored_layout_job(
                            display_name,
                            egui::FontId::proportional(13.0),
                            egui_colors::ET_TEXT_HOVER,
                        ))
                        .wrap_mode(egui::TextWrapMode::Truncate),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if last_played_idx == Some(sel_idx) {
                            ui.label(
                                egui::RichText::new("LAST PLAYED")
                                    .size(9.5)
                                    .strong()
                                    .color(egui_colors::ACCENT_GOLD),
                            );
                        } else if entry.times_played <= NEW_MAP_PLAYED_THRESHOLD {
                            ui.label(
                                egui::RichText::new("NEW")
                                    .size(9.5)
                                    .strong()
                                    .color(egui::Color32::from_rgb(90, 215, 235)),
                            );
                        }
                    });
                });
                ui.separator();
                let last_str = if entry.last_played <= 0 {
                    "Never".to_owned()
                } else if entry.last_played == 1 {
                    "1 map ago".to_owned()
                } else {
                    format!("{} maps ago", entry.last_played)
                };
                egui::Grid::new("db_mv_info_grid")
                    .num_columns(2)
                    .spacing([10.0, 2.0])
                    .show(ui, |ui| {
                        let kv = |ui: &mut egui::Ui, k: &str, v: String, c: egui::Color32| {
                            ui.label(
                                egui::RichText::new(k)
                                    .size(10.5)
                                    .color(egui_colors::TEXT_MUTED),
                            );
                            ui.label(egui::RichText::new(v).size(10.5).monospace().color(c));
                            ui.end_row();
                        };
                        kv(
                            ui,
                            "Votes:",
                            format!("{votes} ({pct}%)"),
                            if votes > 0 {
                                egui_colors::ACCENT_COMPATIBLE
                            } else {
                                egui_colors::TEXT_PARCHMENT
                            },
                        );
                        kv(ui, "Last Played:", last_str, egui_colors::TEXT_PARCHMENT);
                        kv(
                            ui,
                            "Times Played:",
                            entry.times_played.to_string(),
                            egui_colors::TEXT_PARCHMENT,
                        );
                        if let Some(Some(bias)) = mv.biases.get(sel_idx) {
                            let (bias_txt, bias_col) = format_map_bias(*bias);
                            kv(ui, "Map Bias:", bias_txt, bias_col);
                        }
                    });
                if !mv.history.is_empty() {
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new("RECENT HISTORY")
                            .size(9.5)
                            .strong()
                            .color(egui_colors::TEXT_MUTED),
                    );
                    ui.add_space(2.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
                        let sel_i32 = sel_idx as i32;
                        for (ago, &h) in mv.history.iter().rev().take(48).enumerate() {
                            let (sq, resp) =
                                ui.allocate_exact_size(egui::vec2(5.0, 8.0), egui::Sense::hover());
                            let color = if h == sel_i32 {
                                egui_colors::ACCENT_COMPATIBLE
                            } else {
                                egui_colors::TEXT_MUTED.gamma_multiply(0.45)
                            };
                            ui.painter()
                                .rect_filled(sq, egui::CornerRadius::ZERO, color);
                            if let Ok(idx) = usize::try_from(h)
                                && let Some(hist_map) = mv.maps.get(idx)
                            {
                                let n = ago + 1;
                                let suffix = if n == 1 { "map ago" } else { "maps ago" };
                                resp.on_hover_text(format!("{} ({n} {suffix})", hist_map.bsp));
                            }
                        }
                    });
                }
            });

            ui.add_space(BOX_GAP);

            // Bottom preview box (`mapVoteBorder2`: levelshot + `.arena` description) fills the
            // remaining height cleanly.
            let preview_h = ui.available_height().max(120.0);
            ui.allocate_ui_with_layout(
                egui::vec2(width, preview_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_min_size(egui::vec2(width, preview_h));
                    ui.set_max_size(egui::vec2(width, preview_h));
                    box_frame().show(ui, |ui| {
                        let ih = (preview_h - 14.0).max(90.0);
                        ui.set_min_size(egui::vec2(iw, ih));
                        ui.set_max_size(egui::vec2(iw, ih));

                        let shot_h = (iw * 0.56).clamp(112.0, (ih * 0.62).max(112.0));
                        if let Some((tex_id, natural)) = preview_levelshot {
                            let (rect, _) = ui
                                .allocate_exact_size(egui::vec2(iw, shot_h), egui::Sense::hover());
                            let painter = ui.painter();
                            painter.rect_filled(
                                rect,
                                egui::CornerRadius::ZERO,
                                egui_colors::BG_DARK,
                            );
                            let inner = rect.shrink(2.0);
                            let img_size = if natural.x > 0.0 && natural.y > 0.0 {
                                let scale =
                                    (inner.width() / natural.x).min(inner.height() / natural.y);
                                egui::vec2(
                                    (natural.x * scale).max(1.0),
                                    (natural.y * scale).max(1.0),
                                )
                            } else {
                                inner.size()
                            };
                            let img_rect = egui::Rect::from_center_size(inner.center(), img_size);
                            painter.image(
                                tex_id,
                                img_rect,
                                egui::Rect::from_min_max(
                                    egui::pos2(0.0, 0.0),
                                    egui::pos2(1.0, 1.0),
                                ),
                                egui::Color32::WHITE,
                            );
                            painter.rect_stroke(
                                rect,
                                egui::CornerRadius::ZERO,
                                egui::Stroke::new(1.0, egui_colors::ET_BORDER),
                                egui::StrokeKind::Inside,
                            );
                        } else {
                            let (rect, _) = ui
                                .allocate_exact_size(egui::vec2(iw, shot_h), egui::Sense::hover());
                            let title_galley = ui.ctx().fonts_mut(|f| {
                                f.layout_job(quake_colored_layout_job(
                                    display_name,
                                    egui::FontId::proportional(14.0),
                                    egui_colors::ET_TEXT_HOVER,
                                ))
                            });
                            let painter = ui.painter();
                            painter.rect_filled(
                                rect,
                                egui::CornerRadius::ZERO,
                                egui_colors::BG_DARK,
                            );
                            painter.rect_stroke(
                                rect,
                                egui::CornerRadius::ZERO,
                                egui::Stroke::new(1.0, egui_colors::ET_BORDER),
                                egui::StrokeKind::Inside,
                            );
                            // Subtle tactical corner brackets inside the preview frame.
                            let arm = 9.0;
                            let inset = 5.0;
                            let bracket = egui::Stroke::new(1.0, egui_colors::ET_BORDER_HOVER);
                            let r = rect.shrink(inset);
                            for (corner, dx, dy) in [
                                (r.left_top(), arm, arm),
                                (r.right_top(), -arm, arm),
                                (r.left_bottom(), arm, -arm),
                                (r.right_bottom(), -arm, -arm),
                            ] {
                                painter.line_segment(
                                    [corner, egui::pos2(corner.x + dx, corner.y)],
                                    bracket,
                                );
                                painter.line_segment(
                                    [corner, egui::pos2(corner.x, corner.y + dy)],
                                    bracket,
                                );
                            }
                            let center = rect.center();
                            let title_pos = egui::pos2(
                                center.x - title_galley.size().x * 0.5,
                                center.y - title_galley.size().y - 2.0,
                            );
                            painter.with_clip_rect(rect.shrink(10.0)).galley(
                                title_pos,
                                title_galley,
                                egui_colors::ET_TEXT_HOVER,
                            );
                            painter.text(
                                egui::pos2(center.x, center.y + 8.0),
                                egui::Align2::CENTER_CENTER,
                                format!("maps/{}.bsp", entry.bsp),
                                egui::FontId::monospace(10.0),
                                egui_colors::TEXT_MUTED,
                            );
                            painter.text(
                                egui::pos2(center.x, center.y + 24.0),
                                egui::Align2::CENTER_CENTER,
                                "No levelshot available",
                                egui::FontId::proportional(9.5),
                                egui_colors::TEXT_MUTED.gamma_multiply(0.7),
                            );
                        }
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new("BRIEFING")
                                .size(9.5)
                                .strong()
                                .color(egui_colors::TEXT_MUTED),
                        );
                        ui.add_space(2.0);
                        let desc_h = ui.available_height().max(28.0);
                        let desc_w = (iw - 8.0).max(120.0);
                        egui::ScrollArea::vertical()
                            .id_salt("db_mv_desc_scroll")
                            .max_height(desc_h)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.set_width(desc_w);
                                if let Some(desc) = mv.descriptions.get(&entry.bsp) {
                                    let mut job = quake_colored_layout_job(
                                        desc,
                                        egui::FontId::proportional(11.0),
                                        egui_colors::TEXT_PARCHMENT,
                                    );
                                    job.wrap.max_width = desc_w;
                                    ui.add(
                                        egui::Label::new(job).wrap_mode(egui::TextWrapMode::Wrap),
                                    );
                                } else {
                                    ui.label(
                                        egui::RichText::new("No map briefing available.")
                                            .size(10.5)
                                            .italics()
                                            .color(egui_colors::TEXT_MUTED),
                                    );
                                }
                            });
                    });
                },
            );
        },
    );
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
            concat!(
                "{\n name \"North Africa\"\n shortname \"cmpgn_na\"\n",
                " maps \"oasis;radar;battery\"\n}\n",
            ),
        )
        .unwrap();
        // Stock `oasis.arena` has a Windows-1252 apostrophe (0x92) and `radar.arena` has
        // 0xFC (`ü`).
        let mut arena =
            b"{\n map \"oasis\"\n longname \"Siwa Oasis\"\n alliedwintext \"High Command".to_vec();
        arena.extend_from_slice(b"\x92s\"\n}\n");
        std::fs::write(scripts.join("oasis.arena"), arena).unwrap();
        std::fs::write(
            scripts.join("radar.arena"),
            b"{\n map \"radar\"\n longname \"W\xfcrzburg Radar\"\n}\n",
        )
        .unwrap();
        let vfs = Vfs::mount(etgold_vfs::VfsConfig::new(&root, &root, "etmain")).unwrap();
        let campaign = locate_campaign(&vfs, "cmpgn_na").expect("campaign");
        assert_eq!(campaign.name, "North Africa");
        assert_eq!(
            campaign.maps,
            vec![
                ("oasis".to_owned(), "Siwa Oasis".to_owned()),
                ("radar".to_owned(), "Würzburg Radar".to_owned()),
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

    #[test]
    fn immaplist_uses_cs_modinfo_skill_rating_and_bounded_history_requests() {
        let mut db = DebriefingState::default();
        // ET:Legacy transmits `g_skillRating` in `CS_MODINFO` (`R`), not `CS_SERVERINFO`.
        db.apply_server_command(&tok(r"cs 40 \X\0\R\2\M\0.500\MV\1\fp\0"));
        db.reset_round(0);
        assert!(
            db.modinfo.contains(r"\R\2"),
            "reset_round must keep CS_MODINFO for the intermission"
        );
        db.apply_server_command(&tok("immaplist 16 oasis 0 2 5 0.512 goldrush 3 4 9 0.487"));
        assert!(db.map_vote.multi);
        assert_eq!(db.map_vote.maps.len(), 2);
        assert_eq!(db.map_vote.maps[0].bsp, "oasis");
        assert_eq!(db.map_vote.maps[0].id, 0);
        assert_eq!(db.map_vote.maps[1].bsp, "goldrush");
        assert_eq!(db.map_vote.maps[1].id, 3);
        assert_eq!(db.map_vote.maps[1].last_played, 4);
        assert_eq!(db.map_vote.maps[1].times_played, 9);

        // Next request is `imvotetally`, then `immaphistory` bounded to `MAX_HISTORY_REQUESTS`.
        assert_eq!(
            db.next_info_request(GT_WOLF_MAPVOTE).as_deref(),
            Some("imvotetally")
        );
        db.apply_server_command(&tok("imvotetally 3 8 2 2 1"));
        assert_eq!(db.map_vote.voters, (3, 8));
        assert_eq!(db.map_vote.votes, vec![2, 1]);
        for _ in 0..MAX_HISTORY_REQUESTS {
            let cmd = db
                .next_info_request(GT_WOLF_MAPVOTE)
                .expect("immaphistory retry");
            assert_eq!(cmd, "immaphistory");
            db.note_request(&cmd);
        }
        assert_eq!(
            db.next_info_request(GT_WOLF_MAPVOTE).as_deref(),
            Some("impt"),
            "missing immaphistory must not stall debriefing stat requests"
        );

        // Fallback detection when neither `CS_MODINFO` nor `CS_SERVERINFO` declares skill rating.
        let rated_args = tok("immaplist 0 oasis 1 2 3 0.500 battery 2 0 1 0.450");
        assert!(detect_immaplist_rating(&rated_args, None));
        assert!(!detect_immaplist_rating(&rated_args, Some(false)));
        let plain_args = tok("immaplist 0 oasis 1 2 3 battery 2 0 1");
        assert!(!detect_immaplist_rating(&plain_args, None));
    }

    #[test]
    fn debrief_panel_cycles_and_map_vote_metadata_helpers_match_original() {
        // Without mapvote: 0 -> 1 -> 2 -> 0 (`CG_Debriefing_NextButton_KeyDown`).
        assert_eq!(DebriefPanel::Scoreboard.next(false), DebriefPanel::Awards);
        assert_eq!(DebriefPanel::Awards.next(false), DebriefPanel::Stats);
        assert_eq!(DebriefPanel::Stats.next(false), DebriefPanel::Scoreboard);
        // With mapvote: 0 -> 1 -> 2 -> 3 -> 0.
        assert_eq!(DebriefPanel::Stats.next(true), DebriefPanel::MapVote);
        assert_eq!(DebriefPanel::MapVote.next(true), DebriefPanel::Scoreboard);

        // History, min_age, biases, and popularity fraction.
        let mut db = DebriefingState::default();
        db.apply_server_command(&tok(r"cs 40 \R\2"));
        db.apply_server_command(&tok("immaplist 0 oasis 0 2 5 0.540 goldrush 1 4 10 0.430"));
        db.apply_server_command(&tok("immaphistory 0 1 1 0 1 1"));
        db.apply_server_command(&tok("imvotetally 2 6 3 1 1"));
        assert_eq!(db.map_vote.min_age, 3);
        assert_eq!(db.map_vote.history, vec![0, 1, 1, 0, 1, 1]);
        assert_eq!(db.map_vote.biases.len(), 2);
        assert!((db.map_vote.biases[0].unwrap() - 0.54).abs() < 1e-4);
        assert!((map_popularity_fraction(&db.map_vote, 0) - 1.0).abs() < 1e-4);
        assert_eq!(format_map_bias(0.54).0, "Axis 54.0%");
        assert_eq!(format_map_bias(0.43).0, "Allies 57.0%");
        assert_eq!(format_map_bias(0.50).0, "50.0% (Even)");

        // Intermission 60-second countdown from `CS_INTERMISSION_START_TIME`.
        let mut state = CGameState::new();
        assert_eq!(intermission_time_left_secs(&state), None);
        state.objective_cs.intermission_start_time_ms = 10_000;
        state.server_time_ms = 25_000;
        assert_eq!(intermission_time_left_secs(&state), Some(45));
        state.server_time_ms = 90_000;
        assert_eq!(intermission_time_left_secs(&state), Some(0));
    }
}
