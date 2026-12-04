use etgold_physics::bg_classes::{WP_AMMO, WP_BINOCULARS, WP_SMOKE_MARKER};
use glam::Vec3;

use super::balancer::ClassAction;

/// Friendly-fire clearance radius (Quake units) required before calling airstrike or artillery.
pub const FIRE_SUPPORT_FF_RADIUS: f32 = 320.0;

/// Nearby teammate ammo status for Field Ops resupply.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AmmoAllyInfo {
    pub entity_id: i32,
    pub pos: Vec3,
    pub needs_ammo: bool,
    pub requested_ammo: bool,
}

/// Candidate outdoor airstrike or artillery target.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FireSupportTarget {
    pub pos: Vec3,
    /// `true` when verified outdoor with clear sky overhead.
    pub has_sky_clearance: bool,
    /// `true` for artillery (`WP_BINOCULARS`), `false` for airstrike (`WP_SMOKE_MARKER`).
    pub prefer_artillery: bool,
}

/// Inputs to [`FieldOpsBrain::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FieldOpsTickInput<'a> {
    pub origin: Vec3,
    pub self_ammo_low: bool,
    /// `true` when enough charge bar is available for an ammo pack (`>= 25%`).
    pub pack_charge_ready: bool,
    /// `true` when the full charge bar is ready for airstrike / artillery (`100%`).
    pub charge_ready: bool,
    pub allies: &'a [AmmoAllyInfo],
    pub friendly_positions: &'a [Vec3],
    pub fire_support_target: Option<FireSupportTarget>,
}

/// Field Ops class behavior state machine (spawn ammo dispensing skipped after revives, self/ally
/// ammo packs, sky-cleared FF-safe airstrikes & artillery).
#[derive(Debug, Clone, Default)]
pub struct FieldOpsBrain {
    spawn_dispense_packs: u8,
}

impl FieldOpsBrain {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Notify Field Ops of spawn (`was_revived == true` skips spawn ammo dispensing per
    /// `goal_dispenseammo`).
    pub fn on_spawn(&mut self, was_revived: bool) {
        self.spawn_dispense_packs = if was_revived { 0 } else { 3 };
    }

    /// Evaluate Field Ops priorities for one tick.
    pub fn step(&mut self, input: &FieldOpsTickInput<'_>) -> ClassAction {
        if input.self_ammo_low && input.pack_charge_ready {
            return ClassAction::MoveAndUse {
                target_pos: input.origin,
                weapon_id: WP_AMMO as u8,
                crouch: false,
                prone: false,
                attack: true,
                activate: false,
                aim_override: Some(input.origin + Vec3::new(28.0, 0.0, -16.0)),
                disable_rifle_nade: false,
            };
        }

        if input.pack_charge_ready {
            let needy = input
                .allies
                .iter()
                .filter(|a| {
                    (a.requested_ammo || a.needs_ammo) && a.pos.distance(input.origin) <= 384.0
                })
                .min_by(|a, b| {
                    b.requested_ammo.cmp(&a.requested_ammo).then_with(|| {
                        a.pos
                            .distance_squared(input.origin)
                            .total_cmp(&b.pos.distance_squared(input.origin))
                    })
                });
            if let Some(ally) = needy {
                return ClassAction::MoveAndUse {
                    target_pos: ally.pos,
                    weapon_id: WP_AMMO as u8,
                    crouch: false,
                    prone: false,
                    attack: ally.pos.distance(input.origin) <= 220.0,
                    activate: false,
                    aim_override: Some(ally.pos + Vec3::new(0.0, 0.0, 20.0)),
                    disable_rifle_nade: false,
                };
            }

            if self.spawn_dispense_packs > 0
                && let Some(near_ally) = input
                    .allies
                    .iter()
                    .find(|a| a.pos.distance(input.origin) <= 256.0)
            {
                self.spawn_dispense_packs -= 1;
                return ClassAction::MoveAndUse {
                    target_pos: near_ally.pos,
                    weapon_id: WP_AMMO as u8,
                    crouch: false,
                    prone: false,
                    attack: true,
                    activate: false,
                    aim_override: Some(near_ally.pos + Vec3::new(0.0, 0.0, 20.0)),
                    disable_rifle_nade: false,
                };
            }
        }

        if input.charge_ready
            && let Some(target) = input.fire_support_target
            && target.has_sky_clearance
        {
            let ff_r2 = FIRE_SUPPORT_FF_RADIUS * FIRE_SUPPORT_FF_RADIUS;
            let friendlies_clear = input
                .friendly_positions
                .iter()
                .all(|&p| p.distance_squared(target.pos) > ff_r2);
            if friendlies_clear {
                let dist = target.pos.distance(input.origin);
                if target.prefer_artillery {
                    return ClassAction::MoveAndUse {
                        target_pos: input.origin,
                        weapon_id: WP_BINOCULARS as u8,
                        crouch: true,
                        prone: false,
                        attack: true,
                        activate: false,
                        aim_override: Some(target.pos),
                        disable_rifle_nade: false,
                    };
                }
                if dist <= 750.0 {
                    return ClassAction::MoveAndUse {
                        target_pos: target.pos,
                        weapon_id: WP_SMOKE_MARKER as u8,
                        crouch: false,
                        prone: false,
                        attack: dist <= 620.0,
                        activate: false,
                        aim_override: Some(target.pos + Vec3::new(0.0, 0.0, 24.0)),
                        disable_rifle_nade: false,
                    };
                }
            }
        }

        ClassAction::None
    }
}
