//! Shoutcaster overlay logic (ET:Legacy `cg_shoutcastoverlay.c`, `cg_consolecmds.c`
//! `scPlus*` / `scMinus*` / `scReset*` / `scSwapTeamLabels`).
//!
//! Pure helpers for the team name / score bars, the per-team player lists with health, the
//! F1-F12 shoutcaster follow keys and the grenade-trail predicate.

use std::collections::BTreeMap;

use etgold_cvar::strip_colors;
use etgold_net::PlayerState;

use crate::classes::{PlayerClass, SkillCategory, Team};
use crate::objectives::{PlayerInfo, TeamInfoEntry};
use crate::weapons::WeaponId;

/// Players listed per team (`MAX_PLAYERS` in `cg_shoutcastoverlay.c`).
pub const SHOUTCAST_MAX_PLAYERS: usize = 6;
/// Follow key slots (F1-F6 Axis, F7-F12 Allies).
pub const SHOUTCAST_FOLLOW_SLOTS: usize = SHOUTCAST_MAX_PLAYERS * 2;
/// `DEFAULT_HEALTH`.
pub const DEFAULT_HEALTH: i32 = 100;
/// `STAT_HEALTH`.
const STAT_HEALTH: usize = 0;

/// Shoutcaster cvars `(name, ET:Legacy default)` (all `CVAR_ARCHIVE`).
pub const SHOUTCAST_CVARS: &[(&str, &str)] = &[
    ("cg_shoutcasterHud", "Shoutcaster"),
    ("cg_shoutcastTeamNameRed", "Axis"),
    ("cg_shoutcastTeamNameBlue", "Allies"),
    ("cg_shoutcastTeamScoreRed", "0"),
    ("cg_shoutcastTeamScoreBlue", "0"),
    ("cg_shoutcastDrawHealth", "0"),
    ("cg_shoutcastGrenadeTrail", "0"),
];

/// Clients listed for `team` (`CG_DrawShoutcastPlayerList`: slot order, at most six).
#[must_use]
pub fn team_list(players: &BTreeMap<i32, PlayerInfo>, team: Team) -> Vec<i32> {
    players
        .values()
        .filter(|p| p.team == team)
        .map(|p| p.client_num)
        .take(SHOUTCAST_MAX_PLAYERS)
        .collect()
}

/// `players[12]`: F1-F6 follow the Axis list, F7-F12 the Allied list.
#[must_use]
pub fn follow_slots(players: &BTreeMap<i32, PlayerInfo>) -> [Option<i32>; SHOUTCAST_FOLLOW_SLOTS] {
    let mut slots = [None; SHOUTCAST_FOLLOW_SLOTS];
    for (i, c) in team_list(players, Team::Axis).into_iter().enumerate() {
        slots[i] = Some(c);
    }
    for (i, c) in team_list(players, Team::Allies).into_iter().enumerate() {
        slots[SHOUTCAST_MAX_PLAYERS + i] = Some(c);
    }
    slots
}

/// `CG_ShoutcastCheckExecKey`: `follow <client>` for follow key `slot` (`1..=12` = F1-F12).
#[must_use]
pub fn follow_command(players: &BTreeMap<i32, PlayerInfo>, slot: usize) -> Option<String> {
    let index = slot.checked_sub(1)?;
    let client = (*follow_slots(players).get(index)?)?;
    Some(format!("follow {client}"))
}

/// Team label: the override cvar unless it prints empty (`Q_PrintStrlen`), else the team name.
#[must_use]
pub fn team_label(custom: &str, team: Team) -> String {
    if strip_colors(custom).trim().is_empty() {
        match team {
            Team::Axis => "Axis",
            _ => "Allies",
        }
        .to_owned()
    } else {
        custom.to_owned()
    }
}

/// `CG_DrawShoutcastTeamNames` text: `style & 1` shows the score, `style & 2` puts it first.
#[must_use]
pub fn team_label_text(label: &str, score: i32, style: i32) -> String {
    if style & 1 == 0 {
        label.to_owned()
    } else if style & 2 != 0 {
        format!("{score} {label}")
    } else {
        format!("{label} {score}")
    }
}

/// Stock styles of `scTeamNamesAxis` (`1`) / `scTeamNamesAllies` (`3`).
#[must_use]
pub const fn default_label_style(team: Team) -> i32 {
    match team {
        Team::Axis => 1,
        _ => 3,
    }
}

/// Shoutcaster score / label console commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScoreCommand {
    /// `scPlus{Red,Blue}Score`.
    Plus(Team),
    /// `scMinus{Red,Blue}Score`.
    Minus(Team),
    /// `scReset{Red,Blue}Score`.
    Reset(Team),
    /// `scSwapTeamLabels`.
    SwapLabels,
}

/// `(command, description)` of the score / label commands.
pub const SCORE_COMMANDS: &[(&str, &str)] = &[
    (
        "scPlusRedScore",
        "Adds a point to the shoutcaster Axis score.",
    ),
    (
        "scMinusRedScore",
        "Removes a point from the shoutcaster Axis score.",
    ),
    ("scResetRedScore", "Resets the shoutcaster Axis score."),
    (
        "scPlusBlueScore",
        "Adds a point to the shoutcaster Allied score.",
    ),
    (
        "scMinusBlueScore",
        "Removes a point from the shoutcaster Allied score.",
    ),
    ("scResetBlueScore", "Resets the shoutcaster Allied score."),
    (
        "scSwapTeamLabels",
        "Swaps the shoutcaster team names and scores.",
    ),
];

impl ScoreCommand {
    /// Parses a command name (case-insensitive).
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        let team = |s: &str| match s {
            "red" => Some(Team::Axis),
            "blue" => Some(Team::Allies),
            _ => None,
        };
        let lower = name.to_ascii_lowercase();
        if lower == "scswapteamlabels" {
            return Some(Self::SwapLabels);
        }
        let rest = lower.strip_prefix("sc")?.strip_suffix("score")?;
        if let Some(t) = rest.strip_prefix("plus") {
            team(t).map(Self::Plus)
        } else if let Some(t) = rest.strip_prefix("minus") {
            team(t).map(Self::Minus)
        } else {
            rest.strip_prefix("reset").and_then(team).map(Self::Reset)
        }
    }
}

/// `cg_shoutcastTeamName*` / `cg_shoutcastTeamScore*` override values.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShoutcastOverrides {
    /// `cg_shoutcastTeamNameRed`.
    pub red_name: String,
    /// `cg_shoutcastTeamNameBlue`.
    pub blue_name: String,
    /// `cg_shoutcastTeamScoreRed`.
    pub red_score: i32,
    /// `cg_shoutcastTeamScoreBlue`.
    pub blue_score: i32,
}

impl ShoutcastOverrides {
    /// Applies a score / label command (`CG_ShoutcastAddScore`, `CG_ShoutcasterSwapTeamLabels`).
    pub fn apply(&mut self, cmd: ScoreCommand) {
        match cmd {
            ScoreCommand::Plus(t) => *self.score_mut(t) += 1,
            ScoreCommand::Minus(t) => *self.score_mut(t) -= 1,
            ScoreCommand::Reset(t) => *self.score_mut(t) = 0,
            ScoreCommand::SwapLabels => {
                std::mem::swap(&mut self.red_name, &mut self.blue_name);
                std::mem::swap(&mut self.red_score, &mut self.blue_score);
            }
        }
    }

    fn score_mut(&mut self, team: Team) -> &mut i32 {
        if team == Team::Axis {
            &mut self.red_score
        } else {
            &mut self.blue_score
        }
    }

    /// Displayed label of `team` (with the stock style's score placement).
    #[must_use]
    pub fn label_text(&self, team: Team) -> String {
        let (name, score) = if team == Team::Axis {
            (&self.red_name, self.red_score)
        } else {
            (&self.blue_name, self.blue_score)
        };
        team_label_text(&team_label(name, team), score, default_label_style(team))
    }
}

/// `CG_GetPlayerMaxHealth`: 100 + 10 per team medic (capped at 125), +15 with Battle Sense 3,
/// x1.12 for medics.
#[must_use]
pub fn player_max_health(players: &BTreeMap<i32, PlayerInfo>, client: i32) -> i32 {
    let Some(player) = players.get(&client) else {
        return DEFAULT_HEALTH;
    };
    let medics = players
        .values()
        .filter(|p| p.team == player.team && p.class == PlayerClass::Medic)
        .count() as i32;
    let mut max = (DEFAULT_HEALTH + 10 * medics).min(125);
    if player
        .skill_levels
        .get(SkillCategory::BattleSense as usize)
        .is_some_and(|&l| l >= 3)
    {
        max += 15;
    }
    if player.class == PlayerClass::Medic {
        max = (max as f32 * 1.12) as i32;
    }
    max
}

/// `CG_GetPlayerHealth`: the snapshot's health for the viewed client, else `tinfo` health.
#[must_use]
pub fn player_health(
    ps: Option<&PlayerState>,
    team_info: &BTreeMap<i32, TeamInfoEntry>,
    client: i32,
) -> i32 {
    match ps {
        Some(ps) if ps.client_num == client => {
            ps.stats.get(STAT_HEALTH).copied().map_or(0, i32::from)
        }
        _ => team_info.get(&client).map_or(0, |t| t.health),
    }
}

/// Health bar fill (`0..=1`).
#[must_use]
pub fn health_fraction(health: i32, max_health: i32) -> f32 {
    if max_health <= 0 {
        return 0.0;
    }
    (health as f32 / max_health as f32).clamp(0.0, 1.0)
}

/// Whether grenade trails are drawn (`(shoutcaster || sv_cheats) && cg_shoutcastGrenadeTrail`).
#[must_use]
pub fn grenade_trail_enabled(shoutcaster: bool, sv_cheats: bool, cvar: i32) -> bool {
    (shoutcaster || sv_cheats) && cvar != 0
}

/// Trail colour of a `GrenadeTrail` missile: blue for smoke, red otherwise; `None` for other
/// weapons.
#[must_use]
pub fn grenade_trail_color(weapon: WeaponId) -> Option<[f32; 3]> {
    match weapon {
        WeaponId::SmokeGrenade => Some([0.0, 0.0, 1.0]),
        WeaponId::GrenadeLauncher | WeaponId::GrenadePineapple | WeaponId::Gpg40 | WeaponId::M7 => {
            Some([1.0, 0.0, 0.0])
        }
        _ => None,
    }
}

/// Class letter and colour code of the multiview / shoutcaster lists (`strClassHighlights`).
#[must_use]
pub const fn class_tag(class: PlayerClass) -> &'static str {
    match class {
        PlayerClass::Soldier => "^1S",
        PlayerClass::Medic => "^7M",
        PlayerClass::Engineer => "^5E",
        PlayerClass::FieldOps => "^2F",
        PlayerClass::CovertOps => "^3C",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn players() -> BTreeMap<i32, PlayerInfo> {
        let mut map = BTreeMap::new();
        for (num, cs) in [
            (0, r"\n\Ax0\t\1\c\1"),
            (1, r"\n\Al1\t\2\c\0"),
            (2, r"\n\Ax2\t\1\c\0\s\3000000"),
            (3, r"\n\Spec\t\3"),
            (5, r"\n\Al5\t\2\c\1"),
        ] {
            map.insert(num, PlayerInfo::parse_configstring(num, cs).unwrap());
        }
        map
    }

    #[test]
    fn team_lists_and_follow_slots() {
        let p = players();
        assert_eq!(team_list(&p, Team::Axis), [0, 2]);
        assert_eq!(team_list(&p, Team::Allies), [1, 5]);
        let slots = follow_slots(&p);
        assert_eq!(slots[0], Some(0));
        assert_eq!(slots[1], Some(2));
        assert_eq!(slots[2], None);
        assert_eq!(slots[6], Some(1));
        assert_eq!(slots[7], Some(5));
        assert_eq!(follow_command(&p, 1).as_deref(), Some("follow 0"));
        assert_eq!(follow_command(&p, 8).as_deref(), Some("follow 5"));
        assert_eq!(follow_command(&p, 3), None);
        assert_eq!(follow_command(&p, 0), None);
        assert_eq!(follow_command(&p, 13), None);
    }

    #[test]
    fn team_names_and_score_overrides() {
        assert_eq!(team_label("", Team::Axis), "Axis");
        assert_eq!(team_label("^7", Team::Allies), "Allies");
        assert_eq!(team_label("^1Red Wolves", Team::Axis), "^1Red Wolves");
        assert_eq!(team_label_text("Axis", 2, 0), "Axis");
        assert_eq!(team_label_text("Axis", 2, 1), "Axis 2");
        assert_eq!(team_label_text("Allies", 3, 3), "3 Allies");

        assert_eq!(
            ScoreCommand::parse("scPlusRedScore"),
            Some(ScoreCommand::Plus(Team::Axis))
        );
        assert_eq!(
            ScoreCommand::parse("SCMINUSBLUESCORE"),
            Some(ScoreCommand::Minus(Team::Allies))
        );
        assert_eq!(
            ScoreCommand::parse("scResetBlueScore"),
            Some(ScoreCommand::Reset(Team::Allies))
        );
        assert_eq!(
            ScoreCommand::parse("scSwapTeamLabels"),
            Some(ScoreCommand::SwapLabels)
        );
        assert_eq!(ScoreCommand::parse("scPlusGreenScore"), None);
        for (name, _) in SCORE_COMMANDS {
            assert!(ScoreCommand::parse(name).is_some(), "{name}");
        }

        let mut o = ShoutcastOverrides {
            red_name: "Wolves".to_owned(),
            blue_name: String::new(),
            ..ShoutcastOverrides::default()
        };
        o.apply(ScoreCommand::Plus(Team::Axis));
        o.apply(ScoreCommand::Plus(Team::Axis));
        o.apply(ScoreCommand::Minus(Team::Allies));
        assert_eq!((o.red_score, o.blue_score), (2, -1));
        assert_eq!(o.label_text(Team::Axis), "Wolves 2");
        assert_eq!(o.label_text(Team::Allies), "-1 Allies");
        o.apply(ScoreCommand::SwapLabels);
        assert_eq!((o.red_name.as_str(), o.blue_name.as_str()), ("", "Wolves"));
        assert_eq!((o.red_score, o.blue_score), (-1, 2));
        assert_eq!(o.label_text(Team::Allies), "2 Wolves");
        o.apply(ScoreCommand::Reset(Team::Allies));
        assert_eq!(o.blue_score, 0);
    }

    #[test]
    fn health_sources_and_max_health() {
        let p = players();
        // Axis: one medic (0) -> 110; client 2 has Battle Sense 3 -> 125.
        assert_eq!(player_max_health(&p, 2), 125);
        // Medic: 110 * 1.12.
        assert_eq!(player_max_health(&p, 0), 123);
        assert_eq!(player_max_health(&p, 42), DEFAULT_HEALTH);

        let mut tinfo = BTreeMap::new();
        tinfo.insert(
            1,
            TeamInfoEntry {
                client_num: 1,
                location: glam::Vec3::ZERO,
                health: 64,
                powerups: 0,
                ping: 0,
            },
        );
        let mut ps = PlayerState {
            client_num: 2,
            ..PlayerState::default()
        };
        ps.stats[STAT_HEALTH] = 90;
        assert_eq!(player_health(Some(&ps), &tinfo, 2), 90);
        assert_eq!(player_health(Some(&ps), &tinfo, 1), 64);
        assert_eq!(player_health(None, &tinfo, 5), 0);
        assert!((health_fraction(55, 110) - 0.5).abs() < 1e-6);
        assert_eq!(health_fraction(-5, 100), 0.0);
    }

    #[test]
    fn grenade_trails() {
        assert!(grenade_trail_enabled(true, false, 1));
        assert!(grenade_trail_enabled(false, true, 1));
        assert!(!grenade_trail_enabled(true, false, 0));
        assert!(!grenade_trail_enabled(false, false, 1));
        assert_eq!(
            grenade_trail_color(WeaponId::SmokeGrenade),
            Some([0.0, 0.0, 1.0])
        );
        assert_eq!(
            grenade_trail_color(WeaponId::GrenadeLauncher),
            Some([1.0, 0.0, 0.0])
        );
        assert_eq!(grenade_trail_color(WeaponId::Mp40), None);
    }
}
