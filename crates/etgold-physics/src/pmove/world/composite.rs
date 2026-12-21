//! [`CompositeWorld`] and [`IndexedCompositeWorld`]: static [`ClipMap`] paired with
//! spatially-indexed dynamic entity colliders.

mod spatial;

use glam::Vec3;

use self::spatial::COMPOSITE_SPATIAL_CACHE;
pub use self::spatial::CompositeColliderIndex;
use super::{DynamicEntityCollider, PmoveWorld};
use crate::clipmap::{ClipMap, TraceResult};
use crate::collision_world::{CollisionWorld, LinkedEntity};
use crate::contents::ENTITYNUM_NONE;

/// World adapter combining a static [`ClipMap`] with a slice of dynamic entity colliders.
///
/// Its [`PmoveWorld::trace`] is ET's `CG_TraceCapsule` / `trap_TraceCapsule`: a world capsule
/// trace followed by `CG_ClipMoveToEntities(capsule = qtrue)` — capsule vs. temp box
/// ([`ClipMap::trace_temp_box_capsule`]) and capsule vs. inline model
/// (`CM_TransformedCapsuleTrace`). An empty `entities` slice gives
/// `CG_TraceCapsule_World` (spectators).
///
/// For hot loops that trace many times against the same collider set, prefer building a
/// caller-owned [`CompositeColliderIndex`] once per frame and calling
/// [`CompositeWorld::with_collider_index`] to skip per-trace collider slice comparison and
/// thread-local cache thrashing.
pub struct CompositeWorld<'a> {
    pub clipmap: &'a ClipMap,
    pub entities: &'a [DynamicEntityCollider],
}

impl<'a> CompositeWorld<'a> {
    /// Construct a [`CompositeWorld`] backed by the thread-local spatial cache.
    #[inline]
    #[must_use]
    pub const fn new(clipmap: &'a ClipMap, entities: &'a [DynamicEntityCollider]) -> Self {
        Self { clipmap, entities }
    }

    /// Construct an [`IndexedCompositeWorld`] backed by a caller-owned [`CompositeColliderIndex`],
    /// avoiding per-trace `O(E)` slice comparisons and thread-local cache thrashing.
    #[inline]
    #[must_use]
    pub const fn with_collider_index(
        clipmap: &'a ClipMap,
        index: &'a CompositeColliderIndex,
    ) -> IndexedCompositeWorld<'a> {
        IndexedCompositeWorld { clipmap, index }
    }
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

    fn sweep(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult {
        self.sweep_filtered(
            start,
            end,
            mins,
            maxs,
            ENTITYNUM_NONE,
            content_mask,
            capsule,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn sweep_filtered(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        pass_entity_num: i32,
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

        COMPOSITE_SPATIAL_CACHE.with_borrow_mut(|cache| {
            cache.sync(self.clipmap, self.entities);
            cache.sweep_prepared(
                self.clipmap,
                start,
                end,
                mins,
                maxs,
                pass_entity_num,
                content_mask,
                capsule,
                &mut best,
            );
        });

        best
    }

    fn point_contents_filtered(&self, point: Vec3, pass_entity_num: i32) -> u32 {
        let mut contents = self.clipmap.point_contents(point, 0);
        if self.entities.is_empty() || !point.is_finite() {
            return contents;
        }

        COMPOSITE_SPATIAL_CACHE.with_borrow_mut(|cache| {
            cache.sync(self.clipmap, self.entities);
            contents |= cache.point_contents_prepared(self.clipmap, point, pass_entity_num);
        });

        contents
    }
}

/// World adapter pairing a static [`ClipMap`] with a caller-owned [`CompositeColliderIndex`].
///
/// Semantically identical to [`CompositeWorld`], but skips per-trace `O(E)` collider slice
/// comparisons and thread-local spatial cache rebuilds when tracing repeatedly against the same
/// synchronized collider index.
pub struct IndexedCompositeWorld<'a> {
    pub clipmap: &'a ClipMap,
    pub index: &'a CompositeColliderIndex,
}

impl<'a> IndexedCompositeWorld<'a> {
    /// Construct an [`IndexedCompositeWorld`] from a static `clipmap` and pre-synced `index`.
    #[inline]
    #[must_use]
    pub const fn new(clipmap: &'a ClipMap, index: &'a CompositeColliderIndex) -> Self {
        Self { clipmap, index }
    }
}

impl IndexedCompositeWorld<'_> {
    /// `CG_Trace`: an axial box sweep against the world and the indexed dynamic colliders.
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

    fn sweep(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult {
        self.sweep_filtered(
            start,
            end,
            mins,
            maxs,
            ENTITYNUM_NONE,
            content_mask,
            capsule,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn sweep_filtered(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        pass_entity_num: i32,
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
        if best.all_solid || self.index.is_empty() || content_mask == 0 {
            return best;
        }

        self.index.sweep_prepared(
            self.clipmap,
            start,
            end,
            mins,
            maxs,
            pass_entity_num,
            content_mask,
            capsule,
            &mut best,
        );

        best
    }

    fn point_contents_filtered(&self, point: Vec3, pass_entity_num: i32) -> u32 {
        let mut contents = self.clipmap.point_contents(point, 0);
        if self.index.is_empty() || !point.is_finite() {
            return contents;
        }
        contents |= self
            .index
            .point_contents_prepared(self.clipmap, point, pass_entity_num);
        contents
    }
}

macro_rules! impl_composite_worlds {
    ($ty:ty) => {
        impl PmoveWorld for $ty {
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
                self.point_contents_filtered(point, ENTITYNUM_NONE)
            }
        }

        impl CollisionWorld for $ty {
            fn box_trace(
                &self,
                start: Vec3,
                end: Vec3,
                mins: Vec3,
                maxs: Vec3,
                model_idx: usize,
                content_mask: u32,
            ) -> TraceResult {
                self.clipmap
                    .box_trace(start, end, mins, maxs, model_idx, content_mask)
            }

            fn capsule_trace(
                &self,
                start: Vec3,
                end: Vec3,
                mins: Vec3,
                maxs: Vec3,
                model_idx: usize,
                content_mask: u32,
            ) -> TraceResult {
                self.clipmap
                    .capsule_trace(start, end, mins, maxs, model_idx, content_mask)
            }

            fn transformed_box_trace(
                &self,
                start: Vec3,
                end: Vec3,
                mins: Vec3,
                maxs: Vec3,
                model_idx: usize,
                content_mask: u32,
                origin: Vec3,
                angles_deg: Vec3,
            ) -> TraceResult {
                self.clipmap.transformed_box_trace(
                    start,
                    end,
                    mins,
                    maxs,
                    model_idx,
                    content_mask,
                    origin,
                    angles_deg,
                )
            }

            fn transformed_box_trace_with_basis(
                &self,
                start: Vec3,
                end: Vec3,
                mins: Vec3,
                maxs: Vec3,
                model_idx: usize,
                content_mask: u32,
                origin: Vec3,
                angles_deg: Vec3,
                basis: Option<[Vec3; 3]>,
            ) -> TraceResult {
                self.clipmap.transformed_trace_with_rotation(
                    start,
                    end,
                    mins,
                    maxs,
                    model_idx,
                    content_mask,
                    origin,
                    crate::clipmap::TransformRotation::from_angles_and_basis(angles_deg, basis),
                    false,
                    true,
                )
            }

            fn transformed_capsule_trace(
                &self,
                start: Vec3,
                end: Vec3,
                mins: Vec3,
                maxs: Vec3,
                model_idx: usize,
                content_mask: u32,
                origin: Vec3,
                angles_deg: Vec3,
            ) -> TraceResult {
                self.clipmap.transformed_capsule_trace(
                    start,
                    end,
                    mins,
                    maxs,
                    model_idx,
                    content_mask,
                    origin,
                    angles_deg,
                )
            }

            fn transformed_capsule_trace_with_basis(
                &self,
                start: Vec3,
                end: Vec3,
                mins: Vec3,
                maxs: Vec3,
                model_idx: usize,
                content_mask: u32,
                origin: Vec3,
                angles_deg: Vec3,
                basis: Option<[Vec3; 3]>,
            ) -> TraceResult {
                self.clipmap.transformed_trace_with_rotation(
                    start,
                    end,
                    mins,
                    maxs,
                    model_idx,
                    content_mask,
                    origin,
                    crate::clipmap::TransformRotation::from_angles_and_basis(angles_deg, basis),
                    true,
                    true,
                )
            }

            fn point_contents(&self, point: Vec3, model_idx: usize) -> u32 {
                self.clipmap.point_contents(point, model_idx)
            }

            fn transformed_point_contents(
                &self,
                point: Vec3,
                model_idx: usize,
                origin: Vec3,
                angles_deg: Vec3,
            ) -> u32 {
                self.clipmap
                    .transformed_point_contents(point, model_idx, origin, angles_deg)
            }

            fn transformed_point_contents_with_basis(
                &self,
                point: Vec3,
                model_idx: usize,
                origin: Vec3,
                angles_deg: Vec3,
                basis: Option<[Vec3; 3]>,
            ) -> u32 {
                self.clipmap.transformed_point_contents_with_rotation(
                    point,
                    model_idx,
                    origin,
                    crate::clipmap::TransformRotation::from_angles_and_basis(angles_deg, basis),
                )
            }

            fn num_inline_models(&self) -> usize {
                self.clipmap.num_models()
            }

            fn inline_model_bounds(&self, model_idx: usize) -> Option<(Vec3, Vec3)> {
                self.clipmap.model_bounds(model_idx)
            }

            fn entity_string(&self) -> &str {
                self.clipmap
                    .egw_world()
                    .map_or("", CollisionWorld::entity_string)
            }

            fn point_leafnum(&self, point: Vec3) -> usize {
                self.clipmap
                    .egw_world()
                    .map_or(0, |w| w.point_leafnum(point))
            }

            fn box_leafnums(&self, mins: Vec3, maxs: Vec3, max_leaves: usize) -> Vec<usize> {
                self.clipmap
                    .egw_world()
                    .map_or_else(Vec::new, |w| w.box_leafnums(mins, maxs, max_leaves))
            }

            fn box_leafnums_into(
                &self,
                mins: Vec3,
                maxs: Vec3,
                max_leaves: usize,
                out: &mut Vec<usize>,
            ) {
                if let Some(w) = self.clipmap.egw_world() {
                    w.box_leafnums_into(mins, maxs, max_leaves, out);
                } else {
                    out.clear();
                }
            }

            fn leaf_cluster(&self, leaf_num: usize) -> i32 {
                self.clipmap
                    .egw_world()
                    .map_or(-1, |w| w.leaf_cluster(leaf_num))
            }

            fn leaf_area(&self, leaf_num: usize) -> i32 {
                self.clipmap
                    .egw_world()
                    .map_or(-1, |w| w.leaf_area(leaf_num))
            }

            fn num_clusters(&self) -> usize {
                self.clipmap
                    .egw_world()
                    .map_or(0, CollisionWorld::num_clusters)
            }

            fn in_pvs(&self, p1: Vec3, p2: Vec3) -> bool {
                self.clipmap.egw_world().is_none_or(|w| w.in_pvs(p1, p2))
            }

            fn in_pvs_ignore_portals(&self, p1: Vec3, p2: Vec3) -> bool {
                self.clipmap
                    .egw_world()
                    .is_none_or(|w| w.in_pvs_ignore_portals(p1, p2))
            }

            fn cluster_pvs(&self, cluster: i32) -> Option<&[u8]> {
                self.clipmap
                    .egw_world()
                    .and_then(|w| w.cluster_pvs(cluster))
            }

            fn adjust_area_portal_state(&mut self, _area1: i32, _area2: i32, _open: bool) {}

            fn areas_connected(&self, area1: i32, area2: i32) -> bool {
                self.clipmap
                    .egw_world()
                    .is_none_or(|w| w.areas_connected(area1, area2))
            }

            fn write_area_bits(&self, area: i32, out: &mut [u8]) -> usize {
                if let Some(w) = self.clipmap.egw_world() {
                    w.write_area_bits(area, out)
                } else {
                    out.fill(0);
                    out.len().min(crate::collision_world::MAX_MAP_AREA_BYTES)
                }
            }

            fn link_entity(&mut self, _entity: LinkedEntity) {}

            fn unlink_entity(&mut self, _entity_num: i32) {}

            fn entities_in_box(&self, _mins: Vec3, _maxs: Vec3, _max_count: usize) -> Vec<i32> {
                Vec::new()
            }

            fn trace_world_and_entities(
                &self,
                start: Vec3,
                end: Vec3,
                mins: Vec3,
                maxs: Vec3,
                pass_entity_num: i32,
                content_mask: u32,
                capsule: bool,
            ) -> TraceResult {
                self.sweep_filtered(
                    start,
                    end,
                    mins,
                    maxs,
                    pass_entity_num,
                    content_mask,
                    capsule,
                )
            }

            fn point_contents_world_and_entities(&self, point: Vec3, pass_entity_num: i32) -> u32 {
                self.point_contents_filtered(point, pass_entity_num)
            }
        }
    };
}

impl_composite_worlds!(CompositeWorld<'_>);
impl_composite_worlds!(IndexedCompositeWorld<'_>);
