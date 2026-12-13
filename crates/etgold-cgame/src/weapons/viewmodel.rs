//! First-person viewmodel dynamics: bob, sway, recoil kick spring, draw dip, scoped FOV and
//! crosshair spread.

use super::*;

/// First-person viewmodel animation state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WeaponAnimState {
    /// Weapon ready at hip/aim pose.
    #[default]
    Idle,
    /// Weapon being drawn after switch.
    Raising,
    /// Weapon being lowered before switch.
    Dropping,
    /// Active firing cycle.
    Firing,
}

/// Client-side first-person weapon viewmodel dynamics: bob, sway, recoil kick spring, draw dip,
/// scoped FOV, and crosshair spread radius.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewModelState {
    /// Currently equipped weapon (`WeaponId::None` when unarmed).
    pub active_weapon: WeaponId,
    /// Current viewmodel animation FSM state.
    pub anim_state: WeaponAnimState,
    /// Walk bob phase in radians.
    pub bob_phase: f32,
    /// View-space positional bob offset.
    pub bob_offset: Vec3,
    /// View-space angular sway `[pitch, yaw, roll]` in degrees.
    pub sway_angles: Vec3,
    /// Spring-simulated recoil positional kickback in view space.
    pub recoil_offset: Vec3,
    /// Velocity of the recoil positional spring.
    pub recoil_velocity: Vec3,
    /// Spring-simulated recoil pitch/yaw kick in degrees.
    pub recoil_angles: Vec3,
    /// Remaining draw/raise timer in milliseconds (`0` when ready).
    pub draw_timer_ms: i32,
    /// Total draw duration in milliseconds.
    pub draw_duration_ms: i32,
    /// Remaining fire cooldown in milliseconds.
    pub fire_cooldown_ms: i32,
    /// `true` when scoped rifle or binoculars zoom is active.
    pub is_scoped: bool,
    /// Effective camera horizontal FOV in degrees.
    pub current_fov_deg: f32,
    /// Computed crosshair spread radius in virtual HUD pixels.
    pub crosshair_spread_radius: f32,
    /// Alternating sign for horizontal yaw recoil kick.
    recoil_side_sign: f32,
    #[serde(default)]
    life: Option<(i32, i16)>,
}

impl Default for ViewModelState {
    fn default() -> Self {
        Self::new(WeaponId::None, 90.0)
    }
}

impl ViewModelState {
    /// Construct a new [`ViewModelState`] for `weapon` at `base_fov_deg`.
    #[must_use]
    pub fn new(weapon: WeaponId, base_fov_deg: f32) -> Self {
        let def = weapon.def();
        Self {
            active_weapon: weapon,
            anim_state: WeaponAnimState::Idle,
            bob_phase: 0.0,
            bob_offset: Vec3::ZERO,
            sway_angles: Vec3::ZERO,
            recoil_offset: Vec3::ZERO,
            recoil_velocity: Vec3::ZERO,
            recoil_angles: Vec3::ZERO,
            draw_timer_ms: 0,
            draw_duration_ms: def.draw_time_ms as i32,
            fire_cooldown_ms: 0,
            is_scoped: optics_active(weapon, 0),
            current_fov_deg: if optics_active(weapon, 0) {
                def.scoped_fov_deg.unwrap_or(base_fov_deg)
            } else {
                base_fov_deg
            },
            crosshair_spread_radius: 4.0,
            recoil_side_sign: 1.0,
            life: None,
        }
    }

    /// Trigger a weapon switch to `new_weapon` (including clearing to [`WeaponId::None`]).
    pub fn on_weapon_switch(&mut self, new_weapon: WeaponId) {
        if new_weapon == self.active_weapon {
            return;
        }
        self.active_weapon = new_weapon;
        self.fire_cooldown_ms = 0;
        if new_weapon == WeaponId::None {
            self.draw_duration_ms = 0;
            self.draw_timer_ms = 0;
            self.bob_offset = Vec3::ZERO;
            self.sway_angles = Vec3::ZERO;
            self.recoil_offset = Vec3::ZERO;
            self.recoil_velocity = Vec3::ZERO;
            self.recoil_angles = Vec3::ZERO;
            self.is_scoped = false;
            self.anim_state = WeaponAnimState::Idle;
            return;
        }
        let def = new_weapon.def();
        self.draw_duration_ms = def.draw_time_ms as i32;
        self.draw_timer_ms = self.draw_duration_ms;
        self.is_scoped = optics_active(new_weapon, 0);
        self.anim_state = if self.draw_timer_ms > 0 {
            WeaponAnimState::Raising
        } else {
            WeaponAnimState::Idle
        };
    }

    /// Apply a firing impulse (recoil kick spring and fire cooldown).
    pub fn on_fire(&mut self) {
        if self.active_weapon == WeaponId::None {
            return;
        }
        let def = self.active_weapon.def();
        self.fire_cooldown_ms = def.fire_interval_ms as i32;
        self.anim_state = WeaponAnimState::Firing;

        // Impulse back along -X (view forward is +X in id Tech 3) and slightly up on +Z.
        self.recoil_velocity.x -= 18.0 + def.recoil_pitch_deg * 4.5;
        self.recoil_velocity.z += def.recoil_pitch_deg * 1.4;
        self.recoil_angles.x = (self.recoil_angles.x - def.recoil_pitch_deg).clamp(-15.0, 15.0);
        self.recoil_angles.y =
            (self.recoil_angles.y + def.recoil_yaw_deg * self.recoil_side_sign).clamp(-10.0, 10.0);
        self.recoil_side_sign = -self.recoil_side_sign;
    }

    /// Combined view-space translational offset (`bob_offset + recoil_offset + draw_dip`).
    #[must_use]
    pub fn total_offset(&self) -> Vec3 {
        let draw_dip = if self.draw_timer_ms > 0 && self.draw_duration_ms > 0 {
            let frac = self.draw_timer_ms as f32 / self.draw_duration_ms as f32;
            Vec3::new(0.0, 0.0, -6.0 * frac)
        } else {
            Vec3::ZERO
        };
        self.bob_offset + self.recoil_offset + draw_dip
    }

    /// Combined view-space angular offset (`sway_angles + recoil_angles`).
    #[must_use]
    pub fn total_angles_deg(&self) -> Vec3 {
        self.sway_angles + self.recoil_angles
    }

    /// Advance timers, spring physics, bob, sway, FOV, and crosshair spread.
    pub fn update(
        &mut self,
        ps: &PlayerState,
        dt_sec: f32,
        look_delta_deg: Vec2,
        base_fov_deg: f32,
    ) {
        self.update_for_profile(
            ps,
            dt_sec,
            look_delta_deg,
            base_fov_deg,
            etgold_physics::GameProfile::Legacy,
        );
    }

    /// Advance timers, spring physics, bob, sway, FOV, and crosshair spread using `game` for
    /// profile-scoped extended mod weapon fallbacks.
    pub fn update_for_profile(
        &mut self,
        ps: &PlayerState,
        dt_sec: f32,
        look_delta_deg: Vec2,
        base_fov_deg: f32,
        game: etgold_physics::GameProfile,
    ) {
        let dt = clamp_viewmodel_dt(dt_sec);
        let dt_ms = (dt * 1000.0).round() as i32;

        let ps_weapon = weapon_id_or_mod_fallback_for(game, ps.weapon).unwrap_or(WeaponId::None);
        let life = (ps.client_num, ps.persistant[PERS_SPAWN_COUNT]);
        if self.life.is_some_and(|previous| previous != life) {
            *self = Self::new(ps_weapon, base_fov_deg);
        }
        self.life = Some(life);
        if ps_weapon != self.active_weapon {
            self.on_weapon_switch(ps_weapon);
        }

        let def = self.active_weapon.def();

        if self.active_weapon == WeaponId::None {
            self.draw_timer_ms = 0;
            self.fire_cooldown_ms = 0;
            self.anim_state = WeaponAnimState::Idle;
            self.bob_offset = Vec3::ZERO;
            self.sway_angles = Vec3::ZERO;
            self.recoil_offset = Vec3::ZERO;
            self.recoil_velocity = Vec3::ZERO;
            self.recoil_angles = Vec3::ZERO;
        } else {
            // Advance draw / fire timers.
            self.draw_timer_ms = (self.draw_timer_ms - dt_ms).max(0);
            self.fire_cooldown_ms = (self.fire_cooldown_ms - dt_ms).max(0);

            // Update animation FSM state.
            self.anim_state = if self.draw_timer_ms > 0 {
                WeaponAnimState::Raising
            } else if self.fire_cooldown_ms > 0 {
                WeaponAnimState::Firing
            } else {
                WeaponAnimState::Idle
            };

            // Weapon walk bob (driven by horizontal speed). Vehicle occupants ride at vehicle
            // speed without running, so suppress walk bob while seated.
            let horiz_speed = if etgold_net::decode_player_vehicle_seat(ps).is_some() {
                0.0
            } else {
                ps.velocity.x.hypot(ps.velocity.y)
            };
            let bob_scale = (horiz_speed / 320.0).clamp(0.0, 1.2);
            if bob_scale > 0.05 {
                self.bob_phase =
                    (self.bob_phase + dt * (8.0 + bob_scale * 4.0)) % std::f32::consts::TAU;
                let bob_x = self.bob_phase.cos() * 0.45 * bob_scale;
                let bob_y = (self.bob_phase * 0.5).sin() * 0.65 * bob_scale;
                let bob_z = (self.bob_phase.sin().abs() - 0.5) * 0.8 * bob_scale;
                self.bob_offset = Vec3::new(bob_x, bob_y, bob_z);
            } else {
                let decay = (-dt * 12.0).exp();
                self.bob_offset *= decay;
            }

            // Look sway (lagged spring damping toward 0). The yaw delta takes the shortest way
            // round so turning across the `±180°` seam never reads as a `±358°` swing.
            let look_delta_deg = if look_delta_deg.is_finite() {
                Vec2::new(
                    look_delta_deg.x,
                    shortest_angle_delta(0.0, look_delta_deg.y),
                )
            } else {
                Vec2::ZERO
            };
            let target_sway = Vec3::new(
                (look_delta_deg.x * 0.15).clamp(-4.0, 4.0),
                (-look_delta_deg.y * 0.15).clamp(-4.0, 4.0),
                (-look_delta_deg.y * 0.1).clamp(-3.0, 3.0),
            );
            let sway_blend = 1.0 - (-dt * 14.0).exp();
            self.sway_angles = self.sway_angles.lerp(target_sway, sway_blend);

            // Exact closed-form damped recoil kick spring (`F = -k*x - c*v`) so recoil trajectory
            // and convergence are mathematically invariant across 60 / 125 / 144 / 240 / 360+ FPS.
            let (next_offset, next_velocity) =
                step_damped_spring(self.recoil_offset, self.recoil_velocity, 180.0, 22.0, dt);
            self.recoil_offset = next_offset;
            self.recoil_velocity = next_velocity;
            let angle_decay = (-dt * 14.0).exp();
            self.recoil_angles *= angle_decay;
        }

        // Scoped FOV: binoculars only zoom while `EF_ZOOMING` (`+zoom` held).
        self.is_scoped = optics_active(self.active_weapon, ps.e_flags);
        let safe_base_fov = if base_fov_deg.is_finite() {
            base_fov_deg.clamp(60.0, 120.0)
        } else {
            90.0
        };
        let target_fov = if self.is_scoped {
            def.scoped_fov_deg.unwrap_or(safe_base_fov)
        } else {
            safe_base_fov
        };
        let fov_blend = 1.0 - (-dt * 20.0).exp();
        self.current_fov_deg += (target_fov - self.current_fov_deg) * fov_blend;

        // Crosshair spread radius (accounts for weapon base spread, stance, speed, and server
        // `aim_spread_scale`).
        let horiz_speed = ps.velocity.x.hypot(ps.velocity.y);
        let pm_flags = PmFlags::from_bits_truncate(ps.pm_flags as u32);
        let eflags = EntityFlags::from_bits_truncate(ps.e_flags as u32);
        let stance_mult = if eflags.contains(EntityFlags::PRONE) {
            0.55
        } else if pm_flags.contains(PmFlags::DUCKED) {
            0.75
        } else {
            1.0
        };
        let move_spread = (horiz_speed / 320.0).clamp(0.0, 1.5) * 10.0;
        let server_spread = (ps.aim_spread_scale.clamp(0, 255) as f32 / 255.0) * 18.0;
        let base_px = (def.base_spread * 0.015).clamp(2.0, 28.0);
        let recoil_px = self.recoil_angles.x.abs() * 1.5;
        self.crosshair_spread_radius =
            ((base_px + move_spread + server_spread + recoil_px) * stance_mult).clamp(2.0, 64.0);
    }
}

/// Clamps a raw viewmodel frame delta into `[0.0, 0.1]` seconds, rejecting `NaN`, infinite, and
/// negative values so viewmodel springs remain bounded and frame-rate-independent.
#[inline]
#[must_use]
pub(super) fn clamp_viewmodel_dt(dt_sec: f32) -> f32 {
    if dt_sec.is_finite() {
        dt_sec.clamp(0.0, 0.1)
    } else {
        0.0
    }
}

/// Exact analytical step of the linear spring ODE `x'' + damping * x' + stiffness * x = 0`,
/// giving identical position and velocity trajectories regardless of frame rate.
#[must_use]
fn step_damped_spring(pos: Vec3, vel: Vec3, stiffness: f32, damping: f32, dt: f32) -> (Vec3, Vec3) {
    if dt <= 0.0 || !dt.is_finite() || !pos.is_finite() || !vel.is_finite() {
        return (
            if pos.is_finite() { pos } else { Vec3::ZERO },
            if vel.is_finite() { vel } else { Vec3::ZERO },
        );
    }
    let alpha = 0.5 * damping;
    let disc = stiffness - alpha * alpha;
    let decay = (-alpha * dt).exp();
    if disc > 1e-6 {
        let omega = disc.sqrt();
        let (sin_w, cos_w) = (omega * dt).sin_cos();
        let inv_omega = 1.0 / omega;
        let next_pos = decay * (pos * cos_w + (vel + alpha * pos) * (sin_w * inv_omega));
        let next_vel =
            decay * (vel * cos_w - (alpha * vel + stiffness * pos) * (sin_w * inv_omega));
        (next_pos, next_vel)
    } else if disc < -1e-6 {
        let beta = (-disc).sqrt();
        let e1 = ((-alpha + beta) * dt).exp();
        let e2 = ((-alpha - beta) * dt).exp();
        let inv_2b = 0.5 / beta;
        let c1 = (vel + (alpha + beta) * pos) * inv_2b;
        let c2 = (-vel - (alpha - beta) * pos) * inv_2b;
        let next_pos = c1 * e1 + c2 * e2;
        let next_vel = c1 * (-alpha + beta) * e1 + c2 * (-alpha - beta) * e2;
        (next_pos, next_vel)
    } else {
        let b = vel + alpha * pos;
        let next_pos = decay * (pos + b * dt);
        let next_vel = decay * (vel - alpha * b * dt);
        (next_pos, next_vel)
    }
}
