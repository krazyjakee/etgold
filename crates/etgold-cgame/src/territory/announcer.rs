//! Match-deciding Territory cues: stock W:ET HQ voice lines (`vo_axis.sounds` /
//! `vo_allies.sounds` in `pak0`) and centre-prints for the dominance-hold countdown, match
//! time-limit warnings and enemy pressure on the local team's HQ, so a round never ends
//! "out of nowhere".
//!
//! Pure edge detection over the decoded territory state. The cgame plays each voice as a
//! buffered global sound script (`CG_AddBufferedSoundScript`), voiced by the local team's HQ.

use crate::classes::Team;

/// Hold time left at which the dominance countdown plays the "thirty seconds" line.
pub const DOMINANCE_FINAL_WARNING_MS: i32 = 30_000;
/// Hold time left from which the dominance countdown centre-prints every second.
pub const DOMINANCE_COUNTDOWN_MS: i32 = 10_000;
/// Minimum interval between two "HQ under attack" alerts.
pub const HQ_ATTACK_REALERT_MS: i32 = 30_000;

/// Match time-limit warnings: time left (ms), voice line, centre-print.
const TIME_WARNINGS: [(i32, TerritoryVoice, &str); 3] = [
    (
        5 * 60_000,
        TerritoryVoice::FiveMinutes,
        "5 minutes remaining!",
    ),
    (
        2 * 60_000,
        TerritoryVoice::TwoMinutes,
        "2 minutes remaining!",
    ),
    (
        30_000,
        TerritoryVoice::ThirtySeconds,
        "30 seconds remaining!",
    ),
];

/// A generic HQ voice line from the stock `vo_<team>.sounds` scripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerritoryVoice {
    /// "Objective captured" (`<team>_hq_objective_captured`).
    ObjectiveCaptured,
    /// "Objective lost" (`<team>_hq_objective_lost`).
    ObjectiveLost,
    /// "Objective secured" (`<team>_hq_objective_secure`).
    ObjectiveSecured,
    /// "Only five minutes, soldier" (`<team>_hq_5minutes`).
    FiveMinutes,
    /// "Two minutes to get outta here, soldier" (`<team>_hq_2minutes`).
    TwoMinutes,
    /// "Thirty seconds, c'mon move it" (`<team>_hq_30seconds`).
    ThirtySeconds,
}

impl TerritoryVoice {
    const fn suffix(self) -> &'static str {
        match self {
            Self::ObjectiveCaptured => "objective_captured",
            Self::ObjectiveLost => "objective_lost",
            Self::ObjectiveSecured => "objective_secure",
            Self::FiveMinutes => "5minutes",
            Self::TwoMinutes => "2minutes",
            Self::ThirtySeconds => "30seconds",
        }
    }

    /// The `.sounds` script voiced by `team`'s HQ (`axis_hq_*` / `allies_hq_*`), `None` for
    /// spectators.
    #[must_use]
    pub fn script(self, team: Team) -> Option<String> {
        let side = match team {
            Team::Axis => "axis",
            Team::Allies => "allies",
            Team::Free | Team::Spectator => return None,
        };
        Some(format!("{side}_hq_{}", self.suffix()))
    }
}

/// Per-frame match clock fed to [`super::TerritoryHudState::step_cues`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerritoryCueClock {
    /// Current server time (ms).
    pub now_ms: i32,
    /// `true` while the round is live (`GS_PLAYING`).
    pub playing: bool,
    /// Match time left (ms), `None` without a time limit.
    pub time_left_ms: Option<i32>,
}

/// One cue to present: an HQ voice line, a centre-print, or both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerritoryCue {
    /// Voice line, played from the local team's HQ.
    pub voice: Option<TerritoryVoice>,
    /// Centre-print text.
    pub text: Option<String>,
    /// Team the cue is about (HUD tint).
    pub team: Option<Team>,
    /// Centre-print duration (ms).
    pub duration_ms: i32,
}

impl TerritoryCue {
    fn new(voice: Option<TerritoryVoice>, text: String, team: Option<Team>) -> Self {
        Self {
            voice,
            text: Some(text),
            team,
            duration_ms: 4000,
        }
    }
}

/// Decoded territory state for one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TerritoryCueInput {
    pub(super) local_team: Team,
    pub(super) clock: TerritoryCueClock,
    pub(super) winner: Option<Team>,
    pub(super) hold_team: Option<Team>,
    pub(super) hold_remaining_ms: Option<i32>,
    pub(super) hold_duration_ms: i32,
    pub(super) hold_regions_needed: usize,
    pub(super) hq_under_attack: bool,
}

/// Edge-detection state across frames.
#[derive(Debug, Clone, Default)]
pub(super) struct TerritoryCueTracker {
    prev_time_left_ms: Option<i32>,
    prev_hold_team: Option<Team>,
    prev_hold_remaining_ms: Option<i32>,
    prev_hq_attack: bool,
    next_hq_alert_ms: Option<i32>,
}

const fn is_side(team: Team) -> bool {
    matches!(team, Team::Axis | Team::Allies)
}

/// Whole seconds left, rounded up (`10_000` → 10, `9_001` → 10, `9_000` → 9).
fn ceil_secs(ms: i32) -> i32 {
    (ms.max(0) + 999) / 1000
}

impl TerritoryCueTracker {
    /// Advances one frame and returns the cues to present.
    pub(super) fn step(&mut self, input: &TerritoryCueInput) -> Vec<TerritoryCue> {
        let mut cues = Vec::new();
        let team = input.local_team;
        let hold = input.hold_team.filter(|t| is_side(*t));
        let hold_left = hold.and(input.hold_remaining_ms);
        let live = input.clock.playing && input.winner.is_none() && is_side(team);
        if !live {
            // Spectating, warmup or intermission: only track state, so joining a team in the
            // middle of a countdown does not replay stale cues.
            self.prev_time_left_ms = None;
            self.prev_hold_team = hold;
            self.prev_hold_remaining_ms = hold_left;
            self.prev_hq_attack = input.hq_under_attack;
            return cues;
        }

        self.step_time_limit(input.clock.time_left_ms, &mut cues);
        self.step_dominance(input, team, hold, hold_left, &mut cues);
        self.step_hq_attack(input, team, &mut cues);
        cues
    }

    fn step_time_limit(&mut self, time_left_ms: Option<i32>, cues: &mut Vec<TerritoryCue>) {
        if let (Some(prev), Some(left)) = (self.prev_time_left_ms, time_left_ms)
            && left > 0
            && let Some(&(_, voice, text)) = TIME_WARNINGS
                .iter()
                .rev()
                .find(|(at, ..)| prev > *at && left <= *at)
        {
            cues.push(TerritoryCue::new(Some(voice), text.to_owned(), None));
        }
        self.prev_time_left_ms = time_left_ms;
    }

    fn step_dominance(
        &mut self,
        input: &TerritoryCueInput,
        team: Team,
        hold: Option<Team>,
        hold_left: Option<i32>,
        cues: &mut Vec<TerritoryCue>,
    ) {
        if hold != self.prev_hold_team {
            match hold {
                Some(holder) => cues.push(dominance_started(input, team, holder)),
                None => {
                    if let Some(prev) = self.prev_hold_team {
                        cues.push(dominance_broken(team, prev));
                    }
                }
            }
        } else if let (Some(holder), Some(left), Some(prev_left)) =
            (hold, hold_left, self.prev_hold_remaining_ms)
        {
            if prev_left > DOMINANCE_FINAL_WARNING_MS && left <= DOMINANCE_FINAL_WARNING_MS {
                let text = if holder == team {
                    "Victory in 30 seconds! Hold your sectors!".to_owned()
                } else {
                    format!(
                        "{} win in 30 seconds! Retake a sector!",
                        holder.display_name()
                    )
                };
                cues.push(TerritoryCue::new(
                    Some(TerritoryVoice::ThirtySeconds),
                    text,
                    Some(holder),
                ));
            } else if left <= DOMINANCE_COUNTDOWN_MS
                && left > 0
                && ceil_secs(left) < ceil_secs(prev_left)
            {
                let text = if holder == team {
                    format!("Victory in {}...", ceil_secs(left))
                } else {
                    format!("{} win in {}...", holder.display_name(), ceil_secs(left))
                };
                cues.push(TerritoryCue {
                    voice: None,
                    text: Some(text),
                    team: Some(holder),
                    duration_ms: 1100,
                });
            }
        }
        self.prev_hold_team = hold;
        self.prev_hold_remaining_ms = hold_left;
    }

    fn step_hq_attack(
        &mut self,
        input: &TerritoryCueInput,
        team: Team,
        cues: &mut Vec<TerritoryCue>,
    ) {
        let now = input.clock.now_ms;
        if input.hq_under_attack
            && !self.prev_hq_attack
            && self
                .next_hq_alert_ms
                .is_none_or(|at| now.wrapping_sub(at) >= 0)
        {
            cues.push(TerritoryCue::new(
                None,
                "Your HQ is under attack! Losing it loses the battle!".to_owned(),
                Some(team),
            ));
            self.next_hq_alert_ms = Some(now.wrapping_add(HQ_ATTACK_REALERT_MS));
        }
        self.prev_hq_attack = input.hq_under_attack;
    }
}

fn hold_terms(input: &TerritoryCueInput) -> String {
    let secs = ceil_secs(input.hold_duration_ms);
    match (input.hold_regions_needed, secs) {
        (0, 0) => String::new(),
        (0, s) => format!(" for {s}s"),
        (n, 0) => format!(" {n} sectors"),
        (n, s) => format!(" {n} sectors for {s}s"),
    }
}

fn dominance_started(input: &TerritoryCueInput, team: Team, holder: Team) -> TerritoryCue {
    let terms = hold_terms(input);
    if holder == team {
        TerritoryCue::new(
            Some(TerritoryVoice::ObjectiveSecured),
            format!("Dominance! Hold{terms} to win!"),
            Some(holder),
        )
    } else {
        TerritoryCue::new(
            Some(TerritoryVoice::ObjectiveLost),
            format!(
                "{} dominance! They win if they hold{terms}. Retake a sector!",
                holder.display_name()
            ),
            Some(holder),
        )
    }
}

fn dominance_broken(team: Team, prev_holder: Team) -> TerritoryCue {
    if prev_holder == team {
        TerritoryCue::new(
            None,
            "Dominance lost! Victory countdown stopped.".to_owned(),
            Some(prev_holder),
        )
    } else {
        TerritoryCue::new(
            Some(TerritoryVoice::ObjectiveSecured),
            format!("{} dominance broken!", prev_holder.display_name()),
            Some(team),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(team: Team) -> TerritoryCueInput {
        TerritoryCueInput {
            local_team: team,
            clock: TerritoryCueClock {
                now_ms: 0,
                playing: true,
                time_left_ms: None,
            },
            winner: None,
            hold_team: None,
            hold_remaining_ms: None,
            hold_duration_ms: 60_000,
            hold_regions_needed: 4,
            hq_under_attack: false,
        }
    }

    fn voices(cues: &[TerritoryCue]) -> Vec<TerritoryVoice> {
        cues.iter().filter_map(|c| c.voice).collect()
    }

    #[test]
    fn voice_scripts_match_stock_sound_scripts() {
        assert_eq!(
            TerritoryVoice::ObjectiveSecured
                .script(Team::Axis)
                .as_deref(),
            Some("axis_hq_objective_secure")
        );
        assert_eq!(
            TerritoryVoice::ThirtySeconds
                .script(Team::Allies)
                .as_deref(),
            Some("allies_hq_30seconds")
        );
        assert_eq!(TerritoryVoice::FiveMinutes.script(Team::Spectator), None);
    }

    #[test]
    fn time_warnings_fire_once_on_crossing() {
        let mut t = TerritoryCueTracker::default();
        let mut i = input(Team::Allies);
        i.clock.time_left_ms = Some(300_500);
        assert!(t.step(&i).is_empty());
        i.clock.time_left_ms = Some(299_990);
        assert_eq!(voices(&t.step(&i)), [TerritoryVoice::FiveMinutes]);
        i.clock.time_left_ms = Some(299_000);
        assert!(t.step(&i).is_empty());
        // A hitch crossing two thresholds only announces the latest one.
        i.clock.time_left_ms = Some(29_000);
        assert_eq!(voices(&t.step(&i)), [TerritoryVoice::ThirtySeconds]);
    }

    #[test]
    fn joining_mid_match_does_not_replay_warnings() {
        let mut t = TerritoryCueTracker::default();
        let mut i = input(Team::Axis);
        i.clock.time_left_ms = Some(20_000);
        assert!(t.step(&i).is_empty());
    }

    #[test]
    fn enemy_dominance_start_thirty_seconds_and_countdown() {
        let mut t = TerritoryCueTracker::default();
        let mut i = input(Team::Allies);
        assert!(t.step(&i).is_empty());

        i.hold_team = Some(Team::Axis);
        i.hold_remaining_ms = Some(59_400);
        let cues = t.step(&i);
        assert_eq!(voices(&cues), [TerritoryVoice::ObjectiveLost]);
        let text = cues[0].text.as_deref().unwrap_or_default();
        assert!(text.contains("4 sectors for 60s"), "{text}");

        i.hold_remaining_ms = Some(30_600);
        assert!(t.step(&i).is_empty());
        i.hold_remaining_ms = Some(30_000);
        assert_eq!(voices(&t.step(&i)), [TerritoryVoice::ThirtySeconds]);

        i.hold_remaining_ms = Some(10_200);
        assert!(t.step(&i).is_empty());
        i.hold_remaining_ms = Some(9_600);
        let cues = t.step(&i);
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].voice, None);
        assert_eq!(cues[0].text.as_deref(), Some("Axis win in 10..."));
    }

    #[test]
    fn own_dominance_start_and_enemy_break() {
        let mut t = TerritoryCueTracker::default();
        let mut i = input(Team::Axis);
        t.step(&i);
        i.hold_team = Some(Team::Axis);
        i.hold_remaining_ms = Some(60_000);
        assert_eq!(voices(&t.step(&i)), [TerritoryVoice::ObjectiveSecured]);
        i.hold_team = None;
        i.hold_remaining_ms = None;
        let cues = t.step(&i);
        assert!(voices(&cues).is_empty());
        assert!(
            cues[0]
                .text
                .as_deref()
                .unwrap_or_default()
                .contains("Dominance lost")
        );

        let mut t = TerritoryCueTracker::default();
        let mut i = input(Team::Allies);
        i.hold_team = Some(Team::Axis);
        i.hold_remaining_ms = Some(40_000);
        t.step(&i);
        i.hold_team = None;
        i.hold_remaining_ms = None;
        assert_eq!(voices(&t.step(&i)), [TerritoryVoice::ObjectiveSecured]);
    }

    #[test]
    fn spectators_and_intermission_stay_silent() {
        let mut t = TerritoryCueTracker::default();
        let mut i = input(Team::Spectator);
        t.step(&i);
        i.hold_team = Some(Team::Axis);
        i.hold_remaining_ms = Some(60_000);
        assert!(t.step(&i).is_empty());

        let mut t = TerritoryCueTracker::default();
        let mut i = input(Team::Axis);
        t.step(&i);
        i.winner = Some(Team::Axis);
        i.hold_team = Some(Team::Axis);
        assert!(t.step(&i).is_empty());
    }

    #[test]
    fn hq_attack_alert_is_rate_limited() {
        let mut t = TerritoryCueTracker::default();
        let mut i = input(Team::Axis);
        i.hq_under_attack = true;
        assert_eq!(t.step(&i).len(), 1);
        i.hq_under_attack = false;
        i.clock.now_ms = 5_000;
        t.step(&i);
        i.hq_under_attack = true;
        i.clock.now_ms = 6_000;
        assert!(t.step(&i).is_empty());
        i.hq_under_attack = false;
        i.clock.now_ms = 31_000;
        t.step(&i);
        i.hq_under_attack = true;
        i.clock.now_ms = 32_000;
        assert_eq!(t.step(&i).len(), 1);
    }
}
