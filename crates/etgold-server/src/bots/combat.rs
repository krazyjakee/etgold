//! Difficulty-scaled aiming, full W:ET / ET:Legacy weapon discipline (overheat feathering,
//! ballistic lead, self-splash/FF/waterproof safety, scoped `SnipeDelay`, Engineer charge
//! conservation), and tactical combat movement.
//!
//! Pure Rust (Bevy-free) in native id Tech 3 right-handed Z-up Quake units (`glam::Vec3`).

use etgold_net::{UserCmd, buttons};
use etgold_physics::bg_classes::{
    WP_AKIMBO_COLT, WP_AKIMBO_LUGER, WP_AKIMBO_SILENCEDCOLT, WP_AKIMBO_SILENCEDLUGER, WP_BAZOOKA,
    WP_BINOCULARS, WP_CARBINE, WP_COLT, WP_FG42, WP_FG42_SCOPE, WP_FLAMETHROWER, WP_GARAND,
    WP_GARAND_SCOPE, WP_GPG40, WP_GRENADE_LAUNCHER, WP_GRENADE_PINEAPPLE, WP_K43, WP_K43_SCOPE,
    WP_KAR98, WP_KNIFE, WP_KNIFE_KABAR, WP_LUGER, WP_M7, WP_MOBILE_BROWNING,
    WP_MOBILE_BROWNING_SET, WP_MOBILE_MG42, WP_MOBILE_MG42_SET, WP_MORTAR, WP_MORTAR_SET,
    WP_MORTAR2, WP_MORTAR2_SET, WP_MP34, WP_MP40, WP_PANZERFAUST, WP_SILENCED_COLT, WP_SILENCER,
    WP_SMOKE_MARKER, WP_STEN, WP_THOMPSON,
};
use etgold_physics::{WP_DUMMY_MG42, shortest_deg_delta};
use glam::{Vec2, Vec3};

use super::locomotion::{
    BotDifficulty, BotMoveSkill, SPRINT_STOP_STAMINA_MS, look_angles_to, weapon_can_fire_underwater,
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
            ..base
        },
        WP_SMOKE_MARKER => WeaponCombatSpec {
            category: WeaponCategory::Utility,
            ideal_range: 520.0,
            max_range: 920.0,
            projectile_speed: 780.0,
            gravity_scale: 1.0,
            ..base
        },
        WP_BINOCULARS => WeaponCombatSpec {
            category: WeaponCategory::Utility,
            ideal_range: 1_800.0,
            max_range: 5_000.0,
            ..base
        },
        _ => base,
    }
}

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

    /// Explicitly set the dynamic skill offset, clamped to safe bounds.
    pub fn set_offset_tiers(&mut self, offset: f32) {
        if offset.is_finite() {
            self.offset_tiers = offset.clamp(-ADJUST_AIM_MAX_OFFSET, ADJUST_AIM_MAX_OFFSET);
        }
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

        // Hysteresis to avoid weapon-switch thrashing on ties or while a switch is in flight.
        if item.weapon_id == ctx.current_weapon {
            score += 0.12;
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
        self.overheat_cooling = false;
        self.burst_elapsed_ms = 0;
        self.sustained_fire_ms = 0;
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
        let profile = self
            .adjust_aim
            .apply_to_profile(DifficultyCombatProfile::for_difficulty(difficulty));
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
/// wounded/reloading cover retreat (`goal_combatmovement`), deriving `BotMoveSkill` from
/// `difficulty`.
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
    compute_combat_movement_with_skill(
        server_time_ms,
        health,
        reloading,
        sprint_time_ms,
        target_distance,
        BotMoveSkill::default_for_difficulty(difficulty),
        suppress,
    )
}

/// Compute combat movement parameterized by an explicit independent [`BotMoveSkill`] (`0..=4`):
/// strafing, crouch-dodging, sprint-strafing, sprint-jumping, and cover retreat.
#[must_use]
pub fn compute_combat_movement_with_skill(
    server_time_ms: i32,
    health: i32,
    reloading: bool,
    sprint_time_ms: i32,
    target_distance: f32,
    move_skill: BotMoveSkill,
    suppress: CombatMovementSuppress,
) -> CombatMovementOutput {
    if suppress.any() {
        return CombatMovementOutput::default();
    }

    let skill = move_skill.profile();
    let retreat_to_cover = health <= skill.retreat_health_threshold || reloading;

    if !skill.strafe_enabled {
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

    let now_ms = server_time_ms.max(0);
    let period_ms = skill.strafe_period_ms.max(1);
    let phase = (now_ms / period_ms) & 1;
    let strafe_mag = (127.0 * skill.strafe_speed_scale).round().clamp(1.0, 127.0) as i8;
    let strafe_dir: i8 = if phase == 0 { strafe_mag } else { -strafe_mag };

    let forward_move = if retreat_to_cover {
        -127
    } else if target_distance > 1_100.0 {
        96
    } else if target_distance < 180.0 {
        -96
    } else {
        0
    };

    let sprint = skill.sprint_strafe_enabled
        && sprint_time_ms > SPRINT_STOP_STAMINA_MS
        && (retreat_to_cover || target_distance < 900.0);

    // Sprint-jumping (moveskill 3..=4) and crouch-dodging (moveskill 2..=4) on distinct phases.
    let mut up_move: i8 = 0;
    if skill.sprint_jump_enabled
        && sprint
        && target_distance < 700.0
        && skill.sprint_jump_period_ms > 0
        && (now_ms % skill.sprint_jump_period_ms) < 120
    {
        up_move = 127;
    } else if skill.crouch_dodge_enabled
        && !sprint
        && (220.0..=1_400.0).contains(&target_distance)
        && skill.crouch_dodge_period_ms > 0
        && (now_ms % skill.crouch_dodge_period_ms) < 280
    {
        up_move = -127;
    }

    CombatMovementOutput {
        forward_move,
        right_move: strafe_dir,
        up_move,
        sprint,
        retreat_to_cover,
    }
}

#[cfg(test)]
mod tests;
