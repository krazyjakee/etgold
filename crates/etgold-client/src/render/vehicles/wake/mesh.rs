//! Procedural boat wake trail simulation and dynamic ribbon + bow-wave mesh builder.
//!
//! All coordinates in this module are in **Bevy Y-up** space (`Vec3`), with horizontal water-plane
//! motion in XZ and water surface height along `+Y`.

use std::collections::VecDeque;

use bevy::asset::RenderAssetUsages;
use bevy::camera::primitives::Aabb;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use etgold_physics::DynamicVehicleSpec;

/// Vertical lift (Quake units) above the water plane so wake ribbons avoid depth fighting while
/// still being cleanly occluded by beaches, rocks, docks, and hull sides.
pub const WAKE_SURFACE_LIFT: f32 = 0.80;

/// Maximum historical trail spine nodes retained per boat wake ribbon.
pub const MAX_WAKE_NODES: usize = 80;

/// Minimum horizontal boat speed (Quake units/sec) required to emit a visible forward/reverse wake.
pub const WAKE_MIN_SPEED: f32 = 18.0;

/// Horizontal displacement (Quake units) in a single frame treated as a respawn / teleport break.
pub const WAKE_TELEPORT_DIST: f32 = 220.0;

/// Longitudinal world-space distance (Quake units) corresponding to `1.0` UV unit along the wake.
const WAKE_UV_WORLD_SCALE: f32 = 1.0 / 64.0;

/// Maximum time (seconds) between trail node emissions while a boat is actively moving or turning.
const WAKE_MAX_SAMPLE_DT: f32 = 0.14;

/// Outer half-width multiplier of the bow-wave wing at the transom relative to `hull_half_width`.
const TRANSOM_OUTER_WIDTH_MULT: f32 = 1.65;

/// Inner edge multiplier of the bow-wave wing along the hull side (strictly outside hull interior
/// so open-well boats never suffer wake clipping across the deck).
const HULL_CHEEK_INNER_MULT: f32 = 0.96;

/// UV lateral coordinate for the bow-wave inner cheek (`0.5 ± 0.5 * (0.96 / 1.65)`), matching the
/// stern wake ribbon's lateral UV at the transom pixel-for-pixel.
const BOW_WING_INNER_SIDE: f32 = HULL_CHEEK_INNER_MULT / TRANSOM_OUTER_WIDTH_MULT;

/// Hull dimensions extracted from a floating [`DynamicVehicleSpec`] for data-driven wake sizing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoatWakeHullDims {
    /// Local `+X` bow extent (positive Quake units from vehicle origin).
    pub bow_x: f32,
    /// Local `-X` stern extent (negative Quake units from vehicle origin).
    pub stern_x: f32,
    /// Half-beam width (`0.5 * (hull_maxs.y - hull_mins.y)`), clamped to a sane minimum.
    pub half_width: f32,
    /// Design top water speed (Quake units/sec) used to normalize wake intensity.
    pub ref_water_speed: f32,
    /// Underwater hull draft (Quake units).
    pub draft: f32,
    /// Wake lifetime (seconds) scaled to hull displacement / beam.
    pub lifetime_sec: f32,
}

impl BoatWakeHullDims {
    /// Derives wake sizing parameters directly from a [`DynamicVehicleSpec`].
    #[must_use]
    pub fn from_spec(spec: &DynamicVehicleSpec) -> Self {
        let bow_x = if spec.hull_maxs.x.is_finite() {
            spec.hull_maxs.x.max(24.0)
        } else {
            96.0
        };
        let stern_x = if spec.hull_mins.x.is_finite() {
            spec.hull_mins.x.min(-24.0)
        } else {
            -96.0
        };
        let raw_half_width = 0.5 * (spec.hull_maxs.y - spec.hull_mins.y);
        let half_width = if raw_half_width.is_finite() {
            raw_half_width.clamp(16.0, 180.0)
        } else {
            36.0
        };
        let (draft, ref_water_speed) = match spec.buoyancy {
            Some(b) => (
                if b.draft.is_finite() {
                    b.draft.clamp(4.0, 96.0)
                } else {
                    18.0
                },
                if b.water_max_speed.is_finite() {
                    b.water_max_speed.clamp(120.0, 800.0)
                } else {
                    300.0
                },
            ),
            None => (
                18.0,
                if spec.max_forward_speed.is_finite() {
                    spec.max_forward_speed.clamp(120.0, 800.0)
                } else {
                    300.0
                },
            ),
        };
        let lifetime_sec = (3.4 + half_width * 0.055).clamp(3.5, 7.5);
        Self {
            bow_x,
            stern_x,
            half_width,
            ref_water_speed,
            draft,
            lifetime_sec,
        }
    }

    /// Minimum horizontal travel (Quake units) before appending a new stern wake spine node.
    #[inline]
    #[must_use]
    pub fn sample_step_dist(self) -> f32 {
        (self.half_width * 0.55).clamp(18.0, 34.0)
    }

    /// Initial half-width at the transom (`age == 0`).
    #[inline]
    #[must_use]
    pub fn transom_half_width(self) -> f32 {
        self.half_width * TRANSOM_OUTER_WIDTH_MULT
    }
}

/// One sampled spine cross-section of a boat's wake trail on the water surface.
#[derive(Debug, Clone, Copy)]
pub struct WakeNode {
    /// Centerline point on the water surface (`y = water_y + WAKE_SURFACE_LIFT`).
    pub pos: Vec3,
    /// Horizontal unit right vector (`+starboard`) in Bevy XZ at emission time.
    pub right: Vec3,
    /// Seconds elapsed since this node was shed.
    pub age: f32,
    /// Total lifetime (seconds) of this node.
    pub lifetime: f32,
    /// Initial half-width at emission (`transom_half_width`).
    pub base_half_width: f32,
    /// Lateral Kelvin expansion rate (Quake units/sec per side).
    pub spread_speed: f32,
    /// Wake foam/wave intensity (`0.0..=1.0`) captured at emission.
    pub intensity: f32,
    /// Cumulative world-space distance traveled along the wake (for world-locked `uv.y`).
    pub dist: f32,
    /// `true` when this node starts a new ribbon segment (e.g. after a forward/reverse flip) so
    /// bridging triangles are omitted instead of twisting into a bowtie.
    pub break_before: bool,
}

impl WakeNode {
    /// Normalized age in `[0.0, 1.0]`.
    #[inline]
    #[must_use]
    pub fn age_norm(&self) -> f32 {
        if self.lifetime <= 1e-4 {
            1.0
        } else {
            (self.age / self.lifetime).clamp(0.0, 1.0)
        }
    }

    /// Current half-width (Quake units from centerline to outer Kelvin V-crest edge).
    #[inline]
    #[must_use]
    pub fn half_width(&self) -> f32 {
        let age = self.age.max(0.0);
        self.base_half_width + self.spread_speed * age.powf(0.88)
    }
}

/// Reusable CPU vertex/index buffers for building one boat wake mesh without steady-state
/// heap allocations.
#[derive(Debug, Default)]
pub struct WakeRibbonBuffers {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub colors: Vec<[f32; 4]>,
    pub tangents: Vec<[f32; 4]>,
    pub indices: Vec<u16>,
}

impl WakeRibbonBuffers {
    /// Clears all staging buffers while preserving allocated capacity.
    pub fn clear(&mut self) {
        self.positions.clear();
        self.normals.clear();
        self.uvs.clear();
        self.colors.clear();
        self.tangents.clear();
        self.indices.clear();
    }

    /// Writes the staged geometry into `mesh` (which must have `MAIN_WORLD | RENDER_WORLD` usage)
    /// and returns its tight local-space [`Aabb`], or `None` when no triangles were emitted.
    pub fn write_to_mesh(&self, mesh: &mut Mesh) -> Option<Aabb> {
        if self.positions.is_empty() || self.indices.len() < 3 {
            return None;
        }
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = Vec3::splat(f32::NEG_INFINITY);
        for p in &self.positions {
            let v = Vec3::from_array(*p);
            min = min.min(v);
            max = max.max(v);
        }
        // Small vertical padding so flat water-plane ribbons keep a non-zero AABB volume.
        min.y -= 2.0;
        max.y += 4.0;
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, self.positions.clone());
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, self.normals.clone());
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, self.uvs.clone());
        mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, self.colors.clone());
        mesh.insert_attribute(Mesh::ATTRIBUTE_TANGENT, self.tangents.clone());
        mesh.insert_indices(Indices::U16(self.indices.clone()));
        Some(Aabb::from_min_max(min, max))
    }
}

/// Builds a tiny hidden placeholder mesh carrying the exact vertex layout used by
/// [`super::BoatWakeMaterial`] (`POSITION`, `NORMAL`, `UV_0`, `COLOR`, `TANGENT`, `Indices::U16`).
#[must_use]
pub fn empty_wake_mesh() -> Mesh {
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0_f32; 3]; 3]);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0, 1.0, 0.0]; 3]);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, vec![[0.0_f32; 2]; 3]);
    mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, vec![[0.0_f32; 4]; 3]);
    mesh.insert_attribute(Mesh::ATTRIBUTE_TANGENT, vec![[1.0, 0.0, 0.0, 1.0]; 3]);
    mesh.insert_indices(Indices::U16(vec![0, 1, 2]));
    mesh
}

/// Live hull sample fed each frame into [`BoatWakeTrack::step_live`].
#[derive(Debug, Clone, Copy)]
pub struct LiveBoatSample {
    /// Hull root translation in Bevy Y-up space.
    pub hull_pos: Vec3,
    /// Horizontal unit forward vector (`+bow`) in Bevy XZ.
    pub fwd_xz: Vec3,
    /// Horizontal unit right vector (`+starboard`) in Bevy XZ.
    pub right_xz: Vec3,
    /// Water surface height (Bevy Y-up) if the hull is currently floating in water.
    pub water_y: Option<f32>,
    /// Hull dimensions for wake sizing.
    pub dims: BoatWakeHullDims,
    /// `true` when the vehicle is destroyed (stops emitting new wake; existing wake fades out).
    pub destroyed: bool,
}

/// Per-frame output from [`BoatWakeTrack::step_live`] driving companion spray & entry splash VFX.
#[derive(Debug, Clone, Copy, Default)]
pub struct BoatWakeStepOutcome {
    /// `true` when the hull transitioned from dry land/air into water at speed (amphibious entry).
    pub entered_water: bool,
    /// Smoothed horizontal velocity in Bevy XZ (Quake units/sec).
    pub vel_xz: Vec3,
    /// Signed forward speed along `fwd_xz` (positive forward, negative reversing).
    pub forward_speed: f32,
    /// Normalized wake activity intensity in `[0.0, 1.0]`.
    pub wake_intensity: f32,
    /// Normalized forward bow-wave intensity in `[0.0, 1.0]`.
    pub bow_intensity: f32,
    /// `true` when a teleport / respawn jump occurred and the trail was reset cleanly.
    pub teleported: bool,
}

/// Per-boat continuous wake trail state (attached to a live boat or detached and fading out).
#[derive(Debug)]
pub struct BoatWakeTrack {
    /// Historical wake spine nodes, ordered **oldest first** (`front`) to **newest** (`back`).
    pub nodes: VecDeque<WakeNode>,
    /// Live head position & orientation for the currently attached boat (drawn seamlessly ahead of
    /// `nodes.back()` so the wake never lags a pixel behind the stern).
    pub live_head: Option<LiveHeadPose>,
    /// Cumulative world-space distance traveled along the active wake.
    pub cumulative_dist: f32,
    /// Time accumulated since the last historical node was pushed.
    pub since_last_sample: f32,
    /// Previous frame's hull translation (Bevy Y-up) for velocity estimation.
    pub last_hull_pos: Option<Vec3>,
    /// Previous frame's horizontal forward direction for yaw-rate estimation.
    pub last_fwd_xz: Option<Vec3>,
    /// Exponentially smoothed horizontal velocity (Bevy XZ).
    pub vel_smoothed: Vec3,
    /// Exponentially smoothed yaw rate (rad/sec).
    pub yaw_rate_smoothed: f32,
    /// Whether the boat was in water on the previous frame (for amphibious entry splash detection).
    pub was_in_water: Option<bool>,
    /// Frame-rate-independent bow/stern spray spawn accumulator (seconds).
    pub spray_accum: f32,
    /// Cycles through `0 = port bow`, `1 = starboard bow`, `2 = stern rooster tail`.
    pub spray_phase: u8,
    /// Cached anchor translation (Bevy Y-up) used as the wake entity's `Transform::translation`.
    pub anchor_pos: Vec3,
    /// Deterministic shader seed for this wake track.
    pub seed: f32,
}

/// Live transom & bow pose of an actively floating boat for zero-lag wake & bow-wave attachment.
#[derive(Debug, Clone, Copy)]
pub struct LiveHeadPose {
    pub hull_pos: Vec3,
    pub fwd_xz: Vec3,
    pub right_xz: Vec3,
    pub water_y: f32,
    pub dims: BoatWakeHullDims,
    pub wake_intensity: f32,
    pub bow_intensity: f32,
    pub forward_speed: f32,
}

impl BoatWakeTrack {
    /// Creates a new empty wake track with deterministic shader `seed`.
    #[must_use]
    pub fn new(seed: f32) -> Self {
        Self {
            nodes: VecDeque::with_capacity(MAX_WAKE_NODES),
            live_head: None,
            cumulative_dist: 0.0,
            since_last_sample: 0.0,
            last_hull_pos: None,
            last_fwd_xz: None,
            vel_smoothed: Vec3::ZERO,
            yaw_rate_smoothed: 0.0,
            was_in_water: None,
            spray_accum: 0.0,
            spray_phase: 0,
            anchor_pos: Vec3::ZERO,
            seed,
        }
    }

    /// `true` when there are neither active trail nodes nor a live bow/stern head to draw.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty() && self.live_head.is_none()
    }

    /// Advances existing wake nodes by `dt` seconds and expires any node past its lifetime.
    pub fn age_nodes(&mut self, dt: f32) {
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        for node in &mut self.nodes {
            node.age += dt;
        }
        while let Some(front) = self.nodes.front() {
            if front.age >= front.lifetime {
                self.nodes.pop_front();
            } else {
                break;
            }
        }
    }

    /// Detaches from a missing/destroyed/beached boat while allowing existing nodes to fade out.
    pub fn step_detached(&mut self, dt: f32) {
        self.live_head = None;
        self.age_nodes(dt);
    }

    /// Advances a live floating vehicle's wake trail for one frame (`dt` already clamped).
    pub fn step_live(&mut self, sample: LiveBoatSample, dt: f32) -> BoatWakeStepOutcome {
        self.age_nodes(dt);

        if !sample.hull_pos.is_finite()
            || !sample.fwd_xz.is_finite()
            || !sample.right_xz.is_finite()
        {
            self.live_head = None;
            return BoatWakeStepOutcome::default();
        }

        let mut outcome = BoatWakeStepOutcome::default();
        let prev_in_water = self.was_in_water;
        let in_water = !sample.destroyed && sample.water_y.is_some();

        // Detect teleport / respawn jumps before computing velocity or emitting nodes.
        if let Some(prev_pos) = self.last_hull_pos {
            let horiz_jump = Vec2::new(
                sample.hull_pos.x - prev_pos.x,
                sample.hull_pos.z - prev_pos.z,
            )
            .length();
            if horiz_jump > WAKE_TELEPORT_DIST {
                self.nodes.clear();
                self.live_head = None;
                self.vel_smoothed = Vec3::ZERO;
                self.yaw_rate_smoothed = 0.0;
                self.since_last_sample = 0.0;
                self.last_hull_pos = Some(sample.hull_pos);
                self.last_fwd_xz = Some(sample.fwd_xz);
                self.was_in_water = Some(in_water);
                outcome.teleported = true;
                return outcome;
            }
            if dt > 1e-4 {
                let raw_vel = Vec3::new(
                    (sample.hull_pos.x - prev_pos.x) / dt,
                    0.0,
                    (sample.hull_pos.z - prev_pos.z) / dt,
                )
                .clamp_length_max(1500.0);
                let alpha = (dt * 12.0).clamp(0.0, 1.0);
                self.vel_smoothed = self.vel_smoothed.lerp(raw_vel, alpha);
            }
        }
        if let Some(prev_fwd) = self.last_fwd_xz
            && dt > 1e-4
        {
            let sin_yaw = (prev_fwd.x * sample.fwd_xz.z - prev_fwd.z * sample.fwd_xz.x)
                .clamp(-1.0, 1.0);
            let raw_yaw_rate = (sin_yaw.asin().abs() / dt).min(6.0);
            let alpha = (dt * 10.0).clamp(0.0, 1.0);
            self.yaw_rate_smoothed += (raw_yaw_rate - self.yaw_rate_smoothed) * alpha;
        }
        self.last_hull_pos = Some(sample.hull_pos);
        self.last_fwd_xz = Some(sample.fwd_xz);
        self.was_in_water = Some(in_water);

        let horiz_speed = Vec2::new(self.vel_smoothed.x, self.vel_smoothed.z).length();
        let forward_speed = self.vel_smoothed.dot(sample.fwd_xz);
        outcome.vel_xz = self.vel_smoothed;
        outcome.forward_speed = forward_speed;

        if in_water && prev_in_water == Some(false) && horiz_speed >= 45.0 {
            outcome.entered_water = true;
        }

        let Some(water_y) = sample.water_y.filter(|y| y.is_finite() && !sample.destroyed) else {
            self.live_head = None;
            return outcome;
        };

        let ref_speed = sample.dims.ref_water_speed.max(120.0);
        let speed_norm = ((horiz_speed - WAKE_MIN_SPEED) / (ref_speed * 0.72)).clamp(0.0, 1.0);
        // Rudder/propeller pivot churn even at very low forward speed.
        let turn_churn = ((self.yaw_rate_smoothed - 0.18) / 1.4).clamp(0.0, 0.45);
        let wake_intensity = speed_norm.max(turn_churn);
        let bow_intensity = if forward_speed > WAKE_MIN_SPEED {
            ((forward_speed - WAKE_MIN_SPEED) / (ref_speed * 0.65)).clamp(0.0, 1.0)
        } else {
            0.0
        };

        outcome.wake_intensity = wake_intensity;
        outcome.bow_intensity = bow_intensity;

        let surface_y = water_y + WAKE_SURFACE_LIFT;
        let stern_world = Vec3::new(
            sample.hull_pos.x + sample.fwd_xz.x * sample.dims.stern_x,
            surface_y,
            sample.hull_pos.z + sample.fwd_xz.z * sample.dims.stern_x,
        );

        self.since_last_sample += dt.max(0.0);

        if wake_intensity > 0.02 {
            self.live_head = Some(LiveHeadPose {
                hull_pos: sample.hull_pos,
                fwd_xz: sample.fwd_xz,
                right_xz: sample.right_xz,
                water_y,
                dims: sample.dims,
                wake_intensity,
                bow_intensity,
                forward_speed,
            });
            self.anchor_pos = stern_world;

            let step_dist = sample.dims.sample_step_dist();
            let (dist_from_last, needs_break) = match self.nodes.back() {
                Some(prev) => {
                    let delta = stern_world - prev.pos;
                    let dist = Vec2::new(delta.x, delta.z).length();
                    let flipped_right = prev.right.dot(sample.right_xz) < 0.0;
                    let sharp_reverse = dist > 6.0 && {
                        let travel_dir = Vec3::new(delta.x, 0.0, delta.z) / dist;
                        // Break the ribbon when reversing against prior forward travel.
                        let prev_fwd = Vec3::new(prev.right.z, 0.0, -prev.right.x);
                        let now_back = forward_speed < -WAKE_MIN_SPEED;
                        let was_fwd = prev_fwd.dot(travel_dir) > 0.35;
                        (now_back && was_fwd) || flipped_right
                    };
                    (dist, sharp_reverse)
                }
                None => (step_dist + 1.0, false),
            };

            if dist_from_last >= step_dist
                || (self.since_last_sample >= WAKE_MAX_SAMPLE_DT && dist_from_last >= 4.0)
            {
                if self.nodes.back().is_some() {
                    self.cumulative_dist += dist_from_last;
                }
                let spread_speed = (horiz_speed * 0.27).clamp(24.0, 115.0);
                if self.nodes.len() >= MAX_WAKE_NODES {
                    self.nodes.pop_front();
                }
                self.nodes.push_back(WakeNode {
                    pos: stern_world,
                    right: sample.right_xz,
                    age: 0.0,
                    lifetime: sample.dims.lifetime_sec,
                    base_half_width: sample.dims.transom_half_width(),
                    spread_speed,
                    intensity: wake_intensity,
                    dist: self.cumulative_dist,
                    break_before: needs_break,
                });
                self.since_last_sample = 0.0;
            }
        } else {
            self.live_head = None;
            if let Some(newest) = self.nodes.back() {
                self.anchor_pos = newest.pos;
            }
        }

        outcome
    }

    /// Populates `bufs` with anchor-relative vertex data for the stern Kelvin wake ribbon plus
    /// port/starboard bow-wave cheek wings. Returns `true` when at least one triangle was written.
    pub fn build_mesh_buffers(&mut self, bufs: &mut WakeRibbonBuffers) -> bool {
        bufs.clear();
        if self.is_empty() {
            return false;
        }

        // Update anchor to newest active point so transparent sorting stays centered near the boat.
        if let Some(head) = self.live_head {
            self.anchor_pos = Vec3::new(
                head.hull_pos.x + head.fwd_xz.x * head.dims.stern_x,
                head.water_y + WAKE_SURFACE_LIFT,
                head.hull_pos.z + head.fwd_xz.z * head.dims.stern_x,
            );
        } else if let Some(newest) = self.nodes.back() {
            self.anchor_pos = newest.pos;
        }
        let anchor = self.anchor_pos;

        // 1. Build the continuous stern Kelvin V-wake + propeller wash ribbon.
        let hist_count = self.nodes.len();
        let append_live_stern = self.live_head.and_then(|head| {
            let stern_pos = Vec3::new(
                head.hull_pos.x + head.fwd_xz.x * head.dims.stern_x,
                head.water_y + WAKE_SURFACE_LIFT,
                head.hull_pos.z + head.fwd_xz.z * head.dims.stern_x,
            );
            let extra_dist = self.nodes.back().map_or(0.0, |prev| {
                Vec2::new(stern_pos.x - prev.pos.x, stern_pos.z - prev.pos.z).length()
            });
            // Skip duplicate vertex if the live stern sits right on top of the latest stored node.
            (extra_dist > 1.5 || hist_count == 0).then_some((head, stern_pos, extra_dist))
        });

        let total_stern_rows = hist_count + usize::from(append_live_stern.is_some());
        if total_stern_rows >= 2 {
            let base_vert = bufs.positions.len() as u16;
            for (idx, node) in self.nodes.iter().enumerate() {
                let age_norm = node.age_norm();
                let hw = node.half_width();
                let tail_fade = if idx == 0 {
                    0.0
                } else if idx == 1 && total_stern_rows > 2 {
                    0.55
                } else {
                    1.0
                };
                let head_fade = if idx + 1 == total_stern_rows && append_live_stern.is_none() {
                    0.0
                } else {
                    1.0
                };
                let geom_mask = tail_fade * head_fade;
                push_ribbon_pair(
                    bufs,
                    node.pos - anchor,
                    node.right,
                    hw,
                    node.dist * WAKE_UV_WORLD_SCALE,
                    [age_norm, node.intensity, 0.0, geom_mask],
                );
            }

            if let Some((head, stern_pos, extra_dist)) = append_live_stern {
                let hw = head.dims.transom_half_width();
                let live_dist = (self.cumulative_dist + extra_dist) * WAKE_UV_WORLD_SCALE;
                push_ribbon_pair(
                    bufs,
                    stern_pos - anchor,
                    head.right_xz,
                    hw,
                    live_dist,
                    [0.0, head.wake_intensity, 0.0, 0.92],
                );
            }

            for row in 0..(total_stern_rows - 1) {
                let next_breaks = self
                    .nodes
                    .get(row + 1)
                    .is_some_and(|next_node| next_node.break_before);
                if next_breaks {
                    continue;
                }
                // `row` is older, `row + 1` is newer (forward); upward +Y CCW winding.
                let old_l = base_vert + (row as u16) * 2;
                let old_r = old_l + 1;
                let new_l = old_l + 2;
                let new_r = old_l + 3;
                bufs.indices
                    .extend_from_slice(&[new_l, old_l, old_r, new_l, old_r, new_r]);
            }
        }

        // 2. Build Port & Starboard Bow-Wave Cheek Wings strictly outside the hull beam so open
        //    boats (`motor_dinghy`, `troop_launch`, `amtrac_lvt`) never get water planes inside
        //    their cockpits, while seamlessly joining the stern wake at the transom.
        if let Some(head) = self.live_head
            && head.bow_intensity > 0.03
        {
            let stern_uv_v = match append_live_stern {
                Some((_, _, extra)) => (self.cumulative_dist + extra) * WAKE_UV_WORLD_SCALE,
                None => self.cumulative_dist * WAKE_UV_WORLD_SCALE,
            };
            append_bow_wave_wings(bufs, &head, anchor, stern_uv_v);
        }

        bufs.indices.len() >= 3
    }
}

/// Pushes one left/right vertex pair (`uv.x = 0.0` port, `uv.x = 1.0` starboard) for the main
/// stern wake ribbon.
fn push_ribbon_pair(
    bufs: &mut WakeRibbonBuffers,
    center_local: Vec3,
    right: Vec3,
    half_width: f32,
    uv_v: f32,
    color: [f32; 4],
) {
    let left_pos = center_local - right * half_width;
    let right_pos = center_local + right * half_width;
    let tangent = [right.x, 0.0, right.z, 1.0];
    bufs.positions.push(left_pos.to_array());
    bufs.normals.push([0.0, 1.0, 0.0]);
    bufs.uvs.push([0.0, uv_v]);
    bufs.colors.push(color);
    bufs.tangents.push(tangent);

    bufs.positions.push(right_pos.to_array());
    bufs.normals.push([0.0, 1.0, 0.0]);
    bufs.uvs.push([1.0, uv_v]);
    bufs.colors.push(color);
    bufs.tangents.push(tangent);
}

/// Appends the port and starboard bow-wave cheek wings curling from just ahead of the bow stem
/// along the outside of the hull to the stern transom.
fn append_bow_wave_wings(
    bufs: &mut WakeRibbonBuffers,
    head: &LiveHeadPose,
    anchor: Vec3,
    stern_uv_v: f32,
) {
    let dims = head.dims;
    let surface_y = head.water_y + WAKE_SURFACE_LIFT;
    let hw = dims.half_width;
    let hull_len = (dims.bow_x - dims.stern_x).max(48.0);

    // 5 longitudinal stations from just ahead of the bow stem to the stern transom:
    // `(x_local, inner_mult, outer_mult, bow_flag, geom_mask)`.
    // Stations 1..4 keep `inner_mult >= 0.84` (outside blunt or tapered hull walls),
    // while station 0 sits 8 u ahead of `bow_x` so even blunt landing-craft ramps stay clear.
    let stations: [(f32, f32, f32, f32, f32); 5] = [
        (dims.bow_x + 8.0, 0.0, 0.36, 1.0, 0.0),
        (dims.bow_x + 1.0, 0.84, 1.18, 1.0, 0.88),
        (dims.bow_x * 0.55, 0.96, 1.32, 1.0, 0.98),
        (0.0, 0.98, 1.48, 0.72, 1.0),
        (dims.stern_x, HULL_CHEEK_INNER_MULT, TRANSOM_OUTER_WIDTH_MULT, 0.0, 0.92),
    ];

    for side_sign in [-1.0_f32, 1.0_f32] {
        let base_vert = bufs.positions.len() as u16;
        // Inner UV maps to `0.5 ± 0.5 * BOW_WING_INNER_SIDE`, outer UV to `0.0` (port) / `1.0`
        // (starboard), matching the stern ribbon's UV coordinates seamlessly at `stern_x`.
        let inner_u = 0.5 + 0.5 * side_sign * BOW_WING_INNER_SIDE;
        let outer_u = if side_sign < 0.0 { 0.0 } else { 1.0 };
        let tangent = [head.right_xz.x, 0.0, head.right_xz.z, 1.0];

        for &(x_local, inner_mult, outer_mult, bow_flag, mask) in &stations {
            let center_world = Vec3::new(
                head.hull_pos.x + head.fwd_xz.x * x_local,
                surface_y,
                head.hull_pos.z + head.fwd_xz.z * x_local,
            );
            let inner_pos = center_world + head.right_xz * (side_sign * hw * inner_mult) - anchor;
            let outer_pos = center_world + head.right_xz * (side_sign * hw * outer_mult) - anchor;
            let dist_ahead_of_stern = (x_local - dims.stern_x).clamp(0.0, hull_len + 16.0);
            let uv_v = stern_uv_v + dist_ahead_of_stern * WAKE_UV_WORLD_SCALE;
            let color = [0.0, head.bow_intensity, bow_flag, mask];

            // Store `(portmost, starboardmost)` per station for identical CCW winding.
            let (p_a, u_a, p_b, u_b) = if side_sign < 0.0 {
                (outer_pos, outer_u, inner_pos, inner_u)
            } else {
                (inner_pos, inner_u, outer_pos, outer_u)
            };

            bufs.positions.push(p_a.to_array());
            bufs.normals.push([0.0, 1.0, 0.0]);
            bufs.uvs.push([u_a, uv_v]);
            bufs.colors.push(color);
            bufs.tangents.push(tangent);

            bufs.positions.push(p_b.to_array());
            bufs.normals.push([0.0, 1.0, 0.0]);
            bufs.uvs.push([u_b, uv_v]);
            bufs.colors.push(color);
            bufs.tangents.push(tangent);
        }

        // Stations run from bow (`i`) toward stern (`i + 1`). Upward +Y CCW winding:
        // bow_l -> stern_l -> stern_r, bow_l -> stern_r -> bow_r.
        for i in 0..(stations.len() - 1) {
            let bow_l = base_vert + (i as u16) * 2;
            let bow_r = bow_l + 1;
            let aft_l = bow_l + 2;
            let aft_r = bow_l + 3;
            bufs.indices
                .extend_from_slice(&[bow_l, aft_l, aft_r, bow_l, aft_r, bow_r]);
        }
    }
}
