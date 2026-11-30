//! Per-entity skeletal `.mds` and vertex `.md3`/`.mdc` frame animation (`CG_Mover`, `CG_Gamemodel`,
//! `CG_Trap` flagpoles, propellers, and mine marker flags).

use std::sync::Arc;

use bevy::prelude::*;
use etgold_cgame::entity_const::{
    ET_ALARMBOX, ET_CONSTRUCTIBLE_MARKER, ET_GAMEMODEL, ET_MOVER, ET_TRAP,
};
use etgold_models::{Md3Model, MdsModel, SkeletonPose};
use etgold_net::EntityState;

use crate::render::models::update_bevy_mesh_positions_normals_in_place;

/// `CG_Trap` `multi_flagpoleAnims` frame interval (`1000 / 15` ms).
const TRAP_FLAGPOLE_FRAME_MS: i32 = 1000 / 15;
/// `CG_Trap` `multi_flagpoleAnims`: `(first_frame, num_frames, loops)`.
const MULTI_FLAGPOLE_ANIMS: [(i32, i32, bool); 9] = [
    (0, 1, false),    // 0: no flags, idle
    (0, 15, false),   // 1: axis flag rising
    (490, 15, false), // 2: allied flag rising
    (20, 211, true),  // 3: axis flag raised
    (255, 211, true), // 4: allied flag raised
    (235, 15, false), // 5: axis switching to allied
    (470, 15, false), // 6: allied switching to axis
    (510, 15, false), // 7: axis flag falling
    (530, 15, false), // 8: allied flag falling
];

/// Runtime animation state for a spawned legacy `.mds` skeletal entity so frame updates skin
/// vertex buffers in place without reallocating `Mesh` assets or scratch buffers.
#[derive(Component, Debug)]
pub struct MdsModelInstance {
    pub(super) model: Arc<MdsModel>,
    surfaces: Vec<(usize, Handle<Mesh>)>,
    pub(super) last_frame: usize,
    /// Reused bone palette of the last evaluated frame.
    pose: SkeletonPose,
    /// Reused skinned positions / normals of one surface.
    positions: Vec<glam::Vec3>,
    normals: Vec<glam::Vec3>,
}

impl MdsModelInstance {
    pub(super) fn new(model: Arc<MdsModel>, surfaces: Vec<(usize, Handle<Mesh>)>) -> Self {
        Self {
            model,
            surfaces,
            last_frame: 0,
            pose: SkeletonPose {
                bone_matrices: Vec::new(),
            },
            positions: Vec::new(),
            normals: Vec::new(),
        }
    }

    /// Skins every surface at `frame` into its mesh in place (`false` when the pose fails).
    pub(super) fn skin_frame(&mut self, frame: usize, meshes: &mut Assets<Mesh>) -> bool {
        let Self {
            model,
            surfaces,
            pose,
            positions,
            normals,
            ..
        } = self;
        if model
            .evaluate_pose_into(
                frame,
                frame,
                0.0,
                frame,
                frame,
                0.0,
                glam::Vec3::ZERO,
                &mut pose.bone_matrices,
            )
            .is_err()
        {
            return false;
        }
        for (surf_idx, handle) in surfaces.iter() {
            if model
                .skin_surface_into(*surf_idx, pose, positions, normals)
                .is_ok()
                && let Some(mut mesh) = meshes.get_mut(handle)
            {
                update_bevy_mesh_positions_normals_in_place(&mut mesh, positions, normals);
            }
        }
        true
    }
}

/// `CG_Trap` capture-and-hold flagpole animation for `teamNum == 1`.
/// Out-of-range `frame` values fall back safely to fixed frame 0.
#[must_use]
pub fn trap_flagpole_anim(frame: i32) -> FrameAnim {
    let Some(&(first, count, loops)) = usize::try_from(frame)
        .ok()
        .and_then(|idx| MULTI_FLAGPOLE_ANIMS.get(idx))
    else {
        return FrameAnim::Fixed(0);
    };
    FrameAnim::Loop {
        first,
        count,
        frame_ms: TRAP_FLAGPOLE_FRAME_MS,
        offset: 0,
        stop_at_end: false,
        hold_last: !loops,
        restart_token: 0,
    }
}

/// How a live vertex model picks its frames (`refEntity_t` `frame` / `oldframe` / `backlerp`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameAnim {
    /// `ent.frame = s->frame` (`CG_General`, `CG_Mover` without `torsoAnim`).
    Fixed(i32),
    /// A `cent->lerpFrame` loop: `count` frames from `first` at `frame_ms` per frame, shown
    /// `offset` frames ahead (`CG_Mover` / `CG_Gamemodel` `torsoAnim` loops, `CG_Trap` capture
    /// flags, propellers, mine marker flags).
    Loop {
        first: i32,
        count: i32,
        frame_ms: i32,
        offset: i32,
        /// `ET_GAMEMODEL` `teamNum == 1`: stop advancing at the end of the loop.
        stop_at_end: bool,
        /// `ET_GAMEMODEL` `clientNum != 0` or one-shot `ET_TRAP` flag transitions: hold the
        /// last frame instead of looping.
        hold_last: bool,
        /// Restart token (`s.anim_movetype` for scripted movers / game models); changing this
        /// while not stopped restarts the clip from `first` even when the frame range is
        /// unchanged (`CG_Mover` / `CG_Gamemodel`).
        restart_token: i32,
    },
}

impl FrameAnim {
    /// Animation sequence for `e_type` and `s`:
    /// - `ET_TRAP` with `teamNum == 1`: `CG_Trap` `multi_flagpoleAnims[frame]`.
    /// - `ET_GAMEMODEL` / `ET_MOVER` / `ET_ALARMBOX` / `ET_CONSTRUCTIBLE_MARKER` with
    ///   `torsoAnim > 0 && weapon > 0`: `CG_Mover` / `CG_Gamemodel` `torsoAnim` loop.
    /// - Everything else: fixed `s.frame`.
    #[must_use]
    pub fn for_entity(e_type: i32, s: &EntityState) -> Self {
        if e_type == ET_TRAP && s.team_num == 1 {
            return trap_flagpole_anim(s.frame);
        }
        let looping = s.torso_anim > 0
            && s.weapon > 0
            && matches!(
                e_type,
                ET_GAMEMODEL | ET_MOVER | ET_ALARMBOX | ET_CONSTRUCTIBLE_MARKER
            );
        if !looping {
            return Self::Fixed(s.frame);
        }
        let gamemodel = e_type == ET_GAMEMODEL;
        Self::Loop {
            first: s.legs_anim.max(0),
            count: s.torso_anim,
            frame_ms: s.weapon,
            offset: s.frame,
            stop_at_end: gamemodel && s.team_num == 1,
            hold_last: gamemodel && s.client_num != 0,
            restart_token: s.anim_movetype,
        }
    }
}

/// Active loop clip identity tracked by [`ModelFrameLerp`] to detect range changes and
/// `animMovetype` restarts without resetting continuous loops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ActiveLoop {
    first: i32,
    count: i32,
    frame_ms: i32,
    offset: i32,
    hold_last: bool,
    restart_token: i32,
}

/// `cent->lerpFrame` of a looping live vertex model.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ModelFrameLerp {
    frame: i32,
    old_frame: i32,
    frame_time: i32,
    old_frame_time: i32,
    active: Option<ActiveLoop>,
}

impl ModelFrameLerp {
    /// Advances the lerp to `now_ms` and returns `(old_frame, frame, backlerp)` (mirrors the
    /// `cg.time >= cent->lerpFrame.frameTime` loops of `CG_Mover` / `CG_Gamemodel` / `CG_Trap`).
    pub fn advance(&mut self, anim: FrameAnim, now_ms: i32) -> (i32, i32, f32) {
        let (first, count, frame_ms, offset, stop_at_end, hold_last, restart_token) = match anim {
            FrameAnim::Fixed(frame) => {
                self.active = None;
                return (frame.max(0), frame.max(0), 0.0);
            }
            FrameAnim::Loop {
                first,
                count,
                frame_ms,
                offset,
                stop_at_end,
                hold_last,
                restart_token,
            } => (
                first.max(0),
                count.max(1),
                frame_ms.max(1),
                offset,
                stop_at_end,
                hold_last,
                restart_token,
            ),
        };
        let end = first.saturating_add(count);
        let norm_offset = offset.rem_euclid(count);
        let terminal = if stop_at_end && !hold_last && norm_offset > 0 {
            end - norm_offset
        } else {
            end - 1
        };
        let next_active = ActiveLoop {
            first,
            count,
            frame_ms,
            offset,
            hold_last,
            restart_token,
        };
        let should_reset = match self.active {
            None => true,
            Some(prev) => {
                let range_changed = prev.first != next_active.first
                    || prev.count != next_active.count
                    || prev.frame_ms != next_active.frame_ms
                    || prev.offset != next_active.offset
                    || prev.hold_last != next_active.hold_last;
                let restarted = !stop_at_end && prev.restart_token != next_active.restart_token;
                range_changed || restarted
            }
        };
        if should_reset {
            *self = Self {
                frame: first,
                old_frame: first,
                frame_time: now_ms,
                old_frame_time: now_ms,
                active: Some(next_active),
            };
        } else if !stop_at_end && let Some(active) = &mut self.active {
            active.restart_token = restart_token;
        }
        // Guard against clock rewind (demo seek / server restart).
        if now_ms < self.old_frame_time {
            self.frame_time = now_ms;
            self.old_frame_time = now_ms;
            self.old_frame = self.frame;
        }
        let stops = hold_last || stop_at_end;
        // Skip whole missed loops (PVS culling, long pauses) instead of replaying every frame.
        let period = i64::from(frame_ms) * i64::from(count);
        let gap = i64::from(now_ms) - i64::from(self.frame_time);
        if gap > period {
            if stops {
                self.frame = terminal;
                self.old_frame = terminal;
                self.frame_time = now_ms;
                self.old_frame_time = now_ms;
            } else {
                let skip = (gap / period) * period;
                self.frame_time = (i64::from(self.frame_time) + skip)
                    .clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                    as i32;
            }
        }
        if now_ms >= self.frame_time {
            if stops && self.frame == terminal {
                self.old_frame = terminal;
                self.frame_time = now_ms;
                self.old_frame_time = now_ms;
            } else {
                while now_ms >= self.frame_time {
                    if stops && self.frame == terminal {
                        self.old_frame = terminal;
                        self.frame_time = now_ms;
                        self.old_frame_time = now_ms;
                        break;
                    }
                    self.old_frame_time = self.frame_time;
                    self.old_frame = self.frame;
                    let Some(next_time) = self.frame_time.checked_add(frame_ms) else {
                        self.frame_time = now_ms;
                        self.old_frame_time = now_ms;
                        break;
                    };
                    self.frame_time = next_time;
                    self.frame += 1;
                    if self.frame >= end {
                        if hold_last {
                            self.frame = end - 1;
                            self.old_frame = end - 1;
                            self.frame_time = now_ms;
                            self.old_frame_time = now_ms;
                            break;
                        }
                        self.frame = first;
                    }
                }
            }
        }
        let backlerp = if self.frame_time == self.old_frame_time {
            0.0
        } else {
            let num = (i64::from(now_ms) - i64::from(self.old_frame_time)) as f32;
            let den = (i64::from(self.frame_time) - i64::from(self.old_frame_time)) as f32;
            1.0 - num / den
        };
        let wrap = |f: i32| first + (f - first).rem_euclid(count);
        (
            wrap(self.old_frame + norm_offset).max(0),
            wrap(self.frame + norm_offset).max(0),
            backlerp.clamp(0.0, 1.0),
        )
    }
}

/// Per-entity vertex buffers of an animated (multi-frame) live `.md3` / `.mdc` model, re-lerped
/// in place when its frame / backlerp changes. Single-frame models keep sharing the cached
/// `LiveModelParts`.
#[derive(Component, Debug)]
pub struct VertexModelInstance {
    pub(super) model: Arc<Md3Model>,
    pub(super) surfaces: Vec<(usize, Handle<Mesh>)>,
    pub(super) lerp: ModelFrameLerp,
    pub(super) last: Option<(usize, usize, u16)>,
    pub(super) positions: Vec<glam::Vec3>,
    pub(super) normals: Vec<glam::Vec3>,
}

/// `backlerp` buckets of [`VertexModelInstance`] re-uploads (6 substeps per keyframe).
const VERTEX_BACKLERP_STEPS: f32 = 6.0;

impl VertexModelInstance {
    /// Advances `anim` to `now_ms` and re-lerps the surfaces when the pose changed; returns the
    /// `(old_frame, frame, backlerp)` drawn (`trap_R_LerpTag` input of attached children).
    pub(super) fn animate(
        &mut self,
        anim: FrameAnim,
        now_ms: i32,
        meshes: &mut Assets<Mesh>,
    ) -> (i32, i32, f32) {
        let (old, frame, backlerp) = self.lerp.advance(anim, now_ms);
        let last = self.model.frames.len().saturating_sub(1);
        let (o, f) = ((old as usize).min(last), (frame as usize).min(last));
        let q = (backlerp * VERTEX_BACKLERP_STEPS).round() as u16;
        let key = if o == f || q == 0 {
            (f, f, 0)
        } else {
            (o, f, q)
        };
        if self.last != Some(key) {
            self.last = Some(key);
            let back = f32::from(key.2) / VERTEX_BACKLERP_STEPS;
            for (idx, handle) in &self.surfaces {
                let Some(surface) = self.model.surfaces.get(*idx) else {
                    continue;
                };
                let n = surface.num_frames.saturating_sub(1);
                if self
                    .model
                    .evaluate_surface_into(
                        *idx,
                        key.0.min(n),
                        key.1.min(n),
                        back,
                        &mut self.positions,
                        &mut self.normals,
                    )
                    .is_ok()
                    && let Some(mut mesh) = meshes.get_mut(handle)
                {
                    update_bevy_mesh_positions_normals_in_place(
                        &mut mesh,
                        &self.positions,
                        &self.normals,
                    );
                }
            }
        }
        (old, frame, backlerp)
    }
}
