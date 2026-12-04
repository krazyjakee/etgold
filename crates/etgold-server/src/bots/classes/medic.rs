use etgold_physics::bg_classes::{WP_MEDIC_SYRINGE, WP_MEDKIT};
use glam::Vec3;

use super::balancer::ClassAction;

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

        let closest_downed = input
            .allies
            .iter()
            .filter(|a| a.is_downed && a.pos.is_finite())
            .min_by(|a, b| {
                a.pos
                    .distance_squared(input.origin)
                    .total_cmp(&b.pos.distance_squared(input.origin))
            });

        if let Some(downed) = closest_downed {
            self.active_revive_target = Some(downed.entity_id);
            let dist = downed.pos.distance(input.origin);
            return ClassAction::MoveAndUse {
                target_pos: downed.pos,
                weapon_id: WP_MEDIC_SYRINGE as u8,
                crouch: dist <= 96.0,
                prone: false,
                attack: dist <= 64.0,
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
                        target_pos: ally.pos,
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

        if input.health > 0 && input.health < (input.max_health * 60) / 100 {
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

        if let Some(hurt) = input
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
                target_pos: hurt.pos,
                weapon_id: WP_MEDKIT as u8,
                crouch: false,
                prone: false,
                attack: hurt.pos.distance(input.origin) <= 220.0,
                activate: false,
                aim_override: Some(hurt.pos + Vec3::new(0.0, 0.0, 24.0)),
                disable_rifle_nade: false,
            };
        }

        if self.spawn_dispense_packs > 0
            && !input.enemy_nearby
            && let Some(near_ally) = input
                .allies
                .iter()
                .find(|a| !a.is_downed && a.pos.distance(input.origin) <= 256.0)
        {
            self.spawn_dispense_packs -= 1;
            return ClassAction::MoveAndUse {
                target_pos: near_ally.pos,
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
