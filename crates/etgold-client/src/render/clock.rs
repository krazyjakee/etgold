//! Unified presentation clock and deterministic PRNG seed derivation for reproducible captures
//! (#42).
//!
//! Normal gameplay uses [`PresentationClockMode::Live`], which mirrors Bevy's live `Time` without
//! mutating any Bevy clock resource or altering gameplay / `etgold-physics` `bg_pmove` math.
//!
//! When `--time-ms`, `--fixed-step-ms`, `--seed`, or a `--scene` `[time]` block is active:
//! - [`PresentationClockMode::Frozen`] pins presentation time to an exact millisecond timestamp
//!   with `dt = 0` on every frame.
//! - [`PresentationClockMode::FixedStep`] starts at `start_ms` and advances by exact `step_ms`
//!   milliseconds per frame (pausable during map/pipeline warmup so every run steps identically).
//! - [`sync_presentation_clock_system`] runs in [`First`] after [`bevy::time::TimeSystems`] to
//!   keep Bevy's `Time`, `Time<Virtual>` (driving GPU `globals.time` / `globals.delta_time` and
//!   `AutoExposure`), and `bevy_hanabi`'s `Time<EffectSimulation>` locked to the exact same
//!   deterministic timestamp while leaving `Time<Real>` untouched for capture delays and network
//!   timers.

use std::time::Duration;

use bevy::prelude::*;
use bevy::time::Virtual;
use bevy_hanabi::EffectSimulation;
use etgold_cgame::{SceneTime, SceneTimeMode};

/// Default wrap period matching Bevy's `Time::DEFAULT_WRAP_PERIOD` (1 hour in milliseconds).
const WRAP_PERIOD_MS: u64 = 3_600_000;

/// Deterministic 64-bit SplitMix64 mixing step (independent of process-random `RandomState`).
#[inline]
#[must_use]
pub const fn mix_u64(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Stable 64-bit FNV-1a hash for subsystem/effect tags and map names.
#[inline]
#[must_use]
pub const fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h = 0xCBF2_9CE4_8422_2325_u64;
    let mut i = 0;
    while i < bytes.len() {
        h ^= bytes[i] as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
        i += 1;
    }
    h
}

/// Operating mode of [`PresentationClock`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PresentationClockMode {
    /// Normal live play: mirrors Bevy's `Time` without mutating any Bevy clock.
    #[default]
    Live,
    /// Frozen at a fixed timestamp `ms` (`dt = 0` on every frame).
    Frozen {
        /// Constant presentation timestamp in milliseconds.
        ms: u64,
    },
    /// Fixed-step frame series starting at `start_ms` and advancing by `step_ms` per frame.
    FixedStep {
        /// Initial presentation timestamp in milliseconds.
        start_ms: u64,
        /// Per-frame presentation increment in milliseconds.
        step_ms: u32,
    },
}

impl From<SceneTimeMode> for PresentationClockMode {
    fn from(mode: SceneTimeMode) -> Self {
        match mode {
            SceneTimeMode::Live => Self::Live,
            SceneTimeMode::Frozen { ms } => Self::Frozen { ms },
            SceneTimeMode::FixedStep { start_ms, step_ms } => {
                Self::FixedStep { start_ms, step_ms }
            }
        }
    }
}

impl From<PresentationClockMode> for SceneTimeMode {
    fn from(mode: PresentationClockMode) -> Self {
        match mode {
            PresentationClockMode::Live => Self::Live,
            PresentationClockMode::Frozen { ms } => Self::Frozen { ms },
            PresentationClockMode::FixedStep { start_ms, step_ms } => {
                Self::FixedStep { start_ms, step_ms }
            }
        }
    }
}

/// Unified renderer/VFX presentation clock and deterministic seed source (#42).
#[derive(Resource, Debug, Clone)]
pub struct PresentationClock {
    mode: PresentationClockMode,
    current_ms: u64,
    elapsed_secs_f64: f64,
    elapsed_secs_wrapped: f32,
    delta_ms: u32,
    delta_secs: f32,
    delta_secs_f64: f64,
    frame_index: u64,
    awaiting_initial_frame: bool,
    paused: bool,
    epoch: u64,
    seed: Option<u64>,
    effect_ordinal: u64,
}

impl Default for PresentationClock {
    fn default() -> Self {
        Self::live()
    }
}

impl PresentationClock {
    /// Normal live presentation clock (unseeded; leaves all Bevy clocks untouched).
    #[must_use]
    pub const fn live() -> Self {
        Self {
            mode: PresentationClockMode::Live,
            current_ms: 0,
            elapsed_secs_f64: 0.0,
            elapsed_secs_wrapped: 0.0,
            delta_ms: 0,
            delta_secs: 0.0,
            delta_secs_f64: 0.0,
            frame_index: 0,
            awaiting_initial_frame: true,
            paused: false,
            epoch: 0,
            seed: None,
            effect_ordinal: 0,
        }
    }

    /// Constructs a [`PresentationClock`] from a validated [`SceneTime`] configuration.
    #[must_use]
    pub fn from_scene_time(cfg: SceneTime) -> Self {
        match cfg.mode {
            SceneTimeMode::Live => Self {
                seed: cfg.seed,
                ..Self::live()
            },
            SceneTimeMode::Frozen { ms } => Self::frozen(ms, cfg.seed),
            SceneTimeMode::FixedStep { start_ms, step_ms } => {
                Self::fixed_step(start_ms, step_ms, cfg.seed)
            }
        }
    }

    /// Constructs a frozen presentation clock pinned to `ms` milliseconds (`dt = 0`).
    #[must_use]
    pub fn frozen(ms: u64, seed: Option<u64>) -> Self {
        let mut clock = Self {
            mode: PresentationClockMode::Frozen { ms },
            seed,
            ..Self::live()
        };
        clock.set_ms(ms, 0);
        clock
    }

    /// Constructs a fixed-step presentation clock starting at `start_ms` and advancing by
    /// `step_ms` per frame (clamped to `>= 1`).
    #[must_use]
    pub fn fixed_step(start_ms: u64, step_ms: u32, seed: Option<u64>) -> Self {
        let step_ms = step_ms.max(1);
        let mut clock = Self {
            mode: PresentationClockMode::FixedStep { start_ms, step_ms },
            seed,
            ..Self::live()
        };
        clock.set_ms(start_ms, 0);
        clock
    }

    fn set_ms(&mut self, elapsed_ms: u64, delta_ms: u32) {
        self.current_ms = elapsed_ms;
        self.elapsed_secs_f64 = elapsed_ms as f64 / 1000.0;
        self.elapsed_secs_wrapped = ((elapsed_ms % WRAP_PERIOD_MS) as f64 / 1000.0) as f32;
        self.delta_ms = delta_ms;
        self.delta_secs_f64 = f64::from(delta_ms) / 1000.0;
        self.delta_secs = self.delta_secs_f64 as f32;
    }

    fn mirror_live(&mut self, time: &Time) {
        self.elapsed_secs_f64 = time.elapsed_secs_f64();
        self.elapsed_secs_wrapped = time.elapsed_secs_wrapped();
        self.current_ms = (self.elapsed_secs_f64.max(0.0) * 1000.0).floor() as u64;
        self.delta_secs = time.delta_secs();
        self.delta_secs_f64 = time.delta_secs_f64();
        self.delta_ms = (self.delta_secs_f64.max(0.0) * 1000.0).round() as u32;
    }

    /// Returns the configured operating mode.
    #[inline]
    #[must_use]
    pub const fn mode(&self) -> PresentationClockMode {
        self.mode
    }

    /// Returns `true` when driven deterministically (`Frozen` or `FixedStep`).
    #[inline]
    #[must_use]
    pub const fn is_deterministic(&self) -> bool {
        !matches!(self.mode, PresentationClockMode::Live)
    }

    /// Returns `true` when frozen at a single timestamp (`dt = 0`).
    #[inline]
    #[must_use]
    pub const fn is_frozen(&self) -> bool {
        matches!(self.mode, PresentationClockMode::Frozen { .. })
    }

    /// Returns `true` when stepping by a fixed per-frame delta.
    #[inline]
    #[must_use]
    pub const fn is_fixed_step(&self) -> bool {
        matches!(self.mode, PresentationClockMode::FixedStep { .. })
    }

    /// Returns `true` when fixed-step advancement is paused (e.g. during map/pipeline warmup).
    #[inline]
    #[must_use]
    pub const fn is_paused(&self) -> bool {
        self.paused
    }

    /// Pauses or unpauses fixed-step advancement. When paused, `current_ms` holds steady and
    /// `delta_ms` is `0`.
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        if paused && self.is_deterministic() {
            let ms = self.current_ms;
            self.set_ms(ms, 0);
        }
    }

    /// Returns the explicit seed configured via `[time] seed` or `--seed`, if any.
    #[inline]
    #[must_use]
    pub const fn seed(&self) -> Option<u64> {
        self.seed
    }

    /// Returns the effective deterministic root seed: explicit `seed` when provided, `Some(0)`
    /// when a deterministic clock mode is active without an explicit seed, or `None` in normal
    /// unseeded live play.
    #[inline]
    #[must_use]
    pub const fn effective_seed(&self) -> Option<u64> {
        match self.seed {
            Some(s) => Some(s),
            None if self.is_deterministic() => Some(0),
            None => None,
        }
    }

    /// Monotonic reset epoch incremented by [`Self::reset`] (e.g. between `--scene` shots).
    #[inline]
    #[must_use]
    pub const fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Frame index elapsed since construction or the most recent [`Self::reset`].
    #[inline]
    #[must_use]
    pub const fn frame_index(&self) -> u64 {
        self.frame_index
    }

    /// Current presentation timestamp in milliseconds.
    #[inline]
    #[must_use]
    pub const fn elapsed_ms(&self) -> u64 {
        self.current_ms
    }

    /// Current presentation elapsed time in seconds (`f32`).
    #[inline]
    #[must_use]
    pub const fn elapsed_secs(&self) -> f32 {
        self.elapsed_secs_f64 as f32
    }

    /// Current presentation elapsed time in seconds (`f64`).
    #[inline]
    #[must_use]
    pub const fn elapsed_secs_f64(&self) -> f64 {
        self.elapsed_secs_f64
    }

    /// Current presentation elapsed time wrapped modulo 1 hour (`f32`, matching `globals.time`).
    #[inline]
    #[must_use]
    pub const fn elapsed_secs_wrapped(&self) -> f32 {
        self.elapsed_secs_wrapped
    }

    /// Current frame delta in milliseconds.
    #[inline]
    #[must_use]
    pub const fn delta_ms(&self) -> u32 {
        self.delta_ms
    }

    /// Current frame delta in seconds (`f32`).
    #[inline]
    #[must_use]
    pub const fn delta_secs(&self) -> f32 {
        self.delta_secs
    }

    /// Current frame delta in seconds (`f64`).
    #[inline]
    #[must_use]
    pub const fn delta_secs_f64(&self) -> f64 {
        self.delta_secs_f64
    }

    /// Converts this clock's configuration into a [`SceneTime`] summary for `manifest.json`.
    #[must_use]
    pub const fn to_scene_time(&self) -> SceneTime {
        SceneTime {
            mode: match self.mode {
                PresentationClockMode::Live => SceneTimeMode::Live,
                PresentationClockMode::Frozen { ms } => SceneTimeMode::Frozen { ms },
                PresentationClockMode::FixedStep { start_ms, step_ms } => {
                    SceneTimeMode::FixedStep { start_ms, step_ms }
                }
            },
            seed: self.seed,
        }
    }

    /// Resets the clock back to its configured start timestamp (`frozen_ms` or `start_ms`),
    /// zeroes `delta`, resets the per-epoch effect seed ordinal, and increments [`Self::epoch`]
    /// so stateful visual/VFX systems reset cleanly between `--scene` shots and variants.
    pub fn reset(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.effect_ordinal = 0;
        self.frame_index = 0;
        self.awaiting_initial_frame = true;
        match self.mode {
            PresentationClockMode::Live => {}
            PresentationClockMode::Frozen { ms } => self.set_ms(ms, 0),
            PresentationClockMode::FixedStep { start_ms, .. } => self.set_ms(start_ms, 0),
        }
    }

    /// Advances the deterministic clock by one presentation frame.
    ///
    /// - In [`PresentationClockMode::Frozen`], `elapsed_ms` remains pinned and `delta_ms` is `0`.
    /// - In [`PresentationClockMode::FixedStep`], when paused `elapsed_ms` holds steady with
    ///   `delta_ms = 0`; when unpaused the very first frame after construction or [`Self::reset`]
    ///   sits at exact `start_ms` (`delta_ms = 0`) and every subsequent frame advances by
    ///   `step_ms`.
    pub fn tick_frame(&mut self) {
        match self.mode {
            PresentationClockMode::Live => {}
            PresentationClockMode::Frozen { ms } => {
                self.awaiting_initial_frame = false;
                self.set_ms(ms, 0);
            }
            PresentationClockMode::FixedStep { start_ms, step_ms } => {
                if self.paused {
                    let ms = self.current_ms;
                    self.set_ms(ms, 0);
                } else if self.awaiting_initial_frame {
                    self.awaiting_initial_frame = false;
                    self.frame_index = 0;
                    self.set_ms(start_ms, 0);
                } else {
                    let next_ms = self.current_ms.saturating_add(u64::from(step_ms));
                    self.frame_index = self.frame_index.saturating_add(1);
                    self.set_ms(next_ms, step_ms);
                }
            }
        }
    }

    /// Derives a deterministic 64-bit seed for `(subsystem, id)` when seeded or deterministic, or
    /// returns `None` in unseeded live play.
    #[must_use]
    pub fn derive_seed_u64(&self, subsystem: &str, id: u64) -> Option<u64> {
        self.effective_seed()
            .map(|root| mix_u64(root ^ fnv1a_64(subsystem.as_bytes()) ^ mix_u64(id)))
    }

    /// Derives a deterministic non-zero 32-bit PRNG seed for `(subsystem, id)` when seeded or
    /// deterministic, or returns `None` in unseeded live play.
    #[must_use]
    pub fn derive_seed_u32(&self, subsystem: &str, id: u64) -> Option<u32> {
        self.derive_seed_u64(subsystem, id).map(|v| {
            let folded = (v as u32) ^ ((v >> 32) as u32);
            if folded == 0 { 1 } else { folded }
        })
    }

    /// Allocates the next deterministic non-zero 32-bit effect PRNG seed for `tag` in the current
    /// epoch (reset by [`Self::reset`]). Returns `None` in unseeded live play.
    pub fn next_effect_seed(&mut self, tag: &str) -> Option<u32> {
        let ordinal = self.effect_ordinal;
        self.effect_ordinal = self.effect_ordinal.wrapping_add(1);
        self.derive_seed_u32(tag, ordinal)
    }

    /// Returns `true` once whenever `clock` advances to a new [`Self::epoch`], updating
    /// `last_epoch` in place. Always returns `false` when `clock` is `None`.
    #[inline]
    pub fn take_epoch_reset(clock: Option<&Self>, last_epoch: &mut u64) -> bool {
        let Some(clock) = clock else {
            return false;
        };
        let epoch = clock.epoch();
        if epoch != *last_epoch {
            *last_epoch = epoch;
            true
        } else {
            false
        }
    }

    /// Resolves presentation elapsed seconds (`f32`), falling back to Bevy's `time` in live mode
    /// or headless tests without [`PresentationClock`].
    #[inline]
    #[must_use]
    pub fn resolve_elapsed_secs(clock: Option<&Self>, time: &Time) -> f32 {
        match clock {
            Some(c) if c.is_deterministic() => c.elapsed_secs(),
            _ => time.elapsed_secs(),
        }
    }

    /// Resolves presentation elapsed seconds (`f64`), falling back to Bevy's `time` in live mode
    /// or headless tests without [`PresentationClock`].
    #[inline]
    #[must_use]
    pub fn resolve_elapsed_secs_f64(clock: Option<&Self>, time: &Time) -> f64 {
        match clock {
            Some(c) if c.is_deterministic() => c.elapsed_secs_f64(),
            _ => time.elapsed_secs_f64(),
        }
    }

    /// Resolves presentation wrapped elapsed seconds (`f32`, modulo 1 hour), falling back to
    /// Bevy's `time` in live mode or headless tests without [`PresentationClock`].
    #[inline]
    #[must_use]
    pub fn resolve_elapsed_secs_wrapped(clock: Option<&Self>, time: &Time) -> f32 {
        match clock {
            Some(c) if c.is_deterministic() => c.elapsed_secs_wrapped(),
            _ => time.elapsed_secs_wrapped(),
        }
    }

    /// Resolves presentation frame delta seconds (`f32`), falling back to Bevy's `time` in live
    /// mode or headless tests without [`PresentationClock`].
    #[inline]
    #[must_use]
    pub fn resolve_delta_secs(clock: Option<&Self>, time: &Time) -> f32 {
        match clock {
            Some(c) if c.is_deterministic() => c.delta_secs(),
            _ => time.delta_secs(),
        }
    }

    /// Resolves presentation frame delta seconds (`f64`), falling back to Bevy's `time` in live
    /// mode or headless tests without [`PresentationClock`].
    #[inline]
    #[must_use]
    pub fn resolve_delta_secs_f64(clock: Option<&Self>, time: &Time) -> f64 {
        match clock {
            Some(c) if c.is_deterministic() => c.delta_secs_f64(),
            _ => time.delta_secs_f64(),
        }
    }
}

/// Builds a fresh Bevy `Time<T>` sitting at exact `(elapsed, delta)` without ever triggering
/// `Time::advance_to`'s monotonic-only assertion when resetting backwards between shots.
fn build_time_at<T: Default>(elapsed: Duration, delta: Duration, wrap_period: Duration) -> Time<T> {
    let mut t = Time::<T>::default();
    if !wrap_period.is_zero() {
        t.set_wrap_period(wrap_period);
    }
    let base = elapsed.saturating_sub(delta);
    if !base.is_zero() {
        t.advance_by(base);
    }
    t.advance_by(delta);
    t
}

/// `First` (after [`bevy::time::TimeSystems`]): synchronizes Bevy's generic `Time`,
/// `Time<Virtual>`, and `bevy_hanabi`'s `Time<EffectSimulation>` with [`PresentationClock`]
/// whenever deterministic capture timing is active.
///
/// In [`PresentationClockMode::Live`], Bevy's clocks are never mutated; live values are simply
/// mirrored into [`PresentationClock`] via `bypass_change_detection()`.
pub fn sync_presentation_clock_system(
    mut clock: ResMut<PresentationClock>,
    time: Option<ResMut<Time>>,
    virtual_time: Option<ResMut<Time<Virtual>>>,
    effect_sim: Option<ResMut<Time<EffectSimulation>>>,
) {
    if !clock.is_deterministic() {
        if let Some(time) = time {
            clock.bypass_change_detection().mirror_live(&time);
        }
        return;
    }

    clock.tick_frame();
    let elapsed = Duration::from_millis(clock.current_ms);
    let delta = Duration::from_millis(u64::from(clock.delta_ms));

    match (virtual_time, time) {
        (Some(mut vt), Some(mut t)) => {
            let wrap = vt.wrap_period();
            *vt = build_time_at::<Virtual>(elapsed, delta, wrap);
            *t = vt.as_generic();
        }
        (Some(mut vt), None) => {
            let wrap = vt.wrap_period();
            *vt = build_time_at::<Virtual>(elapsed, delta, wrap);
        }
        (None, Some(mut t)) => {
            let wrap = t.wrap_period();
            *t = build_time_at::<()>(elapsed, delta, wrap);
        }
        (None, None) => {}
    }
    if let Some(mut sim) = effect_sim {
        let wrap = sim.wrap_period();
        *sim = build_time_at::<EffectSimulation>(elapsed, delta, wrap);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_clock_leaves_bevy_time_untouched_and_unseeded() {
        let mut app = App::new();
        let mut t = Time::<()>::default();
        t.advance_by(Duration::from_millis(4321));
        app.insert_resource(t)
            .insert_resource(PresentationClock::live())
            .add_systems(First, sync_presentation_clock_system);

        app.update();

        let bevy_time = app.world().resource::<Time>();
        assert_eq!(bevy_time.elapsed(), Duration::from_millis(4321));
        assert_eq!(bevy_time.delta(), Duration::from_millis(4321));

        let clock = app.world().resource::<PresentationClock>();
        assert!(!clock.is_deterministic());
        assert_eq!(clock.elapsed_ms(), 4321);
        assert_eq!(clock.effective_seed(), None);
        assert_eq!(clock.derive_seed_u32("weather", 1), None);
    }

    #[test]
    fn frozen_clock_pins_bevy_and_hanabi_time_with_zero_delta() {
        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<Time<Virtual>>()
            .init_resource::<Time<EffectSimulation>>()
            .insert_resource(PresentationClock::frozen(12_000, Some(7)))
            .add_systems(First, sync_presentation_clock_system);

        for _ in 0..5 {
            app.update();
            let clock = app.world().resource::<PresentationClock>();
            assert!(clock.is_frozen());
            assert_eq!(clock.elapsed_ms(), 12_000);
            assert_eq!(clock.delta_ms(), 0);
            assert!((clock.elapsed_secs_f64() - 12.0).abs() < 1e-9);
            assert!((clock.elapsed_secs_wrapped() - 12.0).abs() < 1e-6);
            assert_eq!(clock.delta_secs(), 0.0);

            let t = app.world().resource::<Time>();
            assert_eq!(t.elapsed(), Duration::from_millis(12_000));
            assert_eq!(t.delta(), Duration::ZERO);

            let sim = app.world().resource::<Time<EffectSimulation>>();
            assert_eq!(sim.elapsed(), Duration::from_millis(12_000));
            assert_eq!(sim.delta(), Duration::ZERO);
        }
    }

    #[test]
    fn fixed_step_clock_steps_deterministically_and_resets_between_shots() {
        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<Time<Virtual>>()
            .init_resource::<Time<EffectSimulation>>()
            .insert_resource(PresentationClock::fixed_step(12_000, 16, Some(7)))
            .add_systems(First, sync_presentation_clock_system);

        // Paused warmup holds start_ms with dt = 0.
        app.world_mut()
            .resource_mut::<PresentationClock>()
            .set_paused(true);
        app.update();
        app.update();
        assert_eq!(
            app.world().resource::<PresentationClock>().elapsed_ms(),
            12_000
        );
        assert_eq!(app.world().resource::<PresentationClock>().delta_ms(), 0);

        // Unpause: frame 0 sits at exact start_ms, then advances by 16 ms/frame.
        app.world_mut()
            .resource_mut::<PresentationClock>()
            .set_paused(false);
        let mut series_a = Vec::new();
        for _ in 0..4 {
            app.update();
            let c = app.world().resource::<PresentationClock>();
            let t = app.world().resource::<Time>();
            let sim = app.world().resource::<Time<EffectSimulation>>();
            assert_eq!(t.elapsed(), Duration::from_millis(c.elapsed_ms()));
            assert_eq!(t.delta(), Duration::from_millis(u64::from(c.delta_ms())));
            assert_eq!(sim.elapsed(), Duration::from_millis(c.elapsed_ms()));
            assert_eq!(sim.delta(), Duration::from_millis(u64::from(c.delta_ms())));
            series_a.push((c.elapsed_ms(), c.delta_ms(), c.frame_index()));
        }
        assert_eq!(
            series_a,
            vec![
                (12_000, 0, 0),
                (12_016, 16, 1),
                (12_032, 16, 2),
                (12_048, 16, 3),
            ]
        );

        // Reset between shots: goes cleanly backwards to start_ms without panicking and reproduces
        // the exact same series.
        let prev_epoch = app.world().resource::<PresentationClock>().epoch();
        app.world_mut().resource_mut::<PresentationClock>().reset();
        assert_eq!(
            app.world().resource::<PresentationClock>().epoch(),
            prev_epoch + 1
        );

        let mut series_b = Vec::new();
        for _ in 0..4 {
            app.update();
            let c = app.world().resource::<PresentationClock>();
            series_b.push((c.elapsed_ms(), c.delta_ms(), c.frame_index()));
        }
        assert_eq!(series_a, series_b);
    }

    #[test]
    fn deterministic_seed_derivation_is_reproducible_and_resets_per_epoch() {
        let mut c1 = PresentationClock::frozen(12_000, Some(7));
        let mut c2 = PresentationClock::frozen(12_000, Some(7));
        let c_other = PresentationClock::frozen(12_000, Some(8));

        assert_eq!(
            c1.derive_seed_u32("atmosphere", fnv1a_64(b"oasis")),
            c2.derive_seed_u32("atmosphere", fnv1a_64(b"oasis"))
        );
        assert_ne!(
            c1.derive_seed_u32("atmosphere", fnv1a_64(b"oasis")),
            c_other.derive_seed_u32("atmosphere", fnv1a_64(b"oasis"))
        );
        assert_ne!(
            c1.derive_seed_u32("atmosphere", 1),
            c1.derive_seed_u32("weather", 1)
        );

        let seq_a: Vec<Option<u32>> = (0..5).map(|_| c1.next_effect_seed("hanabi")).collect();
        assert!(seq_a.iter().all(|s| s.is_some_and(|v| v != 0)));

        // After reset(), the per-epoch sequence starts identically from ordinal 0.
        c1.reset();
        let seq_b: Vec<Option<u32>> = (0..5).map(|_| c1.next_effect_seed("hanabi")).collect();
        assert_eq!(seq_a, seq_b);

        // Deterministic mode with no explicit seed still provides a stable fallback seed (0).
        let unseeded_det = PresentationClock::frozen(5000, None);
        assert_eq!(unseeded_det.effective_seed(), Some(0));
        assert!(unseeded_det.derive_seed_u32("weather", 1).is_some());
    }
}
