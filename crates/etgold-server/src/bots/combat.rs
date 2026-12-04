//! Difficulty-scaled aiming, full W:ET / ET:Legacy weapon discipline (overheat feathering,
//! ballistic lead, self-splash/FF/waterproof safety, scoped `SnipeDelay`, Engineer charge
//! conservation), and tactical combat movement (#157).
//!
//! Pure Rust (Bevy-free) in native id Tech 3 right-handed Z-up Quake units (`glam::Vec3`).

use etgold_net::{UserCmd, buttons};
use etgold_physics::bg_classes::{
    WP_AKIMBO_COLT, WP_AKIMBO_LUGER, WP_AKIMBO_SILENCEDCOLT, WP_AKIMBO_SILENCEDLUGER, WP_BAZOOKA,
    WP_CARBINE, WP_COLT, WP_FG42, WP_FG42_SCOPE, WP_FLAMETHROWER, WP_GARAND, WP_GARAND_SCOPE,
    WP_GPG40, WP_GRENADE_LAUNCHER, WP_GRENADE_PINEAPPLE, WP_K43, WP_K43_SCOPE, WP_KAR98, WP_KNIFE,
    WP_KNIFE_KABAR, WP_LUGER, WP_M7, WP_MOBILE_BROWNING, WP_MOBILE_BROWNING_SET, WP_MOBILE_MG42,
    WP_MOBILE_MG42_SET, WP_MORTAR, WP_MORTAR_SET, WP_MORTAR2, WP_MORTAR2_SET, WP_MP34, WP_MP40,
    WP_PANZERFAUST, WP_SILENCED_COLT, WP_SILENCER, WP_STEN, WP_THOMPSON,
};
use etgold_physics::{WP_DUMMY_MG42, shortest_deg_delta};
use glam::{Vec2, Vec3};

use super::locomotion::{
    BotDifficulty, SPRINT_STOP_STAMINA_MS, look_angles_to, weapon_can_fire_underwater,
};
use super::perception::PerceivedTarget;

/// Default W:ET explosive splash safety radius (Quake units; prevents self-damage on close-range
/// rockets, rifle grenades, and hand grenades).
pub const DEFAULT_SPLASH_SAFETY_RADIUS: f32 = 256.0;

/// Standard W:ET world gravity (Quake units/sec^2) used for ballistic arc compensation.
pub const ET_GRAVITY: f32 = 800.0;

/// Normalized weapon heat threshold at which overheating weapons feather (release trigger).
pub const HEAT_FEATHER_HIGH: f32 = 0.80;

/// Normalized weapon heat threshold at which feathered weapons resume firing.
pub const HEAT_FEATHER_LOW: f32 = 0.45;

/// Broad combat category of a W:ET weapon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WeaponCategory {
    Melee,
    Pistol,
    Smg,
    Rifle,
    ScopedRifle,
    HeavyMg,
    Rocket,
    RifleGrenade,
    HandGrenade,
    Flamethrower,
    Mortar,
    Utility,
}

/// Per-weapon combat specification mirroring W:ET / ET:Legacy Axis & Allies counterparts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeaponCombatSpec {
    pub weapon_id: u8,
    pub category: WeaponCategory,
    pub min_range: f32,
    pub ideal_range: f32,
    pub max_range: f32,
    /// Projectile speed in Quake units/sec (`0.0` = instant hitscan).
    pub projectile_speed: f32,
    /// Gravity multiplier (`0.0` = flat trajectory, `1.0` = standard `800 u/s^2` arc).
    pub gravity_scale: f32,
    /// Self-splash exclusion radius (Quake units; `0.0` for non-explosive weapons).
    pub splash_radius: f32,
    /// `true` for weapons that build heat (`Sten`, `MP34`, `Mobile MG42`/`Browning`, fixed MG42).
    pub overheats: bool,
    /// `true` when currently in zoomed scoped mode (`WP_*_SCOPE`).
    pub is_scoped: bool,
    /// Corresponding scoped alt weapon ID (e.g. `WP_GARAND -> Some(WP_GARAND_SCOPE)`).
    pub scoped_alt: Option<u8>,
    /// `true` for cooked grenades (`FireOnRelease`: hold attack then release to throw).
    pub fire_on_release: bool,
    /// `true` for Engineer rifle grenades (`WP_GPG40`, `WP_M7`) that consume Engineer charge bar.
    pub uses_engineer_charge: bool,
    /// `true` when effective against armoured vehicles (`Panzerfaust`, `Bazooka`, `Mortar`).
    pub anti_vehicle: bool,
}

/// Look up the [`WeaponCombatSpec`] for W:ET / ET:Legacy weapon ID `weapon_id`.
#[must_use]
pub const fn weapon_combat_spec(weapon_id: u8) -> WeaponCombatSpec {
    let id = weapon_id as i32;
    let base = WeaponCombatSpec {
        weapon_id,
        category: WeaponCategory::Utility,
        min_range: 0.0,
        ideal_range: 256.0,
        max_range: 512.0,
        projectile_speed: 0.0,
        gravity_scale: 0.0,
        splash_radius: 0.0,
        overheats: false,
        is_scoped: false,
        scoped_alt: None,
        fire_on_release: false,
        uses_engineer_charge: false,
        anti_vehicle: false,
    };
    match id {
        WP_KNIFE | WP_KNIFE_KABAR => WeaponCombatSpec {
            category: WeaponCategory::Melee,
            ideal_range: 48.0,
            max_range: 84.0,
            ..base
        },
        WP_LUGER | WP_COLT | WP_SILENCER | WP_SILENCED_COLT => WeaponCombatSpec {
            category: WeaponCategory::Pistol,
            ideal_range: 360.0,
            max_range: 1_100.0,
            ..base
        },
        WP_AKIMBO_LUGER | WP_AKIMBO_COLT | WP_AKIMBO_SILENCEDLUGER | WP_AKIMBO_SILENCEDCOLT => {
            WeaponCombatSpec {
                category: WeaponCategory::Pistol,
                ideal_range: 320.0,
                max_range: 1_000.0,
                ..base
            }
        }
        WP_MP40 | WP_THOMPSON => WeaponCombatSpec {
            category: WeaponCategory::Smg,
            ideal_range: 520.0,
            max_range: 1_650.0,
            ..base
        },
        WP_STEN | WP_MP34 => WeaponCombatSpec {
            category: WeaponCategory::Smg,
            ideal_range: 620.0,
            max_range: 1_900.0,
            overheats: true,
            ..base
        },
        WP_KAR98 | WP_CARBINE => WeaponCombatSpec {
            category: WeaponCategory::Rifle,
            ideal_range: 850.0,
            max_range: 2_600.0,
            ..base
        },
        WP_GARAND => WeaponCombatSpec {
            category: WeaponCategory::Rifle,
            ideal_range: 1_000.0,
            max_range: 2_800.0,
            scoped_alt: Some(WP_GARAND_SCOPE as u8),
            ..base
        },
        WP_K43 => WeaponCombatSpec {
            category: WeaponCategory::Rifle,
            ideal_range: 1_000.0,
            max_range: 2_800.0,
            scoped_alt: Some(WP_K43_SCOPE as u8),
            ..base
        },
        WP_FG42 => WeaponCombatSpec {
            category: WeaponCategory::Rifle,
            ideal_range: 700.0,
            max_range: 2_100.0,
            scoped_alt: Some(WP_FG42_SCOPE as u8),
            ..base
        },
        WP_GARAND_SCOPE | WP_K43_SCOPE | WP_FG42_SCOPE => WeaponCombatSpec {
            category: WeaponCategory::ScopedRifle,
            min_range: 550.0,
            ideal_range: 2_200.0,
            max_range: 5_000.0,
            is_scoped: true,
            ..base
        },
        WP_PANZERFAUST | WP_BAZOOKA => WeaponCombatSpec {
            category: WeaponCategory::Rocket,
            min_range: DEFAULT_SPLASH_SAFETY_RADIUS,
            ideal_range: 900.0,
            max_range: 3_200.0,
            projectile_speed: 2_500.0,
            splash_radius: DEFAULT_SPLASH_SAFETY_RADIUS,
            anti_vehicle: true,
            ..base
        },
        WP_GPG40 | WP_M7 => WeaponCombatSpec {
            category: WeaponCategory::RifleGrenade,
            min_range: DEFAULT_SPLASH_SAFETY_RADIUS,
            ideal_range: 850.0,
            max_range: 1_900.0,
            projectile_speed: 1_200.0,
            gravity_scale: 1.0,
            splash_radius: DEFAULT_SPLASH_SAFETY_RADIUS,
            uses_engineer_charge: true,
            ..base
        },
        WP_GRENADE_LAUNCHER | WP_GRENADE_PINEAPPLE => WeaponCombatSpec {
            category: WeaponCategory::HandGrenade,
            min_range: DEFAULT_SPLASH_SAFETY_RADIUS,
            ideal_range: 520.0,
            max_range: 920.0,
            projectile_speed: 780.0,
            gravity_scale: 1.0,
            splash_radius: DEFAULT_SPLASH_SAFETY_RADIUS,
            fire_on_release: true,
            ..base
        },
        WP_FLAMETHROWER => WeaponCombatSpec {
            category: WeaponCategory::Flamethrower,
            ideal_range: 260.0,
            max_range: 480.0,
            projectile_speed: 950.0,
            ..base
        },
        WP_MOBILE_MG42
        | WP_MOBILE_MG42_SET
        | WP_MOBILE_BROWNING
        | WP_MOBILE_BROWNING_SET
        | WP_DUMMY_MG42 => WeaponCombatSpec {
            category: WeaponCategory::HeavyMg,
            ideal_range: 1_100.0,
            max_range: 3_200.0,
            overheats: true,
            ..base
        },
        WP_MORTAR | WP_MORTAR_SET | WP_MORTAR2 | WP_MORTAR2_SET => WeaponCombatSpec {
            category: WeaponCategory::Mortar,
            min_range: 512.0,
            ideal_range: 2_400.0,
            max_range: 5_600.0,
            projectile_speed: 2_000.0,
            gravity_scale: 1.0,
            splash_radius: 320.0,
            anti_vehicle: true,
            ..base
        },
        _ => base,
    }
}

/// Difficulty-scaled aiming, reaction, burst, sniper-delay, and strafing profile.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DifficultyCombatProfile {
    pub reaction_delay_ms: i32,
    pub max_slew_deg_per_sec: f32,
    pub spring_stiffness: f32,
    pub damping_ratio: f32,
    pub tracking_error_deg: f32,
    pub headshot_bias: f32,
    pub burst_fire_ms: u32,
    pub burst_pause_ms: u32,
    pub snipe_delay_ms: u32,
    pub strafe_enabled: bool,
    pub sprint_strafe_enabled: bool,
}

impl DifficultyCombatProfile {
    /// Return calibrated combat parameters for `difficulty` (`0..=4`).
    #[must_use]
    pub const fn for_difficulty(difficulty: BotDifficulty) -> Self {
        match difficulty {
            BotDifficulty::Easy => Self {
                reaction_delay_ms: 420,
                max_slew_deg_per_sec: 200.0,
                spring_stiffness: 18.0,
                damping_ratio: 0.92,
                tracking_error_deg: 3.6,
                headshot_bias: 0.05,
                burst_fire_ms: 280,
                burst_pause_ms: 260,
                snipe_delay_ms: 1_400,
                strafe_enabled: false,
                sprint_strafe_enabled: false,
            },
            BotDifficulty::Normal => Self {
                reaction_delay_ms: 280,
                max_slew_deg_per_sec: 280.0,
                spring_stiffness: 28.0,
                damping_ratio: 0.88,
                tracking_error_deg: 2.2,
                headshot_bias: 0.20,
                burst_fire_ms: 360,
                burst_pause_ms: 190,
                snipe_delay_ms: 1_100,
                strafe_enabled: true,
                sprint_strafe_enabled: false,
            },
            BotDifficulty::Hard => Self {
                reaction_delay_ms: 180,
                max_slew_deg_per_sec: 380.0,
                spring_stiffness: 42.0,
                damping_ratio: 0.85,
                tracking_error_deg: 1.2,
                headshot_bias: 0.42,
                burst_fire_ms: 440,
                burst_pause_ms: 140,
                snipe_delay_ms: 850,
                strafe_enabled: true,
                sprint_strafe_enabled: true,
            },
            BotDifficulty::Expert => Self {
                reaction_delay_ms: 110,
                max_slew_deg_per_sec: 480.0,
                spring_stiffness: 58.0,
                damping_ratio: 0.84,
                tracking_error_deg: 0.55,
                headshot_bias: 0.62,
                burst_fire_ms: 520,
                burst_pause_ms: 100,
                snipe_delay_ms: 680,
                strafe_enabled: true,
                sprint_strafe_enabled: true,
            },
            BotDifficulty::Insane => Self {
                reaction_delay_ms: 60,
                max_slew_deg_per_sec: 600.0,
                spring_stiffness: 78.0,
                damping_ratio: 0.82,
                tracking_error_deg: 0.20,
                headshot_bias: 0.78,
                burst_fire_ms: 600,
                burst_pause_ms: 70,
                snipe_delay_ms: 520,
                strafe_enabled: true,
                sprint_strafe_enabled: true,
            },
        }
    }
}

/// Inventory entry for one weapon owned by a bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnedWeaponAmmo {
    pub weapon_id: u8,
    pub clip: i32,
    pub reserve: i32,
}

impl OwnedWeaponAmmo {
    #[inline]
    #[must_use]
    pub const fn has_any_ammo(self) -> bool {
        let spec = weapon_combat_spec(self.weapon_id);
        matches!(spec.category, WeaponCategory::Melee) || self.clip > 0 || self.reserve > 0
    }
}

/// Weapon selection context passed to [`select_best_weapon`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeaponSelectContext {
    pub target_distance: f32,
    pub target_is_vehicle: bool,
    pub target_is_shielded: bool,
    pub water_level: i32,
    pub current_weapon: u8,
    pub in_mid_duel: bool,
    /// Suppress `WP_GPG40`/`WP_M7` rifle grenades to conserve Engineer charge for dynamite/mines.
    pub disable_rifle_nade: bool,
    pub is_deployed_heavy: bool,
}

/// Select the highest-desirability owned weapon for the current combat context.
///
/// Honors waterproof checks underwater, self-splash distance (`DEFAULT_SPLASH_SAFETY_RADIUS`),
/// `PW_INVULNERABLE` spawn-shield explosive conservation, Engineer charge conservation, and
/// mid-duel empty-clip sidearm/knife switches.
#[must_use]
pub fn select_best_weapon(inventory: &[OwnedWeaponAmmo], ctx: &WeaponSelectContext) -> Option<u8> {
    let mut best: Option<(f32, u8)> = None;
    let dist = ctx.target_distance.max(0.0);

    for &item in inventory {
        if !item.has_any_ammo() {
            continue;
        }
        let spec = weapon_combat_spec(item.weapon_id);
        if spec.category == WeaponCategory::Utility {
            continue;
        }
        // Underwater: only select waterproof weapons (e.g. knife).
        if ctx.water_level >= 3 && !weapon_can_fire_underwater(item.weapon_id) {
            continue;
        }
        // Engineer charge-bar conservation when executing dynamite/landmine goals.
        if ctx.disable_rifle_nade && spec.uses_engineer_charge {
            continue;
        }
        // Self-splash safety: never pick rockets/grenades/mortars inside splash radius.
        if spec.splash_radius > 0.0 && dist < spec.splash_radius {
            continue;
        }
        // Never waste explosives on spawn-shielded (`PW_INVULNERABLE`) targets.
        if ctx.target_is_shielded
            && matches!(
                spec.category,
                WeaponCategory::Rocket
                    | WeaponCategory::RifleGrenade
                    | WeaponCategory::HandGrenade
                    | WeaponCategory::Mortar
            )
        {
            continue;
        }
        // Flamethrower is dry, close-quarters only.
        if spec.category == WeaponCategory::Flamethrower
            && (ctx.water_level >= 2 || dist > spec.max_range)
        {
            continue;
        }

        let mut score = match spec.category {
            WeaponCategory::Smg => 0.85,
            WeaponCategory::Rifle => 0.82,
            WeaponCategory::ScopedRifle => {
                if dist >= spec.min_range {
                    0.92
                } else {
                    0.20
                }
            }
            WeaponCategory::HeavyMg => {
                if ctx.is_deployed_heavy {
                    1.05
                } else {
                    0.55
                }
            }
            WeaponCategory::Pistol => 0.52,
            WeaponCategory::Melee => {
                if dist <= spec.max_range {
                    0.65
                } else {
                    0.05
                }
            }
            WeaponCategory::Rocket => {
                if ctx.target_is_vehicle {
                    1.40
                } else if dist >= spec.min_range && dist <= 1_800.0 {
                    0.95
                } else {
                    0.30
                }
            }
            WeaponCategory::RifleGrenade => {
                if dist >= spec.min_range && dist <= spec.max_range {
                    0.88
                } else {
                    0.15
                }
            }
            WeaponCategory::HandGrenade => {
                if dist >= spec.min_range && dist <= spec.max_range {
                    0.45
                } else {
                    0.05
                }
            }
            WeaponCategory::Flamethrower => 0.98,
            WeaponCategory::Mortar => {
                if ctx.is_deployed_heavy && dist >= spec.min_range {
                    1.15
                } else {
                    0.10
                }
            }
            WeaponCategory::Utility => 0.0,
        };

        // Penalize out-of-range weapons.
        if dist > spec.max_range {
            score *= 0.15;
        } else {
            let range_delta = (dist - spec.ideal_range).abs() / spec.max_range.max(1.0);
            score *= (1.0 - 0.35 * range_delta).clamp(0.4, 1.0);
        }

        // Mid-duel clip-empty fallback: strongly prefer loaded sidearm/knife over empty primary.
        if ctx.in_mid_duel && !matches!(spec.category, WeaponCategory::Melee) && item.clip <= 0 {
            score *= 0.25;
        }

        // Slight hysteresis to avoid weapon-switch thrashing on ties.
        if item.weapon_id == ctx.current_weapon {
            score += 0.04;
        }

        if best.is_none_or(|(best_score, _)| score > best_score) {
            best = Some((score, item.weapon_id));
        }
    }

    best.map(|(_, w)| w)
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
    overheat_cooling: bool,
    burst_elapsed_ms: u32,
    snipe_cooldown_ms: u32,
    grenade_cook_ms: u32,
    noise_phase: f32,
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
            overheat_cooling: false,
            burst_elapsed_ms: 0,
            snipe_cooldown_ms: 0,
            grenade_cook_ms: 0,
            noise_phase: 0.0,
        }
    }

    /// Reset transient spring/cooldown state (e.g. on respawn).
    pub fn reset(&mut self) {
        self.aim_velocity = Vec2::ZERO;
        self.initialized = false;
        self.overheat_cooling = false;
        self.burst_elapsed_ms = 0;
        self.snipe_cooldown_ms = 0;
        self.grenade_cook_ms = 0;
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
        let profile = DifficultyCombatProfile::for_difficulty(difficulty);
        let spec = weapon_combat_spec(weapon_id);
        let dt_sec = (dt_ms as f32 * 0.001).clamp(0.001, 0.2);

        if !self.initialized {
            self.aim_angles = if current_angles.is_finite() {
                current_angles
            } else {
                Vec3::ZERO
            };
            self.initialized = true;
        }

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
        let aim_pt = compute_ballistic_aim_point(eye_pos, raw_target_pt, target.velocity, spec);

        // Add subtle deterministic human-like tracking wobble scaled by difficulty.
        let (mut desired_pitch, mut desired_yaw) = look_angles_to(eye_pos, aim_pt);
        desired_yaw += self.noise_phase.sin() * profile.tracking_error_deg;
        let pitch_wobble = (self.noise_phase * 1.37).cos() * profile.tracking_error_deg * 0.6;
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
                // Cook hand grenade briefly then release to throw.
                self.grenade_cook_ms = self.grenade_cook_ms.saturating_add(dt_ms);
                if self.grenade_cook_ms < 850 {
                    want_attack = true;
                } else {
                    want_attack = false;
                    self.grenade_cook_ms = 0;
                }
            } else {
                // Burst/recoil control at medium-long range.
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
            aim_error_deg,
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
    pub aim_error_deg: f32,
    pub fired: bool,
}

/// Conditions that automatically suppress lateral combat strafing (`goal_combatmovement`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CombatMovementSuppress {
    pub reviving: bool,
    pub zoomed: bool,
    pub deployed_heavy: bool,
    pub on_ladder: bool,
    pub swimming: bool,
    pub prone: bool,
}

impl CombatMovementSuppress {
    /// Returns `true` if combat strafing must be suppressed this tick.
    #[inline]
    #[must_use]
    pub const fn any(self) -> bool {
        self.reviving
            || self.zoomed
            || self.deployed_heavy
            || self.on_ladder
            || self.swimming
            || self.prone
    }
}

/// Tactical combat movement output merged into a bot's [`UserCmd`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CombatMovementOutput {
    pub forward_move: i8,
    pub right_move: i8,
    pub up_move: i8,
    pub sprint: bool,
    pub retreat_to_cover: bool,
}

/// Compute distance- and difficulty-scaled combat strafing, ET sprint-strafing, crouching, and
/// wounded/reloading cover retreat (`goal_combatmovement`).
#[must_use]
pub fn compute_combat_movement(
    server_time_ms: i32,
    health: i32,
    reloading: bool,
    sprint_time_ms: i32,
    target_distance: f32,
    difficulty: BotDifficulty,
    suppress: CombatMovementSuppress,
) -> CombatMovementOutput {
    if suppress.any() {
        return CombatMovementOutput::default();
    }

    let profile = DifficultyCombatProfile::for_difficulty(difficulty);
    let retreat_to_cover = health <= 35 || reloading;

    if !profile.strafe_enabled {
        return CombatMovementOutput {
            forward_move: if retreat_to_cover { -127 } else { 0 },
            right_move: 0,
            up_move: if health > 50 && target_distance > 500.0 {
                -127
            } else {
                0
            },
            sprint: false,
            retreat_to_cover,
        };
    }

    // Alternate strafe direction every ~650 ms (faster at higher difficulty).
    let period_ms = match difficulty {
        BotDifficulty::Easy | BotDifficulty::Normal => 800,
        BotDifficulty::Hard => 650,
        BotDifficulty::Expert => 520,
        BotDifficulty::Insane => 420,
    };
    let phase = (server_time_ms.max(0) / period_ms) & 1;
    let strafe_dir: i8 = if phase == 0 { 127 } else { -127 };

    let forward_move = if retreat_to_cover {
        -127
    } else if target_distance > 1_100.0 {
        96
    } else if target_distance < 180.0 {
        -96
    } else {
        0
    };

    let sprint = profile.sprint_strafe_enabled
        && sprint_time_ms > SPRINT_STOP_STAMINA_MS
        && (retreat_to_cover || target_distance < 900.0);

    CombatMovementOutput {
        forward_move,
        right_move: strafe_dir,
        up_move: 0,
        sprint,
        retreat_to_cover,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bots::perception::BotPosture;

    fn sample_target(dist: f32, visible: bool) -> PerceivedTarget {
        PerceivedTarget {
            entity_id: 4,
            last_known_pos: Vec3::new(dist, 0.0, 0.0),
            velocity: Vec3::ZERO,
            posture: BotPosture::Standing,
            is_vehicle: false,
            is_shielded: false,
            currently_visible: visible,
            last_seen_ms: 2_000,
            first_seen_ms: 1_000,
            distance: dist,
            threat_score: 1.0,
        }
    }

    #[test]
    fn difficulty_scales_aim_slew_reaction_and_never_snaps_instantaneously() {
        let easy_p = DifficultyCombatProfile::for_difficulty(BotDifficulty::Easy);
        let insane_p = DifficultyCombatProfile::for_difficulty(BotDifficulty::Insane);
        assert!(insane_p.reaction_delay_ms < easy_p.reaction_delay_ms);
        assert!(insane_p.max_slew_deg_per_sec > easy_p.max_slew_deg_per_sec);
        assert!(insane_p.tracking_error_deg < easy_p.tracking_error_deg);

        // Target is 90 degrees to the left (+Y); a single 50ms tick must NOT snap immediately.
        let mut aim = BotAimController::new();
        let target = PerceivedTarget {
            last_known_pos: Vec3::new(0.0, 400.0, 0.0),
            ..sample_target(400.0, true)
        };
        let step = aim.update(
            2_000,
            50,
            Vec3::new(0.0, 0.0, 48.0),
            Vec3::ZERO,
            Vec3::ZERO,
            WP_MP40 as u8,
            0.0,
            0,
            &target,
            BotDifficulty::Hard,
            &[],
            false,
        );
        assert!(
            step.aim_angles.y > 0.0 && step.aim_angles.y < 30.0,
            "aim must slew smoothly without snapping: yaw={}",
            step.aim_angles.y
        );
    }

    #[test]
    fn heat_feathering_splash_ff_waterproof_and_engineer_charge_conservation() {
        // 1. Heat feathering on Sten (`WP_STEN`) pauses at >= 0.80 and resumes at <= 0.45.
        let mut aim = BotAimController::new();
        let target = sample_target(400.0, true);
        let hot = aim.update(
            2_000,
            50,
            Vec3::new(0.0, 0.0, 48.0),
            Vec3::ZERO,
            Vec3::ZERO,
            WP_STEN as u8,
            0.85,
            0,
            &target,
            BotDifficulty::Insane,
            &[],
            false,
        );
        assert!(aim.is_overheat_cooling());
        assert!(!hot.fired);

        let cooled = aim.update(
            2_050,
            50,
            Vec3::new(0.0, 0.0, 48.0),
            Vec3::ZERO,
            Vec3::ZERO,
            WP_STEN as u8,
            0.40,
            0,
            &target,
            BotDifficulty::Insane,
            &[],
            false,
        );
        assert!(!aim.is_overheat_cooling());
        assert!(cooled.fired);

        // 2. Friendly-fire blocks shot when ally stands in line of fire and g_friendlyfire = 1.
        let blocked_ff = aim.update(
            2_100,
            50,
            Vec3::new(0.0, 0.0, 48.0),
            Vec3::ZERO,
            Vec3::ZERO,
            WP_MP40 as u8,
            0.0,
            0,
            &target,
            BotDifficulty::Insane,
            &[Vec3::new(200.0, 0.0, 0.0)],
            true,
        );
        assert!(!blocked_ff.fired);

        // 3. Weapon selection: self-splash safety, spawn-shield safety, waterproof switch,
        //    Engineer charge conservation, and empty-clip pistol switch.
        let inv = [
            OwnedWeaponAmmo {
                weapon_id: WP_PANZERFAUST as u8,
                clip: 1,
                reserve: 3,
            },
            OwnedWeaponAmmo {
                weapon_id: WP_GPG40 as u8,
                clip: 1,
                reserve: 4,
            },
            OwnedWeaponAmmo {
                weapon_id: WP_MP40 as u8,
                clip: 0,
                reserve: 60,
            },
            OwnedWeaponAmmo {
                weapon_id: WP_LUGER as u8,
                clip: 8,
                reserve: 24,
            },
            OwnedWeaponAmmo {
                weapon_id: WP_KNIFE as u8,
                clip: 1,
                reserve: 0,
            },
        ];

        // Close range (< 256u) mid-duel with empty MP40 clip: avoids Panzer/GPG40 splash and
        // switches to loaded Luger sidearm.
        let pick_close = select_best_weapon(
            &inv,
            &WeaponSelectContext {
                target_distance: 180.0,
                target_is_vehicle: false,
                target_is_shielded: false,
                water_level: 0,
                current_weapon: WP_MP40 as u8,
                in_mid_duel: true,
                disable_rifle_nade: false,
                is_deployed_heavy: false,
            },
        );
        assert_eq!(pick_close, Some(WP_LUGER as u8));

        // Shielded target at 600u: refuses to waste Panzerfaust/GPG40.
        let pick_shielded = select_best_weapon(
            &inv,
            &WeaponSelectContext {
                target_distance: 600.0,
                target_is_vehicle: false,
                target_is_shielded: true,
                water_level: 0,
                current_weapon: WP_LUGER as u8,
                in_mid_duel: false,
                disable_rifle_nade: false,
                is_deployed_heavy: false,
            },
        );
        assert_ne!(pick_shielded, Some(WP_PANZERFAUST as u8));
        assert_ne!(pick_shielded, Some(WP_GPG40 as u8));

        // Engineer conserving charge suppresses GPG40 rifle grenade.
        let eng_inv = [
            OwnedWeaponAmmo {
                weapon_id: WP_GPG40 as u8,
                clip: 1,
                reserve: 4,
            },
            OwnedWeaponAmmo {
                weapon_id: WP_KAR98 as u8,
                clip: 10,
                reserve: 40,
            },
        ];
        let pick_eng = select_best_weapon(
            &eng_inv,
            &WeaponSelectContext {
                target_distance: 800.0,
                target_is_vehicle: false,
                target_is_shielded: false,
                water_level: 0,
                current_weapon: WP_KAR98 as u8,
                in_mid_duel: false,
                disable_rifle_nade: true,
                is_deployed_heavy: false,
            },
        );
        assert_eq!(pick_eng, Some(WP_KAR98 as u8));

        // Fully submerged (`water_level == 3`): switches to waterproof knife.
        let pick_underwater = select_best_weapon(
            &inv,
            &WeaponSelectContext {
                target_distance: 80.0,
                target_is_vehicle: false,
                target_is_shielded: false,
                water_level: 3,
                current_weapon: WP_MP40 as u8,
                in_mid_duel: true,
                disable_rifle_nade: false,
                is_deployed_heavy: false,
            },
        );
        assert_eq!(pick_underwater, Some(WP_KNIFE as u8));
    }

    #[test]
    fn combat_movement_sprint_strafes_and_suppresses_when_reviving_or_deployed() {
        let active = compute_combat_movement(
            1_000,
            100,
            false,
            12_000,
            450.0,
            BotDifficulty::Hard,
            CombatMovementSuppress::default(),
        );
        assert_ne!(active.right_move, 0);
        assert!(active.sprint);

        // Suppressed while reviving, zoomed, deployed on MG42/mortar, on ladder, or swimming.
        let suppressed = compute_combat_movement(
            1_000,
            100,
            false,
            12_000,
            450.0,
            BotDifficulty::Insane,
            CombatMovementSuppress {
                reviving: true,
                ..Default::default()
            },
        );
        assert_eq!(suppressed.right_move, 0);
        assert!(!suppressed.sprint);

        // Low health triggers cover retreat.
        let hurt = compute_combat_movement(
            1_000,
            25,
            false,
            12_000,
            450.0,
            BotDifficulty::Hard,
            CombatMovementSuppress::default(),
        );
        assert!(hurt.retreat_to_cover);
        assert!(hurt.forward_move < 0);
    }
}
