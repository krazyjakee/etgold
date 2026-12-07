use etgold_physics::bg_classes::{WP_MEDIC_SYRINGE, WP_MEDKIT};
use glam::Vec3;

use super::balancer::ClassAction;
use crate::bots::locomotion::WAYPOINT_REACH_RADIUS;

/// Centre-to-centre gap a reviving medic keeps from the body: a player box is 30 units wide
/// (`STAND_MINS`/`STAND_MAXS` ±15), plus a margin so the revived player doesn't stand up inside
/// the medic.
pub const MEDIC_REVIVE_STANDOFF: f32 = 40.0;

/// Centre-to-centre gap a medic keeps from a living teammate it hands health packs to: one
/// player width plus a margin, so the bot stops beside the patient instead of walking into them.
pub const MEDIC_HEAL_STANDOFF: f32 = 48.0;

/// Maximum distance (Quake units) a Medic bot will detour from its objective to revive a downed
/// teammate (~5 s sprint, keeping Medics from abandoning objectives to cross a 49k-unit map).
pub const MEDIC_REVIVE_SEARCH_RADIUS: f32 = 1_400.0;

/// Syringe trigger distance. Path following stops within [`WAYPOINT_REACH_RADIUS`] of the
/// standoff point, so the medic may halt up to that much farther out; the native syringe still
/// reaches the body from there (72 units from the eye to a ±24 body box).
const REVIVE_ATTACK_DIST: f32 = MEDIC_REVIVE_STANDOFF + WAYPOINT_REACH_RADIUS + 4.0;

/// Approach point `standoff` units from `patient` on the medic's side (horizontal only, at the
/// patient's height), so the medic stops beside the patient and faces them instead of pathing
/// onto their origin and clipping into them. A medic directly above or below the patient picks
/// an arbitrary side.
#[must_use]
pub fn medic_standoff_point(medic: Vec3, patient: Vec3, standoff: f32) -> Vec3 {
    let mut away = medic - patient;
    away.z = 0.0;
    let dir = away.try_normalize().unwrap_or(Vec3::X);
    patient + dir * standoff
}

/// Nearby downed or wounded teammate observed by a Medic.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MedicAllyInfo {
    pub entity_id: i32,
    pub pos: Vec3,
    pub health: i32,
    pub max_health: i32,
    pub is_downed: bool,
}

/// Inputs to [`MedicBrain::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MedicTickInput<'a> {
    pub origin: Vec3,
    pub health: i32,
    pub max_health: i32,
    pub has_adrenaline_unlock: bool,
    pub adrenaline_active: bool,
    /// `true` when enough charge bar is available for a medpack (`>= 25%`).
    pub pack_charge_ready: bool,
    pub under_heavy_fire_or_push: bool,
    pub enemy_nearby: bool,
    pub allies: &'a [MedicAllyInfo],
}

/// Medic class behavior state machine (revives with closer-ally preemption, post-revive medpack
/// toss, spawn health dispensing, self-heal, and Adrenaline activation).
#[derive(Debug, Clone, Default)]
pub struct MedicBrain {
    active_revive_target: Option<i32>,
    post_revive_heal_target: Option<(i32, u8)>,
    spawn_dispense_packs: u8,
}

impl MedicBrain {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Notify the Medic brain of a fresh spawn (`goal_dispensehealth`).
    pub fn on_spawn(&mut self) {
        self.active_revive_target = None;
        self.post_revive_heal_target = None;
        self.spawn_dispense_packs = 3;
    }

    /// Evaluate Medic priorities for one tick.
    pub fn step(&mut self, input: &MedicTickInput<'_>) -> ClassAction {
        if input.has_adrenaline_unlock && !input.adrenaline_active && input.under_heavy_fire_or_push
        {
            return ClassAction::ActivateAdrenaline;
        }

        let max_revive_sq = MEDIC_REVIVE_SEARCH_RADIUS * MEDIC_REVIVE_SEARCH_RADIUS;
        let closest_downed = input
            .allies
            .iter()
            .filter(|a| {
                a.is_downed
                    && a.pos.is_finite()
                    && a.pos.distance_squared(input.origin) <= max_revive_sq
            })
            .min_by(|a, b| {
                a.pos
                    .distance_squared(input.origin)
                    .total_cmp(&b.pos.distance_squared(input.origin))
            });

        if let Some(downed) = closest_downed {
            self.active_revive_target = Some(downed.entity_id);
            let dist = downed.pos.distance(input.origin);
            return ClassAction::MoveAndUse {
                target_pos: medic_standoff_point(input.origin, downed.pos, MEDIC_REVIVE_STANDOFF),
                weapon_id: WP_MEDIC_SYRINGE as u8,
                crouch: dist <= 96.0,
                prone: false,
                attack: dist <= REVIVE_ATTACK_DIST,
                activate: false,
                aim_override: Some(downed.pos + Vec3::new(0.0, 0.0, 12.0)),
                disable_rifle_nade: false,
            };
        }

        // If our previous revive target just stood back up, queue post-revive medpack heal.
        if let Some(revived_id) = self.active_revive_target.take()
            && input
                .allies
                .iter()
                .any(|a| a.entity_id == revived_id && !a.is_downed && a.health < a.max_health)
        {
            self.post_revive_heal_target = Some((revived_id, 2));
        }

        if !input.enemy_nearby
            && input.pack_charge_ready
            && let Some((ally_id, remaining)) = self.post_revive_heal_target
        {
            if let Some(ally) = input
                .allies
                .iter()
                .find(|a| a.entity_id == ally_id && !a.is_downed && a.health < a.max_health)
            {
                let dist = ally.pos.distance(input.origin);
                if dist <= 256.0 {
                    if remaining <= 1 {
                        self.post_revive_heal_target = None;
                    } else {
                        self.post_revive_heal_target = Some((ally_id, remaining - 1));
                    }
                    return ClassAction::MoveAndUse {
                        target_pos: medic_standoff_point(
                            input.origin,
                            ally.pos,
                            MEDIC_HEAL_STANDOFF,
                        ),
                        weapon_id: WP_MEDKIT as u8,
                        crouch: false,
                        prone: false,
                        attack: true,
                        activate: false,
                        aim_override: Some(ally.pos + Vec3::new(0.0, 0.0, 24.0)),
                        disable_rifle_nade: false,
                    };
                }
            } else {
                self.post_revive_heal_target = None;
            }
        }

        if input.pack_charge_ready
            && input.health > 0
            && input.health < (input.max_health * 60) / 100
        {
            return ClassAction::MoveAndUse {
                target_pos: input.origin,
                weapon_id: WP_MEDKIT as u8,
                crouch: false,
                prone: false,
                attack: true,
                activate: false,
                aim_override: Some(input.origin + Vec3::new(32.0, 0.0, -16.0)),
                disable_rifle_nade: false,
            };
        }

        if input.pack_charge_ready
            && let Some(hurt) = input
                .allies
                .iter()
                .filter(|a| !a.is_downed && a.health > 0 && a.health < (a.max_health * 80) / 100)
                .min_by(|a, b| {
                    a.pos
                        .distance_squared(input.origin)
                        .total_cmp(&b.pos.distance_squared(input.origin))
                })
            && hurt.pos.distance(input.origin) <= 384.0
        {
            return ClassAction::MoveAndUse {
                target_pos: medic_standoff_point(input.origin, hurt.pos, MEDIC_HEAL_STANDOFF),
                weapon_id: WP_MEDKIT as u8,
                crouch: false,
                prone: false,
                attack: hurt.pos.distance(input.origin) <= 220.0,
                activate: false,
                aim_override: Some(hurt.pos + Vec3::new(0.0, 0.0, 24.0)),
                disable_rifle_nade: false,
            };
        }

        if input.pack_charge_ready
            && self.spawn_dispense_packs > 0
            && !input.enemy_nearby
            && let Some(near_ally) = input
                .allies
                .iter()
                .find(|a| !a.is_downed && a.pos.distance(input.origin) <= 256.0)
        {
            self.spawn_dispense_packs -= 1;
            return ClassAction::MoveAndUse {
                target_pos: medic_standoff_point(input.origin, near_ally.pos, MEDIC_HEAL_STANDOFF),
                weapon_id: WP_MEDKIT as u8,
                crouch: false,
                prone: false,
                attack: true,
                activate: false,
                aim_override: Some(near_ally.pos + Vec3::new(0.0, 0.0, 20.0)),
                disable_rifle_nade: false,
            };
        }

        ClassAction::None
    }
}
