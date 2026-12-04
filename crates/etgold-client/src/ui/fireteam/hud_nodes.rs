//! Native `bevy_ui` compact fireteam overlay box and 3D-projected overhead fireteam sprites.
//!
//! Replaces the always-on egui fireteam HUD elements so pure gameplay with an active fireteam
//! executes zero `bevy_egui` work.

mod layout;
mod sprites;
mod sync;

pub(super) use layout::spawn_fireteam_hud_system;
pub use layout::{
    FireteamOverlayRoot, FireteamProceduralArt, FireteamSpritesRoot, fireteam_overlay_geometry,
    format_rally_status_bevy, procedural_fireteam_diamond_image, status_bevy_color,
};
pub(super) use sprites::update_fireteam_sprites_system;
pub(super) use sync::update_fireteam_hud_system;
