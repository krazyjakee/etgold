//! Map reveal curtain: holds the loading screen until the first frames have settled, then fades.

use super::*;

/// Seconds the reveal curtain takes to fade from the loading screen into the live world.
pub(super) const REVEAL_FADE_SECS: f64 = 0.7;
/// Consecutive idle render frames before the world counts as settled: filters the one-frame idle
/// gaps between pipeline batches queued by newly activated cameras, HUD and models.
pub(super) const REVEAL_SETTLE_FRAMES: u32 = 12;
/// Minimum wall time the pipeline cache must stay idle before the curtain lifts.
pub(super) const REVEAL_SETTLE_SECS: f64 = 0.3;
/// Hard cap on holding the curtain so a material that keeps queueing pipelines cannot trap the
/// player behind the loading screen.
pub(super) const REVEAL_MAX_HOLD_SECS: f64 = 15.0;

/// Reveal curtain lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(super) enum RevealPhase {
    /// No curtain.
    #[default]
    Inactive,
    /// Opaque, waiting for the world's render pipelines to settle.
    Holding {
        /// Hold start (real seconds).
        since: f64,
        /// Start of the current idle streak.
        idle_since: Option<f64>,
        /// Render frames in the current idle streak.
        idle_frames: u32,
        /// Last observed [`RenderPipelinesReady::frames_rendered`].
        last_frame: u64,
    },
    /// Fading out to reveal the world.
    Fading {
        /// Fade start (real seconds).
        since: f64,
    },
}

/// One frame of render-world readiness fed to [`MapRevealCurtain::update`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RevealSample {
    /// [`RenderPipelinesReady::frames_rendered`].
    pub frames_rendered: u64,
    /// `true` while pipelines compile, the map loads, or map warmup proxies are pending.
    pub busy: bool,
    /// [`RenderPipelinesReady::waiting_pipelines`].
    pub waiting_pipelines: u32,
}

/// Loading-screen curtain kept over the world after `Connecting -> InGame` (#320 follow-up).
///
/// The connecting screen holds only while the primary camera warms map pipelines (capped at a few
/// seconds). Entering the game activates the sky portal, HUD, view weapon and player models, whose
/// pipelines compile over the next frames, so map chunks would pop in one by one. The curtain
/// keeps drawing the same loading screen above everything while all of that renders underneath,
/// then fades it out once the pipeline cache stays idle.
#[derive(Resource, Debug, Default)]
pub struct MapRevealCurtain {
    phase: RevealPhase,
    waiting: u32,
    peak_waiting: u32,
    progress: f32,
    opacity: f32,
    held_secs: f64,
}

impl MapRevealCurtain {
    /// Raises the opaque curtain at `now` (real seconds); `frames_rendered` seeds the idle streak.
    pub fn begin(&mut self, now: f64, frames_rendered: u64) {
        *self = Self {
            phase: RevealPhase::Holding {
                since: now,
                idle_since: None,
                idle_frames: 0,
                last_frame: frames_rendered,
            },
            opacity: 1.0,
            ..Self::default()
        };
    }

    /// Drops the curtain immediately (disconnect, back to a menu).
    pub fn cancel(&mut self) {
        *self = Self::default();
    }

    /// `true` while the curtain draws anything.
    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.phase != RevealPhase::Inactive
    }

    /// `true` while fading out to the world.
    #[must_use]
    pub fn is_fading(&self) -> bool {
        matches!(self.phase, RevealPhase::Fading { .. })
    }

    /// Curtain opacity `[0.0, 1.0]`.
    #[must_use]
    pub const fn opacity(&self) -> f32 {
        self.opacity
    }

    /// Monotonic settle progress `[0.0, 1.0]`.
    #[must_use]
    pub const fn progress(&self) -> f32 {
        self.progress
    }

    /// Pipelines still compiling at the last sample.
    #[must_use]
    pub const fn waiting_pipelines(&self) -> u32 {
        self.waiting
    }

    /// Seconds since the curtain went up.
    #[must_use]
    pub const fn held_secs(&self) -> f64 {
        self.held_secs
    }

    /// Advances the curtain at `now` (real seconds).
    pub fn update(&mut self, now: f64, sample: RevealSample) {
        match self.phase {
            RevealPhase::Inactive => self.opacity = 0.0,
            RevealPhase::Holding {
                since,
                mut idle_since,
                mut idle_frames,
                last_frame,
            } => {
                let new_frames = sample.frames_rendered.saturating_sub(last_frame);
                self.held_secs = (now - since).max(0.0);
                self.waiting = sample.waiting_pipelines;
                self.peak_waiting = self.peak_waiting.max(sample.waiting_pipelines);
                if sample.busy {
                    idle_since = None;
                    idle_frames = 0;
                } else if new_frames > 0 {
                    idle_since.get_or_insert(now);
                    idle_frames =
                        idle_frames.saturating_add(u32::try_from(new_frames).unwrap_or(u32::MAX));
                }

                let compiled = if self.peak_waiting == 0 {
                    1.0
                } else {
                    1.0 - self.waiting as f32 / self.peak_waiting as f32
                };
                let settle = (idle_frames as f32 / REVEAL_SETTLE_FRAMES as f32).min(1.0);
                let target = if sample.busy {
                    0.85 * compiled
                } else {
                    0.85 + 0.15 * settle
                };
                self.progress = self.progress.max(target.clamp(0.0, 1.0));

                let settled = idle_frames >= REVEAL_SETTLE_FRAMES
                    && idle_since.is_some_and(|t| now - t >= REVEAL_SETTLE_SECS);
                let timed_out = self.held_secs >= REVEAL_MAX_HOLD_SECS;
                if settled || timed_out {
                    if !settled {
                        tracing::warn!(
                            waiting = self.waiting,
                            "map reveal curtain timed out with pipelines still compiling"
                        );
                    } else {
                        tracing::debug!(
                            held_secs = self.held_secs,
                            peak_pipelines = self.peak_waiting,
                            "map settled; revealing world"
                        );
                    }
                    self.progress = 1.0;
                    self.phase = RevealPhase::Fading { since: now };
                } else {
                    self.phase = RevealPhase::Holding {
                        since,
                        idle_since,
                        idle_frames,
                        last_frame: sample.frames_rendered,
                    };
                }
                self.opacity = 1.0;
            }
            RevealPhase::Fading { since } => {
                let t = ((now - since) / REVEAL_FADE_SECS).clamp(0.0, 1.0) as f32;
                // Smoothstep: eases out of the loading screen and into the world.
                self.opacity = 1.0 - t * t * (3.0 - 2.0 * t);
                if t >= 1.0 {
                    self.cancel();
                }
            }
        }
    }
}

/// `Update`: raises the [`MapRevealCurtain`] on `Connecting -> InGame` and lifts it once the
/// render world's pipeline cache stays idle. Headless worlds (no render frames) skip it.
#[allow(clippy::too_many_arguments)]
pub fn update_map_reveal_curtain_system(
    time: Res<Time<Real>>,
    screen: Res<State<UiScreen>>,
    mut curtain: ResMut<MapRevealCurtain>,
    pipelines_ready: Option<Res<RenderPipelinesReady>>,
    warmup: Option<Res<PipelineWarmupState>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    map_load: Option<Res<MapLoadState>>,
    mut prev_screen: Local<Option<UiScreen>>,
) {
    let current = *screen.get();
    let prev = prev_screen.replace(current);
    let frames_rendered = pipelines_ready
        .as_deref()
        .map_or(0, |r| r.frames_rendered());
    if current != UiScreen::InGame || frames_rendered == 0 {
        if curtain.is_visible() {
            curtain.cancel();
        }
        return;
    }
    let Some(ready) = pipelines_ready.as_deref() else {
        return;
    };
    let now = time.elapsed_secs_f64();
    if prev == Some(UiScreen::Connecting) {
        curtain.begin(now, frames_rendered);
    }
    if !curtain.is_visible() {
        return;
    }
    let bsp_ptr = loaded_map
        .as_deref()
        .and_then(|m| m.bsp.as_ref())
        .map(|b| std::sync::Arc::as_ptr(b) as usize);
    let busy = !ready.is_ready()
        || map_load.as_deref().is_some_and(MapLoadState::is_loading)
        || warmup
            .as_deref()
            .is_some_and(|w| w.is_map_warmup_pending(bsp_ptr));
    curtain.update(
        now,
        RevealSample {
            frames_rendered,
            busy,
            waiting_pipelines: ready.waiting_pipelines(),
        },
    );
}
