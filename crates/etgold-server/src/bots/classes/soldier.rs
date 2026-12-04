use etgold_physics::bg_classes::{
    WP_BAZOOKA, WP_FLAMETHROWER, WP_MOBILE_BROWNING, WP_MOBILE_BROWNING_SET, WP_MOBILE_MG42,
    WP_MOBILE_MG42_SET, WP_MORTAR, WP_MORTAR_SET, WP_MORTAR2, WP_MORTAR2_SET, WP_PANZERFAUST,
};
use etgold_physics::shortest_deg_delta;
use glam::Vec3;

use super::balancer::ClassAction;
use crate::bots::combat::ET_GRAVITY;
use crate::bots::locomotion::look_angles_to;
use crate::bots::path::BotTeam;

/// Maximum effective flamethrower range (Quake units, dry ground only).
pub const FLAMETHROWER_MAX_RANGE: f32 = 500.0;

/// Maximum half-arc (degrees) of a deployed Mobile MG42 / Mobile Browning bipod before taking
/// flanking damage forces an immediate undeploy.
pub const MOBILE_MG_HALF_ARC_DEG: f32 = 55.0;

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

/// Soldier class behavior state machine (anti-vehicle Panzer/Bazooka, Mobile MG42/Browning bipod
/// overwatch with out-of-arc undeploy, Mobile Mortar ballistic solver, and close-quarters dry
/// Flamethrower).
#[derive(Debug, Clone, Default)]
pub struct SoldierBrain;

impl SoldierBrain {
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    /// Solve indirect mortar launch `(pitch_deg, yaw_deg)` for `origin -> target` using standard
    /// W:ET mortar speed (`2000 u/s`) and high-angle ballistic arc (`-85° .. -25°` pitch).
    #[must_use]
    pub fn solve_mortar_angles(&self, origin: Vec3, target: Vec3) -> Option<(f32, f32)> {
        let d = target - origin;
        let range = (d.x * d.x + d.y * d.y).sqrt();
        if !range.is_finite() || !(400.0..=5_600.0).contains(&range) {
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

    /// Evaluate Soldier heavy-weapon priorities for one tick.
    pub fn step(&mut self, input: &SoldierTickInput) -> ClassAction {
        let w = i32::from(input.primary_weapon);
        let is_mobile_mg = matches!(
            w,
            WP_MOBILE_MG42 | WP_MOBILE_MG42_SET | WP_MOBILE_BROWNING | WP_MOBILE_BROWNING_SET
        );
        let is_mortar = matches!(w, WP_MORTAR | WP_MORTAR_SET | WP_MORTAR2 | WP_MORTAR2_SET);
        let is_rocket = matches!(w, WP_PANZERFAUST | WP_BAZOOKA);

        if is_mobile_mg {
            if input.is_deployed
                && let Some(dmg_yaw) = input.damage_source_yaw
                && shortest_deg_delta(input.view_yaw_deg, dmg_yaw).abs() > MOBILE_MG_HALF_ARC_DEG
            {
                return ClassAction::UndeployAndStand;
            }
            if let Some(ow_pos) = input.overwatch_pos {
                let dist = ow_pos.distance(input.origin);
                let set_weapon = if input.team == BotTeam::Axis {
                    WP_MOBILE_MG42_SET as u8
                } else {
                    WP_MOBILE_BROWNING_SET as u8
                };
                return ClassAction::MoveAndUse {
                    target_pos: ow_pos,
                    weapon_id: if dist <= 48.0 {
                        set_weapon
                    } else {
                        input.primary_weapon
                    },
                    crouch: false,
                    prone: dist <= 48.0,
                    attack: false,
                    activate: false,
                    aim_override: input.overwatch_aim,
                    disable_rifle_nade: false,
                };
            }
        }

        if is_mortar {
            let threatened = input.nearest_enemy_dist.is_some_and(|d| d < 350.0);
            if input.is_deployed && (threatened || input.primary_ammo <= 0) {
                return ClassAction::UndeployAndStand;
            }
            if !threatened
                && input.primary_ammo > 0
                && input.has_sky_clearance
                && let Some(target) = input.mortar_target_pos
                && let Some((pitch, yaw)) = self.solve_mortar_angles(input.origin, target)
            {
                let set_weapon = if input.team == BotTeam::Axis {
                    WP_MORTAR2_SET as u8
                } else {
                    WP_MORTAR_SET as u8
                };
                // Encode resolved ballistic direction as a distant look point.
                let pitch_r = (-pitch).to_radians();
                let yaw_r = yaw.to_radians();
                let dir = Vec3::new(
                    pitch_r.cos() * yaw_r.cos(),
                    pitch_r.cos() * yaw_r.sin(),
                    pitch_r.sin(),
                );
                return ClassAction::MoveAndUse {
                    target_pos: input.origin,
                    weapon_id: set_weapon,
                    crouch: true,
                    prone: false,
                    attack: input.is_deployed,
                    activate: false,
                    aim_override: Some(input.origin + dir * 1_000.0),
                    disable_rifle_nade: false,
                };
            }
        }

        if is_rocket
            && input.primary_ammo > 0
            && let Some(veh_pos) = input.enemy_vehicle_pos
            && veh_pos.distance(input.origin) >= 256.0
        {
            return ClassAction::MoveAndUse {
                target_pos: input.origin,
                weapon_id: input.primary_weapon,
                crouch: false,
                prone: false,
                attack: true,
                activate: false,
                aim_override: Some(veh_pos + Vec3::new(0.0, 0.0, 40.0)),
                disable_rifle_nade: false,
            };
        }

        if w == WP_FLAMETHROWER
            && input.water_level < 2
            && input.primary_ammo > 0
            && let Some(enemy_pos) = input.close_enemy_pos
            && enemy_pos.distance(input.origin) < FLAMETHROWER_MAX_RANGE
        {
            return ClassAction::MoveAndUse {
                target_pos: enemy_pos,
                weapon_id: WP_FLAMETHROWER as u8,
                crouch: false,
                prone: false,
                attack: true,
                activate: false,
                aim_override: Some(enemy_pos + Vec3::new(0.0, 0.0, 28.0)),
                disable_rifle_nade: false,
            };
        }

        ClassAction::None
    }
}
