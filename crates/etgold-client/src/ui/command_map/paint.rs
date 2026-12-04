//! egui map painter shared by the compass, the expanded automap and the limbo command map.

mod icons;
mod limbo;
mod territory;
#[cfg(test)]
mod tests;
mod textures;

#[cfg(test)]
pub(super) use self::icons::objective_pulse_ring;
pub use self::icons::{
    MapPaintOptions, objective_breathe_alpha, paint_map_icons, priority_accent_color,
};
pub use self::limbo::{
    LimboMapClick, LimboMapFeedback, LimboRecentClick, SPAWN_BANNER_SECS, SPAWN_RIPPLE_SECS,
    limbo_command_map, limbo_command_map_interactive, limbo_command_map_with_territory,
};
pub(crate) use self::limbo::{
    paint_click_ripple_at, paint_spawn_reticle, paint_spawn_status_banner,
};
pub use self::territory::{
    TerritoryLinkStyle, TerritoryOverlayPaintStats, classify_territory_link,
    paint_active_capture_zone_bar, paint_territory_overlay, territory_link_stroke,
    territory_owner_color,
};
#[cfg(test)]
pub(super) use self::textures::{CIRCLE_SEGMENTS, map_textures_signature};
pub use self::textures::{
    MapPaintScratch, MapShape, MapTextures, paint_map_background, team_color,
};
