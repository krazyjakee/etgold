//! Cosmetic ragdoll for wounded bodies thrown through the air (an explosion's knockback on a
//! player who is down but still revivable, or a body that falls a long way).
//!
//! The server keeps simulating the body (`PM_DEAD` `bg_pmove`) and networks its origin, so the
//! ragdoll never moves the body itself: its root bone stays pinned to the networked origin and
//! only the rest of the skeleton flops around it, colliding with the world. Hitboxes, revives and
//! gibbing therefore stay exactly where the server has them. Once the body is on the ground again
//! the limbs settle for a moment, then the pose blends back into the animation, which is held at
//! the lying-down end of the death clip (or restarted at the lying start of the wounded loop) so
//! the body sits up and calls for a medic on the usual timeline.
//!
//! Pure client-side presentation behind `cg_ragdoll`; nothing here feeds prediction or the
//! network. The solver is a small position-based dynamics (PBD) particle system built from the
//! `.mdx` bone hierarchy, so it works for any character skeleton:
//! - bones at least [`MIN_SEGMENT`] units from their parent become particles; shorter bones
//!   (clavicles, fingers) ride rigidly on their nearest particle ancestor;
//! - the trunk (every particle whose subtree holds two or more limb ends, plus the shoulder and
//!   hip roots hanging off it) is shape-matched as one rigid body;
//! - limbs are distance-constrained chains with cone limits relative to the segment above;
//! - every bone's rotation is its launch rotation carried by the rotation of its segment.

use bevy::prelude::ResMut;
use etgold_cvar::CvarFlags;
use etgold_models::{CharacterAnimations, LerpFrame, LerpPart, MdxBoneInfo};
use etgold_physics::{CONTENTS_SOLID, ClipMap};
use glam::{Mat3, Mat4, Quat, Vec3};

use crate::hardware_profile::HardwareTier;
use crate::ui::CvarStore;

/// `cg_ragdoll`: `1` = wounded bodies thrown through the air ragdoll until they land.
pub const RAGDOLL_CVAR: &str = "cg_ragdoll";

/// `g_gravity` default (units/s²).
const GRAVITY: f32 = 800.0;
/// Speed (units/s) an airborne wounded body needs before it ragdolls.
const LAUNCH_SPEED: f32 = 250.0;
/// Bones closer than this (units) to their parent ride rigidly on it instead of simulating.
const MIN_SEGMENT: f32 = 4.0;
/// Limb segments shorter than this (head, toes) get the tight [`CONE_SHORT`] limit.
const SHORT_SEGMENT: f32 = 8.0;
/// Cone limit (radians) of a short end segment (neck to head, foot to toe).
const CONE_SHORT: f32 = 0.79;
/// Cone limit (radians) of a limb's first segment against the trunk (shoulder, hip).
const CONE_ROOT: f32 = 1.48;
/// Cone limit (radians) of a further limb segment against the one above (elbow, knee).
const CONE_LIMB: f32 = 1.22;
/// Half extent (units) of the box each particle sweeps through the world.
const PARTICLE_RADIUS: f32 = 3.0;
/// Gap (units) kept between a particle and the surface it hit.
const CONTACT_SKIN: f32 = 0.125;
/// Fraction of tangential velocity lost per substep in contact with the world.
const CONTACT_FRICTION: f32 = 0.35;
/// Target substep length (seconds).
const SUBSTEP_SECS: f32 = 1.0 / 120.0;
/// Most substeps per frame for near-field airborne ragdolls (#94, #123).
const MAX_SUBSTEPS: usize = 2;
/// Longest frame (seconds) simulated in one go (`1/30 s`); slower frames run in slow motion.
const MAX_FRAME_SECS: f32 = 1.0 / 30.0;
/// Constraint iterations per substep at full detail.
const ITERATIONS: usize = 4;
/// Constraint iterations per substep for distant / settling ragdolls.
const COARSE_ITERATIONS: usize = 2;
/// Minimum elapsed time (ms) between simulation + re-skin ticks for distant / settling ragdolls
/// (~30 Hz, aligned so 60 Hz steps cleanly every other frame).
const COARSE_STEP_INTERVAL_MS: f32 = 32.0;
/// Camera distance (Quake units) within which an airborne ragdoll simulates at full detail.
pub const RAGDOLL_FULL_DETAIL_DIST: f32 = 768.0;
/// Exponential air drag (1/s).
const AIR_DRAG: f32 = 0.6;
/// Fastest a particle may move (units/s); keeps a bad frame from exploding the solver.
const MAX_PARTICLE_SPEED: f32 = 4000.0;
/// Share of the body's velocity the limbs start with, so they trail behind the root.
const LIMB_LAG: f32 = 0.55;
/// Tumble rate (rad/s) at [`SPIN_REF_SPEED`]: the body pitches over along the throw.
const SPIN_RATE: f32 = 6.0;
/// Launch speed (units/s) giving the full [`SPIN_RATE`].
const SPIN_REF_SPEED: f32 = 500.0;
/// Largest random roll (rad/s) about the throw direction.
const ROLL_RATE: f32 = 2.5;
/// Below this speed (units/s) for [`SLOW_LAND_MS`] the body counts as landed even without a
/// ground entity (wedged on a ledge, stuck in a corner).
const SLOW_SPEED: f32 = 40.0;
/// See [`SLOW_SPEED`].
const SLOW_LAND_MS: f32 = 300.0;
/// Longest flight (ms) before handing back to the animation regardless.
const MAX_FLIGHT_MS: f32 = 4000.0;
/// Time (ms) the limbs keep simulating on the ground before blending back.
const SETTLE_MS: f32 = 300.0;
/// Blend (ms) from the ragdoll pose back into the animation.
const BLEND_MS: f32 = 450.0;
/// A rig not updated for this long (ms; culled, paused demo seek, map change) drops its ragdoll.
const MAX_FRAME_GAP_MS: i32 = 250;
/// An origin jump (units) larger than this in one frame is a teleport / respawn.
const TELEPORT_DIST: f32 = 256.0;
/// Skeletons with more bones than this are not ragdolled.
const MAX_BONES: usize = 256;
/// Skeletons with fewer particles than this are not ragdolled.
const MIN_PARTICLES: usize = 4;

/// `Startup`: registers [`RAGDOLL_CVAR`] (an imported config's value is kept).
pub fn register_ragdoll_cvars_system(cvars: Option<ResMut<CvarStore>>) {
    if let Some(mut cvars) = cvars {
        let _ = cvars.0.register(RAGDOLL_CVAR, "1", CvarFlags::ARCHIVE);
    }
}

/// Simulation and collision detail level for an active ragdoll (#94, #123).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RagdollQuality {
    /// Near-field airborne ragdoll: up to [`MAX_SUBSTEPS`] substeps, swept box traces with slide,
    /// and per-frame skinning.
    #[default]
    Full,
    /// Distant or settling ragdoll: 1 substep, point traces without slide, and ~30 Hz simulation /
    /// re-skin cadence.
    Coarse,
}

/// Maximum concurrent active ragdolls calibrated per [`HardwareTier`] (#94, #123).
#[must_use]
pub const fn max_active_ragdolls_for_tier(tier: HardwareTier) -> usize {
    match tier {
        HardwareTier::High => 6,
        HardwareTier::Mid => 3,
        HardwareTier::Low => 1,
        HardwareTier::Software => 0,
    }
}

/// Maximum camera distance (Quake units) at which ragdolls may spawn or stay active (#94, #123).
#[must_use]
pub const fn ragdoll_max_distance_for_tier(tier: HardwareTier) -> f32 {
    match tier {
        HardwareTier::High => 2048.0,
        HardwareTier::Mid => 1536.0,
        HardwareTier::Low => 1024.0,
        HardwareTier::Software => 0.0,
    }
}

/// Choose [`RagdollQuality`] from camera distance (`distance_qu`). Non-finite or negative
/// distances degrade safely to [`RagdollQuality::Coarse`].
#[must_use]
pub fn ragdoll_quality_for_distance(distance_qu: f32) -> RagdollQuality {
    if distance_qu.is_finite() && (0.0..=RAGDOLL_FULL_DETAIL_DIST).contains(&distance_qu) {
        RagdollQuality::Full
    } else {
        RagdollQuality::Coarse
    }
}

/// Select up to `max_count` nearest visible ragdoll candidates `(id, distance_sq)` within
/// `max_dist` (Quake units), writing winners into `out_selected` without steady-frame allocations.
pub fn select_ragdoll_budget<T: Copy + Ord>(
    candidates: &mut Vec<(T, f32)>,
    max_dist: f32,
    max_count: usize,
    out_selected: &mut Vec<T>,
) {
    out_selected.clear();
    if max_count == 0 || !max_dist.is_finite() || max_dist <= 0.0 {
        return;
    }
    let max_dist_sq = max_dist * max_dist;
    candidates.retain(|&(_, d2)| d2.is_finite() && d2 <= max_dist_sq);
    candidates.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    out_selected.extend(candidates.iter().take(max_count).map(|&(id, _)| id));
}

/// Per-frame inputs deciding whether a body ragdolls.
#[derive(Debug, Clone, Copy)]
pub struct RagdollFrame {
    /// `cg_ragdoll` on and the body eligible (within tier cap/distance/frustum, not a corpse).
    pub enabled: bool,
    /// `EF_DEAD` (wounded or dead).
    pub dead: bool,
    /// `groundEntityNum != ENTITYNUM_NONE`; `None` when unknown.
    pub on_ground: Option<bool>,
    /// Networked velocity (units/s, ET Z-up).
    pub velocity: Vec3,
    /// Body origin this frame (ET Z-up).
    pub origin: Vec3,
    /// `cg.time` (ms).
    pub now_ms: i32,
    /// `cg.frametime` (ms).
    pub frametime_ms: f32,
    /// Distance-scaled simulation/skinning quality for this frame.
    pub quality: RagdollQuality,
}

/// What the caller has to do with the body's animation this frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RagdollPlan {
    /// The ragdoll is handing back: restart the lerp frames with [`hand_back`].
    pub hand_back: bool,
}

/// Everything [`RagdollSlot::apply`] needs to drive the bone matrices.
pub struct RagdollPose<'a> {
    /// The skeleton's bone hierarchy.
    pub bones: &'a [MdxBoneInfo],
    /// Body origin (ET Z-up).
    pub origin: Vec3,
    /// Body orientation (`AnglesToAxis(legsAngles)`), model space to world.
    pub axis: Mat3,
    /// `cg.frametime` (ms).
    pub frametime_ms: f32,
    /// Varies the launch tumble per body.
    pub seed: u32,
    /// World collision; `None` simulates without it.
    pub clip: Option<&'a ClipMap>,
    /// Distance-scaled simulation/collision quality for this step.
    pub quality: RagdollQuality,
}

/// Ragdoll state of one character (inside its `CharacterAnimState`).
#[derive(Debug, Clone)]
pub struct RagdollSlot {
    active: Option<Box<Ragdoll>>,
    /// Cleared on launch; set again once the body is on the ground (or alive), so a body that
    /// keeps falling after a ragdoll handed back does not launch a second one mid-air.
    armed: bool,
    /// Launch `(velocity, cg.time)` decided by [`Self::begin_frame`], consumed by
    /// [`Self::apply`].
    launch: Option<(Vec3, i32)>,
}

impl Default for RagdollSlot {
    fn default() -> Self {
        Self {
            active: None,
            armed: true,
            launch: None,
        }
    }
}

impl RagdollSlot {
    /// Whether the ragdoll currently owns the character's pose (either simulating or launching).
    #[must_use]
    pub fn owns_pose(&self) -> bool {
        self.active.is_some() || self.launch.is_some()
    }

    /// Whether the ragdoll requires a pose evaluation and CPU skinning pass on this frame.
    ///
    /// Returns `false` for distant or settling ragdolls between ~30 Hz ticks so they do not force
    /// full GPU mesh re-uploads on every high-FPS render frame (#94, #123).
    #[must_use]
    pub fn needs_reskin(&self) -> bool {
        self.launch.is_some() || self.active.as_deref().is_some_and(|rd| rd.step_due)
    }

    /// Whether this body is currently ragdolling or eligible to launch a ragdoll this frame (used
    /// by the distance-prioritized concurrent ragdoll budget selector).
    #[must_use]
    pub fn eligible_for_budget(&self, dead: bool, on_ground: Option<bool>, velocity: Vec3) -> bool {
        if !dead {
            return false;
        }
        self.active.is_some()
            || (self.armed
                && on_ground == Some(false)
                && velocity.is_finite()
                && velocity.length_squared() >= LAUNCH_SPEED * LAUNCH_SPEED)
    }

    /// Drops any ragdoll; the animation takes over immediately.
    pub fn cancel(&mut self) {
        self.active = None;
        self.launch = None;
    }

    /// Advances launch / landing / hand-back decisions; call before the lerp frames run.
    pub fn begin_frame(&mut self, f: &RagdollFrame) -> RagdollPlan {
        let mut plan = RagdollPlan::default();
        self.launch = None;
        if !f.dead || f.on_ground == Some(true) {
            self.armed = true;
        }
        if let Some(rd) = self.active.as_deref_mut() {
            let gap = f.now_ms.wrapping_sub(rd.last_ms);
            let teleported =
                !f.origin.is_finite() || f.origin.distance(rd.last_origin) > TELEPORT_DIST;
            if !f.enabled || !f.dead || !(0..=MAX_FRAME_GAP_MS).contains(&gap) || teleported {
                self.active = None;
                return plan;
            }
            rd.last_ms = f.now_ms;
            rd.last_origin = f.origin;
            let dt = sanitize_ms(f.frametime_ms);
            rd.phase_ms += dt;
            rd.pending_ms = (rd.pending_ms + dt).min(MAX_FRAME_SECS * 1000.0);
            match rd.phase {
                Phase::Flight => {
                    if f.velocity.length_squared() < SLOW_SPEED * SLOW_SPEED {
                        rd.slow_ms += dt;
                    } else {
                        rd.slow_ms = 0.0;
                    }
                    if f.on_ground == Some(true)
                        || rd.phase_ms >= MAX_FLIGHT_MS
                        || rd.slow_ms >= SLOW_LAND_MS
                    {
                        rd.phase = Phase::Settle;
                        rd.phase_ms = 0.0;
                    }
                }
                Phase::Settle => {
                    if rd.phase_ms >= SETTLE_MS {
                        rd.phase = Phase::Blend;
                        rd.phase_ms = 0.0;
                        plan.hand_back = true;
                    }
                }
                Phase::Blend => {
                    if rd.phase_ms >= BLEND_MS {
                        self.active = None;
                        return plan;
                    }
                }
            }
            let coarse = f.quality == RagdollQuality::Coarse || rd.phase != Phase::Flight;
            rd.step_due = !coarse
                || !rd.has_posed
                || plan.hand_back
                || rd.pending_ms >= COARSE_STEP_INTERVAL_MS;
            return plan;
        }
        if f.enabled
            && f.dead
            && self.armed
            && f.on_ground == Some(false)
            && f.origin.is_finite()
            && f.velocity.is_finite()
            && f.velocity.length_squared() >= LAUNCH_SPEED * LAUNCH_SPEED
        {
            self.launch = Some((f.velocity, f.now_ms));
        }
        plan
    }

    /// The animation number to feed `part`'s lerp frame instead of the networked `server` one.
    ///
    /// While the body is in the air (and settling) a non-looping clip (the death fall) is played
    /// through to its last, lying-down frame and held there even after the server moves on to
    /// the looping wounded clip, so the sit-up does not start before the body has landed.
    pub fn anim_input(&mut self, anims: &CharacterAnimations, part: LerpPart, server: i32) -> i32 {
        let Some(rd) = self.active.as_deref_mut() else {
            return server;
        };
        if rd.phase == Phase::Blend {
            return server;
        }
        let slot = usize::from(part == LerpPart::Torso);
        if anims.get(server).is_some_and(|a| a.calc_loop_frames() == 0) {
            rd.held[slot] = Some(server);
            server
        } else {
            rd.held[slot].unwrap_or(server)
        }
    }

    /// Drives `matrices` (the animated model-space pose, already evaluated) for this frame.
    /// Returns whether the ragdoll still owns the pose afterwards.
    pub fn apply(&mut self, ctx: &RagdollPose<'_>, matrices: &mut [Mat4]) -> bool {
        if let Some((velocity, now_ms)) = self.launch.take() {
            // The launch frame shows the animated pose unchanged; the flight starts from it.
            self.active = Ragdoll::launch(ctx, matrices, velocity, now_ms).map(Box::new);
            if self.active.is_some() {
                self.armed = false;
            }
            return self.active.is_some();
        }
        let Some(rd) = self.active.as_deref_mut() else {
            return false;
        };
        if rd.links.len() != matrices.len() {
            self.active = None;
            return false;
        }
        match rd.phase {
            Phase::Flight | Phase::Settle => {
                if rd.step_due {
                    let step_ms = if rd.pending_ms > 0.0 {
                        rd.pending_ms
                    } else {
                        ctx.frametime_ms
                    };
                    rd.pending_ms = 0.0;
                    rd.step_due = false;
                    rd.has_posed = true;
                    let step_quality = if rd.phase == Phase::Settle {
                        RagdollQuality::Coarse
                    } else {
                        ctx.quality
                    };
                    if !rd.step(ctx, step_ms, step_quality) {
                        self.active = None;
                        return false;
                    }
                }
                rd.write_pose(ctx.origin, ctx.axis, matrices);
                true
            }
            Phase::Blend => {
                rd.pending_ms = 0.0;
                rd.step_due = false;
                rd.has_posed = true;
                if rd.frozen.len() != matrices.len() {
                    let mut frozen = vec![Mat4::IDENTITY; matrices.len()];
                    rd.write_pose(ctx.origin, ctx.axis, &mut frozen);
                    rd.frozen = frozen;
                }
                let t = (rd.phase_ms / BLEND_MS).clamp(0.0, 1.0);
                if t >= 1.0 {
                    self.active = None;
                    return false;
                }
                blend_poses(&rd.frozen, matrices, t * t * (3.0 - 2.0 * t));
                true
            }
        }
    }
}

/// Restarts `lerp` on the networked animation `server` as the ragdoll hands back: a
/// non-looping clip (the death fall) jumps straight to its last, lying-down frame; a looping one
/// (the wounded idle) starts over from its first frame, which is also lying down.
pub fn hand_back(
    lerp: &mut LerpFrame,
    anims: &CharacterAnimations,
    server: i32,
    part: LerpPart,
    now_ms: i32,
) {
    let Some(anim) = anims.get(server) else {
        return;
    };
    let looping = anim.calc_loop_frames() != 0;
    lerp.clear(anims, server, part, now_ms);
    if !looping {
        lerp.hold_last_frame(anims, now_ms);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// In the air: limbs simulate around the pinned root.
    Flight,
    /// Landed: limbs keep simulating so they come to rest on the floor.
    Settle,
    /// Blending the frozen ragdoll pose back into the animation.
    Blend,
}

#[derive(Debug, Clone)]
struct Particle {
    /// Particle of the nearest particle ancestor bone.
    parent: Option<usize>,
    /// The single particle child of a limb particle (its outgoing segment).
    child: Option<usize>,
    /// Distance to `parent` at launch.
    rest_len: f32,
    /// Unit direction from `parent` at launch (world).
    launch_dir: Vec3,
    /// Cone limit (radians) of the segment from `parent` against the segment above it.
    cone: f32,
    /// Root bone: follows the networked origin.
    pinned: bool,
    /// Its subtree holds two or more limb ends: rotates with the trunk.
    trunk_bone: bool,
    /// Part of the rigid trunk shape (trunk bones plus the limb roots hanging off them).
    trunk_member: bool,
    /// Model-space position at launch (pinned particles keep it relative to the origin).
    pin_model: Vec3,
    pos: Vec3,
    vel: Vec3,
}

#[derive(Debug, Clone, Copy)]
struct BoneLink {
    /// The bone's own particle, or its nearest particle ancestor's.
    anchor: usize,
    /// Launch offset from the anchor particle (world; zero for the particle's own bone).
    offset: Vec3,
    /// Launch rotation (world).
    rot0: Mat3,
}

#[derive(Debug, Clone)]
struct Ragdoll {
    particles: Vec<Particle>,
    links: Vec<BoneLink>,
    /// Particle indices of the rigid trunk.
    trunk: Vec<usize>,
    /// Launch offsets of [`Self::trunk`] from their centroid (world).
    trunk_rest: Vec<Vec3>,
    /// Rotation of the trunk since launch.
    trunk_rot: Quat,
    /// Per particle: rotation since launch of the segment ending at it.
    seg_rot: Vec<Quat>,
    /// Scratch: particle positions at the start of a substep.
    start: Vec<Vec3>,
    /// Scratch: contact normal per particle this substep.
    contacts: Vec<Option<Vec3>>,
    /// Scratch: pinned particle lerp targets `(particle_idx, from, to)` reused across steps.
    pin_targets: Vec<(usize, Vec3, Vec3)>,
    phase: Phase,
    phase_ms: f32,
    slow_ms: f32,
    /// Accumulated frametime (ms) waiting for the next coarse simulation tick.
    pending_ms: f32,
    /// Whether the ragdoll should step and re-skin on the current frame.
    step_due: bool,
    /// Whether the ragdoll has produced at least one skinned pose since launch.
    has_posed: bool,
    /// Ragdoll pose captured when the blend back starts.
    frozen: Vec<Mat4>,
    /// Non-looping (legs, torso) animation being held until hand-back.
    held: [Option<i32>; 2],
    last_ms: i32,
    last_origin: Vec3,
}

impl Ragdoll {
    /// Builds the particle system from the animated pose `pose` and launches it at `velocity`.
    fn launch(ctx: &RagdollPose<'_>, pose: &[Mat4], velocity: Vec3, now_ms: i32) -> Option<Self> {
        let bones = ctx.bones;
        let n = bones.len();
        if n == 0 || n > MAX_BONES || pose.len() != n || !ctx.origin.is_finite() {
            return None;
        }
        let parent_of = |b: usize| -> Option<usize> {
            usize::try_from(bones[b].parent)
                .ok()
                .filter(|&p| p < n && p != b)
        };
        // Parents before children (depth order; the parser rejects cycles, the bound guards it).
        let mut depth = vec![0usize; n];
        for (b, d) in depth.iter_mut().enumerate() {
            let mut cur = parent_of(b);
            while let Some(p) = cur {
                *d += 1;
                if *d > n {
                    return None;
                }
                cur = parent_of(p);
            }
        }
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(|&b| depth[b]);

        let p0: Vec<Vec3> = pose
            .iter()
            .map(|m| ctx.origin + ctx.axis * m.w_axis.truncate())
            .collect();
        if !p0.iter().all(|p| p.is_finite()) {
            return None;
        }

        let mut anchor = vec![usize::MAX; n];
        let mut particles: Vec<Particle> = Vec::new();
        for &b in &order {
            let parent = parent_of(b);
            let is_particle = parent.is_none_or(|p| p0[b].distance(p0[p]) >= MIN_SEGMENT);
            if !is_particle {
                let rides_on = parent.map_or(usize::MAX, |p| anchor[p]);
                anchor[b] = rides_on;
                continue;
            }
            let parent_particle = parent.map(|p| anchor[p]).filter(|&a| a != usize::MAX);
            let (rest_len, launch_dir) = parent_particle.map_or((0.0, Vec3::Z), |q| {
                let d = p0[b] - particles[q].pos;
                (d.length(), d.normalize_or(Vec3::Z))
            });
            anchor[b] = particles.len();
            particles.push(Particle {
                parent: parent_particle,
                child: None,
                rest_len,
                launch_dir,
                cone: std::f32::consts::PI,
                pinned: parent_particle.is_none(),
                trunk_bone: false,
                trunk_member: false,
                pin_model: pose[b].w_axis.truncate(),
                pos: p0[b],
                vel: Vec3::ZERO,
            });
        }
        let m = particles.len();
        if m < MIN_PARTICLES || anchor.contains(&usize::MAX) {
            return None;
        }

        // Limb ends in each subtree (children always come after their parent).
        let mut leaves = vec![0u32; m];
        let mut child_count = vec![0u32; m];
        let mut last_child = vec![None; m];
        for i in (0..m).rev() {
            if leaves[i] == 0 {
                leaves[i] = 1;
            }
            if let Some(q) = particles[i].parent {
                leaves[q] += leaves[i];
                child_count[q] += 1;
                last_child[q] = Some(i);
            }
        }
        for i in 0..m {
            let trunk_bone = leaves[i] >= 2;
            let parent_trunk = particles[i].parent.is_some_and(|q| particles[q].trunk_bone);
            let p = &mut particles[i];
            p.trunk_bone = trunk_bone;
            p.trunk_member = trunk_bone || (parent_trunk && child_count[i] > 0);
            if !trunk_bone && child_count[i] == 1 {
                p.child = last_child[i];
            }
        }
        for i in 0..m {
            let Some(q) = particles[i].parent else {
                continue;
            };
            if particles[i].trunk_member {
                continue;
            }
            particles[i].cone = if particles[i].rest_len < SHORT_SEGMENT {
                CONE_SHORT
            } else if particles[q].trunk_member {
                CONE_ROOT
            } else {
                CONE_LIMB
            };
        }

        // Launch velocities: the root moves with the body, the rest lag behind and tumble.
        let speed = velocity.length();
        let throw = Vec3::new(velocity.x, velocity.y, 0.0).normalize_or(ctx.axis.x_axis);
        let spin_axis = Vec3::Z.cross(throw).normalize_or_zero();
        let roll = (hash01(ctx.seed) * 2.0 - 1.0) * ROLL_RATE;
        let omega = spin_axis * SPIN_RATE * (speed / SPIN_REF_SPEED).clamp(0.4, 1.2) + throw * roll;
        let root = particles[0].pos;
        for p in &mut particles {
            p.vel = if p.pinned {
                velocity
            } else {
                velocity * LIMB_LAG + omega.cross(p.pos - root)
            };
        }

        let trunk: Vec<usize> = (0..m).filter(|&i| particles[i].trunk_member).collect();
        let centroid = if trunk.is_empty() {
            Vec3::ZERO
        } else {
            trunk.iter().map(|&i| particles[i].pos).sum::<Vec3>() / trunk.len() as f32
        };
        let trunk_rest = trunk.iter().map(|&i| particles[i].pos - centroid).collect();

        let links = (0..n)
            .map(|b| BoneLink {
                anchor: anchor[b],
                offset: p0[b] - particles[anchor[b]].pos,
                rot0: ctx.axis * Mat3::from_mat4(pose[b]),
            })
            .collect();

        Some(Self {
            particles,
            links,
            trunk,
            trunk_rest,
            trunk_rot: Quat::IDENTITY,
            seg_rot: vec![Quat::IDENTITY; m],
            start: vec![Vec3::ZERO; m],
            contacts: vec![None; m],
            pin_targets: Vec::with_capacity(1),
            phase: Phase::Flight,
            phase_ms: 0.0,
            slow_ms: 0.0,
            pending_ms: 0.0,
            step_due: true,
            has_posed: false,
            frozen: Vec::new(),
            held: [None; 2],
            last_ms: now_ms,
            last_origin: ctx.origin,
        })
    }

    /// Simulates one frame. Returns `false` if the solver blew up (the ragdoll is dropped).
    fn step(&mut self, ctx: &RagdollPose<'_>, step_ms: f32, quality: RagdollQuality) -> bool {
        let dt = (sanitize_ms(step_ms) / 1000.0).min(MAX_FRAME_SECS);
        if dt <= 0.0 {
            return true;
        }
        let max_steps = match quality {
            RagdollQuality::Full => MAX_SUBSTEPS,
            RagdollQuality::Coarse => 1,
        };
        let steps = ((dt / SUBSTEP_SECS).ceil() as usize).clamp(1, max_steps);
        let iterations = match quality {
            RagdollQuality::Full => ITERATIONS,
            RagdollQuality::Coarse => COARSE_ITERATIONS,
        };
        let h = dt / steps as f32;
        let drag = (-AIR_DRAG * h).exp();
        let gravity = Vec3::new(0.0, 0.0, -GRAVITY);
        self.pin_targets.clear();
        for (i, p) in self.particles.iter().enumerate() {
            if p.pinned {
                self.pin_targets
                    .push((i, p.pos, ctx.origin + ctx.axis * p.pin_model));
            }
        }

        for s in 1..=steps {
            let t = s as f32 / steps as f32;
            for (i, p) in self.particles.iter_mut().enumerate() {
                self.start[i] = p.pos;
                self.contacts[i] = None;
                if !p.pinned {
                    p.vel = (p.vel + gravity * h) * drag;
                    p.pos += p.vel * h;
                }
            }
            for &(i, from, to) in &self.pin_targets {
                self.particles[i].pos = from.lerp(to, t);
            }
            for _ in 0..iterations {
                self.solve_distances();
                self.match_trunk();
                self.update_frames(true);
            }
            self.collide(ctx.clip, quality);
            for (i, p) in self.particles.iter_mut().enumerate() {
                let mut v = (p.pos - self.start[i]) / h;
                if let Some(n) = self.contacts[i] {
                    let vn = v.dot(n);
                    let tangent = v - n * vn;
                    v = n * vn.max(0.0) + tangent * (1.0 - CONTACT_FRICTION);
                }
                p.vel = v.clamp_length_max(MAX_PARTICLE_SPEED);
            }
        }
        self.update_frames(false);
        self.particles
            .iter()
            .all(|p| p.pos.is_finite() && p.vel.is_finite())
            && self.trunk_rot.is_finite()
    }

    /// Keeps every limb link at its launch length (trunk links are handled by the shape match).
    fn solve_distances(&mut self) {
        for i in 0..self.particles.len() {
            let Some(q) = self.particles[i].parent else {
                continue;
            };
            let (a, b) = (&self.particles[i], &self.particles[q]);
            if a.trunk_member && b.trunk_member {
                continue;
            }
            let wa = inv_mass(a);
            let wb = inv_mass(b);
            let w = wa + wb;
            let d = a.pos - b.pos;
            let len = d.length();
            if w <= 0.0 || len < 1e-5 {
                continue;
            }
            let corr = d * ((len - a.rest_len) / (len * w));
            self.particles[i].pos -= corr * wa;
            self.particles[q].pos += corr * wb;
        }
    }

    /// Moves the trunk members onto their best-fit rigid pose (about the pinned root).
    fn match_trunk(&mut self) {
        let k = self.trunk.len();
        if k < 2 {
            return;
        }
        let c = self
            .trunk
            .iter()
            .map(|&i| self.particles[i].pos)
            .sum::<Vec3>()
            / k as f32;
        let mut a = Mat3::ZERO;
        for (&i, q) in self.trunk.iter().zip(&self.trunk_rest) {
            let d = self.particles[i].pos - c;
            a += Mat3::from_cols(d * q.x, d * q.y, d * q.z);
        }
        self.trunk_rot = extract_rotation(&a, self.trunk_rot);
        let shift = self
            .trunk
            .iter()
            .zip(&self.trunk_rest)
            .find(|(i, _)| self.particles[**i].pinned)
            .map_or(Vec3::ZERO, |(&i, q)| {
                self.particles[i].pos - (c + self.trunk_rot * *q)
            });
        for (&i, q) in self.trunk.iter().zip(&self.trunk_rest) {
            if !self.particles[i].pinned {
                self.particles[i].pos = c + self.trunk_rot * *q + shift;
            }
        }
    }

    /// Recomputes each segment's rotation top-down, optionally clamping it into its cone first.
    fn update_frames(&mut self, enforce_cones: bool) {
        for i in 0..self.particles.len() {
            let p = &self.particles[i];
            let Some(q) = p.parent.filter(|_| !p.trunk_member) else {
                self.seg_rot[i] = self.trunk_rot;
                continue;
            };
            let frame = self.seg_rot[q];
            let rest = (frame * p.launch_dir).normalize_or(Vec3::Z);
            let base = self.particles[q].pos;
            let offset = p.pos - base;
            let len = offset.length();
            let mut dir = if len > 1e-5 { offset / len } else { rest };
            if enforce_cones && !p.pinned && rest.dot(dir) < p.cone.cos() {
                let axis = rest.cross(dir);
                let axis = if axis.length_squared() > 1e-8 {
                    axis.normalize()
                } else {
                    rest.any_orthonormal_vector()
                };
                dir = Quat::from_axis_angle(axis, p.cone) * rest;
                let rest_len = p.rest_len;
                self.particles[i].pos = base + dir * rest_len;
            }
            self.seg_rot[i] = (Quat::from_rotation_arc(rest, dir) * frame).normalize();
        }
    }

    /// Sweeps every free particle from its substep start through the world, sliding once at full
    /// detail and using a single point trace at [`RagdollQuality::Coarse`].
    fn collide(&mut self, clip: Option<&ClipMap>, quality: RagdollQuality) {
        let Some(clip) = clip else {
            return;
        };
        let point_trace = quality == RagdollQuality::Coarse;
        let ext = if point_trace {
            Vec3::ZERO
        } else {
            Vec3::splat(PARTICLE_RADIUS)
        };
        for (i, p) in self.particles.iter_mut().enumerate() {
            if p.pinned {
                continue;
            }
            let from = self.start[i];
            let to = p.pos;
            if from.distance_squared(to) < 1e-8 {
                continue;
            }
            let tr = clip.box_trace(from, to, -ext, ext, 0, CONTENTS_SOLID);
            // Started inside a wall (the animated pose clipped into it): let it pass.
            if tr.start_solid || tr.all_solid || tr.fraction >= 1.0 {
                continue;
            }
            let n = tr.plane_normal.normalize_or(Vec3::Z);
            let hit = tr.end_pos + n * CONTACT_SKIN;
            p.pos = if point_trace {
                hit
            } else {
                let remaining = to - tr.end_pos;
                let slide = remaining - n * remaining.dot(n);
                let tr2 = clip.box_trace(hit, hit + slide, -ext, ext, 0, CONTENTS_SOLID);
                if tr2.start_solid || tr2.all_solid {
                    hit
                } else {
                    tr2.end_pos
                }
            };
            self.contacts[i] = Some(n);
        }
    }

    /// Rotation since launch applied to bone particle `i` (and the rigid bones riding on it).
    fn particle_delta(&self, i: usize) -> Quat {
        let p = &self.particles[i];
        if p.trunk_bone || p.parent.is_none() {
            self.trunk_rot
        } else if let Some(c) = p.child {
            self.seg_rot[c]
        } else {
            self.seg_rot[i]
        }
    }

    /// Writes the simulated skeleton as model-space bone matrices.
    fn write_pose(&self, origin: Vec3, axis: Mat3, out: &mut [Mat4]) {
        let to_model = axis.transpose();
        for (link, out) in self.links.iter().zip(out.iter_mut()) {
            let delta = Mat3::from_quat(self.particle_delta(link.anchor));
            let pos = self.particles[link.anchor].pos + delta * link.offset;
            let rot = to_model * (delta * link.rot0);
            let pos = to_model * (pos - origin);
            *out = Mat4::from_cols(
                rot.x_axis.extend(0.0),
                rot.y_axis.extend(0.0),
                rot.z_axis.extend(0.0),
                pos.extend(1.0),
            );
        }
    }
}

fn inv_mass(p: &Particle) -> f32 {
    if p.pinned {
        0.0
    } else if p.trunk_member {
        0.5
    } else {
        1.0
    }
}

/// Rotation part of `a` (Müller et al., "A Robust Method to Extract the Rotational Part of
/// Deformations"), warm-started from `q`.
fn extract_rotation(a: &Mat3, q: Quat) -> Quat {
    let mut q = q;
    for _ in 0..16 {
        let r = Mat3::from_quat(q);
        let num = r.x_axis.cross(a.x_axis) + r.y_axis.cross(a.y_axis) + r.z_axis.cross(a.z_axis);
        let den =
            (r.x_axis.dot(a.x_axis) + r.y_axis.dot(a.y_axis) + r.z_axis.dot(a.z_axis)).abs() + 1e-9;
        let omega = num / den;
        let w = omega.length();
        if !w.is_finite() || w < 1e-9 {
            break;
        }
        q = (Quat::from_axis_angle(omega / w, w) * q).normalize();
    }
    q
}

/// `out = lerp(from, out, w)` per bone (translation lerp, rotation slerp).
fn blend_poses(from: &[Mat4], out: &mut [Mat4], w: f32) {
    for (o, f) in out.iter_mut().zip(from) {
        let rf = Quat::from_mat3(&Mat3::from_mat4(*f)).normalize();
        let ro = Quat::from_mat3(&Mat3::from_mat4(*o)).normalize();
        let t = f.w_axis.truncate().lerp(o.w_axis.truncate(), w);
        *o = Mat4::from_rotation_translation(rf.slerp(ro, w), t);
    }
}

fn sanitize_ms(ms: f32) -> f32 {
    if ms.is_finite() {
        ms.clamp(0.0, 1000.0)
    } else {
        0.0
    }
}

/// Hash of `seed` in `[0, 1]`.
fn hash01(seed: u32) -> f32 {
    let mut x = seed.wrapping_mul(0x9E37_79B9) ^ 0x85EB_CA6B;
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    x as f32 / u32::MAX as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pelvis, spine, neck, head, two three-segment arms and two three-segment legs, standing.
    fn test_skeleton() -> (Vec<MdxBoneInfo>, Vec<Mat4>) {
        let spec: [(&str, i32, Vec3); 16] = [
            ("pelvis", -1, Vec3::new(0.0, 0.0, 0.0)),
            ("spine", 0, Vec3::new(0.0, 0.0, 10.0)),
            ("neck", 1, Vec3::new(0.0, 0.0, 22.0)),
            ("head", 2, Vec3::new(0.0, 0.0, 28.0)),
            ("l_upperarm", 2, Vec3::new(0.0, 8.0, 20.0)),
            ("l_forearm", 4, Vec3::new(0.0, 8.0, 8.0)),
            ("l_hand", 5, Vec3::new(0.0, 8.0, -2.0)),
            ("r_upperarm", 2, Vec3::new(0.0, -8.0, 20.0)),
            ("r_forearm", 7, Vec3::new(0.0, -8.0, 8.0)),
            ("r_hand", 8, Vec3::new(0.0, -8.0, -2.0)),
            ("l_thigh", 1, Vec3::new(0.0, 5.0, -2.0)),
            ("l_calf", 10, Vec3::new(0.0, 5.0, -18.0)),
            ("l_foot", 11, Vec3::new(0.0, 5.0, -34.0)),
            ("r_thigh", 1, Vec3::new(0.0, -5.0, -2.0)),
            ("r_calf", 13, Vec3::new(0.0, -5.0, -18.0)),
            ("r_foot", 14, Vec3::new(0.0, -5.0, -34.0)),
        ];
        let bones = spec
            .iter()
            .map(|(name, parent, _)| MdxBoneInfo {
                name: (*name).to_owned(),
                parent: *parent,
                torso_weight: 0.0,
                parent_dist: 0.0,
                flags: 0,
            })
            .collect();
        let pose = spec
            .iter()
            .map(|(_, _, pos)| Mat4::from_translation(*pos))
            .collect();
        (bones, pose)
    }

    fn ctx<'a>(bones: &'a [MdxBoneInfo], origin: Vec3) -> RagdollPose<'a> {
        RagdollPose {
            bones,
            origin,
            axis: Mat3::IDENTITY,
            frametime_ms: 16.0,
            seed: 7,
            clip: None,
            quality: RagdollQuality::Full,
        }
    }

    fn frame(
        dead: bool,
        on_ground: bool,
        velocity: Vec3,
        origin: Vec3,
        now_ms: i32,
    ) -> RagdollFrame {
        RagdollFrame {
            enabled: true,
            dead,
            on_ground: Some(on_ground),
            velocity,
            origin,
            now_ms,
            frametime_ms: 16.0,
            quality: RagdollQuality::Full,
        }
    }

    #[test]
    fn classifies_trunk_and_limbs() {
        let (bones, pose) = test_skeleton();
        let rd = Ragdoll::launch(&ctx(&bones, Vec3::ZERO), &pose, Vec3::X * 400.0, 0).unwrap();
        // Every test bone is far enough from its parent to be its own particle.
        let by_bone = |b: usize| &rd.particles[rd.links[b].anchor];
        // Pelvis, spine and neck branch into several limb ends.
        for b in [0, 1, 2] {
            assert!(by_bone(b).trunk_bone, "bone {b}");
        }
        // Shoulders and hips are rigid with the trunk; the head and hands are free.
        for b in [4, 7, 10, 13] {
            assert!(
                by_bone(b).trunk_member && !by_bone(b).trunk_bone,
                "bone {b}"
            );
        }
        for b in [3, 5, 6, 11, 12] {
            assert!(!by_bone(b).trunk_member, "bone {b}");
        }
        assert!(by_bone(0).pinned);
    }

    #[test]
    fn launch_frame_keeps_the_animated_pose_and_root_follows_the_origin() {
        let (bones, pose) = test_skeleton();
        let mut slot = RagdollSlot::default();
        let origin = Vec3::new(100.0, 0.0, 50.0);
        let velocity = Vec3::new(450.0, 0.0, 300.0);
        slot.begin_frame(&frame(true, false, velocity, origin, 1000));
        let mut m = pose.clone();
        assert!(slot.apply(&ctx(&bones, origin), &mut m));
        for (a, b) in m.iter().zip(&pose) {
            assert!(a.abs_diff_eq(*b, 1e-4));
        }

        let mut origin = origin;
        for k in 1..=30 {
            origin += velocity * 0.016;
            let plan = slot.begin_frame(&frame(true, false, velocity, origin, 1000 + k * 16));
            assert!(!plan.hand_back);
            let mut m = pose.clone();
            assert!(slot.apply(&ctx(&bones, origin), &mut m));
            // The pinned root stays at its animated model-space position.
            assert!(m[0].w_axis.truncate().abs_diff_eq(Vec3::ZERO, 1e-3));
            // Limb links keep their length.
            let upper = m[5].w_axis.truncate() - m[6].w_axis.truncate();
            assert!((upper.length() - 10.0).abs() < 0.5, "{}", upper.length());
            assert!(m.iter().all(|x| x.is_finite()));
        }
    }

    #[test]
    fn landing_settles_then_hands_back_and_blends_out() {
        let (bones, pose) = test_skeleton();
        let mut slot = RagdollSlot::default();
        let origin = Vec3::ZERO;
        let velocity = Vec3::new(400.0, 0.0, 200.0);
        slot.begin_frame(&frame(true, false, velocity, origin, 0));
        assert!(slot.apply(&ctx(&bones, origin), &mut pose.clone()));

        let mut hand_backs = 0;
        let mut now = 0;
        let mut ended = false;
        for _ in 0..200 {
            now += 16;
            let plan = slot.begin_frame(&frame(true, true, Vec3::ZERO, origin, now));
            hand_backs += usize::from(plan.hand_back);
            if !slot.apply(&ctx(&bones, origin), &mut pose.clone()) {
                ended = true;
                break;
            }
        }
        assert_eq!(hand_backs, 1);
        assert!(ended);
        assert!(!slot.owns_pose());
        // Still on the ground: no relaunch.
        slot.begin_frame(&frame(true, true, velocity, origin, now + 16));
        assert!(!slot.owns_pose());
    }

    #[test]
    fn revive_cancels_and_slow_or_grounded_bodies_do_not_launch() {
        let (bones, pose) = test_skeleton();
        let mut slot = RagdollSlot::default();
        slot.begin_frame(&frame(true, true, Vec3::X * 600.0, Vec3::ZERO, 0));
        assert!(!slot.owns_pose());
        slot.begin_frame(&frame(true, false, Vec3::X * 100.0, Vec3::ZERO, 16));
        assert!(!slot.owns_pose());
        slot.begin_frame(&frame(false, false, Vec3::X * 600.0, Vec3::ZERO, 32));
        assert!(!slot.owns_pose());

        slot.begin_frame(&frame(true, false, Vec3::X * 600.0, Vec3::ZERO, 48));
        assert!(slot.apply(&ctx(&bones, Vec3::ZERO), &mut pose.clone()));
        slot.begin_frame(&frame(false, false, Vec3::X * 600.0, Vec3::ZERO, 64));
        assert!(!slot.owns_pose());
    }

    #[test]
    fn extract_rotation_recovers_a_rigid_rotation() {
        let rot = Quat::from_euler(glam::EulerRot::XYZ, 0.3, -0.5, 0.6);
        let rest = [
            Vec3::X * 3.0,
            Vec3::Y * 5.0,
            Vec3::new(1.0, 2.0, -4.0),
            Vec3::ZERO,
        ];
        let c0 = rest.iter().sum::<Vec3>() / 4.0;
        let mut a = Mat3::ZERO;
        for q in rest {
            let q = q - c0;
            let d = rot * q;
            a += Mat3::from_cols(d * q.x, d * q.y, d * q.z);
        }
        let got = extract_rotation(&a, Quat::IDENTITY);
        assert!(got.angle_between(rot) < 1e-2);
    }

    #[test]
    fn tier_caps_distance_and_budget_select_nearest_visible() {
        assert!(
            max_active_ragdolls_for_tier(HardwareTier::High)
                > max_active_ragdolls_for_tier(HardwareTier::Mid)
        );
        assert!(
            max_active_ragdolls_for_tier(HardwareTier::Mid)
                > max_active_ragdolls_for_tier(HardwareTier::Low)
        );
        assert_eq!(max_active_ragdolls_for_tier(HardwareTier::Software), 0);
        assert!(
            ragdoll_max_distance_for_tier(HardwareTier::High)
                > ragdoll_max_distance_for_tier(HardwareTier::Low)
        );
        assert_eq!(
            ragdoll_quality_for_distance(RAGDOLL_FULL_DETAIL_DIST),
            RagdollQuality::Full
        );
        assert_eq!(
            ragdoll_quality_for_distance(RAGDOLL_FULL_DETAIL_DIST + 1.0),
            RagdollQuality::Coarse
        );
        assert_eq!(
            ragdoll_quality_for_distance(f32::NAN),
            RagdollQuality::Coarse
        );

        let mut candidates = vec![
            (1u32, 900.0 * 900.0),
            (2u32, 300.0 * 300.0),
            (3u32, 2500.0 * 2500.0),
            (4u32, 500.0 * 500.0),
            (5u32, 100.0 * 100.0),
        ];
        let mut selected = Vec::new();
        select_ragdoll_budget(&mut candidates, 2048.0, 3, &mut selected);
        assert_eq!(selected, vec![5, 2, 4]);
    }

    #[test]
    fn coarse_and_settling_ragdolls_throttle_reskins_and_reuse_pin_targets() {
        let (bones, pose) = test_skeleton();
        let mut slot = RagdollSlot::default();
        let origin = Vec3::ZERO;
        let velocity = Vec3::new(400.0, 0.0, 200.0);
        assert!(slot.eligible_for_budget(true, Some(false), velocity));
        assert!(!slot.eligible_for_budget(false, Some(false), velocity));

        let mut f = frame(true, false, velocity, origin, 0);
        f.quality = RagdollQuality::Coarse;
        f.frametime_ms = 8.0;
        slot.begin_frame(&f);
        assert!(slot.needs_reskin());
        assert!(slot.apply(&ctx(&bones, origin), &mut pose.clone()));

        // First post-launch frame poses once, then 8 ms frames wait until the ~30 Hz interval.
        f.now_ms = 8;
        slot.begin_frame(&f);
        assert!(slot.needs_reskin());
        let mut coarse_ctx = ctx(&bones, origin);
        coarse_ctx.quality = RagdollQuality::Coarse;
        coarse_ctx.frametime_ms = 8.0;
        assert!(slot.apply(&coarse_ctx, &mut pose.clone()));

        f.now_ms = 16;
        slot.begin_frame(&f);
        assert!(!slot.needs_reskin());
        f.now_ms = 24;
        slot.begin_frame(&f);
        assert!(!slot.needs_reskin());
        f.now_ms = 32;
        slot.begin_frame(&f);
        assert!(!slot.needs_reskin());
        f.now_ms = 40;
        slot.begin_frame(&f);
        assert!(slot.needs_reskin());
        assert!(slot.apply(&coarse_ctx, &mut pose.clone()));
        assert_eq!(slot.active.as_deref().unwrap().pin_targets.len(), 1);
    }
}
