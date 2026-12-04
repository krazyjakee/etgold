use etgold_physics::bg_classes::{WP_DYNAMITE, WP_LANDMINE, WP_PLIERS};
use glam::Vec3;

use super::balancer::ClassAction;

/// Blast-safe retreat distance (Quake units) after arming `WP_DYNAMITE`.
pub const DYNAMITE_SAFE_DISTANCE: f32 = 400.0;

/// Active dynamite plant/arm/guard sub-phase.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DynamitePhase {
    #[default]
    Idle,
    Approaching,
    ThrowingCharge,
    ArmingPliers,
    RetreatingAndGuarding,
}

/// Armed enemy dynamite candidate for high-priority defuse interrupt.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EnemyDynamiteInfo {
    pub pos: Vec3,
    pub fuse_remaining_ms: u32,
}

/// Engineer dynamite plant objective status.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlantObjectiveInfo {
    pub pos: Vec3,
    /// `true` when the bot is already within server plant/blast reach of the objective.
    pub in_reach: bool,
    /// Unarmed dynamite already lying at objective awaiting pliers arming.
    pub unarmed_charge_pos: Option<Vec3>,
    /// Armed friendly dynamite position (`XPLO_ARMED`).
    pub armed_charge_pos: Option<Vec3>,
}

/// Repair / construction target (damaged vehicle hull perimeter, constructible, or forward spawn).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RepairTargetInfo {
    /// Walk destination (closest reachable edge / stand point).
    pub pos: Vec3,
    /// World point to look at once in work reach.
    pub aim_pos: Vec3,
    /// `true` when the bot is already within server pliers work reach.
    pub in_reach: bool,
    /// `true` when repairing an oriented vehicle hull perimeter (crouch for cover).
    pub is_vehicle_hull: bool,
}

/// Landmine planting or disarming opportunity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LandmineOpportunity {
    pub pos: Vec3,
    pub is_enemy_spotted_mine: bool,
    pub is_mineable_surface: bool,
    pub unarmed_own_mine: bool,
}

/// Inputs to [`EngineerBrain::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EngineerTickInput {
    pub origin: Vec3,
    pub charge_ready: bool,
    pub team_active_mines: usize,
    pub team_max_landmines: usize,
    pub enemy_dynamite: Option<EnemyDynamiteInfo>,
    pub plant_objective: Option<PlantObjectiveInfo>,
    pub repair_target: Option<RepairTargetInfo>,
    pub landmine: Option<LandmineOpportunity>,
}

/// Engineer class behavior state machine (defuse interrupt, full dynamite plant/arm/guard cycle
/// with rifle-nade charge conservation, vehicle/constructible repair, and capped landmine loop).
#[derive(Debug, Clone, Default)]
pub struct EngineerBrain {
    dynamite_phase: DynamitePhase,
}

impl EngineerBrain {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    #[must_use]
    pub const fn dynamite_phase(&self) -> DynamitePhase {
        self.dynamite_phase
    }

    /// Evaluate Engineer priorities for one tick.
    pub fn step(&mut self, input: &EngineerTickInput) -> ClassAction {
        if let Some(dyno) = input.enemy_dynamite {
            let dist = dyno.pos.distance(input.origin);
            let est_travel_ms = ((dist / 260.0) * 1000.0) as u32;
            // Defuse takes ~4-5s of pliers work; interrupt whenever reachable in time.
            if est_travel_ms.saturating_add(4_500) < dyno.fuse_remaining_ms {
                return ClassAction::MoveAndUse {
                    target_pos: dyno.pos,
                    weapon_id: WP_PLIERS as u8,
                    crouch: dist <= 96.0,
                    prone: false,
                    attack: dist <= 72.0,
                    activate: false,
                    aim_override: (dist <= 96.0).then_some(dyno.pos),
                    disable_rifle_nade: true,
                };
            }
        }

        if let Some(obj) = input.plant_objective {
            if let Some(armed_pos) = obj.armed_charge_pos {
                self.dynamite_phase = DynamitePhase::RetreatingAndGuarding;
                let away = (input.origin - armed_pos).normalize_or(Vec3::X);
                let flat_away = Vec3::new(away.x, away.y, 0.0).normalize_or(Vec3::X);
                let safe_pos = armed_pos + flat_away * DYNAMITE_SAFE_DISTANCE;
                return ClassAction::RetreatAndGuard {
                    safe_pos,
                    watch_pos: armed_pos,
                    disable_rifle_nade: true,
                };
            }
            if let Some(unarmed_pos) = obj.unarmed_charge_pos {
                self.dynamite_phase = DynamitePhase::ArmingPliers;
                let dist = unarmed_pos.distance(input.origin);
                return ClassAction::MoveAndUse {
                    target_pos: unarmed_pos,
                    weapon_id: WP_PLIERS as u8,
                    crouch: dist <= 96.0,
                    prone: false,
                    attack: dist <= 72.0,
                    activate: false,
                    aim_override: (dist <= 96.0).then_some(unarmed_pos),
                    disable_rifle_nade: true,
                };
            }
            let dist = obj.pos.distance(input.origin);
            if (obj.in_reach || dist <= 84.0) && input.charge_ready {
                self.dynamite_phase = DynamitePhase::ThrowingCharge;
                return ClassAction::MoveAndUse {
                    target_pos: obj.pos,
                    weapon_id: WP_DYNAMITE as u8,
                    crouch: true,
                    prone: false,
                    attack: true,
                    activate: false,
                    aim_override: Some(obj.pos),
                    disable_rifle_nade: true,
                };
            }
            self.dynamite_phase = DynamitePhase::Approaching;
            return ClassAction::MoveAndUse {
                target_pos: obj.pos,
                weapon_id: WP_DYNAMITE as u8,
                crouch: false,
                prone: false,
                attack: false,
                activate: false,
                aim_override: None,
                disable_rifle_nade: true,
            };
        }
        self.dynamite_phase = DynamitePhase::Idle;

        if let Some(rep) = input.repair_target {
            let dist = rep.pos.distance(input.origin);
            let in_reach = rep.in_reach || dist <= 80.0;
            return ClassAction::MoveAndUse {
                target_pos: rep.pos,
                weapon_id: WP_PLIERS as u8,
                crouch: in_reach || (rep.is_vehicle_hull && dist <= 96.0),
                prone: false,
                attack: in_reach,
                activate: false,
                aim_override: in_reach.then_some(rep.aim_pos),
                disable_rifle_nade: false,
            };
        }

        if let Some(mine) = input.landmine {
            let dist = mine.pos.distance(input.origin);
            if mine.is_enemy_spotted_mine || mine.unarmed_own_mine {
                return ClassAction::MoveAndUse {
                    target_pos: mine.pos,
                    weapon_id: WP_PLIERS as u8,
                    crouch: dist <= 96.0,
                    prone: false,
                    attack: dist <= 72.0,
                    activate: false,
                    aim_override: (dist <= 96.0).then_some(mine.pos),
                    disable_rifle_nade: true,
                };
            }
            if mine.is_mineable_surface
                && input.charge_ready
                && input.team_active_mines < input.team_max_landmines
            {
                return ClassAction::MoveAndUse {
                    target_pos: mine.pos,
                    weapon_id: WP_LANDMINE as u8,
                    crouch: dist <= 96.0,
                    prone: false,
                    attack: dist <= 64.0,
                    activate: false,
                    aim_override: (dist <= 96.0).then_some(mine.pos),
                    disable_rifle_nade: true,
                };
            }
        }

        ClassAction::None
    }
}
