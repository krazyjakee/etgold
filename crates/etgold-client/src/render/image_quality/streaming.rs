//! Distance / PVS driven HD texture mip streaming within the VRAM budget.

mod material_index;
mod mip_tail;
mod planner;
mod system;

#[cfg(test)]
mod tests;

pub use mip_tail::{
    PendingStreamRegistration, SidecarMapKind, StreamReloadSource, StreamSurfaceBound,
    StreamedMipTail, StreamedMipTailData,
};
#[cfg(test)]
pub use planner::TextureStreamEntry;
pub use planner::{StreamAction, TextureStreamingState};
pub use system::update_texture_streaming_system;
