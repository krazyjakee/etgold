//! Collision worlds for `bg_pmove`: `pm->trace` / `pm->pointcontents` over the static
//! [`crate::clipmap::ClipMap`] plus dynamic entity colliders (`CG_TraceCapsule`,
//! `CG_ClipMoveToEntities`).

mod composite;

use glam::Vec3;

use crate::clipmap::{ClipMap, TraceResult};

pub use composite::{CompositeColliderIndex, CompositeWorld, IndexedCompositeWorld};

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
    /// Box `[mins, maxs]` rotated by `angles_deg` around `origin` (drivable vehicle hulls):
    /// the same shape the server traces via [`crate::vehicle::trace_oriented_box`].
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
