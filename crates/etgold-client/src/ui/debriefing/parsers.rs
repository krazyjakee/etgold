//! Intermission debriefing parsers: `CS_ENDGAME_STATS`, `imwa`/`impt`/`impkd`/`imws`,
//! `immaplist`/`immaphistory`/`imvotetally`, `.campaign` scripts, and skill XP bars.

use etgold_cgame::{
    CGameState, SK_NUM_SKILLS, SKILL_XP_THRESHOLDS, SkillLevelTable, Team as CgTeam,
};
use etgold_cvar::{CmdArgs, c_atof as atof, c_atoi as atoi};
use etgold_vfs::Vfs;

use crate::ui::stats::WEAPON_STATS_INFO;

use super::{AWARD_NAMES, GT_WOLF_CAMPAIGN, MAX_MAPS_PER_CAMPAIGN};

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

/// A script file as text; stock `.arena` files carry stray Latin-1 bytes (`oasis.arena`), so
/// invalid UTF-8 is replaced rather than rejected.
pub(super) fn read_script(vfs: &Vfs, path: &str) -> Option<String> {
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
