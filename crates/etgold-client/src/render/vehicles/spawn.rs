mod rig;
mod sync;

#[cfg(test)]
pub(super) use rig::{spawn_stock_md3_vehicle_rig, spawn_vehicle_rig};
pub use sync::{VehicleSyncScratch, VehicleVisualRoot, sync_vehicle_entities_system};
#[cfg(test)]
pub(super) use sync::{resolve_rider_entities, seat_translation_on_hull};
