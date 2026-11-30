//! W:ET command map & automap (ET:Legacy `cg_commandmap.c`, `cg_locations.c`).
//!
//! * [`MapCoords`]: worldspawn `mapcoordsmins` / `mapcoordsmaxs` and the world → map transform
//!   (`CG_TransformToCommandMapCoord`), with a bounding-box fallback when a map has none.
//! * [`CommandMapData`]: the `levelshots/<map>_cc` image, command map icons, and the
//!   [`LocationTable`] (location files / `target_location` entities, grid-coordinate fallback),
//!   reloaded whenever the map or VFS changes. Missing art falls back to procedural shapes.
//! * [`MapProjection`] / [`paint_map_background_with`] / [`paint_map_icons_with_options`]: the
//!   shared egui map painter used by the compass ([`crate::ui::compass`]), the expanded automap
//!   (`+mapexpand`), and the limbo command map.
//! * Live icon selection from `entnfo`, exact entity / `tinfo` positions, and spawn flags.

mod coords;
mod icons;
mod paint;
mod projection;
#[cfg(test)]
mod tests;

use bevy::prelude::*;

pub use coords::{
    AUTOMAP_COMMANDS, AutomapState, CommandMapData, LOC_FTEAM, LOC_KEEPUNKNOWN, LOC_SHOWCOORDS,
    LocationGrid, LocationTable, MapCoords, MapLocation, adjust_automap_zoom,
    handle_automap_commands_system, load_command_map_system, parse_location_file, parse_vec2,
    raw_map_name, register_automap_system, register_local_command, target_locations,
};
pub use icons::{
    LiveMapView, MapIcon, MapIconKind, MapIconPriority, PrimaryObjectiveSummary,
    classify_map_entity, collect_map_icons, collect_map_icons_into, format_map_distance,
    primary_objective_oids, primary_objective_summary,
};
pub use paint::{
    MapPaintOptions, MapPaintScratch, MapShape, MapTextures, limbo_command_map_with_time,
    map_textures_signature, objective_breathe_alpha, objective_pulse_ring,
    paint_map_background_with, paint_map_icons_with_options, priority_accent_color, team_color,
};
pub use projection::{
    MapProjection, clip_to_unit_uv, clip_to_unit_uv_into, compass_rotation_deg, hit_spawn, rotate,
};

#[cfg(test)]
use paint::CIRCLE_SEGMENTS;

/// `AUTOMAP_ZOOM`: default `cg_automapZoom`.
pub const AUTOMAP_ZOOM_DEFAULT: f32 = 5.159;
/// `CG_AdjustAutomapZoom` upper bound (`~1.2^11`).
pub const AUTOMAP_ZOOM_MAX: f32 = 7.43;
/// `CG_AdjustAutomapZoom` lower bound (`M_SQRT2 * 0.5`).
pub const AUTOMAP_ZOOM_MIN: f32 = std::f32::consts::SQRT_2 * 0.5;
/// `FLAGSIZE_NORMAL`: spawn flag size (and click box) on the limbo command map, in 640x480 units.
pub const FLAGSIZE_NORMAL: f32 = 32.0;

/// Icon art loaded once per VFS (missing files fall back to procedural shapes).
pub const MAP_ICON_PATHS: &[&str] = &[
    "gfx/2d/compass",
    "gfx/limbo/cm_flagaxis",
    "gfx/limbo/cm_flagallied",
    "gfx/limbo/cm_constaxis",
    "gfx/limbo/cm_constallied",
    "gfx/limbo/cm_dynamite",
    "gfx/limbo/cm_churchill",
    "sprites/landmine_axis",
    "sprites/landmine_allied",
    "sprites/cm_medic_revive",
    "sprites/fireteam",
    MORTAR_HIT_ICON,
];

/// `cgs.media.ccMortarHit`.
pub const MORTAR_HIT_ICON: &str = "gfx/limbo/cm_mort_hit";

/// Bevy plugin managing command-map assets and automap zoom/toggle commands.
pub struct CommandMapPlugin;

impl Plugin for CommandMapPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<CommandMapData>()
            .init_resource::<AutomapState>()
            .add_systems(Startup, register_automap_system)
            .add_systems(
                Update,
                (
                    // Reuses the stock images `load_ui_vfs_assets_system` decoded for this mount.
                    load_command_map_system.after(crate::ui::vfs_assets::load_ui_vfs_assets_system),
                    handle_automap_commands_system.after(crate::cmd::CmdSystems::Execute),
                ),
            );
    }
}
