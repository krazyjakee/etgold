//! Collision worlds for `bg_pmove`: `pm->trace` / `pm->pointcontents` over the static
//! [`ClipMap`] plus dynamic entity colliders (`CG_TraceCapsule`, `CG_ClipMoveToEntities`).

use glam::Vec3;

use crate::clipmap::{ClipMap, ModelWorldBounds, TraceResult};
use crate::vehicle::{oriented_box_world_bounds, point_in_oriented_box, trace_oriented_box};

/// Collision query interface required by `bg_pmove` (implemented by [`ClipMap`] and dynamic worlds).
pub trait PmoveWorld {
    /// `pm->trace`: sweep the player volume `[mins, maxs]` from `start` to `end` against world &
    /// dynamic colliders.
    ///
    /// ET always installs capsule traces here (`g_active.c`: `pm.trace = trap_TraceCapsule`,
    /// `cg_predict.c`: `cg_pmove.trace = CG_TraceCapsule`), and every `bg_pmove` trace —
    /// including the prone `PM_TraceLegs` / `PM_TraceHead` body traces, which are handed
    /// `pm->trace` — goes through it, so the provided implementations sweep the capsule fitted
    /// to `[mins, maxs]` ([`ClipMap::capsule_trace`]).
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult;

    /// Query combined `CONTENTS_*` flags at a single Z-up world point.
    fn point_contents(&self, point: Vec3) -> u32;
}

impl PmoveWorld for ClipMap {
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        self.capsule_trace(start, end, mins, maxs, 0, content_mask)
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        self.point_contents(point, 0)
    }
}

/// Dynamic entity collider (inline rotated brush model, axis-aligned temp box or oriented vehicle
/// hull box) for [`CompositeWorld`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DynamicEntityCollider {
    /// Axis-aligned dynamic entity bounding box (other players, crates, ammo packs).
    TempBox {
        entity_num: i32,
        origin: Vec3,
        mins: Vec3,
        maxs: Vec3,
        contents: u32,
    },
    /// Translated & rotated inline BSP brush submodel (`*1`, `*2`, doors, tanks, bridges).
    InlineModel {
        entity_num: i32,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    },
    /// Box `[mins, maxs]` rotated by `angles_deg` around `origin` (ETGold drivable vehicle
    /// hulls, #86 / #87): the same shape the server traces via
    /// [`crate::vehicle::trace_oriented_box`].
    OrientedBox {
        entity_num: i32,
        origin: Vec3,
        angles_deg: Vec3,
        mins: Vec3,
        maxs: Vec3,
        contents: u32,
    },
}

impl DynamicEntityCollider {
    /// Entity number this collider belongs to.
    #[must_use]
    pub const fn entity_num(&self) -> i32 {
        match *self {
            Self::TempBox { entity_num, .. }
            | Self::InlineModel { entity_num, .. }
            | Self::OrientedBox { entity_num, .. } => entity_num,
        }
    }
}

/// World adapter combining a static [`ClipMap`] with a slice of dynamic entity colliders.
///
/// Its [`PmoveWorld::trace`] is ET's `CG_TraceCapsule` / `trap_TraceCapsule`: a world capsule
/// trace followed by `CG_ClipMoveToEntities(capsule = qtrue)` — capsule vs. temp box
/// ([`ClipMap::trace_temp_box_capsule`]) and capsule vs. inline model
/// (`CM_TransformedCapsuleTrace`). An empty `entities` slice gives
/// `CG_TraceCapsule_World` (spectators).
pub struct CompositeWorld<'a> {
    pub clipmap: &'a ClipMap,
    pub entities: &'a [DynamicEntityCollider],
}

impl CompositeWorld<'_> {
    /// `CG_Trace`: an axial box sweep against the world and the dynamic colliders
    /// (`CG_ClipMoveToEntities(capsule = qfalse)`), as the camera traces use (third-person
    /// camera, view shake).
    #[must_use]
    pub fn box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        self.sweep(start, end, mins, maxs, content_mask, false)
    }

    #[allow(clippy::too_many_lines)]
    fn sweep(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult {
        let mut best = if capsule {
            self.clipmap
                .capsule_trace(start, end, mins, maxs, 0, content_mask)
        } else {
            self.clipmap
                .box_trace(start, end, mins, maxs, 0, content_mask)
        };
        if best.all_solid || self.entities.is_empty() || content_mask == 0 {
            return best;
        }

        // Conservative world-space sweep AABB enclosing the traced box/capsule plus padding.
        let offset = (mins + maxs) * 0.5;
        let sym_maxs = maxs - offset;
        let sym_mins = mins - offset;
        let radius = sym_maxs.x.min(sym_maxs.z);
        let half_ext = sym_mins
            .abs()
            .max(sym_maxs.abs())
            .max(Vec3::new(radius, radius, sym_maxs.z));
        let start_c = start + offset;
        let end_c = end + offset;
        let trace_mins = start_c.min(end_c) - half_ext - Vec3::splat(2.0);
        let trace_maxs = start_c.max(end_c) + half_ext + Vec3::splat(2.0);
        let model_trace_mins = trace_mins - Vec3::splat(2.0);
        let model_trace_maxs = trace_maxs + Vec3::splat(2.0);

        for entity in self.entities {
            let mut candidate = match *entity {
                DynamicEntityCollider::TempBox {
                    entity_num,
                    origin,
                    mins: box_mins,
                    maxs: box_maxs,
                    contents,
                } => {
                    if (contents & content_mask) == 0 {
                        continue;
                    }
                    let wmin = origin + box_mins;
                    let wmax = origin + box_maxs;
                    if trace_maxs.x < wmin.x
                        || trace_mins.x > wmax.x
                        || trace_maxs.y < wmin.y
                        || trace_mins.y > wmax.y
                        || trace_maxs.z < wmin.z
                        || trace_mins.z > wmax.z
                    {
                        continue;
                    }
                    let sweep_box = if capsule {
                        ClipMap::trace_temp_box_capsule
                    } else {
                        ClipMap::trace_temp_box
                    };
                    let mut tr =
                        sweep_box(start, end, mins, maxs, origin, box_mins, box_maxs, contents);
                    if tr.fraction < 1.0 || tr.start_solid || tr.all_solid {
                        tr.entity_num = entity_num;
                    }
                    tr
                }
                DynamicEntityCollider::InlineModel {
                    entity_num,
                    model_idx,
                    origin,
                    angles_deg,
                } => {
                    match self
                        .clipmap
                        .model_conservative_world_bounds(model_idx, origin, angles_deg)
                    {
                        ModelWorldBounds::Bounds(wmin, wmax) => {
                            if model_trace_maxs.x < wmin.x
                                || model_trace_mins.x > wmax.x
                                || model_trace_maxs.y < wmin.y
                                || model_trace_mins.y > wmax.y
                                || model_trace_maxs.z < wmin.z
                                || model_trace_mins.z > wmax.z
                            {
                                continue;
                            }
                        }
                        ModelWorldBounds::Missing => continue,
                        ModelWorldBounds::Unbounded => {}
                    }
                    let mut tr = self.clipmap.transformed_trace_unchecked_bounds(
                        start,
                        end,
                        mins,
                        maxs,
                        model_idx,
                        content_mask,
                        origin,
                        angles_deg,
                        capsule,
                    );
                    if tr.fraction < 1.0 || tr.start_solid || tr.all_solid {
                        tr.entity_num = entity_num;
                    }
                    tr
                }
                DynamicEntityCollider::OrientedBox {
                    entity_num,
                    origin,
                    angles_deg,
                    mins: box_mins,
                    maxs: box_maxs,
                    contents,
                } => {
                    if (contents & content_mask) == 0 {
                        continue;
                    }
                    let (wmin, wmax) =
                        oriented_box_world_bounds(origin, angles_deg, box_mins, box_maxs);
                    if trace_maxs.x < wmin.x
                        || trace_mins.x > wmax.x
                        || trace_maxs.y < wmin.y
                        || trace_mins.y > wmax.y
                        || trace_maxs.z < wmin.z
                        || trace_mins.z > wmax.z
                    {
                        continue;
                    }
                    let mut tr = trace_oriented_box(
                        start, end, mins, maxs, origin, angles_deg, box_mins, box_maxs, contents,
                        capsule,
                    );
                    if tr.fraction < 1.0 || tr.start_solid || tr.all_solid {
                        tr.entity_num = entity_num;
                    }
                    tr
                }
            };

            if candidate.all_solid {
                candidate.start_solid = true;
                return candidate;
            }
            if candidate.start_solid {
                best.start_solid = true;
            }
            if candidate.fraction < best.fraction {
                let old_start_solid = best.start_solid;
                best = candidate;
                best.start_solid |= old_start_solid;
            }
        }

        best
    }
}

impl PmoveWorld for CompositeWorld<'_> {
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        self.sweep(start, end, mins, maxs, content_mask, true)
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        let mut contents = self.clipmap.point_contents(point, 0);
        if self.entities.is_empty() {
            return contents;
        }
        let point_min = point - Vec3::splat(2.0);
        let point_max = point + Vec3::splat(2.0);
        for entity in self.entities {
            match *entity {
                DynamicEntityCollider::TempBox {
                    origin,
                    mins,
                    maxs,
                    contents: box_contents,
                    ..
                } => {
                    if box_contents == 0 {
                        continue;
                    }
                    let wmin = origin + mins;
                    let wmax = origin + maxs;
                    if point.x >= wmin.x
                        && point.x <= wmax.x
                        && point.y >= wmin.y
                        && point.y <= wmax.y
                        && point.z >= wmin.z
                        && point.z <= wmax.z
                    {
                        contents |= box_contents;
                    }
                }
                DynamicEntityCollider::InlineModel {
                    model_idx,
                    origin,
                    angles_deg,
                    ..
                } => {
                    match self
                        .clipmap
                        .model_conservative_world_bounds(model_idx, origin, angles_deg)
                    {
                        ModelWorldBounds::Bounds(wmin, wmax) => {
                            if point_max.x < wmin.x
                                || point_min.x > wmax.x
                                || point_max.y < wmin.y
                                || point_min.y > wmax.y
                                || point_max.z < wmin.z
                                || point_min.z > wmax.z
                            {
                                continue;
                            }
                        }
                        ModelWorldBounds::Missing => continue,
                        ModelWorldBounds::Unbounded => {}
                    }
                    contents |= self.clipmap.transformed_point_contents_unchecked_bounds(
                        point, model_idx, origin, angles_deg,
                    );
                }
                DynamicEntityCollider::OrientedBox {
                    origin,
                    angles_deg,
                    mins,
                    maxs,
                    contents: box_contents,
                    ..
                } => {
                    if box_contents != 0
                        && point_in_oriented_box(point, origin, angles_deg, mins, maxs)
                    {
                        contents |= box_contents;
                    }
                }
            }
        }
        contents
    }
}
