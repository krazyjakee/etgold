//! W:ET team class & heavy-weapon balancer plus full state machines for all five classes:
//! Medic, Field Ops, Engineer, Soldier, and Covert Ops (#158).
//!
//! Pure Rust (Bevy-free) in native id Tech 3 right-handed Z-up Quake units (`glam::Vec3`).

use etgold_physics::bg_classes::{
    WP_AKIMBO_COLT, WP_AKIMBO_LUGER, WP_AKIMBO_SILENCEDCOLT, WP_AKIMBO_SILENCEDLUGER, WP_AMMO,
    WP_BAZOOKA, WP_BINOCULARS, WP_CARBINE, WP_COLT, WP_DYNAMITE, WP_FG42, WP_FLAMETHROWER,
    WP_GARAND, WP_K43, WP_KAR98, WP_KNIFE, WP_KNIFE_KABAR, WP_LANDMINE, WP_LUGER, WP_MEDIC_SYRINGE,
    WP_MEDKIT, WP_MOBILE_BROWNING, WP_MOBILE_BROWNING_SET, WP_MOBILE_MG42, WP_MOBILE_MG42_SET,
    WP_MORTAR, WP_MORTAR_SET, WP_MORTAR2, WP_MORTAR2_SET, WP_MP34, WP_MP40, WP_PANZERFAUST,
    WP_PLIERS, WP_SATCHEL, WP_SATCHEL_DET, WP_SILENCED_COLT, WP_SILENCER, WP_SMOKE_BOMB,
    WP_SMOKE_MARKER, WP_STEN, WP_THOMPSON,
};
use etgold_physics::shortest_deg_delta;
use glam::Vec3;

use super::combat::ET_GRAVITY;
use super::lifecycle::BotClass;
use super::locomotion::look_angles_to;
use super::path::BotTeam;

/// Blast-safe retreat distance (Quake units) after arming `WP_DYNAMITE`.
pub const DYNAMITE_SAFE_DISTANCE: f32 = 400.0;

/// Blast-safe retreat distance (Quake units) before detonating `WP_SATCHEL`.
pub const SATCHEL_SAFE_DISTANCE: f32 = 340.0;

/// Friendly-fire clearance radius (Quake units) required before calling airstrike or artillery.
pub const FIRE_SUPPORT_FF_RADIUS: f32 = 320.0;

/// Maximum effective flamethrower range (Quake units, dry ground only).
pub const FLAMETHROWER_MAX_RANGE: f32 = 500.0;

/// Maximum half-arc (degrees) of a deployed Mobile MG42 / Mobile Browning bipod before taking
/// flanking damage forces an immediate undeploy.
pub const MOBILE_MG_HALF_ARC_DEG: f32 = 55.0;

/// Current class distribution on one team (counting BOTH human and bot players).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TeamRosterCounts {
    pub soldier: usize,
    pub medic: usize,
    pub engineer: usize,
    pub field_ops: usize,
    pub covert_ops: usize,
}

impl TeamRosterCounts {
    /// Total players across all five classes.
    #[inline]
    #[must_use]
    pub const fn total(&self) -> usize {
        self.soldier + self.medic + self.engineer + self.field_ops + self.covert_ops
    }

    /// Count of players currently in `class`.
    #[inline]
    #[must_use]
    pub const fn count(&self, class: BotClass) -> usize {
        match class {
            BotClass::Soldier => self.soldier,
            BotClass::Medic => self.medic,
            BotClass::Engineer => self.engineer,
            BotClass::FieldOps => self.field_ops,
            BotClass::CovertOps => self.covert_ops,
        }
    }

    /// Increment the counter for `class`.
    pub fn record(&mut self, class: BotClass) {
        match class {
            BotClass::Soldier => self.soldier += 1,
            BotClass::Medic => self.medic += 1,
            BotClass::Engineer => self.engineer += 1,
            BotClass::FieldOps => self.field_ops += 1,
            BotClass::CovertOps => self.covert_ops += 1,
        }
    }
}

/// Active specialized heavy/sniper loadout counts on a single team.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ActiveHeavyCounts {
    pub panzer_bazooka: usize,
    pub mobile_mg: usize,
    pub mortar: usize,
    pub flamethrower: usize,
    pub scoped_sniper: usize,
}

/// Per-team heavy & specialized weapon caps scaled to team size (`goal_selectweapons`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TeamWeaponLimits {
    pub max_panzer_bazooka: usize,
    pub max_mobile_mg: usize,
    pub max_mortar: usize,
    pub max_flamethrower: usize,
    pub max_scoped_sniper: usize,
}

impl TeamWeaponLimits {
    /// Derive balanced heavy-weapon caps for a team of `team_size` players.
    #[must_use]
    pub const fn for_team_size(team_size: usize) -> Self {
        let base = if team_size < 4 {
            1
        } else if team_size < 10 {
            2
        } else {
            team_size / 5
        };
        Self {
            max_panzer_bazooka: base,
            max_mobile_mg: base,
            max_mortar: if team_size < 6 {
                1
            } else {
                const_max_usize(team_size / 8, 1)
            },
            max_flamethrower: if team_size < 8 {
                1
            } else {
                const_max_usize(team_size / 8, 1)
            },
            max_scoped_sniper: if team_size < 6 {
                1
            } else {
                const_max_usize(team_size / 6, 1)
            },
        }
    }
}

const fn const_max_usize(a: usize, b: usize) -> usize {
    if a > b { a } else { b }
}

/// Primary + secondary weapon loadout selected for a spawning bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BotLoadoutSelection {
    pub primary_weapon: u8,
    pub secondary_weapon: u8,
}

/// Choose the most needed [`BotClass`] for a team accounting for both human and bot players.
///
/// Guarantees Medic & Engineer coverage first on small teams, then converges smoothly toward
/// balanced W:ET ratios (~30% Medic, ~25% Engineer, ~18% Field Ops, ~15% Soldier, ~12% Covert).
#[must_use]
pub fn choose_balanced_class(roster: &TeamRosterCounts) -> BotClass {
    if roster.medic == 0 {
        return BotClass::Medic;
    }
    if roster.engineer == 0 {
        return BotClass::Engineer;
    }
    if roster.total() >= 3 && roster.field_ops == 0 {
        return BotClass::FieldOps;
    }

    let projected = (roster.total() + 1) as f32;
    let targets: [(BotClass, f32); 5] = [
        (BotClass::Medic, projected * 0.30),
        (BotClass::Engineer, projected * 0.25),
        (BotClass::FieldOps, projected * 0.18),
        (BotClass::Soldier, projected * 0.15),
        (BotClass::CovertOps, projected * 0.12),
    ];

    let mut best_class = BotClass::Medic;
    let mut best_deficit = f32::NEG_INFINITY;
    for (class, desired) in targets {
        let deficit = desired - (roster.count(class) as f32);
        if deficit > best_deficit {
            best_deficit = deficit;
            best_class = class;
        }
    }
    best_class
}

/// Select primary and secondary weapons for a bot on `team` / `class`, respecting heavy-weapon
/// caps and Lv4 Light Weapons (Akimbo) / Lv4 Heavy Weapons (Soldier SMG) skill unlocks.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn select_bot_loadout(
    team: BotTeam,
    class: BotClass,
    heavy_counts: &ActiveHeavyCounts,
    team_size: usize,
    light_weapons_lv4: bool,
    heavy_weapons_lv4: bool,
    prefer_anti_vehicle: bool,
    prefer_indoor_cqb: bool,
) -> BotLoadoutSelection {
    let is_axis = team == BotTeam::Axis;
    let limits = TeamWeaponLimits::for_team_size(team_size);
    let smg = if is_axis { WP_MP40 } else { WP_THOMPSON } as u8;
    let pistol = match (is_axis, class == BotClass::CovertOps, light_weapons_lv4) {
        (true, true, true) => WP_AKIMBO_SILENCEDLUGER as u8,
        (false, true, true) => WP_AKIMBO_SILENCEDCOLT as u8,
        (true, true, false) => WP_SILENCER as u8,
        (false, true, false) => WP_SILENCED_COLT as u8,
        (true, false, true) => WP_AKIMBO_LUGER as u8,
        (false, false, true) => WP_AKIMBO_COLT as u8,
        (true, false, false) => WP_LUGER as u8,
        (false, false, false) => WP_COLT as u8,
    };

    let primary_weapon = match class {
        BotClass::Medic | BotClass::FieldOps => smg,
        BotClass::Engineer => {
            if prefer_indoor_cqb {
                smg
            } else if is_axis {
                WP_KAR98 as u8
            } else {
                WP_CARBINE as u8
            }
        }
        BotClass::CovertOps => {
            if heavy_counts.scoped_sniper < limits.max_scoped_sniper && !prefer_indoor_cqb {
                if is_axis {
                    WP_K43 as u8
                } else {
                    WP_GARAND as u8
                }
            } else if is_axis {
                WP_MP34 as u8
            } else if heavy_counts.scoped_sniper.is_multiple_of(2) {
                WP_STEN as u8
            } else {
                WP_FG42 as u8
            }
        }
        BotClass::Soldier => {
            if prefer_anti_vehicle && heavy_counts.panzer_bazooka < limits.max_panzer_bazooka {
                if is_axis {
                    WP_PANZERFAUST as u8
                } else {
                    WP_BAZOOKA as u8
                }
            } else if prefer_indoor_cqb && heavy_counts.flamethrower < limits.max_flamethrower {
                WP_FLAMETHROWER as u8
            } else if heavy_counts.mobile_mg < limits.max_mobile_mg {
                if is_axis {
                    WP_MOBILE_MG42 as u8
                } else {
                    WP_MOBILE_BROWNING as u8
                }
            } else if heavy_counts.mortar < limits.max_mortar {
                if is_axis {
                    WP_MORTAR2 as u8
                } else {
                    WP_MORTAR as u8
                }
            } else if heavy_counts.panzer_bazooka < limits.max_panzer_bazooka {
                if is_axis {
                    WP_PANZERFAUST as u8
                } else {
                    WP_BAZOOKA as u8
                }
            } else {
                smg
            }
        }
    };

    let secondary_weapon = if class == BotClass::Soldier && heavy_weapons_lv4 {
        smg
    } else {
        pistol
    };

    BotLoadoutSelection {
        primary_weapon,
        secondary_weapon,
    }
}

/// High-level action produced by a class behavior state machine for the bot controller.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ClassAction {
    /// No class-specific override active; fall back to objective/combat loop.
    None,
    /// Move toward `target_pos`, switch to `weapon_id`, and perform posture/fire/use action.
    MoveAndUse {
        target_pos: Vec3,
        weapon_id: u8,
        crouch: bool,
        prone: bool,
        attack: bool,
        activate: bool,
        aim_override: Option<Vec3>,
        disable_rifle_nade: bool,
    },
    /// Retreat outside an explosive blast zone and watch `watch_pos` (guarding armed dynamite).
    RetreatAndGuard {
        safe_pos: Vec3,
        watch_pos: Vec3,
        disable_rifle_nade: bool,
    },
    /// Inject `WP_MEDIC_ADRENALINE` during an objective push or heavy combat.
    ActivateAdrenaline,
    /// Switch to `WP_SATCHEL_DET` and detonate an already-placed satchel charge.
    DetonateSatchel,
    /// Undeploy bipod / pack up mortar and stand immediately (threatened from outside arc).
    UndeployAndStand,
    /// Hold fire to preserve Covert Ops disguise while infiltrating enemy lines.
    HoldFireStealth,
}

// ============================================================================
// 1. MEDIC STATE MACHINE
// ============================================================================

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
        // 1. Adrenaline boost when unlocked during heavy fire or objective push.
        if input.has_adrenaline_unlock && !input.adrenaline_active && input.under_heavy_fire_or_push
        {
            return ClassAction::ActivateAdrenaline;
        }

        // 2. Find closest downed teammate (preempts current revive run if a closer ally falls).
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

        // 3. Post-revive medpack heal when no enemy or closer downed ally is nearby.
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

        // 4. Self-heal when low (`goal_supplyself`).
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

        // 5. Heal nearby wounded ally or dispense medpacks shortly after spawn.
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

// ============================================================================
// 2. FIELD OPS STATE MACHINE
// ============================================================================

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
        // 1. Self ammo resupply when low (`goal_supplyself`).
        if input.self_ammo_low {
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

        // 2. Resupply requesting or low-ammo nearby ally.
        let needy = input
            .allies
            .iter()
            .filter(|a| (a.requested_ammo || a.needs_ammo) && a.pos.distance(input.origin) <= 384.0)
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

        // 3. Spawn ammo dispensing (skipped after revives).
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

        // 4. Outdoor sky-cleared, FF-safe airstrike or artillery fire support.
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

// ============================================================================
// 3. ENGINEER STATE MACHINE
// ============================================================================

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
    /// Unarmed dynamite already lying at objective awaiting pliers arming.
    pub unarmed_charge_pos: Option<Vec3>,
    /// Armed friendly dynamite position (`XPLO_ARMED`).
    pub armed_charge_pos: Option<Vec3>,
}

/// Repair target (friendly damaged vehicle hull perimeter, constructible, or static MG42).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RepairTargetInfo {
    pub pos: Vec3,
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
        // 1. High-priority Defuse interrupt within reachable fuse time (`goal_defuse`).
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
                    aim_override: Some(dyno.pos),
                    disable_rifle_nade: true,
                };
            }
        }

        // 2. Full Dynamite cycle (`goal_plant`): throw -> arm with pliers -> retreat & guard.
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
                    aim_override: Some(unarmed_pos),
                    disable_rifle_nade: true,
                };
            }
            let dist = obj.pos.distance(input.origin);
            if dist <= 84.0 && input.charge_ready {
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

        // 3. Repair damaged friendly vehicle (hull perimeter, crouching), constructible, or MG42.
        if let Some(rep) = input.repair_target {
            let dist = rep.pos.distance(input.origin);
            return ClassAction::MoveAndUse {
                target_pos: rep.pos,
                weapon_id: WP_PLIERS as u8,
                crouch: rep.is_vehicle_hull || dist <= 96.0,
                prone: false,
                attack: dist <= 80.0,
                activate: false,
                aim_override: Some(rep.pos),
                disable_rifle_nade: false,
            };
        }

        // 4. Landmines (`PlantMine`): disarm spotted enemy mines, arm own mine, or plant if under
        //    `team_max_landmines` on a `mineable` surface.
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
                    aim_override: Some(mine.pos),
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
                    aim_override: Some(mine.pos),
                    disable_rifle_nade: true,
                };
            }
        }

        ClassAction::None
    }
}

// ============================================================================
// 4. SOLDIER STATE MACHINE
// ============================================================================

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
/// overwatch with out-of-arc undeploy, Mobile Mortar ballistic solver with impact correction, and
/// close-quarters dry Flamethrower).
#[derive(Debug, Clone, Default)]
pub struct SoldierBrain {
    /// Accumulated mortar impact correction offset (Z-up XY) learned from splash feedback.
    mortar_correction: Vec3,
}

impl SoldierBrain {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adjust subsequent mortar solutions from observed shell impact feedback.
    pub fn apply_mortar_impact_feedback(&mut self, impact_pos: Vec3, intended_target: Vec3) {
        if impact_pos.is_finite() && intended_target.is_finite() {
            let err = intended_target - impact_pos;
            self.mortar_correction =
                (self.mortar_correction + err * 0.5).clamp(Vec3::splat(-400.0), Vec3::splat(400.0));
        }
    }

    /// Solve indirect mortar launch `(pitch_deg, yaw_deg)` for `origin -> target` using standard
    /// W:ET mortar speed (`2000 u/s`) and high-angle ballistic arc (`-85° .. -25°` pitch).
    #[must_use]
    pub fn solve_mortar_angles(&self, origin: Vec3, target: Vec3) -> Option<(f32, f32)> {
        let adjusted = target + self.mortar_correction;
        let d = adjusted - origin;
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
        // High-arc indirect mortar elevation angle above horizon.
        let elev_rad = ((v2 + disc.sqrt()) / (ET_GRAVITY * range)).atan();
        let elev_deg = elev_rad.to_degrees().clamp(25.0, 85.0);
        let (_, yaw) = look_angles_to(origin, adjusted);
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

        // 1. Mobile MG42 / Mobile Browning: undeploy immediately if damaged from outside firing
        //    arc; otherwise move to overwatch and deploy prone.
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

        // 2. Mobile Mortar / Mortar2: pack up if threatened closely or empty; otherwise fire
        //    indirect ballistic shells outdoors with sky clearance.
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

        // 3. Anti-vehicle Panzerfaust / Bazooka fire outside self-splash radius.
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

        // 4. Close-quarters Flamethrower (< 500u, dry only).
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

// ============================================================================
// 5. COVERT OPS STATE MACHINE
// ============================================================================

/// Active satchel toss/retreat/detonate sub-phase.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SatchelPhase {
    #[default]
    Idle,
    Approaching,
    Tossing,
    RetreatingToDetonate,
}

/// Downed enemy corpse eligible for Covert Ops uniform stealing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EnemyCorpseInfo {
    pub pos: Vec3,
    pub is_gibbed: bool,
}

/// Inputs to [`CovertOpsBrain::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CovertOpsTickInput {
    pub team: BotTeam,
    pub origin: Vec3,
    pub is_disguised: bool,
    pub took_damage_recently: bool,
    pub enemy_watching_close: bool,
    pub smoke_charge_ready: bool,
    pub enemy_corpse: Option<EnemyCorpseInfo>,
    pub satchel_target_pos: Option<Vec3>,
    pub active_satchel_pos: Option<Vec3>,
    pub smoke_screen_pos: Option<Vec3>,
    pub mine_scan_pos: Option<Vec3>,
}

/// Covert Ops class behavior state machine (knife-gib & crouch-`USE` uniform stealing, stealth
/// hold-fire while disguised, satchel toss/retreat/detonate, smoke screening, and mine spotting).
#[derive(Debug, Clone, Default)]
pub struct CovertOpsBrain {
    satchel_phase: SatchelPhase,
}

impl CovertOpsBrain {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    #[must_use]
    pub const fn satchel_phase(&self) -> SatchelPhase {
        self.satchel_phase
    }

    /// Evaluate Covert Ops priorities for one tick.
    pub fn step(&mut self, input: &CovertOpsTickInput) -> ClassAction {
        // 1. Active satchel charge: retreat outside blast radius, then detonate via WP_SATCHEL_DET.
        if let Some(satchel_pos) = input.active_satchel_pos {
            self.satchel_phase = SatchelPhase::RetreatingToDetonate;
            let dist = satchel_pos.distance(input.origin);
            if dist >= SATCHEL_SAFE_DISTANCE {
                self.satchel_phase = SatchelPhase::Idle;
                return ClassAction::DetonateSatchel;
            }
            let away = (input.origin - satchel_pos).normalize_or(Vec3::X);
            let flat_away = Vec3::new(away.x, away.y, 0.0).normalize_or(Vec3::X);
            let safe_pos = satchel_pos + flat_away * (SATCHEL_SAFE_DISTANCE + 48.0);
            return ClassAction::MoveAndUse {
                target_pos: safe_pos,
                weapon_id: WP_SATCHEL_DET as u8,
                crouch: false,
                prone: false,
                attack: false,
                activate: false,
                aim_override: None,
                disable_rifle_nade: false,
            };
        }

        // 2. Place satchel charge onto constructible, command post, forward spawn, or vehicle.
        if let Some(target_pos) = input.satchel_target_pos {
            let dist = target_pos.distance(input.origin);
            if dist <= 160.0 {
                self.satchel_phase = SatchelPhase::Tossing;
                return ClassAction::MoveAndUse {
                    target_pos,
                    weapon_id: WP_SATCHEL as u8,
                    crouch: false,
                    prone: false,
                    attack: true,
                    activate: false,
                    aim_override: Some(target_pos + Vec3::new(0.0, 0.0, 16.0)),
                    disable_rifle_nade: false,
                };
            }
            self.satchel_phase = SatchelPhase::Approaching;
            return ClassAction::MoveAndUse {
                target_pos,
                weapon_id: WP_SATCHEL as u8,
                crouch: false,
                prone: false,
                attack: false,
                activate: false,
                aim_override: None,
                disable_rifle_nade: false,
            };
        }
        self.satchel_phase = SatchelPhase::Idle;

        // 3. Uniform stealing (`goal_covertops`): knife-gib downed enemy, then crouch + USE.
        if !input.is_disguised
            && !input.enemy_watching_close
            && let Some(corpse) = input.enemy_corpse
            && corpse.pos.distance(input.origin) <= 320.0
        {
            let dist = corpse.pos.distance(input.origin);
            let knife = if input.team == BotTeam::Axis {
                WP_KNIFE as u8
            } else {
                WP_KNIFE_KABAR as u8
            };
            if !corpse.is_gibbed {
                return ClassAction::MoveAndUse {
                    target_pos: corpse.pos,
                    weapon_id: knife,
                    crouch: dist <= 80.0,
                    prone: false,
                    attack: dist <= 64.0,
                    activate: false,
                    aim_override: Some(corpse.pos + Vec3::new(0.0, 0.0, 8.0)),
                    disable_rifle_nade: false,
                };
            }
            return ClassAction::MoveAndUse {
                target_pos: corpse.pos,
                weapon_id: knife,
                crouch: true,
                prone: false,
                attack: false,
                activate: dist <= 64.0,
                aim_override: Some(corpse.pos + Vec3::new(0.0, 0.0, 8.0)),
                disable_rifle_nade: false,
            };
        }

        // 4. Smoke grenade screening across open push lanes.
        if input.smoke_charge_ready
            && let Some(smoke_pos) = input.smoke_screen_pos
            && smoke_pos.distance(input.origin) <= 700.0
        {
            return ClassAction::MoveAndUse {
                target_pos: smoke_pos,
                weapon_id: WP_SMOKE_BOMB as u8,
                crouch: false,
                prone: false,
                attack: true,
                activate: false,
                aim_override: Some(smoke_pos + Vec3::new(0.0, 0.0, 24.0)),
                disable_rifle_nade: false,
            };
        }

        // 5. Binocular mine spotting along approach lanes.
        if let Some(scan_pos) = input.mine_scan_pos {
            return ClassAction::MoveAndUse {
                target_pos: input.origin,
                weapon_id: WP_BINOCULARS as u8,
                crouch: true,
                prone: false,
                attack: false,
                activate: false,
                aim_override: Some(scan_pos),
                disable_rifle_nade: false,
            };
        }

        // 6. Preserve stealth disguise (`goal_indisguise`): hold fire unless damaged.
        if input.is_disguised && !input.took_damage_recently {
            return ClassAction::HoldFireStealth;
        }

        ClassAction::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn team_class_and_heavy_weapon_balancer_respects_humans_caps_and_lv4_unlocks() {
        let mut roster = TeamRosterCounts::default();
        // First two picks guarantee Medic then Engineer.
        assert_eq!(choose_balanced_class(&roster), BotClass::Medic);
        roster.record(BotClass::Medic);
        assert_eq!(choose_balanced_class(&roster), BotClass::Engineer);
        roster.record(BotClass::Engineer);

        // Fill a 12-player team and verify every class is represented cleanly.
        for _ in 0..10 {
            let next = choose_balanced_class(&roster);
            roster.record(next);
        }
        assert_eq!(roster.total(), 12);
        assert!(roster.medic >= 3);
        assert!(roster.engineer >= 2);
        assert!(roster.field_ops >= 2);
        assert!(roster.soldier >= 1);
        assert!(roster.covert_ops >= 1);

        // Heavy-weapon caps + Lv4 unlocks (Akimbo pistol, Soldier SMG secondary).
        let limits = TeamWeaponLimits::for_team_size(6);
        let maxed = ActiveHeavyCounts {
            panzer_bazooka: limits.max_panzer_bazooka,
            mobile_mg: limits.max_mobile_mg,
            mortar: limits.max_mortar,
            flamethrower: limits.max_flamethrower,
            scoped_sniper: limits.max_scoped_sniper,
        };
        let sold = select_bot_loadout(
            BotTeam::Axis,
            BotClass::Soldier,
            &maxed,
            6,
            true,
            true,
            true,
            false,
        );
        assert_eq!(
            sold.primary_weapon, WP_MP40 as u8,
            "capped heavy falls back to SMG"
        );
        assert_eq!(
            sold.secondary_weapon, WP_MP40 as u8,
            "Lv4 Heavy Weapons grants SMG secondary"
        );

        let cov = select_bot_loadout(
            BotTeam::Allies,
            BotClass::CovertOps,
            &ActiveHeavyCounts::default(),
            6,
            true,
            false,
            false,
            false,
        );
        assert_eq!(cov.primary_weapon, WP_GARAND as u8);
        assert_eq!(cov.secondary_weapon, WP_AKIMBO_SILENCEDCOLT as u8);
    }

    #[test]
    fn medic_preempts_for_closer_downed_ally_and_heals_after_revive() {
        let mut medic = MedicBrain::new();
        medic.on_spawn();

        let far_downed = MedicAllyInfo {
            entity_id: 1,
            pos: Vec3::new(300.0, 0.0, 0.0),
            health: 0,
            max_health: 100,
            is_downed: true,
        };
        let near_downed = MedicAllyInfo {
            entity_id: 2,
            pos: Vec3::new(48.0, 0.0, 0.0),
            health: 0,
            max_health: 100,
            is_downed: true,
        };

        let act = medic.step(&MedicTickInput {
            origin: Vec3::ZERO,
            health: 100,
            max_health: 100,
            has_adrenaline_unlock: false,
            adrenaline_active: false,
            under_heavy_fire_or_push: false,
            enemy_nearby: false,
            allies: &[far_downed, near_downed],
        });
        assert!(matches!(
            act,
            ClassAction::MoveAndUse {
                weapon_id,
                attack: true,
                ..
            } if weapon_id == WP_MEDIC_SYRINGE as u8
        ));

        // Ally 2 is revived (alive at 50 HP) -> Medic follows up with WP_MEDKIT.
        let revived = MedicAllyInfo {
            entity_id: 2,
            pos: Vec3::new(48.0, 0.0, 0.0),
            health: 50,
            max_health: 100,
            is_downed: false,
        };
        let heal = medic.step(&MedicTickInput {
            origin: Vec3::ZERO,
            health: 100,
            max_health: 100,
            has_adrenaline_unlock: false,
            adrenaline_active: false,
            under_heavy_fire_or_push: false,
            enemy_nearby: false,
            allies: &[revived],
        });
        assert!(matches!(
            heal,
            ClassAction::MoveAndUse {
                weapon_id,
                attack: true,
                ..
            } if weapon_id == WP_MEDKIT as u8
        ));
    }

    #[test]
    fn field_ops_skips_spawn_dispense_after_revive_and_checks_sky_and_ff_for_fire_support() {
        let mut fops = FieldOpsBrain::new();
        fops.on_spawn(true); // revived -> no spawn ammo dump
        let ally = AmmoAllyInfo {
            entity_id: 3,
            pos: Vec3::new(64.0, 0.0, 0.0),
            needs_ammo: false,
            requested_ammo: false,
        };
        let after_revive = fops.step(&FieldOpsTickInput {
            origin: Vec3::ZERO,
            self_ammo_low: false,
            charge_ready: true,
            allies: &[ally],
            friendly_positions: &[],
            fire_support_target: None,
        });
        assert_eq!(after_revive, ClassAction::None);

        // Outdoor target with friendly inside blast zone -> suppressed.
        let tgt = FireSupportTarget {
            pos: Vec3::new(400.0, 0.0, 0.0),
            has_sky_clearance: true,
            prefer_artillery: false,
        };
        let blocked_ff = fops.step(&FieldOpsTickInput {
            origin: Vec3::ZERO,
            self_ammo_low: false,
            charge_ready: true,
            allies: &[],
            friendly_positions: &[Vec3::new(350.0, 0.0, 0.0)],
            fire_support_target: Some(tgt),
        });
        assert_eq!(blocked_ff, ClassAction::None);

        // Clear of friendlies and outdoor -> throws WP_SMOKE_MARKER.
        let clear = fops.step(&FieldOpsTickInput {
            origin: Vec3::ZERO,
            self_ammo_low: false,
            charge_ready: true,
            allies: &[],
            friendly_positions: &[Vec3::new(-400.0, 0.0, 0.0)],
            fire_support_target: Some(tgt),
        });
        assert!(matches!(
            clear,
            ClassAction::MoveAndUse { weapon_id, attack: true, .. }
                if weapon_id == WP_SMOKE_MARKER as u8
        ));
    }

    #[test]
    fn engineer_full_dynamite_cycle_defuse_interrupt_and_landmine_cap() {
        let mut eng = EngineerBrain::new();

        // 1. Throw dynamite at objective (conserving charge bar via disable_rifle_nade = true).
        let throw_act = eng.step(&EngineerTickInput {
            origin: Vec3::new(20.0, 0.0, 0.0),
            charge_ready: true,
            team_active_mines: 0,
            team_max_landmines: 10,
            enemy_dynamite: None,
            plant_objective: Some(PlantObjectiveInfo {
                pos: Vec3::new(50.0, 0.0, 0.0),
                unarmed_charge_pos: None,
                armed_charge_pos: None,
            }),
            repair_target: None,
            landmine: None,
        });
        assert_eq!(eng.dynamite_phase(), DynamitePhase::ThrowingCharge);
        assert!(matches!(
            throw_act,
            ClassAction::MoveAndUse {
                weapon_id,
                disable_rifle_nade: true,
                ..
            } if weapon_id == WP_DYNAMITE as u8
        ));

        // 2. Arm thrown charge with crouched pliers.
        let arm_act = eng.step(&EngineerTickInput {
            origin: Vec3::new(20.0, 0.0, 0.0),
            charge_ready: true,
            team_active_mines: 0,
            team_max_landmines: 10,
            enemy_dynamite: None,
            plant_objective: Some(PlantObjectiveInfo {
                pos: Vec3::new(50.0, 0.0, 0.0),
                unarmed_charge_pos: Some(Vec3::new(50.0, 0.0, 0.0)),
                armed_charge_pos: None,
            }),
            repair_target: None,
            landmine: None,
        });
        assert_eq!(eng.dynamite_phase(), DynamitePhase::ArmingPliers);
        assert!(matches!(
            arm_act,
            ClassAction::MoveAndUse {
                weapon_id,
                crouch: true,
                attack: true,
                ..
            } if weapon_id == WP_PLIERS as u8
        ));

        // 3. Armed charge -> retreat outside blast radius and guard.
        let guard_act = eng.step(&EngineerTickInput {
            origin: Vec3::new(20.0, 0.0, 0.0),
            charge_ready: true,
            team_active_mines: 0,
            team_max_landmines: 10,
            enemy_dynamite: None,
            plant_objective: Some(PlantObjectiveInfo {
                pos: Vec3::new(50.0, 0.0, 0.0),
                unarmed_charge_pos: None,
                armed_charge_pos: Some(Vec3::new(50.0, 0.0, 0.0)),
            }),
            repair_target: None,
            landmine: None,
        });
        assert_eq!(eng.dynamite_phase(), DynamitePhase::RetreatingAndGuarding);
        assert!(matches!(guard_act, ClassAction::RetreatAndGuard { .. }));

        // 4. High-priority enemy dynamite defuse interrupts guarding when reachable within fuse.
        let defuse_act = eng.step(&EngineerTickInput {
            origin: Vec3::ZERO,
            charge_ready: true,
            team_active_mines: 10,
            team_max_landmines: 10,
            enemy_dynamite: Some(EnemyDynamiteInfo {
                pos: Vec3::new(40.0, 0.0, 0.0),
                fuse_remaining_ms: 12_000,
            }),
            plant_objective: None,
            repair_target: None,
            landmine: Some(LandmineOpportunity {
                pos: Vec3::new(10.0, 0.0, 0.0),
                is_enemy_spotted_mine: false,
                is_mineable_surface: true,
                unarmed_own_mine: false,
            }),
        });
        assert!(matches!(
            defuse_act,
            ClassAction::MoveAndUse { weapon_id, attack: true, .. }
                if weapon_id == WP_PLIERS as u8
        ));
    }

    #[test]
    fn soldier_mg_undeploys_on_flank_damage_and_mortar_solves_ballistics() {
        let mut sold = SoldierBrain::new();
        let undeploy = sold.step(&SoldierTickInput {
            team: BotTeam::Axis,
            origin: Vec3::ZERO,
            view_yaw_deg: 0.0,
            water_level: 0,
            primary_weapon: WP_MOBILE_MG42_SET as u8,
            primary_ammo: 150,
            is_deployed: true,
            has_sky_clearance: true,
            nearest_enemy_dist: Some(600.0),
            damage_source_yaw: Some(150.0), // behind firing arc!
            enemy_vehicle_pos: None,
            overwatch_pos: Some(Vec3::ZERO),
            overwatch_aim: Some(Vec3::new(500.0, 0.0, 0.0)),
            mortar_target_pos: None,
            close_enemy_pos: None,
        });
        assert_eq!(undeploy, ClassAction::UndeployAndStand);

        let (pitch, yaw) = sold
            .solve_mortar_angles(Vec3::ZERO, Vec3::new(2_000.0, 0.0, 0.0))
            .expect("valid mortar solution");
        assert!((-85.0..-25.0).contains(&pitch));
        assert!(yaw.abs() < 1.0);
    }

    #[test]
    fn covert_ops_steals_uniform_holds_fire_disguised_and_detonates_satchel_safely() {
        let mut cov = CovertOpsBrain::new();

        // 1. Gib downed enemy corpse with knife first.
        let gib = cov.step(&CovertOpsTickInput {
            team: BotTeam::Axis,
            origin: Vec3::ZERO,
            is_disguised: false,
            took_damage_recently: false,
            enemy_watching_close: false,
            smoke_charge_ready: false,
            enemy_corpse: Some(EnemyCorpseInfo {
                pos: Vec3::new(32.0, 0.0, 0.0),
                is_gibbed: false,
            }),
            satchel_target_pos: None,
            active_satchel_pos: None,
            smoke_screen_pos: None,
            mine_scan_pos: None,
        });
        assert!(matches!(
            gib,
            ClassAction::MoveAndUse {
                weapon_id,
                attack: true,
                activate: false,
                ..
            } if weapon_id == WP_KNIFE as u8
        ));

        // 2. Once gibbed, crouch + USE to steal uniform.
        let steal = cov.step(&CovertOpsTickInput {
            team: BotTeam::Axis,
            origin: Vec3::ZERO,
            is_disguised: false,
            took_damage_recently: false,
            enemy_watching_close: false,
            smoke_charge_ready: false,
            enemy_corpse: Some(EnemyCorpseInfo {
                pos: Vec3::new(32.0, 0.0, 0.0),
                is_gibbed: true,
            }),
            satchel_target_pos: None,
            active_satchel_pos: None,
            smoke_screen_pos: None,
            mine_scan_pos: None,
        });
        assert!(matches!(
            steal,
            ClassAction::MoveAndUse {
                crouch: true,
                activate: true,
                ..
            }
        ));

        // 3. Disguised & undamaged -> hold fire stealth.
        let stealth = cov.step(&CovertOpsTickInput {
            team: BotTeam::Axis,
            origin: Vec3::ZERO,
            is_disguised: true,
            took_damage_recently: false,
            enemy_watching_close: false,
            smoke_charge_ready: false,
            enemy_corpse: None,
            satchel_target_pos: None,
            active_satchel_pos: None,
            smoke_screen_pos: None,
            mine_scan_pos: None,
        });
        assert_eq!(stealth, ClassAction::HoldFireStealth);

        // 4. Placed satchel: retreats while inside blast radius, detonates once safe.
        let retreat = cov.step(&CovertOpsTickInput {
            team: BotTeam::Axis,
            origin: Vec3::new(64.0, 0.0, 0.0),
            is_disguised: false,
            took_damage_recently: false,
            enemy_watching_close: false,
            smoke_charge_ready: false,
            enemy_corpse: None,
            satchel_target_pos: None,
            active_satchel_pos: Some(Vec3::ZERO),
            smoke_screen_pos: None,
            mine_scan_pos: None,
        });
        assert!(matches!(
            retreat,
            ClassAction::MoveAndUse { weapon_id, attack: false, .. }
                if weapon_id == WP_SATCHEL_DET as u8
        ));

        let det = cov.step(&CovertOpsTickInput {
            team: BotTeam::Axis,
            origin: Vec3::new(SATCHEL_SAFE_DISTANCE + 32.0, 0.0, 0.0),
            is_disguised: false,
            took_damage_recently: false,
            enemy_watching_close: false,
            smoke_charge_ready: false,
            enemy_corpse: None,
            satchel_target_pos: None,
            active_satchel_pos: Some(Vec3::ZERO),
            smoke_screen_pos: None,
            mine_scan_pos: None,
        });
        assert_eq!(det, ClassAction::DetonateSatchel);
    }
}
