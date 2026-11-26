//! Background music (`S_StartBackgroundTrack` stream 0): `CS_MUSIC` / `CS_MUSIC_QUEUE`,
//! `mu_start` / `mu_play` / `mu_stop` / `mu_fade`, `snd_fade`, and the `music` / `stopmusic`
//! console commands (ET:Legacy `cg_servercmds.c`, `cg_main.c`, `snd_dma.c`).

use std::collections::BTreeMap;

use bevy::prelude::*;
use etgold_cvar::CmdArgs;

/// `CS_MUSIC`.
pub const CS_MUSIC: u16 = 2;
/// `CS_MUSIC_QUEUE`.
pub const CS_MUSIC_QUEUE: u16 = 27;
/// Loop name meaning "play once, then return to the previous loop" (`mu_play`).
pub const ONE_TIME_ONLY: &str = "onetimeonly";
/// Stock W:ET intermission victory track for Axis (`sound/music/axis_win.wav`).
pub const AXIS_WIN_MUSIC: &str = "sound/music/axis_win.wav";
/// Stock W:ET intermission victory track for Allies (`sound/music/allies_win.wav`).
pub const ALLIES_WIN_MUSIC: &str = "sound/music/allies_win.wav";
/// Optional mod/custom defeat track for Axis (`sound/music/axis_lose.wav`).
pub const AXIS_LOSE_MUSIC: &str = "sound/music/axis_lose.wav";
/// Optional mod/custom defeat track for Allies (`sound/music/allies_lose.wav`).
pub const ALLIES_LOSE_MUSIC: &str = "sound/music/allies_lose.wav";

/// Selects the end-of-round intermission music track for a map winner (`CS_MULTI_MAPWINNER`)
/// and local player team (`CG_Debriefing_Setup` / `CG_DrawIntermission`, #317).
///
/// Prefers team-specific defeat tracks (`axis_lose.wav` / `allies_lose.wav`) when the local
/// player is on the losing team and `has_track` confirms the file exists in the mounted VFS,
/// otherwise falls back to stock W:ET's `sound/music/axis_win.wav` or
/// `sound/music/allies_win.wav`.
#[must_use]
pub fn intermission_music_track(
    winner: etgold_cgame::Team,
    local_team: Option<etgold_cgame::Team>,
    has_track: impl Fn(&str) -> bool,
) -> Option<&'static str> {
    match winner {
        etgold_cgame::Team::Axis => {
            if local_team == Some(etgold_cgame::Team::Allies) && has_track(ALLIES_LOSE_MUSIC) {
                Some(ALLIES_LOSE_MUSIC)
            } else {
                Some(AXIS_WIN_MUSIC)
            }
        }
        etgold_cgame::Team::Allies => {
            if local_team == Some(etgold_cgame::Team::Axis) && has_track(AXIS_LOSE_MUSIC) {
                Some(AXIS_LOSE_MUSIC)
            } else {
                Some(ALLIES_WIN_MUSIC)
            }
        }
        _ => None,
    }
}

/// Builds the one-shot [`MusicCommand::Start`] for intermission victory/defeat music (#317).
#[must_use]
pub fn intermission_music_command(
    winner: etgold_cgame::Team,
    local_team: Option<etgold_cgame::Team>,
    has_track: impl Fn(&str) -> bool,
) -> Option<MusicCommand> {
    let track = intermission_music_track(winner, local_team, has_track)?;
    Some(MusicCommand::Start {
        intro: track.to_owned(),
        loop_track: String::new(),
        fade_in_ms: 0,
    })
}

/// Music control request.
#[derive(Message, Debug, Clone, PartialEq)]
pub enum MusicCommand {
    /// `S_StartBackgroundTrack(intro, loop, fade)`: `mu_start`, `mu_play`, `CS_MUSIC`, `music`.
    /// An empty `intro` stops the music.
    Start {
        /// Track played first.
        intro: String,
        /// Track looped after the intro (`""` = none, [`ONE_TIME_ONLY`] = keep current loop).
        loop_track: String,
        /// Fade-in time in ms (`0` = instant).
        fade_in_ms: i32,
    },
    /// `CS_MUSIC_QUEUE` (`QUEUED_PLAY_LOOPED`): becomes the new loop once the current track
    /// ends. Empty clears the queue and the loop.
    Queue {
        /// Track name.
        track: String,
    },
    /// `mu_stop` / `stopmusic`: fade out, then stop and clear queue and loop.
    Stop {
        /// Fade-out time in ms.
        fade_out_ms: i32,
    },
    /// `mu_fade <target> <ms>`: fade the music stream.
    Fade {
        /// Target volume `0..=1`.
        target: f32,
        /// Duration in ms.
        ms: i32,
    },
    /// `snd_fade <target> <ms> <stop>` / `rockandroll`: fade every sound.
    FadeAll {
        /// Target volume `0..=1`.
        target: f32,
        /// Duration in ms.
        ms: i32,
        /// Stop all sounds once faded out.
        stop: bool,
    },
}

/// Parses music server commands (`mu_*`, `snd_fade`, `rockandroll`) and music configstring
/// updates (`cs 2 ...`, `cs 27 ...`).
#[must_use]
pub fn parse_music_server_command(command: &str) -> Option<MusicCommand> {
    let args = CmdArgs::tokenize(command);
    let int = |n: usize| args.argv(n).trim().parse::<f32>().map_or(0, |v| v as i32);
    let float = |n: usize| args.argv(n).trim().parse::<f32>().unwrap_or(0.0);
    match args.argv(0).to_ascii_lowercase().as_str() {
        "mu_start" => Some(MusicCommand::Start {
            intro: args.argv(1).to_owned(),
            loop_track: args.argv(1).to_owned(),
            fade_in_ms: int(2),
        }),
        "mu_play" => Some(MusicCommand::Start {
            intro: args.argv(1).to_owned(),
            loop_track: ONE_TIME_ONLY.to_owned(),
            fade_in_ms: int(2),
        }),
        "mu_stop" => Some(MusicCommand::Stop {
            fade_out_ms: int(1),
        }),
        "mu_fade" => Some(MusicCommand::Fade {
            target: float(1),
            ms: int(2),
        }),
        "snd_fade" => Some(MusicCommand::FadeAll {
            target: float(1),
            ms: int(2),
            stop: int(3) != 0,
        }),
        "rockandroll" => Some(MusicCommand::FadeAll {
            target: 1.0,
            ms: 1000,
            stop: false,
        }),
        "cs" => {
            let index = args.argv(1).parse::<u16>().ok()?;
            let value = args.args_from(2);
            if index == CS_MUSIC && value.trim().is_empty() {
                return Some(MusicCommand::Stop { fade_out_ms: 0 });
            }
            music_from_configstring(index, &value)
        }
        _ => None,
    }
}

/// `CG_StartMusic` / `CG_QueueMusic` for a configstring value.
#[must_use]
pub fn music_from_configstring(index: u16, value: &str) -> Option<MusicCommand> {
    let args = CmdArgs::tokenize(value);
    match index {
        CS_MUSIC => (!args.argv(0).is_empty()).then(|| {
            let intro = args.argv(0).to_owned();
            let loop_track = if args.argv(1).is_empty() {
                intro.clone()
            } else {
                args.argv(1).to_owned()
            };
            MusicCommand::Start {
                intro,
                loop_track,
                fade_in_ms: 0,
            }
        }),
        CS_MUSIC_QUEUE => Some(MusicCommand::Queue {
            track: args.argv(0).to_owned(),
        }),
        _ => None,
    }
}

/// Music commands for a fresh gamestate's configstrings (`CG_Init` -> `CG_StartMusic`).
#[must_use]
pub fn music_from_configstrings(configstrings: &BTreeMap<u16, String>) -> Vec<MusicCommand> {
    [CS_MUSIC, CS_MUSIC_QUEUE]
        .into_iter()
        .filter_map(|i| {
            configstrings
                .get(&i)
                .and_then(|v| music_from_configstring(i, v))
        })
        .filter(|c| !matches!(c, MusicCommand::Queue { track } if track.is_empty()))
        .collect()
}

/// Linear volume ramp (`S_GetStreamingFade`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fade {
    start_vol: f32,
    target: f32,
    start_ms: f64,
    end_ms: f64,
}

impl Fade {
    /// Constant volume.
    #[must_use]
    pub const fn constant(vol: f32) -> Self {
        Self {
            start_vol: vol,
            target: vol,
            start_ms: 0.0,
            end_ms: 0.0,
        }
    }

    /// Ramp from the current value to `target` over `ms`.
    pub fn retarget(&mut self, now_ms: f64, target: f32, ms: i32) {
        let current = self.value(now_ms);
        let target = target.clamp(0.0, 1.0);
        *self = if ms <= 0 {
            Self::constant(target)
        } else {
            Self {
                start_vol: current,
                target,
                start_ms: now_ms,
                end_ms: now_ms + f64::from(ms),
            }
        };
    }

    /// Volume at `now_ms`.
    #[must_use]
    pub fn value(&self, now_ms: f64) -> f32 {
        if now_ms >= self.end_ms || self.end_ms <= self.start_ms {
            return self.target;
        }
        let t = ((now_ms - self.start_ms) / (self.end_ms - self.start_ms)) as f32;
        self.start_vol + (self.target - self.start_vol) * t.clamp(0.0, 1.0)
    }

    /// Whether the ramp finished at a silent target.
    #[must_use]
    pub fn faded_out(&self, now_ms: f64) -> bool {
        self.target <= 0.0 && now_ms >= self.end_ms
    }
}

/// Playback change requested by [`MusicState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MusicAction {
    /// Replace the current track. Tracks always play once; loops restart from
    /// [`MusicState::on_track_finished`] so a queued track can take over at the loop boundary,
    /// like `S_UpdateStreamingSounds` reopening the stream.
    Play {
        /// Track path.
        path: String,
    },
    /// Stop the music stream.
    Stop,
    /// Stop every sound (`snd_fade ... 1` completed).
    StopAll,
}

/// Background track state machine (stream 0 of `snd_dma.c`).
#[derive(Debug, Clone, PartialEq)]
pub struct MusicState {
    /// Track currently playing.
    pub current: Option<String>,
    /// Loop that follows the current track.
    pub loop_track: Option<String>,
    /// Queued loop (`CS_MUSIC_QUEUE`).
    pub queue: Option<String>,
    /// Music stream fade.
    pub fade: Fade,
    /// Global fade (`snd_fade`).
    pub all_fade: Fade,
    stop_all_pending: bool,
}

impl Default for MusicState {
    fn default() -> Self {
        Self {
            current: None,
            loop_track: None,
            queue: None,
            fade: Fade::constant(1.0),
            all_fade: Fade::constant(1.0),
            stop_all_pending: false,
        }
    }
}

fn non_empty(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_owned())
}

impl MusicState {
    /// Applies a command.
    pub fn apply(&mut self, cmd: &MusicCommand, now_ms: f64) -> Vec<MusicAction> {
        match cmd {
            MusicCommand::Start {
                intro,
                loop_track,
                fade_in_ms,
            } => {
                let Some(intro) = non_empty(intro) else {
                    return self.stop_now();
                };
                if !loop_track.eq_ignore_ascii_case(ONE_TIME_ONLY) {
                    self.loop_track = non_empty(loop_track);
                }
                self.fade = Fade::constant(if *fade_in_ms > 0 { 0.0 } else { 1.0 });
                self.fade.retarget(now_ms, 1.0, *fade_in_ms);
                self.play(intro)
            }
            MusicCommand::Queue { track } => {
                self.queue = non_empty(track);
                if self.queue.is_none() {
                    self.loop_track = None;
                }
                Vec::new()
            }
            MusicCommand::Stop { fade_out_ms } => {
                self.queue = None;
                self.loop_track = None;
                if *fade_out_ms <= 0 {
                    return self.stop_now();
                }
                self.fade.retarget(now_ms, 0.0, *fade_out_ms);
                Vec::new()
            }
            MusicCommand::Fade { target, ms } => {
                self.fade.retarget(now_ms, *target, *ms);
                Vec::new()
            }
            MusicCommand::FadeAll { target, ms, stop } => {
                self.all_fade.retarget(now_ms, *target, *ms);
                self.stop_all_pending = *stop;
                Vec::new()
            }
        }
    }

    /// The non-looping current track finished: play the queue, else the loop.
    pub fn on_track_finished(&mut self) -> Vec<MusicAction> {
        if let Some(next) = self.queue.take() {
            self.loop_track = Some(next.clone());
            return self.play(next);
        }
        match self.loop_track.clone() {
            Some(next) => self.play(next),
            None => {
                self.current = None;
                Vec::new()
            }
        }
    }

    /// Per-frame update: stops streams that faded out.
    pub fn tick(&mut self, now_ms: f64) -> Vec<MusicAction> {
        let mut actions = Vec::new();
        if self.current.is_some() && self.fade.faded_out(now_ms) {
            actions.extend(self.stop_now());
        }
        if self.stop_all_pending && self.all_fade.faded_out(now_ms) {
            self.stop_all_pending = false;
            actions.extend(self.stop_now());
            actions.push(MusicAction::StopAll);
        }
        actions
    }

    fn play(&mut self, path: String) -> Vec<MusicAction> {
        self.current = Some(path.clone());
        vec![MusicAction::Play { path }]
    }

    fn stop_now(&mut self) -> Vec<MusicAction> {
        self.current = None;
        self.fade = Fade::constant(1.0);
        vec![MusicAction::Stop]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_music_commands_and_configstrings() {
        assert_eq!(
            parse_music_server_command("mu_start sound/music/x.wav 2000"),
            Some(MusicCommand::Start {
                intro: "sound/music/x.wav".into(),
                loop_track: "sound/music/x.wav".into(),
                fade_in_ms: 2000
            })
        );
        assert_eq!(
            parse_music_server_command("mu_stop 500"),
            Some(MusicCommand::Stop { fade_out_ms: 500 })
        );
        assert_eq!(
            parse_music_server_command("cs 27 \"sound/music/l.wav\""),
            Some(MusicCommand::Queue {
                track: "sound/music/l.wav".into()
            })
        );
        assert_eq!(
            parse_music_server_command("cs 2 \"a.wav b.wav\""),
            Some(MusicCommand::Start {
                intro: "a.wav".into(),
                loop_track: "b.wav".into(),
                fade_in_ms: 0
            })
        );
        assert_eq!(
            parse_music_server_command("cs 2 \"sound/music/solo.wav\""),
            Some(MusicCommand::Start {
                intro: "sound/music/solo.wav".into(),
                loop_track: "sound/music/solo.wav".into(),
                fade_in_ms: 0
            })
        );
        assert_eq!(
            parse_music_server_command("cs 2 \"\""),
            Some(MusicCommand::Stop { fade_out_ms: 0 })
        );
        assert_eq!(
            parse_music_server_command("cs 27 \"\""),
            Some(MusicCommand::Queue {
                track: String::new()
            })
        );
        assert!(parse_music_server_command("cs 3 hello").is_none());
        assert!(parse_music_server_command("print hi").is_none());
        let mut cs = BTreeMap::new();
        cs.insert(CS_MUSIC, String::new());
        cs.insert(CS_MUSIC_QUEUE, String::new());
        assert!(music_from_configstrings(&cs).is_empty());
    }

    #[test]
    fn mu_start_fades_in_over_two_seconds() {
        let mut m = MusicState::default();
        let cmd = parse_music_server_command("mu_start sound/music/x.wav 2000").unwrap();
        assert_eq!(
            m.apply(&cmd, 1000.0),
            vec![MusicAction::Play {
                path: "sound/music/x.wav".into()
            }]
        );
        assert_eq!(m.fade.value(1000.0), 0.0);
        assert!((m.fade.value(2000.0) - 0.5).abs() < 1e-6);
        assert_eq!(m.fade.value(3000.0), 1.0);
        assert!(
            m.tick(1000.0).is_empty(),
            "fading in does not stop the stream"
        );
        // The loop restarts when the track ends.
        assert_eq!(
            m.on_track_finished(),
            vec![MusicAction::Play {
                path: "sound/music/x.wav".into()
            }]
        );
    }

    #[test]
    fn queued_loop_starts_after_one_shot_ends() {
        let mut m = MusicState::default();
        m.apply(
            &parse_music_server_command("mu_start sound/music/a.wav").unwrap(),
            0.0,
        );
        m.apply(
            &parse_music_server_command("mu_play sound/music/once.wav").unwrap(),
            0.0,
        );
        assert_eq!(m.loop_track.as_deref(), Some("sound/music/a.wav"));
        m.apply(
            &music_from_configstring(CS_MUSIC_QUEUE, "sound/music/loop.wav").unwrap(),
            0.0,
        );
        assert_eq!(
            m.on_track_finished(),
            vec![MusicAction::Play {
                path: "sound/music/loop.wav".into()
            }]
        );
        assert!(m.queue.is_none());
        // mu_play returns to the previous loop afterwards.
        m.apply(
            &parse_music_server_command("mu_play sound/music/sting.wav").unwrap(),
            0.0,
        );
        assert_eq!(
            m.on_track_finished(),
            vec![MusicAction::Play {
                path: "sound/music/loop.wav".into()
            }]
        );
    }

    #[test]
    fn stop_and_fade_out() {
        let mut m = MusicState::default();
        m.apply(&parse_music_server_command("mu_start a.wav").unwrap(), 0.0);
        m.apply(&parse_music_server_command("mu_stop 1000").unwrap(), 100.0);
        assert!(m.tick(600.0).is_empty());
        assert!((m.fade.value(600.0) - 0.5).abs() < 1e-6);
        assert_eq!(m.tick(1100.0), vec![MusicAction::Stop]);
        assert!(m.current.is_none() && m.loop_track.is_none());
        m.apply(
            &parse_music_server_command("snd_fade 0 100 1").unwrap(),
            0.0,
        );
        assert_eq!(m.tick(200.0), vec![MusicAction::Stop, MusicAction::StopAll]);
        m.apply(&parse_music_server_command("rockandroll").unwrap(), 300.0);
        assert_eq!(m.all_fade.value(1300.0), 1.0);
    }

    #[test]
    fn intermission_music_selects_win_and_optional_lose_tracks() {
        use etgold_cgame::Team;

        // Stock pak0 only ships axis_win.wav and allies_win.wav.
        let stock_only = |p: &str| matches!(p, AXIS_WIN_MUSIC | ALLIES_WIN_MUSIC);
        assert_eq!(
            intermission_music_track(Team::Axis, Some(Team::Axis), stock_only),
            Some(AXIS_WIN_MUSIC)
        );
        assert_eq!(
            intermission_music_track(Team::Axis, Some(Team::Allies), stock_only),
            Some(AXIS_WIN_MUSIC)
        );
        assert_eq!(
            intermission_music_track(Team::Allies, Some(Team::Allies), stock_only),
            Some(ALLIES_WIN_MUSIC)
        );
        assert_eq!(
            intermission_music_track(Team::Allies, Some(Team::Axis), stock_only),
            Some(ALLIES_WIN_MUSIC)
        );
        assert_eq!(
            intermission_music_track(Team::Spectator, Some(Team::Axis), stock_only),
            None
        );

        // When a mod provides lose tracks, losing team hears its defeat track.
        let with_lose = |_: &str| true;
        assert_eq!(
            intermission_music_track(Team::Axis, Some(Team::Allies), with_lose),
            Some(ALLIES_LOSE_MUSIC)
        );
        assert_eq!(
            intermission_music_track(Team::Allies, Some(Team::Axis), with_lose),
            Some(AXIS_LOSE_MUSIC)
        );
        assert_eq!(
            intermission_music_track(Team::Axis, Some(Team::Spectator), with_lose),
            Some(AXIS_WIN_MUSIC)
        );

        assert_eq!(
            intermission_music_command(Team::Allies, Some(Team::Allies), stock_only),
            Some(MusicCommand::Start {
                intro: ALLIES_WIN_MUSIC.to_owned(),
                loop_track: String::new(),
                fade_in_ms: 0,
            })
        );
    }
}
