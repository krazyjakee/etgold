//! Parsers for the intermission server commands (`impt`, `impkd`, `imwa`, `imws`, `immaplist`,
//! `immaphistory`, `imvotetally`) and the `CS_ENDGAME_STATS` awards.

use super::*;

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
    pub kills: i32,
    pub assists: i32,
    pub deaths: i32,
    pub gibs: i32,
    pub self_kills: i32,
    pub team_kills: i32,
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

/// `imsr`: `(rating, delta_rating)` per client slot (`CG_Debriefing_ParseSkillRating`).
#[must_use]
pub fn parse_imsr(args: &CmdArgs) -> Vec<(i32, (f32, f32))> {
    etgold_cgame::parse_imsr_pairs(args)
}

/// Formats a debriefing skill rating delta (`+0.42` green, `-0.18` red, `+0.00` muted, or `"-"`).
#[must_use]
pub fn format_skill_rating_delta(delta: Option<f32>) -> (String, egui::Color32) {
    match delta {
        Some(d) if d.is_finite() => {
            let rounded = (d * 100.0).round() / 100.0;
            if rounded > 0.0 {
                (format!("+{rounded:.2}"), egui_colors::ACCENT_COMPATIBLE)
            } else if rounded < 0.0 {
                (format!("{rounded:.2}"), egui_colors::ACCENT_CRIMSON)
            } else {
                ("+0.00".to_owned(), egui_colors::TEXT_MUTED)
            }
        }
        _ => ("-".to_owned(), egui_colors::TEXT_MUTED),
    }
}

/// `impkd0` (first half of the slots) / `impkd1` (second half): 7 values per slot.
#[must_use]
pub fn parse_impkd(args: &CmdArgs, second_half: bool) -> Vec<(i32, KillStats)> {
    let n = args.argc().saturating_sub(1) / 7;
    let base = if second_half { n } else { 0 };
    parse_impkd_with_base(args, base)
}

/// Parses an `impkd*` chunk starting at client slot `base` (7 values per slot).
#[must_use]
pub fn parse_impkd_with_base(args: &CmdArgs, base: usize) -> Vec<(i32, KillStats)> {
    let n = args.argc().saturating_sub(1) / 7;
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
