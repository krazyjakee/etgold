//! Server-side and generic collision world abstraction ([`CollisionWorld`]) plus the IBSP v47
//! implementation ([`IbspCollisionWorld`]).
//!
//! All spatial coordinates remain in native id Tech 3 **right-handed Z-up `f32`** (`glam::Vec3`).

use glam::Vec3;

use crate::clipmap::TraceResult;
use crate::pmove::PmoveWorld;

mod entity_index;
mod ibsp;
mod portals;
mod trait_def;

#[cfg(test)]
mod tests;

pub(crate) use entity_index::{LinkedEntityIndex, dda_traverse_2d};
pub use ibsp::IbspCollisionWorld;
pub(crate) use portals::{
    AreaPortalGraph, point_contents_world_and_linked_entities, trace_world_and_linked_entities,
};
pub use trait_def::{
    CollisionWorld, LinkedEntity, MAX_AREA_PORTALS, MAX_LINKED_ENTITY_INDEX, MAX_MAP_AREA_BYTES,
};

/// Adapts a [`CollisionWorld`] into a [`PmoveWorld`] while ignoring `pass_entity_num`.
pub struct CollisionWorldPmoveAdapter<'a> {
    pub world: &'a dyn CollisionWorld,
    pub pass_entity_num: i32,
}

impl<'a> CollisionWorldPmoveAdapter<'a> {
    #[must_use]
    pub const fn new(world: &'a dyn CollisionWorld, pass_entity_num: i32) -> Self {
        Self {
            world,
            pass_entity_num,
        }
    }
}

impl PmoveWorld for CollisionWorldPmoveAdapter<'_> {
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        self.world.trace_world_and_entities(
            start,
            end,
            mins,
            maxs,
            self.pass_entity_num,
            content_mask,
            true,
        )
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        self.world
            .point_contents_world_and_entities(point, self.pass_entity_num)
    }
}
