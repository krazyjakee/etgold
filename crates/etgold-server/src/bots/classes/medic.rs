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

/// Maximum distance (Quake units) for pocket-healing an active objective carrier or planting
/// Engineer.
pub const MEDIC_POCKET_HEAL_RADIUS: f32 = 440.0;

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

/// Tactical role of a friendly player for Medic revive & pocket-heal prioritization.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MedicAllyRole {
    #[default]
    Standard,
    /// Teammate carrying gold/documents/radar parts or pushing an active capture point.
    ObjectiveCarrier,
    /// Engineer actively planting, arming, defusing, or building/repairing an objective.
    PlantingOrBuildingEngineer,
}

/// Role-annotated ally observation for Medic pocket-healing and prioritized revives.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PocketMedicAllyInfo {
    pub base: MedicAllyInfo,
    pub role: MedicAllyRole,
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

/// Extended Omni-Bot parity inputs to [`MedicBrain::step_full`], adding pocket-healing for
/// objective carriers & planting Engineers, safe self-overheal, and escort adrenaline triggers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MedicSkillInput<'a> {
    pub base: MedicTickInput<'a>,
    /// Role-annotated allies (overrides `base.allies` when non-empty).
    pub pocket_allies: &'a [PocketMedicAllyInfo],
    /// `true` to drop a proactive self-overheal medpack when safe (`!enemy_nearby`) up to W:ET's
    /// `+12.5%` Medic overheal ceiling.
    pub allow_self_overheal: bool,
    /// `true` when escorting an active objective carrier (triggers Adrenaline when unlocked).
    pub escorting_objective_carrier: bool,
}

impl<'a> MedicSkillInput<'a> {
    /// Wrap a legacy [`MedicTickInput`] with parity defaults.
    #[must_use]
    pub const fn from_base(base: MedicTickInput<'a>) -> Self {
        Self {
            base,
            pocket_allies: &[],
            allow_self_overheal: false,
            escorting_objective_carrier: false,
        }
    }
}

/// Medic class behavior state machine (prioritized revives with closer-ally preemption, immediate
/// post-revive medpack drop, pocket-healing objective carriers & planting Engineers, proactive
/// ally heals, self-heal/overheal, spawn health dispensing, and Adrenaline activation).
#[derive(Debug, Clone, Default)]
pub struct MedicBrain {
    active_revive_target: Option<i32>,
    post_revive_heal_target: Option<(i32, u8)>,
    spawn_dispense_packs: u8,
    pub(crate) patient: Option<MedicAllyInfo>,
    approach: Option<PatientApproach>,
    cooldowns: Vec<(i32, i32)>,
}

#[derive(Debug, Clone)]
struct PatientApproach {
    id: i32,
    downed: bool,
    best_distance: f32,
    last_progress_ms: i32,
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
        self.patient = None;
        self.approach = None;
        self.cooldowns.clear();
    }

    pub(crate) fn can_assist(&self, id: i32, now: i32) -> bool {
        !self
            .cooldowns
            .iter()
            .any(|&(other, until)| other == id && now < until)
    }

    /// Track actual progress toward the patient independently of path changes, jumping in
    /// place and the stationary work grace period. A successful revive starts a new job.
    pub(crate) fn track_patient(&mut self, origin: Vec3, now: i32) -> bool {
        self.cooldowns.retain(|&(_, until)| now < until);
        let Some(patient) = self.patient else {
            self.approach = None;
            return true;
        };
        let distance = origin.distance(patient.pos);
        let id = patient.entity_id;
        if let Some(job) = &self.approach
            && job.id == id
            && job.downed == patient.is_downed
            && distance > job.best_distance - 32.0
        {
            if now.saturating_sub(job.last_progress_ms) < 5_000 {
                return true;
            }
            self.cooldowns.push((id, now.saturating_add(15_000)));
            self.approach = None;
            self.active_revive_target = None;
            self.post_revive_heal_target = None;
            return false;
        }
        self.approach = Some(PatientApproach {
            id,
            downed: patient.is_downed,
            best_distance: distance,
            last_progress_ms: now,
        });
        true
    }

    /// Evaluate Medic priorities for one tick from base [`MedicTickInput`].
    pub fn step(&mut self, input: &MedicTickInput<'_>) -> ClassAction {
        let full = MedicSkillInput::from_base(*input);
        self.step_full(&full)
    }

    /// Evaluate full Omni-Bot parity Medic priorities for one tick.
    pub fn step_full(&mut self, input: &MedicSkillInput<'_>) -> ClassAction {
        self.patient = None;
        let base = &input.base;

        // 1. Adrenaline boost when unlocked during heavy pushes or objective carrier escorts.
        if base.has_adrenaline_unlock
            && !base.adrenaline_active
            && (base.under_heavy_fire_or_push || input.escorting_objective_carrier)
        {
            return ClassAction::ActivateAdrenaline;
        }

        let max_revive_sq = MEDIC_REVIVE_SEARCH_RADIUS * MEDIC_REVIVE_SEARCH_RADIUS;

        // 2. Syringe revive prioritization (closer-ally preemption + priority bonus for downed
        //    objective carriers / planting Engineers).
        let best_downed: Option<MedicAllyInfo> = if !input.pocket_allies.is_empty() {
            input
                .pocket_allies
                .iter()
                .filter(|a| {
                    a.base.is_downed
                        && a.base.pos.is_finite()
                        && a.base.pos.distance_squared(base.origin) <= max_revive_sq
                })
                .min_by(|a, b| {
                    let eff_a = a.base.pos.distance(base.origin)
                        - if a.role != MedicAllyRole::Standard {
                            180.0
                        } else {
                            0.0
                        };
                    let eff_b = b.base.pos.distance(base.origin)
                        - if b.role != MedicAllyRole::Standard {
                            180.0
                        } else {
                            0.0
                        };
                    eff_a.total_cmp(&eff_b)
                })
                .map(|a| a.base)
        } else {
            base.allies
                .iter()
                .filter(|a| {
                    a.is_downed
                        && a.pos.is_finite()
                        && a.pos.distance_squared(base.origin) <= max_revive_sq
                })
                .min_by(|a, b| {
                    a.pos
                        .distance_squared(base.origin)
                        .total_cmp(&b.pos.distance_squared(base.origin))
                })
                .copied()
        };

        if let Some(downed) = best_downed {
            self.patient = Some(downed);
            self.active_revive_target = Some(downed.entity_id);
            let dist = downed.pos.distance(base.origin);
            return ClassAction::MoveAndUse {
                target_pos: medic_standoff_point(base.origin, downed.pos, MEDIC_REVIVE_STANDOFF),
                weapon_id: WP_MEDIC_SYRINGE as u8,
                crouch: dist <= 96.0,
                prone: false,
                attack: dist <= REVIVE_ATTACK_DIST,
                activate: false,
                aim_override: Some(downed.pos + Vec3::new(0.0, 0.0, 12.0)),
                disable_rifle_nade: false,
            };
        }

        // Helper lookup over either `pocket_allies` or `base.allies`.
        let find_living_ally = |entity_id: i32| -> Option<MedicAllyInfo> {
            if !input.pocket_allies.is_empty() {
                input
                    .pocket_allies
                    .iter()
                    .find(|a| {
                        a.base.entity_id == entity_id
                            && !a.base.is_downed
                            && a.base.health < a.base.max_health
                    })
                    .map(|a| a.base)
            } else {
                base.allies
                    .iter()
                    .find(|a| a.entity_id == entity_id && !a.is_downed && a.health < a.max_health)
                    .copied()
            }
        };

        // 3. Immediate post-revive medpack drop onto freshly revived teammates.
        if let Some(revived_id) = self.active_revive_target.take()
            && find_living_ally(revived_id).is_some()
        {
            self.post_revive_heal_target = Some((revived_id, 2));
        }

        if !base.enemy_nearby
            && base.pack_charge_ready
            && let Some((ally_id, remaining)) = self.post_revive_heal_target
        {
            if let Some(ally) = find_living_ally(ally_id) {
                let dist = ally.pos.distance(base.origin);
                if dist <= 256.0 {
                    self.patient = Some(ally);
                    if remaining <= 1 {
                        self.post_revive_heal_target = None;
                    } else {
                        self.post_revive_heal_target = Some((ally_id, remaining - 1));
                    }
                    return ClassAction::MoveAndUse {
                        target_pos: medic_standoff_point(
                            base.origin,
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

        // 4. Pocket-healing active objective carriers and planting/building Engineers.
        if base.pack_charge_ready && !input.pocket_allies.is_empty() {
            let pocket_vip = input
                .pocket_allies
                .iter()
                .filter(|a| {
                    let vip = matches!(
                        a.role,
                        MedicAllyRole::ObjectiveCarrier | MedicAllyRole::PlantingOrBuildingEngineer
                    );
                    let needs_topoff = a.base.health < a.base.max_health
                        || (!base.enemy_nearby && a.base.health < a.base.max_health + 12);
                    vip && !a.base.is_downed
                        && a.base.health > 0
                        && needs_topoff
                        && a.base.pos.distance(base.origin) <= MEDIC_POCKET_HEAL_RADIUS
                })
                .min_by(|a, b| {
                    let frac_a = a.base.health as f32 / a.base.max_health.max(1) as f32;
                    let frac_b = b.base.health as f32 / b.base.max_health.max(1) as f32;
                    frac_a.total_cmp(&frac_b).then_with(|| {
                        a.base
                            .pos
                            .distance_squared(base.origin)
                            .total_cmp(&b.base.pos.distance_squared(base.origin))
                    })
                });
            if let Some(vip) = pocket_vip {
                self.patient = Some(vip.base);
                let dist = vip.base.pos.distance(base.origin);
                return ClassAction::MoveAndUse {
                    target_pos: medic_standoff_point(
                        base.origin,
                        vip.base.pos,
                        MEDIC_HEAL_STANDOFF,
                    ),
                    weapon_id: WP_MEDKIT as u8,
                    crouch: false,
                    prone: false,
                    attack: dist <= 240.0,
                    activate: false,
                    aim_override: Some(vip.base.pos + Vec3::new(0.0, 0.0, 24.0)),
                    disable_rifle_nade: false,
                };
            }
        }

        // 5. Self-heal when injured (< 60% HP).
        if base.pack_charge_ready && base.health > 0 && base.health < (base.max_health * 60) / 100 {
            return ClassAction::MoveAndUse {
                target_pos: base.origin,
                weapon_id: WP_MEDKIT as u8,
                crouch: false,
                prone: false,
                attack: true,
                activate: false,
                aim_override: Some(base.origin + Vec3::new(32.0, 0.0, -16.0)),
                disable_rifle_nade: false,
            };
        }

        // 6. Proactive medpack drops for injured nearby teammates (< 80% HP within 384u).
        if base.pack_charge_ready {
            let hurt: Option<MedicAllyInfo> = if !input.pocket_allies.is_empty() {
                input
                    .pocket_allies
                    .iter()
                    .map(|a| a.base)
                    .filter(|a| {
                        !a.is_downed
                            && a.health > 0
                            && a.health < (a.max_health * 80) / 100
                            && a.pos.distance(base.origin) <= 384.0
                    })
                    .min_by(|a, b| {
                        a.pos
                            .distance_squared(base.origin)
                            .total_cmp(&b.pos.distance_squared(base.origin))
                    })
            } else {
                base.allies
                    .iter()
                    .copied()
                    .filter(|a| {
                        !a.is_downed
                            && a.health > 0
                            && a.health < (a.max_health * 80) / 100
                            && a.pos.distance(base.origin) <= 384.0
                    })
                    .min_by(|a, b| {
                        a.pos
                            .distance_squared(base.origin)
                            .total_cmp(&b.pos.distance_squared(base.origin))
                    })
            };
            if let Some(ally) = hurt {
                self.patient = Some(ally);
                return ClassAction::MoveAndUse {
                    target_pos: medic_standoff_point(base.origin, ally.pos, MEDIC_HEAL_STANDOFF),
                    weapon_id: WP_MEDKIT as u8,
                    crouch: false,
                    prone: false,
                    attack: ally.pos.distance(base.origin) <= 220.0,
                    activate: false,
                    aim_override: Some(ally.pos + Vec3::new(0.0, 0.0, 24.0)),
                    disable_rifle_nade: false,
                };
            }
        }

        // 7. Safe self-overheal up to W:ET's Medic overheal cap (`+12.5%` above `max_health`).
        let overheal_cap = base.max_health + (base.max_health / 8).max(12);
        if input.allow_self_overheal
            && base.pack_charge_ready
            && !base.enemy_nearby
            && base.health > 0
            && base.health < overheal_cap
        {
            return ClassAction::MoveAndUse {
                target_pos: base.origin,
                weapon_id: WP_MEDKIT as u8,
                crouch: false,
                prone: false,
                attack: true,
                activate: false,
                aim_override: Some(base.origin + Vec3::new(28.0, 0.0, -16.0)),
                disable_rifle_nade: false,
            };
        }

        // 8. Spawn health dispensing (`goal_dispensehealth`).
        if base.pack_charge_ready && self.spawn_dispense_packs > 0 && !base.enemy_nearby {
            let near_ally: Option<MedicAllyInfo> = if !input.pocket_allies.is_empty() {
                input
                    .pocket_allies
                    .iter()
                    .map(|a| a.base)
                    .find(|a| !a.is_downed && a.pos.distance(base.origin) <= 256.0)
            } else {
                base.allies
                    .iter()
                    .copied()
                    .find(|a| !a.is_downed && a.pos.distance(base.origin) <= 256.0)
            };
            if let Some(ally) = near_ally {
                self.patient = Some(ally);
                self.spawn_dispense_packs -= 1;
                return ClassAction::MoveAndUse {
                    target_pos: medic_standoff_point(base.origin, ally.pos, MEDIC_HEAL_STANDOFF),
                    weapon_id: WP_MEDKIT as u8,
                    crouch: false,
                    prone: false,
                    attack: true,
                    activate: false,
                    aim_override: Some(ally.pos + Vec3::new(0.0, 0.0, 20.0)),
                    disable_rifle_nade: false,
                };
            }
        }

        ClassAction::None
    }
}
