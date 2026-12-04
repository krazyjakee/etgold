//! Tank hydraulic turret traverse and chassis suspension landing thump models.

use etgold_physics::TANK_SPEC;

use super::tuning::{exp_alpha, lerp};

/// Output of one frame of [`TurretAudioModel`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TurretAudioOutput {
    pub spin_gain: f32,
    pub spin_speed: f64,
    pub trigger_start: bool,
    pub trigger_stop: bool,
    pub is_silent: bool,
}

/// Hysteresis + fade model for tank main turret hydraulic traverse audio.
#[derive(Debug, Clone, Default)]
pub struct TurretAudioModel {
    spinning: bool,
    hold_secs: f32,
    envelope: f32,
    cue_cooldown_secs: f32,
    smooth_rate: f32,
}

impl TurretAudioModel {
    const START_RATE_DEG_PER_SEC: f32 = 9.0;
    const STOP_RATE_DEG_PER_SEC: f32 = 3.5;
    const HOLD_WINDOW_SECS: f32 = 0.11;
    const FADE_IN_SECS: f32 = 0.08;
    const FADE_OUT_SECS: f32 = 0.15;
    const CUE_COOLDOWN_SECS: f32 = 0.35;

    /// Whether the turret traverse loop is completely silent.
    #[must_use]
    pub const fn is_silent(&self) -> bool {
        !self.spinning && self.envelope <= 0.001
    }

    pub fn tick(
        &mut self,
        dt: f32,
        yaw_rate_deg_per_sec: f32,
        enabled: bool,
        enclosed_first_person: bool,
    ) -> TurretAudioOutput {
        let dt = if dt.is_finite() {
            dt.clamp(0.0, 0.1)
        } else {
            0.0
        };
        let rate = if yaw_rate_deg_per_sec.is_finite() && enabled {
            yaw_rate_deg_per_sec.abs()
        } else {
            0.0
        };
        self.cue_cooldown_secs = (self.cue_cooldown_secs - dt).max(0.0);
        self.smooth_rate += (rate - self.smooth_rate) * exp_alpha(12.0, dt);

        let mut trigger_start = false;
        let mut trigger_stop = false;
        if !enabled {
            self.spinning = false;
            self.hold_secs = 0.0;
        } else if self.spinning {
            if self.smooth_rate >= Self::STOP_RATE_DEG_PER_SEC {
                self.hold_secs = Self::HOLD_WINDOW_SECS;
            } else {
                self.hold_secs = (self.hold_secs - dt).max(0.0);
                if self.hold_secs <= 0.0 {
                    self.spinning = false;
                    if self.cue_cooldown_secs <= 0.0 {
                        trigger_stop = true;
                        self.cue_cooldown_secs = Self::CUE_COOLDOWN_SECS;
                    }
                }
            }
        } else if self.smooth_rate >= Self::START_RATE_DEG_PER_SEC {
            self.spinning = true;
            self.hold_secs = Self::HOLD_WINDOW_SECS;
            if self.cue_cooldown_secs <= 0.0 {
                trigger_start = true;
                self.cue_cooldown_secs = Self::CUE_COOLDOWN_SECS;
            }
        }

        if self.spinning {
            self.envelope = (self.envelope + dt / Self::FADE_IN_SECS).min(1.0);
        } else {
            self.envelope = (self.envelope - dt / Self::FADE_OUT_SECS).max(0.0);
        }

        let norm = (self.smooth_rate / TANK_SPEC.turret_slew_deg_per_sec.max(1.0)).clamp(0.0, 1.0);
        let gain_scale = if enclosed_first_person { 0.42 } else { 0.36 };
        let spin_gain = (self.envelope * gain_scale * (0.65 + 0.35 * norm)).clamp(0.0, 1.0);
        let spin_speed = f64::from(lerp(0.90, 1.12, norm));
        let is_silent = !self.spinning && self.envelope <= 0.001;

        TurretAudioOutput {
            spin_gain,
            spin_speed,
            trigger_start,
            trigger_stop,
            is_silent,
        }
    }
}

/// Detects sharp vertical landing/bump impulses to trigger a low-pitched chassis thump.
#[derive(Debug, Clone, Default)]
pub struct SuspensionThumpModel {
    prev_vel_z: Option<f32>,
    cooldown_secs: f32,
}

impl SuspensionThumpModel {
    const MIN_IMPULSE_QU_PER_SEC: f32 = 95.0;
    const MAX_IMPULSE_QU_PER_SEC: f32 = 320.0;
    const COOLDOWN_SECS: f32 = 0.45;

    /// Returns `Some((gain, speed))` when the chassis absorbs a landing/bump impulse.
    pub fn tick(&mut self, dt: f32, vel_z: f32, enabled: bool) -> Option<(f32, f64)> {
        let dt = if dt.is_finite() {
            dt.clamp(0.0, 0.1)
        } else {
            0.0
        };
        self.cooldown_secs = (self.cooldown_secs - dt).max(0.0);
        if !enabled || !vel_z.is_finite() {
            self.prev_vel_z = None;
            return None;
        }
        let prev = self.prev_vel_z.replace(vel_z)?;
        // Positive delta from downward motion (landing/compression bottom-out).
        let impulse = vel_z - prev;
        if prev < -45.0 && impulse >= Self::MIN_IMPULSE_QU_PER_SEC && self.cooldown_secs <= 0.0 {
            self.cooldown_secs = Self::COOLDOWN_SECS;
            let strength = ((impulse - Self::MIN_IMPULSE_QU_PER_SEC)
                / (Self::MAX_IMPULSE_QU_PER_SEC - Self::MIN_IMPULSE_QU_PER_SEC))
                .clamp(0.0, 1.0);
            let gain = lerp(0.24, 0.65, strength);
            let speed = f64::from(lerp(0.66, 0.56, strength));
            Some((gain, speed))
        } else {
            None
        }
    }
}
