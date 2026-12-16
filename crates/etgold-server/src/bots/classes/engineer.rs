use etgold_bsp::NAV_AREA_MINEABLE;
use etgold_physics::bg_classes::{WP_DYNAMITE, WP_GPG40, WP_LANDMINE, WP_M7, WP_PLIERS};
use glam::Vec3;

use super::balancer::ClassAction;
use crate::bots::combat::{DEFAULT_SPLASH_SAFETY_RADIUS, ET_GRAVITY};
use crate::bots::path::BotTeam;

/// Blast-safe retreat distance (Quake units) after arming `WP_DYNAMITE`.
pub const DYNAMITE_SAFE_DISTANCE: f32 = 400.0;

// Leave room for the difference between the bot origin and the host's 64-unit eye trace.
const CHARGE_WORK_DISTANCE: f32 = 56.0;

/// Launch speed (Quake units/sec) of W:ET Engineer rifle grenades (`WP_GPG40` / `WP_M7`).
pub const RIFLE_GRENADE_SPEED: f32 = 1_200.0;

/// Minimum safe launch distance (Quake units) for Engineer rifle grenades (prevents self-splash).
pub const RIFLE_GRENADE_MIN_RANGE: f32 = DEFAULT_SPLASH_SAFETY_RADIUS;

/// Maximum effective ballistic range (Quake units) for Engineer rifle grenades.
pub const RIFLE_GRENADE_MAX_RANGE: f32 = 1_900.0;

/// Friendly-fire splash exclusion radius (Quake units) around rifle grenade impact points.
pub const RIFLE_GRENADE_FF_RADIUS: f32 = DEFAULT_SPLASH_SAFETY_RADIUS;

/// Current dynamite task, including an interrupt to defuse a hostile charge.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DynamitePhase {
    #[default]
    Idle,
    Approaching,
    ThrowingCharge,
    ArmingPliers,
    RetreatingAndGuarding,
    Defusing,
}

/// Axis-aligned hitbox descriptor for a live `trigger_objective_info`, `func_constructible`,
/// `func_explosive`, or vehicle/MG42 hull so Engineer traces land squarely on the hitbox.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HitboxBounds {
    pub center: Vec3,
    pub half_extents: Vec3,
}

impl HitboxBounds {
    /// Construct a [`HitboxBounds`] from world-space `mins` and `maxs`.
    #[must_use]
    pub fn from_mins_maxs(mins: Vec3, maxs: Vec3) -> Self {
        let center = (mins + maxs) * 0.5;
        let half_extents = ((maxs - mins) * 0.5).abs();
        Self {
            center,
            half_extents,
        }
    }
}

/// Compute a precise world aim point inside `hitbox` closest to the bot's eye (`origin + 32u`),
/// ensuring W:ET pliers / dynamite traces hit the live objective or constructible bounding box.
#[must_use]
pub fn compute_hitbox_work_aim(origin: Vec3, hitbox: HitboxBounds) -> Vec3 {
    if !origin.is_finite() || !hitbox.center.is_finite() || !hitbox.half_extents.is_finite() {
        return hitbox.center;
    }
    let eye = origin + Vec3::new(0.0, 0.0, 32.0);
    let mins = hitbox.center - hitbox.half_extents;
    let maxs = hitbox.center + hitbox.half_extents;
    let surface = eye.clamp(mins, maxs);
    // Pull slightly inward toward hitbox center so edge floating-point jitter still hits solid.
    surface.lerp(hitbox.center, 0.25)
}

/// Category of repair/construction target governing cover stance and approach offset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RepairTargetKind {
    #[default]
    Constructible,
    ScriptMoverVehicle,
    DamagedMg42Nest,
    ForwardSpawn,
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

/// Candidate fortified position or enemy cluster for Engineer rifle grenade (`WP_GPG40`/`WP_M7`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RifleGrenadeTarget {
    pub pos: Vec3,
    pub velocity: Vec3,
    /// `true` when targeting a fortified nest, choke point, or multi-enemy cluster.
    pub is_fortified_or_cluster: bool,
    /// `true` when overhead ceiling clearance allows the ballistic arc without self-splash.
    pub has_ceiling_clearance: bool,
}

/// Solve an exact W:ET ballistic aim point for Engineer rifle grenades (`WP_GPG40` / `WP_M7`,
/// launch speed `1200 u/s`, gravity `800 u/s^2`), rejecting self-splash (`< 256u`) and
/// out-of-range (`> 1900u`) shots.
#[must_use]
pub fn solve_rifle_grenade_aim(origin: Vec3, target_pos: Vec3, target_vel: Vec3) -> Option<Vec3> {
    if !origin.is_finite() || !target_pos.is_finite() {
        return None;
    }
    let muzzle = origin + Vec3::new(0.0, 0.0, 42.0);
    let raw_dist = muzzle.distance(target_pos);
    if !(RIFLE_GRENADE_MIN_RANGE..=RIFLE_GRENADE_MAX_RANGE).contains(&raw_dist) {
        return None;
    }
    let est_flight = (raw_dist / RIFLE_GRENADE_SPEED).clamp(0.05, 2.5);
    let lead_pos = if target_vel.is_finite() {
        target_pos + target_vel * est_flight
    } else {
        target_pos
    };
    let d = lead_pos - muzzle;
    let range = (d.x * d.x + d.y * d.y).sqrt();
    if !(RIFLE_GRENADE_MIN_RANGE..=RIFLE_GRENADE_MAX_RANGE).contains(&range) {
        return None;
    }
    let v2 = RIFLE_GRENADE_SPEED * RIFLE_GRENADE_SPEED;
    let disc = v2 * v2 - ET_GRAVITY * (ET_GRAVITY * range * range + 2.0 * d.z * v2);
    if disc < 0.0 {
        return None;
    }
    // Low-angle direct-fire ballistic arc for fast time-of-flight and low roof clearance.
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
    Some(muzzle + dir * 1_000.0)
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

/// Extended Omni-Bot parity inputs to [`EngineerBrain::step_full`], adding hitbox targeting,
/// under-fire stance adaptation, cover-aware repair/retreat, `NAV_AREA_MINEABLE` verification,
/// and ballistic rifle-grenade targeting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EngineerSkillInput<'a> {
    pub base: EngineerTickInput,
    pub team: BotTeam,
    /// `true` when taking fire while working on an objective (drops prone in reach).
    pub under_fire: bool,
    /// `true` when this Engineer spawned with `WP_GPG40` / `WP_M7`.
    pub has_rifle_grenade: bool,
    pub rifle_grenade_ammo: i32,
    /// `true` when an enemy is within immediate close-quarters range (pause landmine planting).
    pub enemy_within_melee: bool,
    /// Optional safe cover point to retreat to during friendly dynamite fuse countdown.
    pub dynamite_cover_pos: Option<Vec3>,
    /// Optional live `trigger_objective_info` / `func_explosive` hitbox for exact plant aim.
    pub objective_hitbox: Option<HitboxBounds>,
    /// Category of repair target (`ScriptMoverVehicle`, `DamagedMg42Nest`, `Constructible`).
    pub repair_kind: RepairTargetKind,
    /// Optional live `func_constructible` / vehicle / MG42 hitbox for exact pliers aim.
    pub repair_hitbox: Option<HitboxBounds>,
    /// Optional threat direction so vehicle/MG42 repairs shelter on the opposite side.
    pub repair_threat_origin: Option<Vec3>,
    /// Navmesh polygon area flags at the candidate landmine spot (checked for `NAV_AREA_MINEABLE`).
    pub landmine_nav_area_flags: u32,
    /// Optional fortified position / cluster target for ballistic rifle grenades.
    pub rifle_grenade_target: Option<RifleGrenadeTarget>,
    /// Active friendly player origins used for rifle-grenade FF safety.
    pub friendly_positions: &'a [Vec3],
    pub friendly_fire_enabled: bool,
}

impl EngineerSkillInput<'_> {
    /// Wrap a legacy [`EngineerTickInput`] with safe parity defaults.
    #[must_use]
    pub const fn from_base(base: EngineerTickInput) -> Self {
        Self {
            base,
            team: BotTeam::Axis,
            under_fire: false,
            has_rifle_grenade: false,
            rifle_grenade_ammo: 0,
            enemy_within_melee: false,
            dynamite_cover_pos: None,
            objective_hitbox: None,
            repair_kind: match base.repair_target {
                Some(rep) if rep.is_vehicle_hull => RepairTargetKind::ScriptMoverVehicle,
                _ => RepairTargetKind::Constructible,
            },
            repair_hitbox: None,
            repair_threat_origin: None,
            landmine_nav_area_flags: 0,
            rifle_grenade_target: None,
            friendly_positions: &[],
            friendly_fire_enabled: false,
        }
    }
}

/// Engineer class behavior state machine (defuse interrupt, full dynamite plant/arm/guard cycle
/// with hitbox aim & cover retreat, cover-aware mover/MG42/constructible repair,
/// `NAV_AREA_MINEABLE` capped landmine loop, and ballistic rifle-grenade targeting).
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

    /// Evaluate Engineer priorities for one tick from base [`EngineerTickInput`].
    pub fn step(&mut self, input: &EngineerTickInput) -> ClassAction {
        let full = EngineerSkillInput::from_base(*input);
        self.step_full(&full)
    }

    /// Evaluate full Omni-Bot parity Engineer priorities for one tick.
    pub fn step_full(&mut self, input: &EngineerSkillInput<'_>) -> ClassAction {
        let base = &input.base;

        // 1. Highest priority: defuse hostile armed dynamite whenever reachable before detonation.
        if let Some(dyno) = base.enemy_dynamite {
            let dist = dyno.pos.distance(base.origin);
            let est_travel_ms = ((dist / 260.0) * 1000.0) as u32;
            // Defuse takes ~4-5s of pliers work; interrupt whenever reachable in time.
            if est_travel_ms.saturating_add(4_500) < dyno.fuse_remaining_ms {
                self.dynamite_phase = DynamitePhase::Defusing;
                let go_prone = input.under_fire && dist <= 64.0;
                return ClassAction::MoveAndUse {
                    target_pos: dyno.pos,
                    weapon_id: WP_PLIERS as u8,
                    crouch: !go_prone && dist <= 96.0,
                    prone: go_prone,
                    attack: dist <= CHARGE_WORK_DISTANCE,
                    activate: false,
                    aim_override: (dist <= 96.0).then_some(dyno.pos + Vec3::new(0.0, 0.0, 4.0)),
                    disable_rifle_nade: true,
                };
            }
        }

        // 2. Full dynamite plant -> arm -> safe cover retreat & guard cycle.
        if let Some(obj) = base.plant_objective {
            if let Some(armed_pos) = obj.armed_charge_pos {
                self.dynamite_phase = DynamitePhase::RetreatingAndGuarding;
                let safe_pos = input
                    .dynamite_cover_pos
                    .filter(|p| p.is_finite() && p.distance(armed_pos) >= DYNAMITE_SAFE_DISTANCE)
                    .unwrap_or_else(|| {
                        let away = (base.origin - armed_pos).normalize_or(Vec3::X);
                        let flat_away = Vec3::new(away.x, away.y, 0.0).normalize_or(Vec3::X);
                        armed_pos + flat_away * DYNAMITE_SAFE_DISTANCE
                    });
                return ClassAction::RetreatAndGuard {
                    safe_pos,
                    watch_pos: armed_pos,
                    disable_rifle_nade: true,
                };
            }
            if let Some(unarmed_pos) = obj.unarmed_charge_pos {
                self.dynamite_phase = DynamitePhase::ArmingPliers;
                let dist = unarmed_pos.distance(base.origin);
                let go_prone = input.under_fire && dist <= 64.0;
                return ClassAction::MoveAndUse {
                    target_pos: unarmed_pos,
                    weapon_id: WP_PLIERS as u8,
                    crouch: !go_prone && dist <= 96.0,
                    prone: go_prone,
                    attack: dist <= CHARGE_WORK_DISTANCE,
                    activate: false,
                    aim_override: (dist <= 96.0).then_some(unarmed_pos + Vec3::new(0.0, 0.0, 4.0)),
                    disable_rifle_nade: true,
                };
            }
            let dist = obj.pos.distance(base.origin);
            let plant_aim = input
                .objective_hitbox
                .map_or(obj.pos, |hb| compute_hitbox_work_aim(base.origin, hb));
            if (obj.in_reach || dist <= 84.0) && base.charge_ready {
                self.dynamite_phase = DynamitePhase::ThrowingCharge;
                let go_prone = input.under_fire && dist <= 64.0;
                return ClassAction::MoveAndUse {
                    target_pos: obj.pos,
                    weapon_id: WP_DYNAMITE as u8,
                    crouch: !go_prone,
                    prone: go_prone,
                    attack: true,
                    activate: false,
                    aim_override: Some(plant_aim),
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

        // 3. Cover-aware repair / construction (vehicles, MG42 nests, constructibles, forward
        //    spawns) with precise live hitbox aim.
        if let Some(rep) = base.repair_target {
            let work_pos = match (input.repair_kind, input.repair_threat_origin) {
                (
                    RepairTargetKind::ScriptMoverVehicle | RepairTargetKind::DamagedMg42Nest,
                    Some(threat),
                ) if !rep.in_reach && threat.is_finite() => {
                    let mut away = rep.aim_pos - threat;
                    away.z = 0.0;
                    let dir = away.try_normalize().unwrap_or(Vec3::X);
                    Vec3::new(
                        rep.aim_pos.x + dir.x * 48.0,
                        rep.aim_pos.y + dir.y * 48.0,
                        rep.pos.z,
                    )
                }
                _ => rep.pos,
            };
            let dist = work_pos.distance(base.origin);
            // Vehicle cover spots sit outside the hull. Only the hull reach check can
            // stop the bot for repairs, or it can freeze just short of pliers range.
            let in_reach = rep.in_reach || (!rep.is_vehicle_hull && dist <= 80.0);
            let exact_aim = input
                .repair_hitbox
                .map_or(rep.aim_pos, |hb| compute_hitbox_work_aim(base.origin, hb));
            let shield_cover = rep.is_vehicle_hull
                || matches!(
                    input.repair_kind,
                    RepairTargetKind::ScriptMoverVehicle | RepairTargetKind::DamagedMg42Nest
                );
            let go_prone = input.under_fire && in_reach && !rep.is_vehicle_hull;
            return ClassAction::MoveAndUse {
                target_pos: work_pos,
                weapon_id: WP_PLIERS as u8,
                crouch: !go_prone && (in_reach || (shield_cover && dist <= 96.0)),
                prone: go_prone,
                attack: in_reach,
                activate: false,
                aim_override: in_reach.then_some(exact_aim),
                disable_rifle_nade: false,
            };
        }

        // 4. Enemy landmine defusal, own unarmed mine arming, or legal soil `PLANTMINE`.
        if let Some(mine) = base.landmine {
            let dist = mine.pos.distance(base.origin);
            if mine.is_enemy_spotted_mine || mine.unarmed_own_mine {
                return ClassAction::MoveAndUse {
                    target_pos: mine.pos,
                    weapon_id: WP_PLIERS as u8,
                    crouch: dist <= 96.0,
                    prone: false,
                    attack: dist <= 72.0,
                    activate: false,
                    aim_override: (dist <= 96.0).then_some(mine.pos + Vec3::new(0.0, 0.0, 2.0)),
                    disable_rifle_nade: true,
                };
            }
            let legal_soil = mine.is_mineable_surface
                || (input.landmine_nav_area_flags & NAV_AREA_MINEABLE) != 0;
            if legal_soil
                && !input.enemy_within_melee
                && base.charge_ready
                && base.team_active_mines < base.team_max_landmines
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

        // 5. Ballistic rifle grenade (`WP_GPG40` / `WP_M7`) against fortified spots / enemy
        //    clusters when Engineer charge is not reserved for dynamite/mines.
        if input.has_rifle_grenade
            && input.rifle_grenade_ammo > 0
            && base.charge_ready
            && let Some(rg_tgt) = input.rifle_grenade_target
            && rg_tgt.is_fortified_or_cluster
            && rg_tgt.has_ceiling_clearance
        {
            let ff_r2 = RIFLE_GRENADE_FF_RADIUS * RIFLE_GRENADE_FF_RADIUS;
            let ff_clear = !input.friendly_fire_enabled
                || input
                    .friendly_positions
                    .iter()
                    .all(|&ally| ally.distance_squared(rg_tgt.pos) > ff_r2);
            if ff_clear
                && let Some(aim_pt) =
                    solve_rifle_grenade_aim(base.origin, rg_tgt.pos, rg_tgt.velocity)
            {
                let rg_weapon = if input.team == BotTeam::Axis {
                    WP_GPG40 as u8
                } else {
                    WP_M7 as u8
                };
                return ClassAction::MoveAndUse {
                    target_pos: base.origin,
                    weapon_id: rg_weapon,
                    crouch: true,
                    prone: false,
                    attack: true,
                    activate: false,
                    aim_override: Some(aim_pt),
                    disable_rifle_nade: false,
                };
            }
        }

        ClassAction::None
    }
}
