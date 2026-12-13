//! Announcer and reinforcement audio: "Prepare to fight" warmup countdown (`CG_PlayAnnouncement`),
//! "Fight!" on entering `GS_PLAYING` (`CG_ParseWolfinfo`), and the own-team reinforcement wave
//! warning (`CG_PlayReinforcementWarning`), gated by `cg_announcer`,
//! `cg_reinforceWarningAudio` and `cg_reinforceWarningTime`.

use bevy::prelude::*;
use etgold_cgame::{GameStateKind, Team};

/// `cgs.media.countPrepare`.
pub const PREPARE_SOUND: &str = "sound/osp/prepare.wav";
/// `cgs.media.countFight`.
pub const FIGHT_SOUND: &str = "sound/osp/fight.wav";
/// `cgs.media.reinforceWarningSound`.
pub const REINFORCE_WARNING_SOUND: &str = "sound/multiplayer/reinforceWarning.wav";
/// The warning is evaluated this far ahead of `cg.time` (`warningLeadMsec`).
pub const REINFORCE_WARNING_LEAD_MS: i32 = 100;

/// A cue to play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnouncerCue {
    /// "Prepare to fight!" (`CHAN_ANNOUNCER`).
    Prepare,
    /// "Fight!" (`CHAN_ANNOUNCER`).
    Fight,
    /// Reinforcement warning (`CHAN_LOCAL_SOUND`).
    ReinforceWarning,
    /// A local, team-specific mission briefing from the map pack.
    Objective(&'static str),
}

impl AnnouncerCue {
    /// Sound file.
    #[must_use]
    pub const fn sound(self) -> &'static str {
        match self {
            Self::Prepare => PREPARE_SOUND,
            Self::Fight => FIGHT_SOUND,
            Self::Objective(path) => path,
            Self::ReinforceWarning => REINFORCE_WARNING_SOUND,
        }
    }
}

/// Announcer request for other systems (e.g. HUD) or tests; played on the announcer channel.
#[derive(Message, Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnnouncerEvent(pub AnnouncerCue);

/// One frame of match state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnnouncerInput {
    /// `cgs.gamestate`.
    pub game_state: GameStateKind,
    /// `cg.warmup` (`CS_WARMUP`, 0 = none).
    pub warmup_end_ms: i32,
    /// `cg.time`.
    pub cg_time_ms: i32,
    /// Local team.
    pub local_team: Team,
    /// `cgs.levelStartTime`.
    pub level_start_ms: i32,
    /// Own team deploy interval (`cg_redlimbotime` / `cg_bluelimbotime`).
    pub reinforce_interval_ms: i32,
    /// Own team offset (`cgs.aReinfOffset[team]`).
    pub reinforce_offset_ms: i32,
    /// `cg_announcer`.
    pub announcer: bool,
    /// `cg_reinforceWarningAudio`.
    pub warning_audio: bool,
    /// `cg_reinforceWarningTime` (seconds).
    pub warning_time_s: i32,
}

/// Edge-detection state across frames.
#[derive(Resource, Debug, Clone, Default)]
pub struct AnnouncerState {
    last_state: Option<GameStateKind>,
    announce_at_warmup_start: bool,
    processed_warmup: Option<i32>,
    last_reinf_secs: i32,
}

/// `CG_CalculateReinfTime` evaluated `lead_ms` ahead: whole seconds until the next wave.
#[must_use]
pub fn reinforce_seconds(
    cg_time_ms: i32,
    level_start_ms: i32,
    interval_ms: i32,
    offset_ms: i32,
    lead_ms: i32,
) -> i32 {
    if interval_ms <= 0 {
        return 0;
    }
    let elapsed = offset_ms + (cg_time_ms + lead_ms) - level_start_ms;
    1 + (interval_ms - elapsed.rem_euclid(interval_ms)) / 1000
}

impl AnnouncerState {
    /// Forgets state (disconnect): the next frame is treated as a fresh join.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Advances one frame and returns the cues to play.
    pub fn step(&mut self, input: &AnnouncerInput) -> Vec<AnnouncerCue> {
        let mut cues = Vec::new();
        let state = input.game_state;

        // FIGHT on the transition into GS_PLAYING (not when joining a running match).
        if let Some(last) = self.last_state
            && last != state
        {
            if state == GameStateKind::WarmupCountdown && last == GameStateKind::Warmup {
                self.announce_at_warmup_start = true;
            }
            if state == GameStateKind::Playing && input.announcer {
                cues.push(AnnouncerCue::Fight);
            }
        }
        self.last_state = Some(state);

        // PREPARE TO FIGHT once per warmup countdown, at 10 s or at countdown start.
        if input.warmup_end_ms > 0 && state != GameStateKind::Playing {
            let sec = (input.warmup_end_ms - input.cg_time_ms) / 1000;
            let announce_sec = if self.announce_at_warmup_start {
                sec
            } else {
                10
            };
            if sec <= announce_sec && self.processed_warmup != Some(input.warmup_end_ms) {
                if input.announcer {
                    cues.push(AnnouncerCue::Prepare);
                }
                self.processed_warmup = Some(input.warmup_end_ms);
            }
        }

        // Reinforcement warning `cg_reinforceWarningTime` seconds before the own wave.
        let team_playing = matches!(input.local_team, Team::Axis | Team::Allies);
        if input.warning_audio
            && input.warning_time_s > 0
            && state == GameStateKind::Playing
            && team_playing
            && input.reinforce_interval_ms > 0
        {
            let own = reinforce_seconds(
                input.cg_time_ms,
                input.level_start_ms,
                input.reinforce_interval_ms,
                input.reinforce_offset_ms,
                REINFORCE_WARNING_LEAD_MS,
            );
            if self.last_reinf_secs != own && own >= 1 && own == input.warning_time_s {
                cues.push(AnnouncerCue::ReinforceWarning);
            }
            self.last_reinf_secs = own;
        } else {
            self.last_reinf_secs = -1;
        }
        cues
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(state: GameStateKind, time: i32) -> AnnouncerInput {
        AnnouncerInput {
            game_state: state,
            warmup_end_ms: 0,
            cg_time_ms: time,
            local_team: Team::Axis,
            level_start_ms: 0,
            reinforce_interval_ms: 30_000,
            reinforce_offset_ms: 0,
            announcer: true,
            warning_audio: false,
            warning_time_s: 0,
        }
    }

    #[test]
    fn warmup_to_playing_plays_fight_exactly_once() {
        let mut a = AnnouncerState::default();
        // Joining a running match does not announce.
        assert!(a.step(&input(GameStateKind::Warmup, 0)).is_empty());
        let mut countdown = input(GameStateKind::WarmupCountdown, 1000);
        countdown.warmup_end_ms = 16_000;
        assert_eq!(a.step(&countdown), vec![AnnouncerCue::Prepare]);
        countdown.cg_time_ms = 8000;
        assert!(a.step(&countdown).is_empty(), "prepare once per countdown");
        let mut fights = 0;
        for t in [16_000, 16_050, 17_000, 30_000] {
            fights += a
                .step(&input(GameStateKind::Playing, t))
                .iter()
                .filter(|c| **c == AnnouncerCue::Fight)
                .count();
        }
        assert_eq!(fights, 1);
    }

    #[test]
    fn cg_announcer_zero_suppresses_announcer() {
        let mut a = AnnouncerState::default();
        let mut w = input(GameStateKind::WarmupCountdown, 0);
        w.announcer = false;
        w.warmup_end_ms = 5000;
        a.step(&w);
        assert!(a.step(&w).is_empty());
        let mut p = input(GameStateKind::Playing, 6000);
        p.announcer = false;
        assert!(a.step(&p).is_empty());
    }

    #[test]
    fn reinforce_warning_fires_warning_time_before_wave() {
        let mut a = AnnouncerState::default();
        let mut fired_at = Vec::new();
        for t in (0..60_000).step_by(50) {
            let mut i = input(GameStateKind::Playing, t);
            i.warning_audio = true;
            i.warning_time_s = 5;
            if a.step(&i).contains(&AnnouncerCue::ReinforceWarning) {
                fired_at.push(t);
            }
        }
        // Waves at 30 s and 60 s: fires once per wave when the (100 ms lead) whole-second
        // countdown reaches 5, i.e. 5 s before the wave (first 50 ms tick at or after 24.9 s).
        assert_eq!(fired_at, vec![24_950, 54_950]);
        assert_eq!(reinforce_seconds(29_000, 0, 30_000, 0, 0), 2);
    }
}
