//! Optional ETGold AI-upscaled HD texture pack and authored PBR sidecar pack, downloaded from a
//! configured release host.

mod installer;
mod state;
#[cfg(test)]
mod tests;
mod view;

pub use installer::HdTextures;
pub(super) use installer::{can_manage, update_hd_textures_system};
pub(crate) use state::{
    ActivePackState, PackEdit, PackStatus, active_pack_state, cosmetic_pbr_pack_paks, enabled_paks,
    has_outdated_installed_pak,
};
pub(super) use state::{has_configured_release, pack_status};
pub(super) use view::{render_install_status, render_options, render_pack_info};
