//! Frame pacing: `com_maxfps` / `com_maxfpsUnfocused` / `com_maxfpsMinimized` (ET `Com_Frame`),
//! `r_swapInterval` present mode and a `com_speeds` timing readout.
//!
//! The limiter waits on whole-millisecond boundaries of the same clock that feeds
//! [`Time<Real>`] (via [`TimeUpdateStrategy::ManualInstant`]), so every frame lasts an integer
//! number of msec exactly like the C client: `com_maxfps 125` gives 8 msec frames (usercmd
//! `serverTime` deltas of 8), `com_maxfps 333` gives 3 msec frames.

use std::time::Duration;

use bevy::platform::time::Instant;
use bevy::prelude::*;
use bevy::time::TimeUpdateStrategy;
use bevy::window::{PresentMode, PrimaryWindow, WindowOccluded};

use crate::demo_play::VideoCapture;
use crate::ui::{ConsoleState, CvarStore, UiScreen};

/// `com_maxfpsMinimized -1`: 10 fps while minimized.
const DEFAULT_MINIMIZED_MSEC: u32 = 100;
/// Sleep until this close to the target, then spin for sub-millisecond accuracy.
const SPIN_MARGIN: Duration = Duration::from_micros(250);

/// Minimum frame msec for the current window state (`Com_Frame`); `0` is uncapped.
///
/// `maxfps <= 0` is uncapped. `unfocused` / `minimized` caps follow ET:Legacy: `-1` is the
/// default (half `com_maxfps` unfocused, 10 fps minimized), `0` falls back to `com_maxfps`.
#[must_use]
pub fn min_frame_msec(
    maxfps: i32,
    maxfps_unfocused: i32,
    maxfps_minimized: i32,
    focused: bool,
    minimized: bool,
) -> u32 {
    let per_fps = |fps: i32| 1000 / fps.clamp(1, 1000) as u32;
    if minimized {
        match maxfps_minimized {
            v if v < 0 => return DEFAULT_MINIMIZED_MSEC,
            v if v > 0 => return per_fps(v),
            _ => {}
        }
    }
    if !focused {
        match maxfps_unfocused {
            v if v < 0 && maxfps / 2 > 0 => return per_fps(maxfps / 2),
            v if v > 0 => return per_fps(v),
            _ => {}
        }
    }
    if maxfps > 0 { per_fps(maxfps) } else { 0 }
}

/// Maps `r_swapInterval` onto a present mode: `0` no vsync, `1` vsync, `-1` adaptive.
#[must_use]
pub fn present_mode_for_swap_interval(swap_interval: i32) -> PresentMode {
    match swap_interval {
        0 => PresentMode::AutoNoVsync,
        v if v < 0 => PresentMode::AutoVsync,
        _ => PresentMode::Fifo,
    }
}

/// Integer-millisecond frame limiter state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameLimiter {
    last_release_ms: Option<u64>,
}

impl FrameLimiter {
    /// A limiter whose current frame started at `frame_start_ms`.
    #[must_use]
    pub fn starting_at(frame_start_ms: u64) -> Self {
        Self {
            last_release_ms: Some(frame_start_ms),
        }
    }

    /// The msec timestamp the next frame may start at, or `None` when it may start now.
    #[must_use]
    pub fn target_ms(&self, min_msec: u32) -> Option<u64> {
        (min_msec > 0)
            .then_some(self.last_release_ms)
            .flatten()
            .map(|last| last + u64::from(min_msec))
    }

    /// Records a frame start at `now_ms`, returning its msec (`com_frameTime - lastTime`).
    pub fn release(&mut self, now_ms: u64) -> u32 {
        let msec = self
            .last_release_ms
            .map_or(0, |last| now_ms.saturating_sub(last));
        self.last_release_ms = Some(now_ms);
        u32::try_from(msec).unwrap_or(u32::MAX)
    }
}

/// Frame timing readout (`com_speeds`), also for the dev tools.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameTimings {
    /// Integer msec of the last frame.
    pub frame_msec: u32,
    /// Current minimum frame msec (`0` uncapped).
    pub min_msec: u32,
    /// Milliseconds of work in the last frame (before the limiter).
    pub work_ms: f32,
    /// Milliseconds the limiter slept / spun in the last frame.
    pub wait_ms: f32,
    /// Smoothed frames per second.
    pub fps: f32,
}

/// Frame limiter resource.
#[derive(Resource, Debug, Default)]
pub struct FramePacer {
    limiter: FrameLimiter,
    /// Latest timings.
    pub timings: FrameTimings,
    /// Whether the primary window is occluded / minimized.
    pub minimized: bool,
    speeds_accum: (u32, f32, f32, u32, u32),
    speeds_last_print_ms: u64,
}

/// Registers frame pacing systems.
pub struct FramePacingPlugin;

impl Plugin for FramePacingPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<FramePacer>()
            .add_systems(PostUpdate, apply_swap_interval_system)
            .add_systems(Last, frame_limiter_system);
    }
}

/// Applies `r_swapInterval` to the primary window's present mode.
fn apply_swap_interval_system(
    cvars: Option<Res<CvarStore>>,
    mut windows: Query<&mut Window, With<PrimaryWindow>>,
    mut synced: Local<bool>,
) {
    let Some(cvars) = cvars else {
        return;
    };
    if *synced && !cvars.is_changed() {
        return;
    }
    let Ok(mut window) = windows.single_mut() else {
        return;
    };
    *synced = true;
    let mode = present_mode_for_swap_interval(cvars.0.get_i32("r_swapInterval").unwrap_or(0));
    if window.present_mode != mode {
        window.present_mode = mode;
    }
}

fn cvar_i32(cvars: Option<&CvarStore>, name: &str, default: i32) -> i32 {
    cvars.and_then(|c| c.0.get_i32(name)).unwrap_or(default)
}

/// `Last`: sleeps / spins until the next whole-msec frame boundary and pins the next
/// frame's [`Time<Real>`] to the release instant.
#[allow(clippy::too_many_arguments)]
fn frame_limiter_system(
    real_time: Res<Time<Real>>,
    cvars: Option<Res<CvarStore>>,
    screen: Option<Res<State<UiScreen>>>,
    video: Option<Res<VideoCapture>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut occluded: MessageReader<WindowOccluded>,
    mut strategy: ResMut<TimeUpdateStrategy>,
    mut pacer: ResMut<FramePacer>,
    console: Option<ResMut<ConsoleState>>,
) {
    for ev in occluded.read() {
        pacer.minimized = ev.occluded;
    }
    if video.as_deref().is_some_and(VideoCapture::recording) {
        return;
    }
    let Some(origin) = real_time.first_update() else {
        return;
    };
    let cvars = cvars.as_deref();
    let (focused, zero_size) = windows.single().map_or((true, false), |w| {
        (
            w.focused,
            w.physical_width() == 0 || w.physical_height() == 0,
        )
    });
    let min_msec = min_frame_msec(
        cvar_i32(cvars, "com_maxfps", 125),
        cvar_i32(cvars, "com_maxfpsUnfocused", -1),
        cvar_i32(cvars, "com_maxfpsMinimized", -1),
        focused,
        pacer.minimized || zero_size,
    );
    let in_game = screen
        .as_deref()
        .is_none_or(|s| *s.get() == UiScreen::InGame);
    let spin_margin = if focused && !pacer.minimized && !zero_size && in_game {
        SPIN_MARGIN
    } else {
        Duration::ZERO
    };

    let ms_since = |instant: Instant| instant.saturating_duration_since(origin).as_millis() as u64;
    let frame_start = origin + real_time.elapsed();
    let work_start = Instant::now();
    // `lastTime`: this frame started at the previous release (see `ManualInstant` below).
    pacer.limiter = FrameLimiter::starting_at(ms_since(frame_start));

    if let Some(target_ms) = pacer.limiter.target_ms(min_msec) {
        let target = origin + Duration::from_millis(target_ms);
        loop {
            let now = Instant::now();
            if ms_since(now) >= target_ms {
                break;
            }
            let remaining = target.saturating_duration_since(now);
            if remaining > spin_margin {
                std::thread::sleep(remaining - spin_margin);
            } else {
                std::hint::spin_loop();
                std::thread::yield_now();
            }
        }
    }

    let release = Instant::now();
    let release_ms = ms_since(release);
    let frame_msec = pacer.limiter.release(release_ms);
    *strategy = TimeUpdateStrategy::ManualInstant(release);

    let work_ms = work_start
        .saturating_duration_since(frame_start)
        .as_secs_f32()
        * 1000.0;
    let wait_ms = release.saturating_duration_since(work_start).as_secs_f32() * 1000.0;
    let fps = if frame_msec > 0 {
        1000.0 / frame_msec as f32
    } else {
        pacer.timings.fps
    };
    pacer.timings = FrameTimings {
        frame_msec,
        min_msec,
        work_ms,
        wait_ms,
        fps: pacer.timings.fps * 0.9 + fps * 0.1,
    };

    // `com_speeds`: once a second, summarize frame msec and time split.
    if cvar_i32(cvars, "com_speeds", 0) != 0 {
        let acc = &mut pacer.speeds_accum;
        acc.0 += 1;
        acc.1 += work_ms;
        acc.2 += wait_ms;
        acc.3 = if acc.0 == 1 {
            frame_msec
        } else {
            acc.3.min(frame_msec)
        };
        acc.4 = acc.4.max(frame_msec);
        if release_ms.saturating_sub(pacer.speeds_last_print_ms) >= 1000 {
            let (frames, work, wait, min, max) = pacer.speeds_accum;
            let elapsed = release_ms.saturating_sub(pacer.speeds_last_print_ms).max(1);
            if let Some(mut console) = console {
                console.push_line(format!(
                    "frames:{frames} fps:{:.1} msec min:{min} max:{max} work:{:.2} wait:{:.2} cap:{min_msec}",
                    frames as f32 * 1000.0 / elapsed as f32,
                    work / frames as f32,
                    wait / frames as f32,
                ));
            }
            pacer.speeds_accum = Default::default();
            pacer.speeds_last_print_ms = release_ms;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maxfps_gives_integer_msec_caps() {
        assert_eq!(min_frame_msec(125, -1, -1, true, false), 8);
        assert_eq!(min_frame_msec(333, -1, -1, true, false), 3);
        assert_eq!(min_frame_msec(76, -1, -1, true, false), 13);
        assert_eq!(min_frame_msec(0, -1, -1, true, false), 0);
        // Unfocused: default half of com_maxfps, explicit cap, or 0 = same as focused.
        assert_eq!(min_frame_msec(125, -1, -1, false, false), 16);
        assert_eq!(min_frame_msec(125, 30, -1, false, false), 33);
        assert_eq!(min_frame_msec(125, 0, -1, false, false), 8);
        assert_eq!(min_frame_msec(0, -1, -1, false, false), 0);
        // Minimized wins over unfocused.
        assert_eq!(min_frame_msec(125, 30, -1, false, true), 100);
        assert_eq!(min_frame_msec(125, 30, 5, false, true), 200);
        assert_eq!(min_frame_msec(125, 30, 0, false, true), 33);
    }

    /// Simulates the limiter on a microsecond clock with varying work per frame.
    fn simulate(min_msec: u32, work_us: &[u64]) -> Vec<u32> {
        let mut limiter = FrameLimiter::default();
        // Releases land just after a msec boundary, as in the real limiter.
        let mut now_us = 1_234_037u64;
        limiter.release(now_us / 1000);
        let mut out = Vec::new();
        for &work in work_us {
            now_us += work;
            if let Some(target) = limiter.target_ms(min_msec)
                && now_us / 1000 < target
            {
                // Spin until the clock reaches the target msec (+ a little wake-up jitter).
                now_us = target * 1000 + 37;
            }
            out.push(limiter.release(now_us / 1000));
        }
        out
    }

    #[test]
    fn maxfps_125_and_333_hold_exact_frame_msec() {
        let work: Vec<u64> = (0..500).map(|i| 300 + (i * 997) % 2600).collect();
        assert!(simulate(8, &work).iter().all(|&m| m == 8));
        let fast: Vec<u64> = (0..500).map(|i| 100 + (i * 331) % 2400).collect();
        assert!(simulate(3, &fast).iter().all(|&m| m == 3));
        // Uncapped: frames are as long as the work (truncated to whole msec).
        assert_eq!(simulate(0, &[2_000, 2_000]), vec![2, 2]);
        // A slow frame overruns the cap; the next one is measured from its real start.
        assert_eq!(simulate(8, &[9_500, 1_000]), vec![9, 8]);
    }

    #[test]
    fn usercmd_server_time_deltas_follow_frame_msec() {
        // `InputState::advance_frame_time` on the limiter's msec clock yields 8 ms deltas.
        let mut state = crate::input::InputState::default();
        let mut limiter = FrameLimiter::default();
        let mut now_ms = 50_000u64;
        limiter.release(now_ms);
        state.advance_frame_time(now_ms);
        let mut last = state.server_time_ms;
        for _ in 0..125 {
            now_ms = limiter.target_ms(8).unwrap();
            limiter.release(now_ms);
            state.advance_frame_time(now_ms);
            assert_eq!(state.server_time_ms - last, 8);
            last = state.server_time_ms;
        }
    }

    #[test]
    fn swap_interval_maps_to_present_mode() {
        assert_eq!(present_mode_for_swap_interval(0), PresentMode::AutoNoVsync);
        assert_eq!(present_mode_for_swap_interval(1), PresentMode::Fifo);
        assert_eq!(present_mode_for_swap_interval(2), PresentMode::Fifo);
        assert_eq!(present_mode_for_swap_interval(-1), PresentMode::AutoVsync);
    }
}
