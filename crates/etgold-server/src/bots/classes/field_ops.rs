use etgold_bsp::NAV_AREA_OUTDOOR;
use etgold_physics::bg_classes::{WP_AMMO, WP_BINOCULARS, WP_SMOKE_MARKER};
use glam::Vec3;

use super::balancer::ClassAction;
use crate::bots::combat::ET_GRAVITY;
use crate::bots::lifecycle::BotClass;

/// Friendly-fire clearance radius (Quake units) required before calling airstrike or artillery.
pub const FIRE_SUPPORT_FF_RADIUS: f32 = 320.0;

/// Minimum safe distance (Quake units) from the Field Ops to an airstrike canister landing spot
/// so bots never drop an airstrike on their own feet.
pub const AIRSTRIKE_MIN_SELF_DIST: f32 = 240.0;

/// Maximum throw distance (Quake units) for an airstrike smoke canister (`WP_SMOKE_MARKER`).
pub const AIRSTRIKE_MAX_THROW_RANGE: f32 = 720.0;

/// Maximum binocular artillery designation range (Quake units).
pub const ARTILLERY_MAX_RANGE: f32 = 4_800.0;

/// Launch speed (Quake units/sec) of a thrown W:ET airstrike canister (`WP_SMOKE_MARKER`).
pub const AIRSTRIKE_THROW_SPEED: f32 = 780.0;

/// Nearby teammate ammo status for Field Ops resupply.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AmmoAllyInfo {
    pub entity_id: i32,
    pub pos: Vec3,
    pub needs_ammo: bool,
    pub requested_ammo: bool,
}

/// Class-aware teammate ammo observation for prioritized Field Ops resupply (prioritizing
/// Engineers, Soldiers, and Medics, plus rapid `NeedAmmo` voice-macro response).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PriorityAmmoAlly {
    pub entity_id: i32,
    pub pos: Vec3,
    pub class: BotClass,
    pub ammo_fraction: f32,
    pub needs_ammo: bool,
    pub requested_ammo: bool,
}

/// Type of binocular artillery target (`ARTILLERY_S` static spot vs `ARTILLERY_D` dynamic cluster).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ArtilleryTargetKind {
    #[default]
    StaticSpot,
    DynamicCluster,
}

/// Paired `CALLARTILLERY` vantage point and `ARTILLERY_S` / `ARTILLERY_D` target with LOS and sky
/// clearance validation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArtillerySpot {
    /// Vantage stand point (`CALLARTILLERY` goal origin).
    pub stand_pos: Vec3,
    /// Target ground point (`ARTILLERY_S` static or `ARTILLERY_D` dynamic enemy cluster).
    pub target_pos: Vec3,
    pub kind: ArtilleryTargetKind,
    /// `true` when clear binocular line of sight exists from `stand_pos` to `target_pos`.
    pub has_los: bool,
    /// `true` when overhead `SURF_SKY` trace succeeded at `target_pos`.
    pub has_sky_clearance: bool,
    /// Navmesh polygon flags at `target_pos` (checked for `NAV_AREA_OUTDOOR`).
    pub target_nav_area_flags: u32,
    /// Estimated enemy count in the target area (`>= 2` for dynamic clusters).
    pub enemy_count: u8,
}

/// Candidate outdoor `AIRSTRIKE` canister target with overhead `SURF_SKY` and throw-arc checks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AirstrikeSpot {
    /// Optional designated throw stand position (`AIRSTRIKE` goal).
    pub stand_pos: Option<Vec3>,
    /// Intended canister landing point.
    pub target_pos: Vec3,
    /// `true` when overhead `SURF_SKY` trace at `target_pos` hit open sky.
    pub has_overhead_sky: bool,
    /// Navmesh polygon flags at `target_pos` (checked for `NAV_AREA_OUTDOOR`).
    pub target_nav_area_flags: u32,
    /// `true` when overhead ceiling along the throw arc is clear so the canister won't bounce back.
    pub ceiling_clear_for_arc: bool,
}

/// Candidate outdoor airstrike or artillery target (legacy base interface).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FireSupportTarget {
    pub pos: Vec3,
    /// `true` when verified outdoor with clear sky overhead.
    pub has_sky_clearance: bool,
    /// `true` for artillery (`WP_BINOCULARS`), `false` for airstrike (`WP_SMOKE_MARKER`).
    pub prefer_artillery: bool,
}

/// Compute a ballistic throw aim point for `WP_SMOKE_MARKER` (`780 u/s`, `800 u/s^2` gravity),
/// rejecting throws too close (`< 240u`, self-strike hazard) or beyond throw range (`> 720u`).
#[must_use]
pub fn solve_airstrike_throw_aim(origin: Vec3, target_pos: Vec3) -> Option<Vec3> {
    if !origin.is_finite() || !target_pos.is_finite() {
        return None;
    }
    let eye = origin + Vec3::new(0.0, 0.0, 44.0);
    let d = target_pos - eye;
    let range = (d.x * d.x + d.y * d.y).sqrt();
    if !(AIRSTRIKE_MIN_SELF_DIST..=AIRSTRIKE_MAX_THROW_RANGE).contains(&range) {
        return None;
    }
    let v2 = AIRSTRIKE_THROW_SPEED * AIRSTRIKE_THROW_SPEED;
    let disc = v2 * v2 - ET_GRAVITY * (ET_GRAVITY * range * range + 2.0 * d.z * v2);
    if disc < 0.0 {
        // Clamp to optimal 45-degree loft when near max range on uphill slopes.
        let yaw = d.y.atan2(d.x);
        let pitch = 38.0_f32.to_radians();
        let dir = Vec3::new(
            pitch.cos() * yaw.cos(),
            pitch.cos() * yaw.sin(),
            pitch.sin(),
        );
        return Some(eye + dir * 600.0);
    }
    let elev_rad = ((v2 - disc.sqrt()) / (ET_GRAVITY * range)).atan();
    if !elev_rad.is_finite() {
        return None;
    }
    let yaw_rad = d.y.atan2(d.x);
    let dir = Vec3::new(
        elev_rad.cos() * yaw_rad.cos(),
        elev_rad.cos() * yaw_rad.sin(),
        elev_rad.sin(),
    );
    Some(eye + dir * 600.0)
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

/// Extended Omni-Bot parity inputs to [`FieldOpsBrain::step_full`], adding class-prioritized ammo
/// sustain, paired `CALLARTILLERY` (`ARTILLERY_S` / `ARTILLERY_D`) spots, and sky/arc-validated
/// `AIRSTRIKE` canister throws.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FieldOpsSkillInput<'a> {
    pub base: FieldOpsTickInput<'a>,
    /// Class-aware ally ammo observations (overrides `base.allies` when non-empty).
    pub priority_allies: &'a [PriorityAmmoAlly],
    /// Candidate `CALLARTILLERY` + `ARTILLERY_S`/`ARTILLERY_D` pairs.
    pub artillery_spots: &'a [ArtillerySpot],
    /// Candidate `AIRSTRIKE` canister target with overhead `SURF_SKY` and ceiling arc checks.
    pub airstrike_spot: Option<AirstrikeSpot>,
}

impl<'a> FieldOpsSkillInput<'a> {
    /// Wrap a legacy [`FieldOpsTickInput`] with parity defaults.
    #[must_use]
    pub const fn from_base(base: FieldOpsTickInput<'a>) -> Self {
        Self {
            base,
            priority_allies: &[],
            artillery_spots: &[],
            airstrike_spot: None,
        }
    }
}

/// Field Ops class behavior state machine (spawn ammo dispensing skipped after revives, class-
/// prioritized self/ally ammo packs & `NeedAmmo` response, paired `CALLARTILLERY` binocular spots,
/// and sky/arc-validated `AIRSTRIKE` canister throws).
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

    /// Evaluate Field Ops priorities for one tick from base [`FieldOpsTickInput`].
    pub fn step(&mut self, input: &FieldOpsTickInput<'_>) -> ClassAction {
        let full = FieldOpsSkillInput::from_base(*input);
        self.step_full(&full)
    }

    /// Evaluate full Omni-Bot parity Field Ops priorities for one tick.
    pub fn step_full(&mut self, input: &FieldOpsSkillInput<'_>) -> ClassAction {
        let base = &input.base;

        // 1. Self-resupply when critically low on ammo.
        if base.self_ammo_low && base.pack_charge_ready {
            return ClassAction::MoveAndUse {
                target_pos: base.origin,
                weapon_id: WP_AMMO as u8,
                crouch: false,
                prone: false,
                attack: true,
                activate: false,
                aim_override: Some(base.origin + Vec3::new(28.0, 0.0, -16.0)),
                disable_rifle_nade: false,
            };
        }

        // 2. Class-prioritized ally ammo pack tossing & rapid `NeedAmmo` response.
        if base.pack_charge_ready {
            if !input.priority_allies.is_empty() {
                if let Some(ally) = pick_priority_ammo_ally(base.origin, input.priority_allies) {
                    let dist = ally.pos.distance(base.origin);
                    let arc_z = 20.0 + (dist * 0.08).clamp(0.0, 28.0);
                    return ClassAction::MoveAndUse {
                        target_pos: ally.pos,
                        weapon_id: WP_AMMO as u8,
                        crouch: false,
                        prone: false,
                        attack: dist <= 240.0,
                        activate: false,
                        aim_override: Some(ally.pos + Vec3::new(0.0, 0.0, arc_z)),
                        disable_rifle_nade: false,
                    };
                }
            } else {
                let needy = base
                    .allies
                    .iter()
                    .filter(|a| {
                        let radius = if a.requested_ammo { 512.0 } else { 384.0 };
                        (a.requested_ammo || a.needs_ammo) && a.pos.distance(base.origin) <= radius
                    })
                    .min_by(|a, b| {
                        b.requested_ammo.cmp(&a.requested_ammo).then_with(|| {
                            a.pos
                                .distance_squared(base.origin)
                                .total_cmp(&b.pos.distance_squared(base.origin))
                        })
                    });
                if let Some(ally) = needy {
                    let dist = ally.pos.distance(base.origin);
                    let arc_z = 20.0 + (dist * 0.08).clamp(0.0, 28.0);
                    return ClassAction::MoveAndUse {
                        target_pos: ally.pos,
                        weapon_id: WP_AMMO as u8,
                        crouch: false,
                        prone: false,
                        attack: dist <= 220.0,
                        activate: false,
                        aim_override: Some(ally.pos + Vec3::new(0.0, 0.0, arc_z)),
                        disable_rifle_nade: false,
                    };
                }
            }

            // Spawn ammo dispensing (skipped after revive via `on_spawn(true)`).
            if self.spawn_dispense_packs > 0 {
                let near_pos = if !input.priority_allies.is_empty() {
                    input
                        .priority_allies
                        .iter()
                        .find(|a| a.pos.distance(base.origin) <= 256.0)
                        .map(|a| a.pos)
                } else {
                    base.allies
                        .iter()
                        .find(|a| a.pos.distance(base.origin) <= 256.0)
                        .map(|a| a.pos)
                };
                if let Some(ally_pos) = near_pos {
                    self.spawn_dispense_packs -= 1;
                    return ClassAction::MoveAndUse {
                        target_pos: ally_pos,
                        weapon_id: WP_AMMO as u8,
                        crouch: false,
                        prone: false,
                        attack: true,
                        activate: false,
                        aim_override: Some(ally_pos + Vec3::new(0.0, 0.0, 20.0)),
                        disable_rifle_nade: false,
                    };
                }
            }
        }

        // 3. Paired `CALLARTILLERY` -> `ARTILLERY_S` / `ARTILLERY_D` binocular fire support.
        let ff_r2 = FIRE_SUPPORT_FF_RADIUS * FIRE_SUPPORT_FF_RADIUS;
        if base.charge_ready && !input.artillery_spots.is_empty() {
            let best_arty = input
                .artillery_spots
                .iter()
                .filter(|spot| {
                    let sky_ok = spot.has_sky_clearance
                        || (spot.target_nav_area_flags & NAV_AREA_OUTDOOR) != 0;
                    let range_ok = spot.stand_pos.distance(spot.target_pos) <= ARTILLERY_MAX_RANGE;
                    let ff_ok = base
                        .friendly_positions
                        .iter()
                        .all(|&p| p.distance_squared(spot.target_pos) > ff_r2)
                        && base.origin.distance_squared(spot.target_pos) > ff_r2;
                    spot.has_los && sky_ok && range_ok && ff_ok
                })
                .max_by(|a, b| {
                    let dyn_a = matches!(a.kind, ArtilleryTargetKind::DynamicCluster);
                    let dyn_b = matches!(b.kind, ArtilleryTargetKind::DynamicCluster);
                    dyn_a
                        .cmp(&dyn_b)
                        .then_with(|| a.enemy_count.cmp(&b.enemy_count))
                        .then_with(|| {
                            b.stand_pos
                                .distance_squared(base.origin)
                                .total_cmp(&a.stand_pos.distance_squared(base.origin))
                        })
                });
            if let Some(spot) = best_arty {
                let at_stand = spot.stand_pos.distance(base.origin) <= 64.0;
                return ClassAction::MoveAndUse {
                    target_pos: spot.stand_pos,
                    weapon_id: WP_BINOCULARS as u8,
                    crouch: at_stand,
                    prone: false,
                    attack: at_stand,
                    activate: false,
                    aim_override: at_stand.then_some(spot.target_pos),
                    disable_rifle_nade: false,
                };
            }
        }

        // 4. Dedicated sky- and arc-validated `AIRSTRIKE` canister throw.
        if base.charge_ready
            && let Some(strike) = input.airstrike_spot
        {
            let sky_ok =
                strike.has_overhead_sky || (strike.target_nav_area_flags & NAV_AREA_OUTDOOR) != 0;
            let ff_ok = base
                .friendly_positions
                .iter()
                .all(|&p| p.distance_squared(strike.target_pos) > ff_r2);
            if sky_ok && strike.ceiling_clear_for_arc && ff_ok {
                let dist = strike.target_pos.distance(base.origin);
                if let Some(throw_aim) = solve_airstrike_throw_aim(base.origin, strike.target_pos)
                    && strike
                        .stand_pos
                        .is_none_or(|s| s.distance(base.origin) <= 96.0)
                {
                    return ClassAction::MoveAndUse {
                        target_pos: strike.stand_pos.unwrap_or(base.origin),
                        weapon_id: WP_SMOKE_MARKER as u8,
                        crouch: false,
                        prone: false,
                        attack: true,
                        activate: false,
                        aim_override: Some(throw_aim),
                        disable_rifle_nade: false,
                    };
                }
                if let Some(stand) = strike.stand_pos {
                    return ClassAction::MoveAndUse {
                        target_pos: stand,
                        weapon_id: WP_SMOKE_MARKER as u8,
                        crouch: false,
                        prone: false,
                        attack: false,
                        activate: false,
                        aim_override: None,
                        disable_rifle_nade: false,
                    };
                }
                if dist > AIRSTRIKE_MAX_THROW_RANGE && dist <= 1_400.0 {
                    return ClassAction::MoveAndUse {
                        target_pos: strike.target_pos,
                        weapon_id: WP_SMOKE_MARKER as u8,
                        crouch: false,
                        prone: false,
                        attack: false,
                        activate: false,
                        aim_override: None,
                        disable_rifle_nade: false,
                    };
                }
            }
        }

        // 5. Legacy single `fire_support_target` path (used by `brain.rs`).
        if base.charge_ready
            && let Some(target) = base.fire_support_target
            && target.has_sky_clearance
        {
            let friendlies_clear = base
                .friendly_positions
                .iter()
                .all(|&p| p.distance_squared(target.pos) > ff_r2);
            if friendlies_clear {
                let dist = target.pos.distance(base.origin);
                if target.prefer_artillery && dist <= ARTILLERY_MAX_RANGE {
                    return ClassAction::MoveAndUse {
                        target_pos: base.origin,
                        weapon_id: WP_BINOCULARS as u8,
                        crouch: true,
                        prone: false,
                        attack: true,
                        activate: false,
                        aim_override: Some(target.pos),
                        disable_rifle_nade: false,
                    };
                }
                if !target.prefer_artillery && dist <= 750.0 {
                    let throw_aim = solve_airstrike_throw_aim(base.origin, target.pos);
                    return ClassAction::MoveAndUse {
                        target_pos: target.pos,
                        weapon_id: WP_SMOKE_MARKER as u8,
                        crouch: false,
                        prone: false,
                        attack: throw_aim.is_some() && dist <= 620.0,
                        activate: false,
                        aim_override: throw_aim.or(Some(target.pos + Vec3::new(0.0, 0.0, 24.0))),
                        disable_rifle_nade: false,
                    };
                }
            }
        }

        ClassAction::None
    }
}

fn pick_priority_ammo_ally(
    origin: Vec3,
    allies: &[PriorityAmmoAlly],
) -> Option<PriorityAmmoAlly> {
    let mut best: Option<(f32, PriorityAmmoAlly)> = None;
    for &ally in allies {
        if !ally.requested_ammo && !ally.needs_ammo {
            continue;
        }
        let dist = ally.pos.distance(origin);
        let max_range = if ally.requested_ammo { 512.0 } else { 384.0 };
        if !dist.is_finite() || dist > max_range {
            continue;
        }
        let class_weight = match ally.class {
            BotClass::Engineer => 1.35,
            BotClass::Soldier => 1.30,
            BotClass::Medic => 1.20,
            BotClass::CovertOps => 1.05,
            BotClass::FieldOps => 0.80,
        };
        let request_bonus = if ally.requested_ammo { 2.5 } else { 0.0 };
        let shortage = (1.0 - ally.ammo_fraction.clamp(0.0, 1.0)) * 1.2;
        let prox = 1.0 - (dist / max_range);
        let score = request_bonus + class_weight + shortage + prox;
        if best.is_none_or(|(best_s, _)| score > best_s) {
            best = Some((score, ally));
        }
    }
    best.map(|(_, ally)| ally)
}
