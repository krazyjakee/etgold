//! Campaign map list (`CG_LocateCampaign`) and skill XP progress bars.

use super::*;

/// `COM_Parse`-style tokens of a `.campaign` script: quoted strings, `{` / `}`, bare words,
/// with `//` and `/* */` comments skipped.
pub(super) fn script_tokens(text: &str) -> Vec<String> {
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
pub(super) fn read_script(vfs: &Vfs, path: &str) -> Option<String> {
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
