//! Server-side spatial & line-of-sight interest management, priority accumulator, MTU byte-budget
//! packing, Protocol 84 carry-forward assembly, coarse out-of-sight sound quantization, and
//! persistent-worker-pool parallel batch evaluation.
//!
//! All spatial coordinates remain in native id Tech 3 **right-handed Z-up `f32`** (`glam::Vec3`).

mod grid;
mod los;
mod mtu;
mod pool;
mod priority;
#[cfg(test)]
mod tests;

pub use grid::{
    DEFAULT_CELL_SIZE, EntityTeam, ObserverChaseCamera, ObserverView, SpatialGrid, TrackedEntity,
};
pub(crate) use los::TickContext;
pub use los::{
    COARSE_SOUND_QUANT_STEP, ENEMY_LOS_PADDING, LOS_OPAQUE_MASK, QuantizedSoundOrigin,
    is_enemy_visible, quantize_out_of_sight_sound_origin, route_sound_origin_for_observer,
};
pub use mtu::{
    AssembledSnapshotEntities, DEFAULT_MTU_PAYLOAD_LIMIT, DEFAULT_MTU_TRAILER_RESERVE,
    DEFAULT_SNAPSHOT_MTU_BUDGET, DynamicMtuBudget, measure_delta_entity_bits, remaining_mtu_budget,
};
pub use pool::{InterestEngine, InterestWorkerPool, evaluate_interest_parallel};
pub(crate) use priority::{WorkerScratch, evaluate_observer_with_dynamic_mtu_raw_into};
pub use priority::{
    ClientInterestState, FAR_ENTITY_DISTANCE, InterestResult, NEAR_ENTITY_DISTANCE,
    evaluate_observer_interest, select_entities_for_observer, select_entities_with_dynamic_mtu,
};
