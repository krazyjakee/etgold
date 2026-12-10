use etgold_bsp::NAV_AREA_OUTDOOR;
use etgold_physics::bg_classes::{
    WP_BAZOOKA, WP_FLAMETHROWER, WP_MOBILE_BROWNING, WP_MOBILE_BROWNING_SET, WP_MOBILE_MG42,
    WP_MOBILE_MG42_SET, WP_MORTAR, WP_MORTAR_SET, WP_MORTAR2, WP_MORTAR2_SET, WP_PANZERFAUST,
};
use etgold_physics::shortest_deg_delta;
use glam::Vec3;

use super::balancer::ClassAction;
use crate::bots::combat::{
    DEFAULT_SPLASH_SAFETY_RADIUS, ET_GRAVITY, HEAT_FEATHER_HIGH, HEAT_FEATHER_LOW,
    friendly_in_line_of_fire,
};
use crate::bots::locomotion::look_angles_to;
use crate::bots::path::BotTeam;

/// Maximum effective flamethrower range (Quake units, dry ground only).
pub const FLAMETHROWER_MAX_RANGE: f32 = 500.0;

/// Approximate flame stream velocity (Quake units/sec) for close-range lead.
pub const FLAMETHROWER_STREAM_SPEED: f32 = 950.0;

/// Maximum half-arc (degrees) of a deployed Mobile MG42 / Mobile Browning bipod before taking
/// flanking damage forces an immediate undeploy.
pub const MOBILE_MG_HALF_ARC_DEG: f32 = 55.0;

/// Minimum safe launch range (Quake units) for Mobile Mortar shells (prevents self-splash).
pub const MORTAR_MIN_SAFE_RANGE: f32 = 512.0;

/// Maximum effective launch range (Quake units) for Mobile Mortar shells.
pub const MORTAR_MAX_RANGE: f32 = 5_600.0;

/// Friendly-fire splash exclusion radius (Quake units) around mortar impact targets.
pub const MORTAR_FF_SPLASH_RADIUS: f32 = 360.0;

/// Minimum safe launch range (Quake units) for Panzerfaust / Bazooka rockets.
pub const PANZER_MIN_SAFE_RANGE: f32 = 280.0;

/// Maximum effective range (Quake units) for Panzerfaust / Bazooka rockets.
pub const PANZER_MAX_RANGE: f32 = 2_800.0;

/// Panzerfaust / Bazooka rocket velocity (Quake units/sec).
pub const PANZER_ROCKET_SPEED: f32 = 2_500.0;

/// W:ET Panzerfaust pre-fire spin-up delay (seconds) included in moving-target lead.
pub const PANZER_PRECHARGE_SEC: f32 = 0.25;

/// Configured `MOBILEMG42` prone deployment spot with aim-arc center and optional locked enemy.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MobileMgSpot {
    pub pos: Vec3,
    pub center_yaw_deg: f32,
    /// Usable half-arc (degrees; clamped to `15..=MOBILE_MG_HALF_ARC_DEG`).
    pub half_arc_deg: f32,
    /// Currently visible enemy inside/near the overwatch lane, if any.
    pub visible_enemy_pos: Option<Vec3>,
}

/// Configured `MOBILEMORTAR` fire mission with stand spot and target vectors to cycle across.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MortarFireMission<'a> {
    pub stand_pos: Option<Vec3>,
    pub targets: &'a [Vec3],
    /// Navmesh polygon flags at the firing spot (checked for `NAV_AREA_OUTDOOR`).
    pub origin_nav_area_flags: u32,
}

/// Target descriptor for Panzerfaust / Bazooka pre-charge lead and splash checks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PanzerTarget {
    pub pos: Vec3,
    pub velocity: Vec3,
    pub is_vehicle: bool,
    pub is_cluster: bool,
}

/// Target descriptor for close-quarters dry Flamethrower engagement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlamerTarget {
    pub pos: Vec3,
    pub velocity: Vec3,
}

/// Compute a pre-charge + rocket-flight lead aim point for `WP_PANZERFAUST` / `WP_BAZOOKA`,
/// rejecting self-splash distances (`< 280u`) and out-of-range targets (`> 2800u`).
#[must_use]
pub fn compute_panzer_precharge_aim(origin: Vec3, target: PanzerTarget) -> Option<Vec3> {
    if !origin.is_finite() || !target.pos.is_finite() {
        return None;
    }
    let muzzle = origin + Vec3::new(0.0, 0.0, 42.0);
    let dist = muzzle.distance(target.pos);
    if !(PANZER_MIN_SAFE_RANGE..=PANZER_MAX_RANGE).contains(&dist) {
        return None;
    }
    let total_lead_t = (PANZER_PRECHARGE_SEC + dist / PANZER_ROCKET_SPEED).clamp(0.1, 2.0);
    let mut predicted = target.pos;
    if target.velocity.is_finite() {
        predicted += target.velocity * total_lead_t;
    }
    // Re-check predicted point against self-splash radius so rushing enemies never cause self-kill.
    if muzzle.distance(predicted) < PANZER_MIN_SAFE_RANGE {
        return None;
    }
    let z_off = if target.is_vehicle { 40.0 } else { 16.0 };
    Some(predicted + Vec3::new(0.0, 0.0, z_off))
}

/// Inputs to [`SoldierBrain::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoldierTickInput {
    pub team: BotTeam,
    pub origin: Vec3,
    pub view_yaw_deg: f32,
    pub water_level: i32,
    pub primary_weapon: u8,
    pub primary_ammo: i32,
    pub is_deployed: bool,
    pub has_sky_clearance: bool,
    pub nearest_enemy_dist: Option<f32>,
    /// Yaw (degrees) toward the source of recent incoming damage, if struck this tick.
    pub damage_source_yaw: Option<f32>,
    pub enemy_vehicle_pos: Option<Vec3>,
    pub overwatch_pos: Option<Vec3>,
    pub overwatch_aim: Option<Vec3>,
    pub mortar_target_pos: Option<Vec3>,
    pub close_enemy_pos: Option<Vec3>,
}

/// Extended Omni-Bot parity inputs to [`SoldierBrain::step_full`], adding Mobile MG42 arc sweeps
/// & barrel overheat feathering, multi-vector Mobile Mortar missions with splash/FF checks, and
/// Panzerfaust / Flamethrower range-band, pre-charge lead, and FF/splash safety.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoldierSkillInput<'a> {
    pub base: SoldierTickInput,
    /// Tick delta in milliseconds (drives Mobile MG42 sweep oscillation).
    pub dt_ms: u32,
    /// Normalized weapon barrel heat (`0.0..=1.0`, for Mobile MG42 overheat feathering).
    pub weapon_heat_frac: f32,
    /// Optional structured `MOBILEMG42` goal spot.
    pub mobile_mg_spot: Option<MobileMgSpot>,
    /// Optional structured `MOBILEMORTAR` multi-vector fire mission.
    pub mortar_mission: Option<MortarFireMission<'a>>,
    /// Optional moving Panzerfaust / Bazooka target (vehicle or infantry cluster).
    pub panzer_target: Option<PanzerTarget>,
    /// Optional moving Flamethrower close-quarters target.
    pub flamer_target: Option<FlamerTarget>,
    /// Friendly player positions used for splash and flame-cone friendly-fire safety.
    pub friendly_positions: &'a [Vec3],
    pub friendly_fire_enabled: bool,
}

impl<'a> SoldierSkillInput<'a> {
    /// Wrap a legacy [`SoldierTickInput`] with parity defaults.
    #[must_use]
    pub const fn from_base(base: SoldierTickInput) -> Self {
        Self {
            base,
            dt_ms: 50,
            weapon_heat_frac: 0.0,
            mobile_mg_spot: None,
            mortar_mission: None,
            panzer_target: None,
            flamer_target: None,
            friendly_positions: &[],
            friendly_fire_enabled: false,
        }
    }
}

/// Soldier class behavior state machine (anti-vehicle/cluster Panzer/Bazooka with pre-charge lead
/// and splash/FF safety, Mobile MG42/Browning bipod overwatch with arc sweep & barrel overheat
/// feathering, Mobile Mortar multi-vector ballistic solver, and close-quarters dry Flamethrower).
#[derive(Debug, Clone, Default)]
pub struct SoldierBrain {
    mg_overheat_cooling: bool,
    mg_sweep_phase: f32,
    mortar_target_idx: usize,
}

impl SoldierBrain {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` while Mobile MG42 overheat feathering is holding fire to cool the barrel.
    #[inline]
    #[must_use]
    pub const fn is_mg_cooling(&self) -> bool {
        self.mg_overheat_cooling
    }

    /// Current index into a [`MortarFireMission::targets`] cycle.
    #[inline]
    #[must_use]
    pub const fn mortar_target_index(&self) -> usize {
        self.mortar_target_idx
    }

    /// Advance the Mobile MG42 prone sweep angle smoothly across `center_yaw_deg ± 0.75 * half_arc`
    /// and return a distant look point in Z-up space.
    #[must_use]
    pub fn sweep_mobile_mg_aim(
        &mut self,
        origin: Vec3,
        center_yaw_deg: f32,
        half_arc_deg: f32,
        dt_ms: u32,
    ) -> Vec3 {
        let dt_sec = (dt_ms as f32 * 0.001).clamp(0.001, 0.25);
        self.mg_sweep_phase = (self.mg_sweep_phase + dt_sec * 1.1) % std::f32::consts::TAU;
        let sweep_limit = half_arc_deg.clamp(10.0, MOBILE_MG_HALF_ARC_DEG) * 0.75;
        let yaw_deg = center_yaw_deg + self.mg_sweep_phase.sin() * sweep_limit;
        let yaw_rad = yaw_deg.to_radians();
        origin + Vec3::new(yaw_rad.cos() * 512.0, yaw_rad.sin() * 512.0, 20.0)
    }

    /// Solve indirect mortar launch `(pitch_deg, yaw_deg)` for `origin -> target` using standard
    /// W:ET mortar speed (`2000 u/s`) and high-angle ballistic arc (`-85° .. -25°` pitch).
    #[must_use]
    pub fn solve_mortar_angles(&self, origin: Vec3, target: Vec3) -> Option<(f32, f32)> {
        let d = target - origin;
        let range = (d.x * d.x + d.y * d.y).sqrt();
        if !range.is_finite() || !(400.0..=MORTAR_MAX_RANGE).contains(&range) {
            return None;
        }
        let speed = 2_000.0_f32;
        let v2 = speed * speed;
        let disc = v2 * v2 - ET_GRAVITY * (ET_GRAVITY * range * range + 2.0 * d.z * v2);
        if disc < 0.0 {
            return None;
        }
        let elev_rad = ((v2 + disc.sqrt()) / (ET_GRAVITY * range)).atan();
        let elev_deg = elev_rad.to_degrees().clamp(25.0, 85.0);
        let (_, yaw) = look_angles_to(origin, target);
        // Negative pitch looks upward in id Tech 3.
        Some((-elev_deg, yaw))
    }

    /// Evaluate Soldier heavy-weapon priorities for one tick from base [`SoldierTickInput`].
    pub fn step(&mut self, input: &SoldierTickInput) -> ClassAction {
        let full = SoldierSkillInput::from_base(*input);
        self.step_full(&full)
    }

    /// Evaluate full Omni-Bot parity Soldier priorities for one tick.
    pub fn step_full(&mut self, input: &SoldierSkillInput<'_>) -> ClassAction {
        let base = &input.base;
        let w = i32::from(base.primary_weapon);
        let is_mobile_mg = matches!(
            w,
            WP_MOBILE_MG42 | WP_MOBILE_MG42_SET | WP_MOBILE_BROWNING | WP_MOBILE_BROWNING_SET
        );
        let is_mortar = matches!(w, WP_MORTAR | WP_MORTAR_SET | WP_MORTAR2 | WP_MORTAR2_SET);
        let is_rocket = matches!(w, WP_PANZERFAUST | WP_BAZOOKA);

        // 1. Mobile MG42 / Mobile Browning prone deployment, arc sweep, and overheat feathering.
        if is_mobile_mg {
            if input.weapon_heat_frac >= HEAT_FEATHER_HIGH {
                self.mg_overheat_cooling = true;
            } else if input.weapon_heat_frac <= HEAT_FEATHER_LOW {
                self.mg_overheat_cooling = false;
            }

            let half_arc = input
                .mobile_mg_spot
                .map_or(MOBILE_MG_HALF_ARC_DEG, |s| {
                    s.half_arc_deg.clamp(15.0, MOBILE_MG_HALF_ARC_DEG)
                });
            let out_of_arc_dmg = base.is_deployed
                && base
                    .damage_source_yaw
                    .is_some_and(|dmg| shortest_deg_delta(base.view_yaw_deg, dmg).abs() > half_arc);
            if base.is_deployed && (out_of_arc_dmg || base.primary_ammo <= 0) {
                return ClassAction::UndeployAndStand;
            }

            let set_weapon = if base.team == BotTeam::Axis {
                WP_MOBILE_MG42_SET as u8
            } else {
                WP_MOBILE_BROWNING_SET as u8
            };

            if let Some(spot) = input.mobile_mg_spot {
                let dist = spot.pos.distance(base.origin);
                let in_spot = dist <= 48.0;
                let (aim_pt, fire_mg) = if let Some(enemy_pos) = spot.visible_enemy_pos {
                    let (_, enemy_yaw) = look_angles_to(base.origin, enemy_pos);
                    let in_arc =
                        shortest_deg_delta(spot.center_yaw_deg, enemy_yaw).abs() <= half_arc;
                    let ff_clear = !friendly_in_line_of_fire(
                        base.origin + Vec3::new(0.0, 0.0, 16.0),
                        enemy_pos + Vec3::new(0.0, 0.0, 28.0),
                        input.friendly_positions,
                        input.friendly_fire_enabled,
                        32.0,
                    );
                    if in_arc {
                        (
                            enemy_pos + Vec3::new(0.0, 0.0, 28.0),
                            base.is_deployed
                                && base.primary_ammo > 0
                                && !self.mg_overheat_cooling
                                && ff_clear,
                        )
                    } else {
                        (
                            self.sweep_mobile_mg_aim(
                                base.origin,
                                spot.center_yaw_deg,
                                half_arc,
                                input.dt_ms,
                            ),
                            false,
                        )
                    }
                } else {
                    (
                        self.sweep_mobile_mg_aim(
                            base.origin,
                            spot.center_yaw_deg,
                            half_arc,
                            input.dt_ms,
                        ),
                        false,
                    )
                };
                return ClassAction::MoveAndUse {
                    target_pos: spot.pos,
                    weapon_id: if in_spot {
                        set_weapon
                    } else {
                        base.primary_weapon
                    },
                    crouch: false,
                    prone: in_spot,
                    attack: fire_mg,
                    activate: false,
                    aim_override: Some(aim_pt),
                    disable_rifle_nade: false,
                };
            }

            if let Some(ow_pos) = base.overwatch_pos {
                let dist = ow_pos.distance(base.origin);
                return ClassAction::MoveAndUse {
                    target_pos: ow_pos,
                    weapon_id: if dist <= 48.0 {
                        set_weapon
                    } else {
                        base.primary_weapon
                    },
                    crouch: false,
                    prone: dist <= 48.0,
                    attack: false,
                    activate: false,
                    aim_override: base.overwatch_aim,
                    disable_rifle_nade: false,
                };
            }
        }

        // 2. Mobile Mortar deployment and multi-vector ballistic pitch/yaw solver with sky,
        //    splash, FF, and ammo discipline.
        if is_mortar {
            let threatened = base.nearest_enemy_dist.is_some_and(|d| d < 350.0);
            let mission_sky_ok = input.mortar_mission.is_some_and(|m| {
                base.has_sky_clearance || (m.origin_nav_area_flags & NAV_AREA_OUTDOOR) != 0
            });
            let sky_ok = base.has_sky_clearance || mission_sky_ok;
            if base.is_deployed && (threatened || base.primary_ammo <= 0 || !sky_ok) {
                return ClassAction::UndeployAndStand;
            }
            if !threatened && base.primary_ammo > 0 && sky_ok {
                let set_weapon = if base.team == BotTeam::Axis {
                    WP_MORTAR2_SET as u8
                } else {
                    WP_MORTAR_SET as u8
                };

                if let Some(mission) = input.mortar_mission
                    && !mission.targets.is_empty()
                {
                    if let Some(stand) = mission.stand_pos
                        && stand.distance(base.origin) > 48.0
                    {
                        return ClassAction::MoveAndUse {
                            target_pos: stand,
                            weapon_id: base.primary_weapon,
                            crouch: false,
                            prone: false,
                            attack: false,
                            activate: false,
                            aim_override: None,
                            disable_rifle_nade: false,
                        };
                    }
                    let ff_r2 = MORTAR_FF_SPLASH_RADIUS * MORTAR_FF_SPLASH_RADIUS;
                    let len = mission.targets.len();
                    for attempt in 0..len {
                        let idx = (self.mortar_target_idx + attempt) % len;
                        let target = mission.targets[idx];
                        let dist = target.distance(base.origin);
                        let ff_clear = !input.friendly_fire_enabled
                            || input
                                .friendly_positions
                                .iter()
                                .all(|&ally| ally.distance_squared(target) > ff_r2);
                        if dist >= MORTAR_MIN_SAFE_RANGE
                            && ff_clear
                            && let Some((pitch, yaw)) =
                                self.solve_mortar_angles(base.origin, target)
                        {
                            if base.is_deployed {
                                self.mortar_target_idx = (idx + 1) % len;
                            }
                            let dir = pitch_yaw_to_dir(pitch, yaw);
                            return ClassAction::MoveAndUse {
                                target_pos: base.origin,
                                weapon_id: set_weapon,
                                crouch: true,
                                prone: false,
                                attack: base.is_deployed,
                                activate: false,
                                aim_override: Some(base.origin + dir * 1_000.0),
                                disable_rifle_nade: false,
                            };
                        }
                    }
                }

                if let Some(target) = base.mortar_target_pos
                    && target.distance(base.origin) >= MORTAR_MIN_SAFE_RANGE
                    && let Some((pitch, yaw)) = self.solve_mortar_angles(base.origin, target)
                {
                    let dir = pitch_yaw_to_dir(pitch, yaw);
                    return ClassAction::MoveAndUse {
                        target_pos: base.origin,
                        weapon_id: set_weapon,
                        crouch: true,
                        prone: false,
                        attack: base.is_deployed,
                        activate: false,
                        aim_override: Some(base.origin + dir * 1_000.0),
                        disable_rifle_nade: false,
                    };
                }
            }
        }

        // 3. Panzerfaust / Bazooka: range-band, pre-charge lead, self-splash & FF safety.
        if is_rocket && base.primary_ammo > 0 && base.water_level < 3 {
            let candidate = input.panzer_target.or_else(|| {
                base.enemy_vehicle_pos.map(|pos| PanzerTarget {
                    pos,
                    velocity: Vec3::ZERO,
                    is_vehicle: true,
                    is_cluster: false,
                })
            });
            if let Some(tgt) = candidate
                && let Some(aim_pt) = compute_panzer_precharge_aim(base.origin, tgt)
            {
                let muzzle = base.origin + Vec3::new(0.0, 0.0, 42.0);
                let splash_r2 = DEFAULT_SPLASH_SAFETY_RADIUS * DEFAULT_SPLASH_SAFETY_RADIUS;
                let ff_corridor_blocked = friendly_in_line_of_fire(
                    muzzle,
                    aim_pt,
                    input.friendly_positions,
                    input.friendly_fire_enabled,
                    36.0,
                );
                let ff_splash_blocked = input.friendly_fire_enabled
                    && input
                        .friendly_positions
                        .iter()
                        .any(|&ally| ally.distance_squared(aim_pt) <= splash_r2);
                if !ff_corridor_blocked && !ff_splash_blocked {
                    return ClassAction::MoveAndUse {
                        target_pos: base.origin,
                        weapon_id: base.primary_weapon,
                        crouch: false,
                        prone: false,
                        attack: true,
                        activate: false,
                        aim_override: Some(aim_pt),
                        disable_rifle_nade: false,
                    };
                }
            }
        }

        // 4. Flamethrower: dry close-quarters range band, flame-stream lead, and FF cone safety.
        if w == WP_FLAMETHROWER && base.water_level < 2 && base.primary_ammo > 0 {
            let candidate = input.flamer_target.or_else(|| {
                base.close_enemy_pos.map(|pos| FlamerTarget {
                    pos,
                    velocity: Vec3::ZERO,
                })
            });
            if let Some(tgt) = candidate {
                let dist = tgt.pos.distance(base.origin);
                if dist < FLAMETHROWER_MAX_RANGE {
                    let lead_t = (dist / FLAMETHROWER_STREAM_SPEED).clamp(0.0, 0.6);
                    let lead_pos = if tgt.velocity.is_finite() {
                        tgt.pos + tgt.velocity * lead_t
                    } else {
                        tgt.pos
                    };
                    let aim_dir = (lead_pos - base.origin).normalize_or_zero();
                    let ff_in_cone = input.friendly_fire_enabled
                        && aim_dir != Vec3::ZERO
                        && input.friendly_positions.iter().any(|&ally| {
                            let to_ally = ally - base.origin;
                            let ad = to_ally.length();
                            ad > 8.0
                                && ad <= (dist + 64.0).min(FLAMETHROWER_MAX_RANGE)
                                && (to_ally / ad).dot(aim_dir) > 0.72
                        });
                    if !ff_in_cone {
                        return ClassAction::MoveAndUse {
                            target_pos: lead_pos,
                            weapon_id: WP_FLAMETHROWER as u8,
                            crouch: false,
                            prone: false,
                            attack: true,
                            activate: false,
                            aim_override: Some(lead_pos + Vec3::new(0.0, 0.0, 28.0)),
                            disable_rifle_nade: false,
                        };
                    }
                }
            }
        }

        ClassAction::None
    }
}

#[inline]
fn pitch_yaw_to_dir(pitch_deg: f32, yaw_deg: f32) -> Vec3 {
    let pitch_r = (-pitch_deg).to_radians();
    let yaw_r = yaw_deg.to_radians();
    Vec3::new(
        pitch_r.cos() * yaw_r.cos(),
        pitch_r.cos() * yaw_r.sin(),
        pitch_r.sin(),
    )
}
