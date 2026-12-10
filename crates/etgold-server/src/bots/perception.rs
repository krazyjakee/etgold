//! Sensory perception, line-of-sight & smoke occlusion, Covert Ops disguise detection,
//! `PW_INVULNERABLE` shield awareness, and explosive/flamethrower hazard avoidance.
//!
//! Pure Rust (Bevy-free) in native id Tech 3 right-handed Z-up Quake units (`glam::Vec3`).

use std::collections::HashMap;

use etgold_physics::{CollisionWorld, ENTITYNUM_NONE, MASK_OPAQUE, angle_vectors};
use glam::Vec3;

use super::locomotion::{BotDifficulty, BotMoveSkill};
use super::path::BotTeam;

/// Standing eye/trace height offset in W:ET (Quake units above entity origin, `+48`).
pub const EYE_HEIGHT_STANDING: f32 = 48.0;

/// Crouched eye/trace height offset in W:ET (Quake units above entity origin, `+24`).
pub const EYE_HEIGHT_CROUCHED: f32 = 24.0;

/// Prone eye/trace height offset in W:ET (Quake units above entity origin, `+16`).
pub const EYE_HEIGHT_PRONE: f32 = 16.0;

/// Standard unzoomed bot sight range (Quake units).
pub const DEFAULT_VIEW_RANGE: f32 = 2_400.0;

/// Extended sight range while zoomed with a scoped sniper rifle or binoculars (Quake units).
pub const ZOOMED_VIEW_RANGE: f32 = 5_200.0;

/// Standard unzoomed horizontal vision cone full-angle (degrees).
pub const DEFAULT_FOV_DEG: f32 = 110.0;

/// Narrowed horizontal vision cone full-angle while zoomed (degrees).
pub const ZOOMED_FOV_DEG: f32 = 34.0;

/// Short-term target memory duration (ms) after an enemy ducks behind cover or smoke.
pub const TARGET_MEMORY_MS: i32 = 4_500;

/// Maximum distance (Quake units) at which passive disguise inspection can spot a calm disguised
/// Covert Ops away from primary objectives.
pub const DISGUISE_MAX_DETECT_DIST: f32 = 1_100.0;

/// How long (ms) a bot remembers a blown Covert Ops disguise once spotted.
pub const BLOWN_DISGUISE_MEMORY_MS: i32 = 12_000;

/// Difficulty-scaled perception profile across all seven Omni-Bot tiers (`0..=6`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DifficultyPerceptionProfile {
    /// Unzoomed horizontal vision cone full-angle (degrees).
    pub fov_deg: f32,
    /// Unzoomed maximum visual sight range (Quake units).
    pub view_range: f32,
    /// Short-term target memory retention after losing line of sight (ms).
    pub target_memory_ms: i32,
    /// Passive Covert Ops disguise suspicion multiplier (`0.0..=1.0`).
    pub disguise_detect_scale: f32,
    /// Multiplier on auditory cue detection radius (gunfire, footsteps, explosions).
    pub hearing_scale: f32,
}

impl DifficultyPerceptionProfile {
    /// Return calibrated perception parameters for Omni-Bot difficulty tier `difficulty` (`0..=6`).
    #[must_use]
    pub const fn for_difficulty(difficulty: BotDifficulty) -> Self {
        match difficulty {
            BotDifficulty::Novice => Self {
                fov_deg: 82.0,
                view_range: 1_800.0,
                target_memory_ms: 2_000,
                disguise_detect_scale: 0.15,
                hearing_scale: 0.65,
            },
            BotDifficulty::Easy => Self {
                fov_deg: 92.0,
                view_range: 2_000.0,
                target_memory_ms: 2_800,
                disguise_detect_scale: 0.28,
                hearing_scale: 0.75,
            },
            BotDifficulty::Normal => Self {
                fov_deg: 102.0,
                view_range: 2_200.0,
                target_memory_ms: 3_600,
                disguise_detect_scale: 0.45,
                hearing_scale: 0.88,
            },
            BotDifficulty::Hard => Self {
                fov_deg: DEFAULT_FOV_DEG,
                view_range: DEFAULT_VIEW_RANGE,
                target_memory_ms: TARGET_MEMORY_MS,
                disguise_detect_scale: 0.62,
                hearing_scale: 1.0,
            },
            BotDifficulty::Expert => Self {
                fov_deg: 118.0,
                view_range: 2_650.0,
                target_memory_ms: 5_500,
                disguise_detect_scale: 0.78,
                hearing_scale: 1.08,
            },
            BotDifficulty::Master => Self {
                fov_deg: 126.0,
                view_range: 2_900.0,
                target_memory_ms: 6_500,
                disguise_detect_scale: 0.88,
                hearing_scale: 1.15,
            },
            BotDifficulty::Insane => Self {
                fov_deg: 135.0,
                view_range: 3_200.0,
                target_memory_ms: 7_500,
                disguise_detect_scale: 0.95,
                hearing_scale: 1.22,
            },
        }
    }
}

/// Posture of a player entity determining exact W:ET eye and aim offsets (`+48`/`+24`/`+16`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum BotPosture {
    #[default]
    Standing,
    Crouched,
    Prone,
}

impl BotPosture {
    /// Exact W:ET eye/trace height offset in Quake units above entity origin.
    #[inline]
    #[must_use]
    pub const fn eye_height(self) -> f32 {
        match self {
            Self::Standing => EYE_HEIGHT_STANDING,
            Self::Crouched => EYE_HEIGHT_CROUCHED,
            Self::Prone => EYE_HEIGHT_PRONE,
        }
    }

    /// Headshot aim height offset above entity origin.
    #[inline]
    #[must_use]
    pub const fn headshot_height(self) -> f32 {
        match self {
            Self::Standing => EYE_HEIGHT_STANDING,
            Self::Crouched => EYE_HEIGHT_CROUCHED,
            Self::Prone => EYE_HEIGHT_PRONE,
        }
    }

    /// Center-of-mass torso aim height offset above entity origin.
    #[inline]
    #[must_use]
    pub const fn torso_height(self) -> f32 {
        match self {
            Self::Standing => 30.0,
            Self::Crouched => 16.0,
            Self::Prone => 10.0,
        }
    }
}

/// Abstract line-of-sight query separating perception from concrete world collision backends.
pub trait LosChecker {
    /// Returns `true` if the segment `start -> end` is unobstructed by solid world geometry,
    /// terrain hills, or `gameplay_occluder` props.
    fn has_clear_los(&self, start: Vec3, end: Vec3) -> bool;
}

/// [`LosChecker`] backed directly by `etgold_physics::CollisionWorld` (`MASK_OPAQUE`).
pub struct CollisionWorldLos<'a> {
    world: &'a dyn CollisionWorld,
    pass_entity_num: i32,
}

impl<'a> CollisionWorldLos<'a> {
    /// Wrap a [`CollisionWorld`] for bot line-of-sight traces.
    #[must_use]
    pub fn new(world: &'a dyn CollisionWorld) -> Self {
        Self {
            world,
            pass_entity_num: ENTITYNUM_NONE,
        }
    }

    /// Wrap a [`CollisionWorld`] while ignoring `pass_entity_num` (the observing bot's entity).
    #[must_use]
    pub fn with_pass_entity(world: &'a dyn CollisionWorld, pass_entity_num: i32) -> Self {
        Self {
            world,
            pass_entity_num,
        }
    }
}

impl LosChecker for CollisionWorldLos<'_> {
    fn has_clear_los(&self, start: Vec3, end: Vec3) -> bool {
        if !start.is_finite() || !end.is_finite() {
            return false;
        }
        let trace = self.world.trace_world_and_entities(
            start,
            end,
            Vec3::ZERO,
            Vec3::ZERO,
            self.pass_entity_num,
            MASK_OPAQUE,
            false,
        );
        !trace.start_solid && trace.fraction >= 1.0 - 1e-3
    }
}

/// Active `WP_SMOKE_BOMB` occlusion sphere blocking bot vision rays.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SmokeCloud {
    pub center: Vec3,
    pub radius: f32,
}

/// Returns `true` if finite segment `a -> b` intersects or lies inside sphere `(center, radius)`.
#[must_use]
pub fn segment_intersects_sphere(a: Vec3, b: Vec3, center: Vec3, radius: f32) -> bool {
    if !a.is_finite()
        || !b.is_finite()
        || !center.is_finite()
        || !radius.is_finite()
        || radius <= 0.0
    {
        return false;
    }
    let ab = b - a;
    let ab_len_sq = ab.length_squared();
    let t = if ab_len_sq > 1e-6 {
        ((center - a).dot(ab) / ab_len_sq).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let closest = a + ab * t;
    closest.distance_squared(center) <= radius * radius
}

/// Returns `true` if `start -> end` is occluded by any active smoke cloud.
#[must_use]
pub fn blocked_by_smoke(start: Vec3, end: Vec3, smoke_clouds: &[SmokeCloud]) -> bool {
    smoke_clouds
        .iter()
        .any(|cloud| segment_intersects_sphere(start, end, cloud.center, cloud.radius))
}

/// Candidate entity (enemy player or vehicle) presented to a bot's perception pass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VisibleCandidate {
    /// Entity or client slot identifier.
    pub entity_id: i32,
    /// True combat team of the entity.
    pub team: BotTeam,
    /// World origin in id Tech 3 Z-up space.
    pub origin: Vec3,
    /// Linear velocity in Z-up Quake units/sec.
    pub velocity: Vec3,
    /// Current stance determining eye/aim height (`+48`/`+24`/`+16`).
    pub posture: BotPosture,
    /// `true` if this entity is a drivable vehicle rather than infantry.
    pub is_vehicle: bool,
    /// `true` if the entity is a Covert Ops disguised as our team.
    pub disguised_as_friendly: bool,
    /// `true` if the disguised player is firing, planting, or acting suspiciously.
    pub suspicious_action: bool,
    /// `true` if the entity is carrying a primary map objective (gold/docs/radar parts).
    pub carrying_objective: bool,
    /// `true` if the entity is inside a primary objective / capture point zone.
    pub near_primary_objective: bool,
    /// `true` if `PW_INVULNERABLE` spawn/revive shield is currently active.
    pub invulnerable: bool,
    /// `true` if the entity has already fired a shot since spawning (breaks spawn shield).
    pub fired_since_spawn: bool,
    /// Current health (`> 0` for alive targets).
    pub health: i32,
}

impl VisibleCandidate {
    /// Returns `true` while spawn/revive `PW_INVULNERABLE` protection is still active.
    #[inline]
    #[must_use]
    pub const fn is_shielded(&self) -> bool {
        self.invulnerable && !self.fired_since_spawn
    }

    /// World-space target center for line-of-sight traces.
    #[inline]
    #[must_use]
    pub fn sight_point(&self) -> Vec3 {
        let z_off = if self.is_vehicle {
            56.0
        } else {
            self.posture.eye_height()
        };
        self.origin + Vec3::new(0.0, 0.0, z_off)
    }
}

/// Non-visual sensory event heard or felt by a bot (gunfire, explosions, footsteps, damage).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SensoryEvent {
    /// Event timestamp in server milliseconds.
    pub server_time_ms: i32,
    /// Source entity/client ID, if known.
    pub source_id: Option<i32>,
    /// World origin of the sound or attacker.
    pub origin: Vec3,
    /// Sensory cue category.
    pub kind: SensoryEventKind,
}

/// Category of audio/damage sensory cue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SensoryEventKind {
    Gunfire,
    Explosion,
    Footstep,
    IncomingDamage,
}

impl SensoryEventKind {
    /// Maximum audible/awareness range (Quake units) for this sensory cue.
    #[inline]
    #[must_use]
    pub const fn hearing_range(self) -> f32 {
        match self {
            Self::Gunfire => 1_600.0,
            Self::Explosion => 2_400.0,
            Self::Footstep => 420.0,
            Self::IncomingDamage => 4_096.0,
        }
    }
}

/// Observer state for one perception update pass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PerceptionObserver {
    pub server_time_ms: i32,
    pub team: BotTeam,
    pub origin: Vec3,
    pub view_angles: Vec3,
    pub posture: BotPosture,
    pub zoomed: bool,
    pub difficulty: BotDifficulty,
    /// Total active players on the server (higher player counts reduce passive disguise spotting).
    pub total_players: usize,
}

impl PerceptionObserver {
    /// Observer eye position in Z-up world coordinates (`origin + eye_height`).
    #[inline]
    #[must_use]
    pub fn eye_pos(&self) -> Vec3 {
        self.origin + Vec3::new(0.0, 0.0, self.posture.eye_height())
    }

    /// Effective sight range (Quake units), scaled by difficulty and extended while zoomed.
    #[inline]
    #[must_use]
    pub const fn view_range(&self) -> f32 {
        if self.zoomed {
            ZOOMED_VIEW_RANGE
        } else {
            DifficultyPerceptionProfile::for_difficulty(self.difficulty).view_range
        }
    }

    /// Effective horizontal vision cone full-angle (degrees), scaled by difficulty when unzoomed.
    #[inline]
    #[must_use]
    pub const fn fov_deg(&self) -> f32 {
        if self.zoomed {
            ZOOMED_FOV_DEG
        } else {
            DifficultyPerceptionProfile::for_difficulty(self.difficulty).fov_deg
        }
    }

    /// Short-term target memory retention span (ms), scaled smoothly across difficulty `0..=6`.
    #[inline]
    #[must_use]
    pub const fn target_memory_ms(&self) -> i32 {
        DifficultyPerceptionProfile::for_difficulty(self.difficulty).target_memory_ms
    }

    /// Auditory cue radius multiplier scaled across difficulty `0..=6`.
    #[inline]
    #[must_use]
    pub const fn hearing_scale(&self) -> f32 {
        DifficultyPerceptionProfile::for_difficulty(self.difficulty).hearing_scale
    }
}

/// Tracked enemy target stored in a bot's perception memory.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PerceivedTarget {
    pub entity_id: i32,
    pub last_known_pos: Vec3,
    pub velocity: Vec3,
    pub posture: BotPosture,
    pub is_vehicle: bool,
    pub is_shielded: bool,
    pub currently_visible: bool,
    pub last_seen_ms: i32,
    pub first_seen_ms: i32,
    pub distance: f32,
    pub threat_score: f32,
}

/// Kind of explosive or area-denial hazard requiring bot evasion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HazardKind {
    LiveGrenade,
    AirstrikeMarker,
    ArmedDynamite,
    ArmedSatchel,
    TriggeredLandmine,
    EnemyFlamethrower,
}

impl HazardKind {
    /// Conservative danger radius (Quake units) that bots sprint outside of.
    #[inline]
    #[must_use]
    pub const fn default_radius(self) -> f32 {
        match self {
            Self::LiveGrenade => 256.0,
            Self::AirstrikeMarker => 420.0,
            Self::ArmedDynamite => 384.0,
            Self::ArmedSatchel => 320.0,
            Self::TriggeredLandmine => 220.0,
            Self::EnemyFlamethrower => 380.0,
        }
    }
}

/// Active world hazard observed near a bot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldHazard {
    pub kind: HazardKind,
    pub origin: Vec3,
    /// Effective danger radius (`<= 0.0` falls back to [`HazardKind::default_radius`]).
    pub radius: f32,
    /// Remaining fuse/detonation time in ms (`None` for continuous hazards like flamethrowers).
    pub fuse_remaining_ms: Option<u32>,
}

impl WorldHazard {
    #[inline]
    #[must_use]
    pub fn effective_radius(&self) -> f32 {
        if self.radius.is_finite() && self.radius > 0.0 {
            self.radius
        } else {
            self.kind.default_radius()
        }
    }
}

/// Computed evasion response when one or more hazards threaten a bot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HazardAvoidance {
    /// Unit horizontal/3D escape direction away from combined hazards.
    pub escape_dir: Vec3,
    /// Target safe point outside all overlapping hazard radii.
    pub safe_point: Vec3,
    /// `true` to hold `+sprint` while escaping.
    pub should_sprint: bool,
    /// `true` to crouch against imminent blast/shrapnel when still inside or near blast edge.
    pub should_crouch: bool,
}

/// Evaluate all active [`WorldHazard`]s near `bot_origin` and compute an escape sprint vector
/// outside blast radii (plus crouch when detonation is imminent).
#[must_use]
pub fn evaluate_hazard_avoidance(
    bot_origin: Vec3,
    hazards: &[WorldHazard],
) -> Option<HazardAvoidance> {
    evaluate_hazard_avoidance_with_skill(bot_origin, hazards, BotMoveSkill::Agile)
}

/// Evaluate all active [`WorldHazard`]s near `bot_origin` scaled by independent `move_skill`
/// (`0..=4`): higher move skill reacts earlier, sprints outside wider blast margins, and crouches
/// against imminent shrapnel; `BotMoveSkill::None` walks slowly without sprint evasion.
#[must_use]
pub fn evaluate_hazard_avoidance_with_skill(
    bot_origin: Vec3,
    hazards: &[WorldHazard],
    move_skill: BotMoveSkill,
) -> Option<HazardAvoidance> {
    if !bot_origin.is_finite() || hazards.is_empty() {
        return None;
    }

    let skill_profile = move_skill.profile();
    let scale = skill_profile.evasion_reaction_scale;
    let crouch_fuse_ms = (600.0 * scale).round().clamp(250.0, 900.0) as u32;

    let mut escape_accum = Vec3::ZERO;
    let mut max_push = 0.0_f32;
    let mut should_crouch = false;
    let mut threatened = false;

    for hazard in hazards {
        if !hazard.origin.is_finite() {
            continue;
        }
        let radius = hazard.effective_radius() * scale.clamp(0.75, 1.25);
        let diff = bot_origin - hazard.origin;
        let dist = diff.length();
        if dist >= radius {
            continue;
        }

        let dir = if dist > 1e-3 {
            Vec3::new(diff.x, diff.y, 0.0).normalize_or(Vec3::X)
        } else {
            Vec3::X
        };
        let urgency = (1.0 - dist / radius).clamp(0.1, 1.0);
        escape_accum += dir * urgency;
        let needed_clearance = (radius - dist) + 64.0 * scale;
        max_push = max_push.max(needed_clearance);

        if skill_profile.crouch_dodge_enabled
            && hazard
                .fuse_remaining_ms
                .is_some_and(|fuse| fuse <= crouch_fuse_ms && dist <= radius * 0.85)
        {
            should_crouch = true;
        }
        threatened = true;
    }

    if !threatened {
        return None;
    }
    let escape_dir = Vec3::new(escape_accum.x, escape_accum.y, 0.0).normalize_or(Vec3::X);
    let safe_point = bot_origin + escape_dir * max_push;

    Some(HazardAvoidance {
        escape_dir,
        safe_point,
        should_sprint: move_skill != BotMoveSkill::None,
        should_crouch,
    })
}

/// Compute Covert Ops disguise detection probability in `[0.0, 1.0]` (`goal_checkdisguise`).
///
/// Never omniscient across the map:
/// - Returns `1.0` automatically if the disguised enemy is near a primary objective, carrying an
///   objective, or performing an overt suspicious action (firing/planting).
/// - Otherwise scales smoothly by distance (`<= DISGUISE_MAX_DETECT_DIST`), `bot_difficulty`,
///   and active `total_players` (crowded servers reduce passive suspicion).
#[must_use]
pub fn disguise_detection_probability(
    distance: f32,
    difficulty: BotDifficulty,
    total_players: usize,
    suspicious_action: bool,
    carrying_objective: bool,
    near_primary_objective: bool,
) -> f32 {
    if !distance.is_finite() || distance < 0.0 {
        return 0.0;
    }
    if suspicious_action || carrying_objective || near_primary_objective {
        return 1.0;
    }
    if distance > DISGUISE_MAX_DETECT_DIST {
        return 0.0;
    }

    let dist_factor = (1.0 - distance / DISGUISE_MAX_DETECT_DIST).clamp(0.0, 1.0);
    let diff_scale = DifficultyPerceptionProfile::for_difficulty(difficulty).disguise_detect_scale;
    // Crowded large-scale matches make blending into a crowd more effective.
    let crowd_damp = (16.0 / (total_players.max(16) as f32))
        .sqrt()
        .clamp(0.35, 1.0);
    (dist_factor * dist_factor * diff_scale * crowd_damp).clamp(0.0, 1.0)
}

/// Per-bot sensory perception memory (visible targets, audio/damage alerts, and blown disguises).
#[derive(Debug, Clone, Default)]
pub struct BotPerception {
    targets: HashMap<i32, PerceivedTarget>,
    blown_disguises: HashMap<i32, i32>,
}

impl BotPerception {
    /// Create an empty perception state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clear all target memory, alerts, and disguise knowledge (on respawn or map change).
    pub fn reset(&mut self) {
        self.targets.clear();
        self.blown_disguises.clear();
    }

    /// Update target memory and visibility against `candidates`, `smoke_clouds`, `events`, and
    /// `los`, returning the highest-priority target (if any).
    ///
    /// `disguise_roll` is a deterministic caller-supplied uniform sample in `[0.0, 1.0)` used to
    /// test probabilistic Covert Ops disguise detection without global RNG state.
    pub fn update<L: LosChecker>(
        &mut self,
        observer: &PerceptionObserver,
        candidates: &[VisibleCandidate],
        smoke_clouds: &[SmokeCloud],
        events: &[SensoryEvent],
        los: &L,
        disguise_roll: f32,
    ) -> Option<PerceivedTarget> {
        let now = observer.server_time_ms;
        let eye = observer.eye_pos();
        let (fwd, _, _) = angle_vectors(observer.view_angles);
        let max_range = observer.view_range();
        let max_range_sq = max_range * max_range;
        let cos_half_fov = (observer.fov_deg() * 0.5).to_radians().cos();

        // Decay stale blown-disguise flags and mark existing targets not-currently-visible.
        self.blown_disguises.retain(|_, &mut expiry| now <= expiry);
        for target in self.targets.values_mut() {
            target.currently_visible = false;
        }

        // 1. Visual perception: cone of vision + smoke check + CollisionWorld LOS + disguise gate.
        for cand in candidates {
            if cand.health <= 0
                || cand.team == observer.team
                || cand.team == BotTeam::Spectator
                || !cand.origin.is_finite()
            {
                continue;
            }
            let target_pt = cand.sight_point();
            let to_target = target_pt - eye;
            let dist_sq = to_target.length_squared();
            if dist_sq > max_range_sq {
                continue;
            }
            let dist = dist_sq.sqrt();
            if dist > 32.0 {
                let dir = to_target / dist;
                if dir.dot(fwd) < cos_half_fov {
                    continue;
                }
            }
            if blocked_by_smoke(eye, target_pt, smoke_clouds) {
                continue;
            }
            if !los.has_clear_los(eye, target_pt) {
                continue;
            }

            // Covert Ops disguise fairness gate.
            if cand.disguised_as_friendly && !self.blown_disguises.contains_key(&cand.entity_id) {
                let prob = disguise_detection_probability(
                    dist,
                    observer.difficulty,
                    observer.total_players,
                    cand.suspicious_action,
                    cand.carrying_objective,
                    cand.near_primary_objective,
                );
                if prob <= 0.0 || disguise_roll >= prob {
                    continue;
                }
                self.blown_disguises
                    .insert(cand.entity_id, now.saturating_add(BLOWN_DISGUISE_MEMORY_MS));
            }

            let is_shielded = cand.is_shielded();
            let base_threat = (1.0 / (dist.max(64.0) / 256.0))
                * if cand.is_vehicle { 1.35 } else { 1.0 }
                * if cand.carrying_objective { 1.4 } else { 1.0 }
                * if is_shielded { 0.35 } else { 1.0 };

            let first_seen_ms = self
                .targets
                .get(&cand.entity_id)
                .map_or(now, |prev| prev.first_seen_ms);
            self.targets.insert(
                cand.entity_id,
                PerceivedTarget {
                    entity_id: cand.entity_id,
                    last_known_pos: cand.origin,
                    velocity: cand.velocity,
                    posture: cand.posture,
                    is_vehicle: cand.is_vehicle,
                    is_shielded,
                    currently_visible: true,
                    last_seen_ms: now,
                    first_seen_ms,
                    distance: dist,
                    threat_score: base_threat,
                },
            );
        }

        // 2. Audio & incoming-damage awareness (updates alert orientation & target memory).
        let hearing_scale = observer.hearing_scale();
        for ev in events {
            if !ev.origin.is_finite() {
                continue;
            }
            let dist = observer.origin.distance(ev.origin);
            let max_hearing = if ev.kind == SensoryEventKind::IncomingDamage {
                ev.kind.hearing_range()
            } else {
                ev.kind.hearing_range() * hearing_scale
            };
            if dist > max_hearing {
                continue;
            }
            if let Some(src_id) = ev.source_id {
                let entry = self
                    .targets
                    .entry(src_id)
                    .or_insert_with(|| PerceivedTarget {
                        entity_id: src_id,
                        last_known_pos: ev.origin,
                        velocity: Vec3::ZERO,
                        posture: BotPosture::Standing,
                        is_vehicle: false,
                        is_shielded: false,
                        currently_visible: false,
                        last_seen_ms: ev.server_time_ms,
                        first_seen_ms: ev.server_time_ms,
                        distance: dist,
                        threat_score: 0.4,
                    });
                if !entry.currently_visible {
                    entry.last_known_pos = ev.origin;
                    entry.last_seen_ms = entry.last_seen_ms.max(ev.server_time_ms);
                    entry.distance = dist;
                    if ev.kind == SensoryEventKind::IncomingDamage {
                        entry.threat_score = entry.threat_score.max(1.2);
                    }
                }
            }
        }

        // 3. Expire stale target memory entries according to difficulty memory span.
        let memory_ms = observer.target_memory_ms();
        self.targets.retain(|_, t| {
            t.currently_visible || now.saturating_sub(t.last_seen_ms) <= memory_ms
        });

        self.best_target()
    }

    /// Return the highest-threat tracked target (preferring currently visible targets).
    #[must_use]
    pub fn best_target(&self) -> Option<PerceivedTarget> {
        self.targets.values().copied().max_by(|a, b| {
            a.currently_visible
                .cmp(&b.currently_visible)
                .then_with(|| a.threat_score.total_cmp(&b.threat_score))
                .then_with(|| b.entity_id.cmp(&a.entity_id))
        })
    }

    /// Returns `true` if `entity_id`'s Covert Ops disguise has been blown to this bot.
    #[inline]
    #[must_use]
    pub fn is_disguise_blown(&self, entity_id: i32) -> bool {
        self.blown_disguises.contains_key(&entity_id)
    }

    /// Read-only view of all tracked targets in short-term memory.
    #[inline]
    #[must_use]
    pub fn targets(&self) -> &HashMap<i32, PerceivedTarget> {
        &self.targets
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct WallLos {
        wall_x: Option<f32>,
    }

    impl LosChecker for WallLos {
        fn has_clear_los(&self, start: Vec3, end: Vec3) -> bool {
            let Some(wx) = self.wall_x else {
                return true;
            };
            !((start.x < wx && end.x > wx) || (start.x > wx && end.x < wx))
        }
    }

    fn base_observer() -> PerceptionObserver {
        PerceptionObserver {
            server_time_ms: 1_000,
            team: BotTeam::Axis,
            origin: Vec3::ZERO,
            view_angles: Vec3::ZERO, // looking along +X
            posture: BotPosture::Standing,
            zoomed: false,
            difficulty: BotDifficulty::Hard,
            total_players: 16,
        }
    }

    fn enemy(id: i32, x: f32) -> VisibleCandidate {
        VisibleCandidate {
            entity_id: id,
            team: BotTeam::Allies,
            origin: Vec3::new(x, 0.0, 0.0),
            velocity: Vec3::ZERO,
            posture: BotPosture::Standing,
            is_vehicle: false,
            disguised_as_friendly: false,
            suspicious_action: false,
            carrying_objective: false,
            near_primary_objective: false,
            invulnerable: false,
            fired_since_spawn: false,
            health: 100,
        }
    }

    #[test]
    fn los_smoke_fov_zoom_and_et_posture_heights_are_enforced() {
        assert_eq!(BotPosture::Standing.eye_height(), 48.0);
        assert_eq!(BotPosture::Crouched.eye_height(), 24.0);
        assert_eq!(BotPosture::Prone.eye_height(), 16.0);

        let mut perc = BotPerception::new();
        let obs = base_observer();

        // Wall at x = 200 blocks enemy at x = 400.
        let blocked = perc.update(
            &obs,
            &[enemy(1, 400.0)],
            &[],
            &[],
            &WallLos {
                wall_x: Some(200.0),
            },
            0.5,
        );
        assert!(blocked.is_none());

        // Smoke bomb centered between bot and enemy occludes sight.
        let smoke = [SmokeCloud {
            center: Vec3::new(200.0, 0.0, 48.0),
            radius: 120.0,
        }];
        let smoked = perc.update(
            &obs,
            &[enemy(1, 400.0)],
            &smoke,
            &[],
            &WallLos { wall_x: None },
            0.5,
        );
        assert!(smoked.is_none());

        // Clear LOS acquires enemy; zooming extends sight range past DEFAULT_VIEW_RANGE.
        let far_enemy = enemy(2, 3_600.0);
        assert!(
            perc.update(&obs, &[far_enemy], &[], &[], &WallLos { wall_x: None }, 0.5)
                .is_none()
        );
        let zoomed_obs = PerceptionObserver {
            zoomed: true,
            ..obs
        };
        let seen_zoomed = perc
            .update(
                &zoomed_obs,
                &[far_enemy],
                &[],
                &[],
                &WallLos { wall_x: None },
                0.5,
            )
            .expect("zoomed sniper should spot distant target");
        assert_eq!(seen_zoomed.entity_id, 2);
    }

    #[test]
    fn disguised_covert_ops_and_spawn_shield_and_short_term_memory() {
        let mut perc = BotPerception::new();
        let obs = base_observer();
        let clear = WallLos { wall_x: None };

        // Far calm disguised Covert Ops beyond DISGUISE_MAX_DETECT_DIST is never omnisciently seen.
        let mut covert = enemy(7, 1_400.0);
        covert.disguised_as_friendly = true;
        assert!(
            perc.update(&obs, &[covert], &[], &[], &clear, 0.0)
                .is_none()
        );

        // Disguised Covert Ops near primary objective is automatically detected.
        covert.near_primary_objective = true;
        let spotted = perc
            .update(&obs, &[covert], &[], &[], &clear, 0.99)
            .expect("disguised enemy at objective must be detected");
        assert_eq!(spotted.entity_id, 7);
        assert!(perc.is_disguise_blown(7));

        // Enemy ducking behind cover stays in short-term memory, then decays past TARGET_MEMORY_MS.
        let later_obs = PerceptionObserver {
            server_time_ms: obs.server_time_ms + 2_000,
            ..obs
        };
        let remembered = perc
            .update(&later_obs, &[], &[], &[], &clear, 0.5)
            .expect("target should stay in short-term memory");
        assert!(!remembered.currently_visible);

        let expired_obs = PerceptionObserver {
            server_time_ms: obs.server_time_ms + TARGET_MEMORY_MS + 100,
            ..obs
        };
        assert!(
            perc.update(&expired_obs, &[], &[], &[], &clear, 0.5)
                .is_none()
        );

        // Spawn/revive shield (`PW_INVULNERABLE`) is flagged until first shot.
        let mut shielded = enemy(9, 300.0);
        shielded.invulnerable = true;
        let seen = perc
            .update(&obs, &[shielded], &[], &[], &clear, 0.5)
            .expect("shielded target tracked");
        assert!(seen.is_shielded);
        shielded.fired_since_spawn = true;
        let unshielded = perc
            .update(&obs, &[shielded], &[], &[], &clear, 0.5)
            .expect("fired target no longer shielded");
        assert!(!unshielded.is_shielded);
    }

    #[test]
    fn hazard_avoidance_computes_sprint_escape_and_imminent_crouch() {
        let hazards = [
            WorldHazard {
                kind: HazardKind::LiveGrenade,
                origin: Vec3::new(64.0, 0.0, 0.0),
                radius: 256.0,
                fuse_remaining_ms: Some(400),
            },
            WorldHazard {
                kind: HazardKind::AirstrikeMarker,
                origin: Vec3::new(120.0, 40.0, 0.0),
                radius: 420.0,
                fuse_remaining_ms: Some(2_500),
            },
        ];
        let avoid = evaluate_hazard_avoidance(Vec3::ZERO, &hazards).expect("must evade grenade");
        assert!(avoid.should_sprint);
        assert!(avoid.should_crouch, "imminent grenade fuse triggers crouch");
        assert!(
            avoid.escape_dir.x < -0.5,
            "escape vector points away from +X grenade"
        );
        assert!(avoid.safe_point.distance(hazards[0].origin) > hazards[0].radius);

        // Far outside all hazard radii -> no evasion needed.
        assert!(evaluate_hazard_avoidance(Vec3::new(-2000.0, 0.0, 0.0), &hazards).is_none());
    }

    #[test]
    fn difficulty_0_to_6_scales_fov_view_range_memory_span_and_disguise_detection() {
        let profiles: Vec<DifficultyPerceptionProfile> = BotDifficulty::ALL
            .iter()
            .map(|&d| DifficultyPerceptionProfile::for_difficulty(d))
            .collect();
        for pair in profiles.windows(2) {
            assert!(pair[1].fov_deg > pair[0].fov_deg);
            assert!(pair[1].view_range > pair[0].view_range);
            assert!(pair[1].target_memory_ms > pair[0].target_memory_ms);
            assert!(pair[1].disguise_detect_scale > pair[0].disguise_detect_scale);
            assert!(pair[1].hearing_scale > pair[0].hearing_scale);
        }

        let clear = WallLos { wall_x: None };
        // Target at ~55 degrees off forward (+X): outside Novice FOV (82 deg -> half 41 deg),
        // inside Insane FOV (135 deg -> half 67.5 deg).
        let flanker = VisibleCandidate {
            origin: Vec3::new(300.0, 430.0, 0.0),
            ..enemy(11, 0.0)
        };
        let novice_obs = PerceptionObserver {
            difficulty: BotDifficulty::Novice,
            ..base_observer()
        };
        let insane_obs = PerceptionObserver {
            difficulty: BotDifficulty::Insane,
            ..base_observer()
        };
        let mut novice_perc = BotPerception::new();
        let mut insane_perc = BotPerception::new();
        assert!(
            novice_perc
                .update(&novice_obs, &[flanker], &[], &[], &clear, 0.5)
                .is_none()
        );
        assert!(
            insane_perc
                .update(&insane_obs, &[flanker], &[], &[], &clear, 0.5)
                .is_some()
        );

        // Target memory expires earlier on Novice (2000ms) than on Insane (7500ms).
        let straight = enemy(12, 400.0);
        assert!(
            novice_perc
                .update(&novice_obs, &[straight], &[], &[], &clear, 0.5)
                .is_some()
        );
        assert!(
            insane_perc
                .update(&insane_obs, &[straight], &[], &[], &clear, 0.5)
                .is_some()
        );
        let at_3500ms = novice_obs.server_time_ms + 3_500;
        assert!(
            novice_perc
                .update(
                    &PerceptionObserver {
                        server_time_ms: at_3500ms,
                        ..novice_obs
                    },
                    &[],
                    &[],
                    &[],
                    &clear,
                    0.5,
                )
                .is_none()
        );
        assert!(
            insane_perc
                .update(
                    &PerceptionObserver {
                        server_time_ms: at_3500ms,
                        ..insane_obs
                    },
                    &[],
                    &[],
                    &[],
                    &clear,
                    0.5,
                )
                .is_some()
        );

        // Moveskill 0 disables sprint/crouch hazard evasion while moveskill 4 sprints & crouches.
        let grenade = [WorldHazard {
            kind: HazardKind::LiveGrenade,
            origin: Vec3::new(64.0, 0.0, 0.0),
            radius: 256.0,
            fuse_remaining_ms: Some(450),
        }];
        let ms0 = evaluate_hazard_avoidance_with_skill(Vec3::ZERO, &grenade, BotMoveSkill::None)
            .expect("still computes walk-out direction");
        let ms4 =
            evaluate_hazard_avoidance_with_skill(Vec3::ZERO, &grenade, BotMoveSkill::Evasive)
                .expect("evasive bot sprints and crouches");
        assert!(!ms0.should_sprint && !ms0.should_crouch);
        assert!(ms4.should_sprint && ms4.should_crouch);
        assert!(ms4.safe_point.length() > ms0.safe_point.length());
    }
}
