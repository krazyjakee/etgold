//! Difficulty-scaled aiming, `AdjustAim` dynamic scaling, ballistic lead, line-of-fire safety,
//! and spring-damped [`BotAimController`].

use etgold_net::{UserCmd, buttons};
use etgold_physics::shortest_deg_delta;
use glam::{Vec2, Vec3};

use super::weapon_select::{WeaponCategory, WeaponCombatSpec, weapon_combat_spec};
use super::{ET_GRAVITY, HEAT_FEATHER_HIGH, HEAT_FEATHER_LOW};
use crate::bots::locomotion::{BotDifficulty, look_angles_to, weapon_can_fire_underwater};
use crate::bots::perception::PerceivedTarget;

/// Difficulty-scaled aiming, reaction, inertia, recoil/spread, burst, sniper-delay, and strafing
/// profile across all seven Omni-Bot difficulty tiers (`0..=6`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DifficultyCombatProfile {
    pub reaction_delay_ms: i32,
    pub max_slew_deg_per_sec: f32,
    pub spring_stiffness: f32,
    pub damping_ratio: f32,
    pub tracking_error_deg: f32,
    /// Additional recoil/spread cone (degrees) accumulated during sustained automatic fire.
    pub spread_error_deg: f32,
    pub headshot_bias: f32,
    /// Fraction of target velocity lead compensated on projectile weapons (`0.0..=1.0`).
    pub ballistic_lead_accuracy: f32,
    pub burst_fire_ms: u32,
    pub burst_pause_ms: u32,
    pub snipe_delay_ms: u32,
    pub strafe_enabled: bool,
    pub sprint_strafe_enabled: bool,
}

impl DifficultyCombatProfile {
    /// Return calibrated combat parameters for Omni-Bot `difficulty` (`0..=6`).
    #[must_use]
    pub const fn for_difficulty(difficulty: BotDifficulty) -> Self {
        match difficulty {
            BotDifficulty::Novice => Self {
                reaction_delay_ms: 540,
                max_slew_deg_per_sec: 145.0,
                spring_stiffness: 12.0,
                damping_ratio: 0.96,
                tracking_error_deg: 4.8,
                spread_error_deg: 3.2,
                headshot_bias: 0.02,
                ballistic_lead_accuracy: 0.25,
                burst_fire_ms: 220,
                burst_pause_ms: 340,
                snipe_delay_ms: 1_700,
                strafe_enabled: false,
                sprint_strafe_enabled: false,
            },
            BotDifficulty::Easy => Self {
                reaction_delay_ms: 420,
                max_slew_deg_per_sec: 200.0,
                spring_stiffness: 18.0,
                damping_ratio: 0.93,
                tracking_error_deg: 3.5,
                spread_error_deg: 2.4,
                headshot_bias: 0.08,
                ballistic_lead_accuracy: 0.45,
                burst_fire_ms: 280,
                burst_pause_ms: 260,
                snipe_delay_ms: 1_400,
                strafe_enabled: true,
                sprint_strafe_enabled: false,
            },
            BotDifficulty::Normal => Self {
                reaction_delay_ms: 310,
                max_slew_deg_per_sec: 275.0,
                spring_stiffness: 27.0,
                damping_ratio: 0.90,
                tracking_error_deg: 2.3,
                spread_error_deg: 1.6,
                headshot_bias: 0.20,
                ballistic_lead_accuracy: 0.65,
                burst_fire_ms: 350,
                burst_pause_ms: 200,
                snipe_delay_ms: 1_120,
                strafe_enabled: true,
                sprint_strafe_enabled: false,
            },
            BotDifficulty::Hard => Self {
                reaction_delay_ms: 210,
                max_slew_deg_per_sec: 360.0,
                spring_stiffness: 40.0,
                damping_ratio: 0.87,
                tracking_error_deg: 1.4,
                spread_error_deg: 1.0,
                headshot_bias: 0.38,
                ballistic_lead_accuracy: 0.82,
                burst_fire_ms: 430,
                burst_pause_ms: 150,
                snipe_delay_ms: 880,
                strafe_enabled: true,
                sprint_strafe_enabled: true,
            },
            BotDifficulty::Expert => Self {
                reaction_delay_ms: 140,
                max_slew_deg_per_sec: 450.0,
                spring_stiffness: 54.0,
                damping_ratio: 0.85,
                tracking_error_deg: 0.80,
                spread_error_deg: 0.55,
                headshot_bias: 0.56,
                ballistic_lead_accuracy: 0.92,
                burst_fire_ms: 500,
                burst_pause_ms: 110,
                snipe_delay_ms: 700,
                strafe_enabled: true,
                sprint_strafe_enabled: true,
            },
            BotDifficulty::Master => Self {
                reaction_delay_ms: 90,
                max_slew_deg_per_sec: 535.0,
                spring_stiffness: 68.0,
                damping_ratio: 0.83,
                tracking_error_deg: 0.42,
                spread_error_deg: 0.28,
                headshot_bias: 0.70,
                ballistic_lead_accuracy: 0.97,
                burst_fire_ms: 560,
                burst_pause_ms: 85,
                snipe_delay_ms: 580,
                strafe_enabled: true,
                sprint_strafe_enabled: true,
            },
            BotDifficulty::Insane => Self {
                reaction_delay_ms: 55,
                max_slew_deg_per_sec: 620.0,
                spring_stiffness: 84.0,
                damping_ratio: 0.81,
                tracking_error_deg: 0.18,
                spread_error_deg: 0.10,
                headshot_bias: 0.82,
                ballistic_lead_accuracy: 1.0,
                burst_fire_ms: 620,
                burst_pause_ms: 65,
                snipe_delay_ms: 480,
                strafe_enabled: true,
                sprint_strafe_enabled: true,
            },
        }
    }
}

/// Maximum signed tier shift permitted by Omni-Bot `AdjustAim` dynamic scaling.
pub const ADJUST_AIM_MAX_OFFSET: f32 = 1.5;

/// Dynamic Omni-Bot `AdjustAim` scaling state that smoothly nudges aim error, reaction latency,
/// and slew speed within bounded limits based on a bot's live combat performance.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AdjustAimState {
    /// Whether dynamic `AdjustAim` scaling is active (`[Difficulty] AdjustAim`).
    pub enabled: bool,
    offset_tiers: f32,
    kills: u32,
    deaths: u32,
}

impl AdjustAimState {
    /// Create a new [`AdjustAimState`] toggled by `enabled`.
    #[inline]
    #[must_use]
    pub const fn new(enabled: bool) -> Self {
        Self {
            enabled,
            offset_tiers: 0.0,
            kills: 0,
            deaths: 0,
        }
    }

    /// Current signed skill offset in `[-ADJUST_AIM_MAX_OFFSET, +ADJUST_AIM_MAX_OFFSET]`.
    #[inline]
    #[must_use]
    pub const fn offset_tiers(&self) -> f32 {
        self.offset_tiers
    }

    /// Number of kills recorded since last reset.
    #[inline]
    #[must_use]
    pub const fn kills(&self) -> u32 {
        self.kills
    }

    /// Number of deaths recorded since last reset.
    #[inline]
    #[must_use]
    pub const fn deaths(&self) -> u32 {
        self.deaths
    }

    /// Record a kill by this bot: gently softens aim if dominating so matches stay fair.
    pub fn record_kill(&mut self) {
        self.kills = self.kills.saturating_add(1);
        if self.enabled {
            self.offset_tiers =
                (self.offset_tiers - 0.12).clamp(-ADJUST_AIM_MAX_OFFSET, ADJUST_AIM_MAX_OFFSET);
        }
    }

    /// Record a death by this bot: gently sharpens aim if struggling.
    pub fn record_death(&mut self) {
        self.deaths = self.deaths.saturating_add(1);
        if self.enabled {
            self.offset_tiers =
                (self.offset_tiers + 0.15).clamp(-ADJUST_AIM_MAX_OFFSET, ADJUST_AIM_MAX_OFFSET);
        }
    }

    /// Reset dynamic offset and K/D counters (e.g. on map change).
    pub fn reset(&mut self) {
        self.offset_tiers = 0.0;
        self.kills = 0;
        self.deaths = 0;
    }

    /// Apply bounded dynamic scaling onto `base` when `self.enabled` is `true`.
    #[must_use]
    pub fn apply_to_profile(&self, base: DifficultyCombatProfile) -> DifficultyCombatProfile {
        if !self.enabled || self.offset_tiers.abs() < 1e-4 {
            return base;
        }
        let off = self
            .offset_tiers
            .clamp(-ADJUST_AIM_MAX_OFFSET, ADJUST_AIM_MAX_OFFSET);
        let react_mul = (1.0 - 0.14 * off).clamp(0.65, 1.45);
        let slew_mul = (1.0 + 0.12 * off).clamp(0.70, 1.35);
        let stiff_mul = (1.0 + 0.14 * off).clamp(0.65, 1.40);
        let err_mul = (1.0 - 0.18 * off).clamp(0.55, 1.60);
        DifficultyCombatProfile {
            reaction_delay_ms: ((base.reaction_delay_ms as f32) * react_mul)
                .round()
                .clamp(40.0, 750.0) as i32,
            max_slew_deg_per_sec: (base.max_slew_deg_per_sec * slew_mul).clamp(110.0, 720.0),
            spring_stiffness: (base.spring_stiffness * stiff_mul).clamp(8.0, 105.0),
            tracking_error_deg: (base.tracking_error_deg * err_mul).clamp(0.10, 6.5),
            spread_error_deg: (base.spread_error_deg * err_mul).clamp(0.05, 4.5),
            headshot_bias: (base.headshot_bias + 0.08 * off).clamp(0.0, 0.90),
            ballistic_lead_accuracy: (base.ballistic_lead_accuracy + 0.08 * off).clamp(0.15, 1.0),
            ..base
        }
    }
}

/// Computes ballistic aim point in Z-up space with target velocity lead and gravity drop
/// compensation (`0.5 * g * t^2`).
#[must_use]
pub fn compute_ballistic_aim_point(
    muzzle: Vec3,
    target_pos: Vec3,
    target_vel: Vec3,
    spec: WeaponCombatSpec,
) -> Vec3 {
    if !muzzle.is_finite() || !target_pos.is_finite() {
        return target_pos;
    }
    if spec.projectile_speed <= 1.0 {
        return target_pos;
    }
    let dist = muzzle.distance(target_pos);
    let t_flight = (dist / spec.projectile_speed).clamp(0.0, 4.0);
    let mut lead = target_pos;
    if target_vel.is_finite() {
        lead += target_vel * t_flight;
    }
    if spec.gravity_scale > 0.0 {
        let drop = 0.5 * ET_GRAVITY * spec.gravity_scale * t_flight * t_flight;
        lead.z += drop;
    }
    lead
}

/// Returns `true` if any friendly player lies inside the firing cylinder from `muzzle` to
/// `aim_point` (honoring `g_friendlyfire`).
#[must_use]
pub fn friendly_in_line_of_fire(
    muzzle: Vec3,
    aim_point: Vec3,
    friendly_positions: &[Vec3],
    friendly_fire_enabled: bool,
    corridor_radius: f32,
) -> bool {
    if !friendly_fire_enabled || !muzzle.is_finite() || !aim_point.is_finite() {
        return false;
    }
    let seg = aim_point - muzzle;
    let len_sq = seg.length_squared();
    if len_sq <= 1e-4 {
        return false;
    }
    let r_sq = corridor_radius.max(16.0).powi(2);
    for &ally in friendly_positions {
        if !ally.is_finite() {
            continue;
        }
        let ally_center = ally + Vec3::new(0.0, 0.0, 32.0);
        let t = (ally_center - muzzle).dot(seg) / len_sq;
        if t <= 0.02 || t >= 0.98 {
            continue;
        }
        let closest = muzzle + seg * t;
        if closest.distance_squared(ally_center) <= r_sq {
            return true;
        }
    }
    false
}

/// Spring-damped, difficulty-scaled aim, burst, overheat-feathering, and sniper-delay controller.
#[derive(Debug, Clone)]
pub struct BotAimController {
    aim_angles: Vec3,
    aim_velocity: Vec2,
    initialized: bool,
    last_update_ms: Option<i32>,
    overheat_cooling: bool,
    burst_elapsed_ms: u32,
    sustained_fire_ms: u32,
    snipe_cooldown_ms: u32,
    grenade_cook_ms: u32,
    noise_phase: f32,
    adjust_aim: AdjustAimState,
}

impl Default for BotAimController {
    fn default() -> Self {
        Self::new()
    }
}

impl BotAimController {
    /// Create a fresh combat aim controller.
    #[must_use]
    pub fn new() -> Self {
        Self {
            aim_angles: Vec3::ZERO,
            aim_velocity: Vec2::ZERO,
            initialized: false,
            last_update_ms: None,
            overheat_cooling: false,
            burst_elapsed_ms: 0,
            sustained_fire_ms: 0,
            snipe_cooldown_ms: 0,
            grenade_cook_ms: 0,
            noise_phase: 0.0,
            adjust_aim: AdjustAimState::new(false),
        }
    }

    /// Enable or disable Omni-Bot `AdjustAim` dynamic aim scaling on this controller.
    pub fn set_adjust_aim(&mut self, enabled: bool) {
        self.adjust_aim.enabled = enabled;
    }

    /// Read-only access to this controller's [`AdjustAimState`].
    #[inline]
    #[must_use]
    pub const fn adjust_aim(&self) -> &AdjustAimState {
        &self.adjust_aim
    }

    /// Mutable access to this controller's [`AdjustAimState`] (e.g. to record kills/deaths).
    #[inline]
    #[must_use]
    pub fn adjust_aim_mut(&mut self) -> &mut AdjustAimState {
        &mut self.adjust_aim
    }

    /// Reset transient spring/cooldown state (e.g. on respawn).
    pub fn reset(&mut self) {
        self.aim_velocity = Vec2::ZERO;
        self.initialized = false;
        self.last_update_ms = None;
        self.overheat_cooling = false;
        self.burst_elapsed_ms = 0;
        self.sustained_fire_ms = 0;
        self.snipe_cooldown_ms = 0;
        self.grenade_cook_ms = 0;
    }

    /// Sync internal aim angles with the bot's live view angles while out of combat so the next
    /// target acquisition slews smoothly from where the bot is actually looking.
    #[inline]
    pub fn sync_angles(&mut self, view_angles: Vec3) {
        if view_angles.is_finite() {
            self.aim_angles = view_angles;
            self.aim_velocity = Vec2::ZERO;
            self.initialized = true;
            self.last_update_ms = None;
        }
    }

    /// Current smoothed aim angles `[pitch, yaw, roll]` in degrees.
    #[inline]
    #[must_use]
    pub const fn aim_angles(&self) -> Vec3 {
        self.aim_angles
    }

    /// Returns `true` when overheat feathering is currently holding fire to cool down.
    #[inline]
    #[must_use]
    pub const fn is_overheat_cooling(&self) -> bool {
        self.overheat_cooling
    }

    /// Advance spring-damped aim toward `target`, apply weapon discipline (overheat feathering,
    /// `SnipeDelay`, grenade cooking, self-splash, FF, waterproof), and return updated `UserCmd`
    /// attack/zoom/reload bits.
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        server_time_ms: i32,
        dt_ms: u32,
        eye_pos: Vec3,
        current_angles: Vec3,
        delta_angles: Vec3,
        weapon_id: u8,
        heat_fraction: f32,
        water_level: i32,
        target: &PerceivedTarget,
        difficulty: BotDifficulty,
        friendly_positions: &[Vec3],
        friendly_fire_enabled: bool,
    ) -> AimStepOutput {
        let profile = self
            .adjust_aim
            .apply_to_profile(DifficultyCombatProfile::for_difficulty(difficulty));
        let spec = weapon_combat_spec(weapon_id);
        let dt_sec = (dt_ms as f32 * 0.001).clamp(0.001, 0.2);

        let stale_gap = self
            .last_update_ms
            .is_some_and(|prev| server_time_ms.saturating_sub(prev).abs() > 250);
        if !self.initialized || stale_gap {
            self.aim_angles = if current_angles.is_finite() {
                current_angles
            } else {
                Vec3::ZERO
            };
            self.aim_velocity = Vec2::ZERO;
            self.initialized = true;
        }
        self.last_update_ms = Some(server_time_ms);

        self.snipe_cooldown_ms = self.snipe_cooldown_ms.saturating_sub(dt_ms);
        self.noise_phase = (self.noise_phase + dt_sec * 3.1) % std::f32::consts::TAU;

        // Aim height blended between torso and headshot according to difficulty headshot_bias.
        let aim_z = if target.is_vehicle {
            48.0
        } else {
            let torso = target.posture.torso_height();
            let head = target.posture.headshot_height();
            torso + (head - torso) * profile.headshot_bias
        };
        let raw_target_pt = target.last_known_pos + Vec3::new(0.0, 0.0, aim_z);
        let scaled_vel = target.velocity * profile.ballistic_lead_accuracy;
        let aim_pt = compute_ballistic_aim_point(eye_pos, raw_target_pt, scaled_vel, spec);

        // Deterministic human-like tracking wobble + sustained-fire recoil/spread cone.
        let recoil_frac = (self.sustained_fire_ms as f32 / 600.0).clamp(0.0, 1.0);
        let total_error_deg = profile.tracking_error_deg + profile.spread_error_deg * recoil_frac;
        let (mut desired_pitch, mut desired_yaw) = look_angles_to(eye_pos, aim_pt);
        desired_yaw += self.noise_phase.sin() * total_error_deg;
        let pitch_wobble = (self.noise_phase * 1.37).cos() * total_error_deg * 0.6;
        desired_pitch = (desired_pitch + pitch_wobble).clamp(-89.0, 89.0);

        // Spring-damped angular slew with hard per-tick rate cap (never snaps instantaneously).
        let err_pitch = desired_pitch - self.aim_angles.x;
        let err_yaw = shortest_deg_delta(self.aim_angles.y, desired_yaw);
        let omega = profile.spring_stiffness.sqrt();
        let damping = 2.0 * profile.damping_ratio * omega;

        let accel_p = profile.spring_stiffness * err_pitch - damping * self.aim_velocity.x;
        let accel_y = profile.spring_stiffness * err_yaw - damping * self.aim_velocity.y;
        self.aim_velocity.x += accel_p * dt_sec;
        self.aim_velocity.y += accel_y * dt_sec;

        let max_step = profile.max_slew_deg_per_sec * dt_sec;
        let step_p = (self.aim_velocity.x * dt_sec).clamp(-max_step, max_step);
        let step_y = (self.aim_velocity.y * dt_sec).clamp(-max_step, max_step);
        self.aim_angles.x = (self.aim_angles.x + step_p).clamp(-89.0, 89.0);
        self.aim_angles.y += step_y;
        self.aim_angles.z = 0.0;

        let final_err_p = (desired_pitch - self.aim_angles.x).abs();
        let final_err_y = shortest_deg_delta(self.aim_angles.y, desired_yaw).abs();
        let aim_error_deg = final_err_p.hypot(final_err_y);

        // Overheat feathering (`Sten`, `MP34`, `Mobile MG42`/`Browning`, fixed MG42).
        if spec.overheats {
            if heat_fraction >= HEAT_FEATHER_HIGH {
                self.overheat_cooling = true;
            } else if heat_fraction <= HEAT_FEATHER_LOW {
                self.overheat_cooling = false;
            }
        } else {
            self.overheat_cooling = false;
        }

        let reaction_ready =
            server_time_ms.saturating_sub(target.first_seen_ms) >= profile.reaction_delay_ms;
        let in_range = target.distance <= spec.max_range;
        let splash_safe = spec.splash_radius <= 0.0 || target.distance >= spec.splash_radius;
        let waterproof_ok = water_level < 3 || weapon_can_fire_underwater(weapon_id);
        let ff_clear = !friendly_in_line_of_fire(
            eye_pos,
            aim_pt,
            friendly_positions,
            friendly_fire_enabled,
            32.0,
        );
        let shield_ok = !target.is_shielded
            || !matches!(
                spec.category,
                WeaponCategory::Rocket
                    | WeaponCategory::RifleGrenade
                    | WeaponCategory::HandGrenade
                    | WeaponCategory::Mortar
            );

        let fire_cone_deg = match spec.category {
            WeaponCategory::ScopedRifle => 2.5,
            WeaponCategory::Rifle => 4.5,
            WeaponCategory::Flamethrower | WeaponCategory::Rocket => 9.0,
            _ => 6.5,
        };

        let mut want_attack = false;
        let mut want_zoom = false;

        if spec.scoped_alt.is_some() && target.distance >= 700.0 && target.currently_visible {
            want_zoom = true;
        }

        let can_fire = target.currently_visible
            && reaction_ready
            && in_range
            && splash_safe
            && waterproof_ok
            && ff_clear
            && shield_ok
            && !self.overheat_cooling
            && aim_error_deg <= fire_cone_deg;

        if can_fire {
            if spec.is_scoped {
                if self.snipe_cooldown_ms == 0 {
                    want_attack = true;
                    self.snipe_cooldown_ms = profile.snipe_delay_ms;
                }
            } else if spec.fire_on_release {
                self.grenade_cook_ms = self.grenade_cook_ms.saturating_add(dt_ms);
                if self.grenade_cook_ms < 850 {
                    want_attack = true;
                } else {
                    want_attack = false;
                    self.grenade_cook_ms = 0;
                }
            } else {
                let cycle = profile
                    .burst_fire_ms
                    .saturating_add(profile.burst_pause_ms)
                    .max(1);
                let burst_pos = self.burst_elapsed_ms % cycle;
                self.burst_elapsed_ms = self.burst_elapsed_ms.wrapping_add(dt_ms);
                want_attack = target.distance < 400.0 || burst_pos < profile.burst_fire_ms;
            }
        } else {
            self.grenade_cook_ms = 0;
        }

        if want_attack {
            self.sustained_fire_ms = self.sustained_fire_ms.saturating_add(dt_ms).min(1_200);
        } else {
            self.sustained_fire_ms = self
                .sustained_fire_ms
                .saturating_sub(dt_ms.saturating_mul(2));
        }

        let mut cmd_buttons = 0u8;
        let mut cmd_wbuttons = 0u8;
        if want_attack {
            cmd_buttons |= buttons::BUTTON_ATTACK;
        }
        if want_zoom {
            cmd_wbuttons |= buttons::WBUTTON_ZOOM;
        }

        AimStepOutput {
            aim_angles: self.aim_angles,
            quantized_cmd_angles: {
                let mut tmp = UserCmd::default();
                tmp.set_view_angles(
                    self.aim_angles.x - delta_angles.x,
                    self.aim_angles.y - delta_angles.y,
                    -delta_angles.z,
                );
                tmp.angles
            },
            buttons: cmd_buttons,
            wbuttons: cmd_wbuttons,
            fired: want_attack,
        }
    }
}

/// Output of one [`BotAimController::update`] step.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AimStepOutput {
    pub aim_angles: Vec3,
    pub quantized_cmd_angles: [i32; 3],
    pub buttons: u8,
    pub wbuttons: u8,
    pub fired: bool,
}
