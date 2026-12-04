//! The per-frame live entity reconciliation system (`CG_AddCEntity`).

mod entity_pass;
mod pool;
mod queries;

pub use self::entity_pass::sync_live_entities_system;
pub(super) use self::queries::{FrameView, SyncedEntity, VisualExtras};
