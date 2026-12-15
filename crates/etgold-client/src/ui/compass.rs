//! W:ET compass minimap & expanded automap (ET:Legacy `CG_DrawNewCompass`,
//! `CG_DrawAutoMap`, `CG_DrawExpandedAutoMap`).
//!
//! The always-on HUD compass minimap (bezel, GPU circular/square map disc, player FOV cone,
//! teammates, fireteam, objectives, spawn flags, landmines, mortar impact, cardinal markers, and
//! primary-objective caption) is rendered natively via `bevy_ui` (`CompassHudRoot` +
//! [`CompassMapMaterial`]), requiring zero `bevy_egui` work during pure gameplay.
//!
//! `MapZoomIn` / `MapZoomOut` change `cg_automapZoom`, `ToggleAutoMap` hides it, and holding
//! `+mapexpand` opens a centred north-up map with temporary wheel zoom and drag panning (drawn in
//! `EguiPrimaryContextPass`). Without a levelshot the map falls back to a dark disc with icons
//! only; without mapcoords it uses a spawn / objective bounding box.

mod expanded;
mod hud_nodes;
mod math;
#[cfg(test)]
mod tests;

use bevy::prelude::*;
use bevy::ui_render::prelude::UiMaterialPlugin;
use bevy_egui::EguiPrimaryContextPass;

use crate::ui::compass_material::{CompassMapMaterial, register_compass_map_shader};
pub use expanded::{CompassCache, render_compass_system};
pub use hud_nodes::CompassHudRoot;
use hud_nodes::{spawn_compass_hud_system, update_compass_hud_system};
pub use math::{
    AUTOMAP_ICON_SIZE, CARDINALS, COMPASS_CARDINAL_POINTS, COMPASS_DECOR,
    COMPASS_POINT_TOWARD_NORTH, COMPASS_SQUARE, CompassRect, EXPANDED_SIZE,
    active_capture_zone_bar_rect, active_capture_zone_bar_rect_stacked, bevy_priority_accent_color,
    bevy_team_color, compass_arrow_rotation_rad, compass_caption_rect, compass_icon_draw_order,
    compass_outer_inner_rects, compass_pass_flags, compass_screen_angle, compass_shape_clamp,
    compass_shape_contains, compass_shape_contains_disc, heading_deg, screen_dir, truncate_caption,
};

/// Bevy plugin for the native HUD compass minimap and on-demand expanded automap.
pub struct CompassPlugin;

impl Plugin for CompassPlugin {
    fn build(&self, app: &mut App) {
        register_compass_map_shader(app);
        // `UiMaterialPlugin` needs the asset server; headless apps keep the plain `bevy_ui` disc.
        if app.world().contains_resource::<AssetServer>()
            && !app.is_plugin_added::<UiMaterialPlugin<CompassMapMaterial>>()
        {
            app.add_plugins(UiMaterialPlugin::<CompassMapMaterial>::default());
        }
        app.add_systems(Startup, spawn_compass_hud_system)
            .add_systems(
                Update,
                update_compass_hud_system
                    .after(crate::ui::hud::layout_hud_system)
                    .after(crate::audio::runtime::run_announcer),
            )
            .add_systems(
                EguiPrimaryContextPass,
                render_compass_system.run_if(crate::ui::any_egui_overlay_visible),
            );
    }
}
