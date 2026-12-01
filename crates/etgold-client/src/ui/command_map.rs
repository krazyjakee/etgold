//! W:ET command map & automap (ET:Legacy `cg_commandmap.c`, `cg_locations.c`).
//!
//! * [`MapCoords`]: worldspawn `mapcoordsmins` / `mapcoordsmaxs` and the world → map transform
//!   (`CG_TransformToCommandMapCoord`), with a bounding-box fallback when a map has none.
//! * [`CommandMapData`]: the `levelshots/<map>_cc` image, command map icons, and the
//!   [`LocationTable`] (location files / `target_location` entities, grid-coordinate fallback),
//!   reloaded whenever the map or VFS changes. Missing art falls back to procedural shapes.
//! * [`MapProjection`] / [`paint_map_background`] / [`paint_map_icons`]: the shared egui map
//!   painter used by the compass ([`crate::ui::compass`]), the expanded automap (`+mapexpand`)
//!   and the limbo command map.
//! * Live icon selection from `entnfo`, exact entity / `tinfo` positions and spawn flags.

use std::collections::HashMap;
use std::sync::Arc;

use bevy::prelude::*;
use etgold_cgame::CGameState;
use etgold_cgame::entity_types::{ET_MISSILE, ET_PLAYER};
pub use etgold_cgame::locations::{
    LOC_FTEAM, LOC_KEEPUNKNOWN, LOC_SHOWCOORDS, LocationGrid, MapLocation, parse_location_file,
};
use etgold_cvar::CvarFlags;
use etgold_physics::pmove::PERS_TEAM;
use glam::{Vec2, Vec3};

use crate::bridge::ClientGameSession;
use crate::cmd::{CommandRegistry, LocalCommandEvent};
use crate::render::{LoadedMapAssets, MapVfsResource};
use crate::ui::state::CvarStore;
use crate::ui::vfs_assets::{UiVfsImage, UiVfsImages, ensure_ui_image, load_command_map_image};

mod icons;
mod objectives;
mod paint;
mod projection;

pub use projection::{MapProjection, clip_to_unit_uv_into, compass_rotation_deg, hit_spawn, rotate};
pub use icons::{
    LiveMapView, MapIcon, MapIconKind, MapIconPriority, classify_map_entity, collect_map_icons_into,
};
pub use objectives::{
    PrimaryObjectiveSummary, format_map_distance, primary_objective_oids, primary_objective_summary,
};
pub use paint::{
    MapPaintOptions, MapPaintScratch, MapShape, MapTextures, limbo_command_map,
    map_textures_signature, objective_breathe_alpha, objective_pulse_ring, paint_map_background,
    paint_map_icons, priority_accent_color, team_color,
};

/// `AUTOMAP_ZOOM`: default `cg_automapZoom`.
pub const AUTOMAP_ZOOM_DEFAULT: f32 = 5.159;
/// `CG_AdjustAutomapZoom` upper bound (`~1.2^11`).
pub const AUTOMAP_ZOOM_MAX: f32 = 7.43;
/// `CG_AdjustAutomapZoom` lower bound (`M_SQRT2 * 0.5`).
pub const AUTOMAP_ZOOM_MIN: f32 = std::f32::consts::SQRT_2 * 0.5;
/// `FLAGSIZE_NORMAL`: spawn flag size (and click box) on the limbo command map, in 640x480 units.
pub const FLAGSIZE_NORMAL: f32 = 32.0;
/// `ET_EXPLOSIVE_INDICATOR` entity type.
const ET_EXPLOSIVE_INDICATOR: i32 = 13;
/// `ET_CONSTRUCTIBLE_INDICATOR` entity type.
const ET_CONSTRUCTIBLE_INDICATOR: i32 = 32;
/// `ET_TANK_INDICATOR` entity type.
const ET_TANK_INDICATOR: i32 = 38;
/// `ET_TANK_INDICATOR_DEAD` entity type.
const ET_TANK_INDICATOR_DEAD: i32 = 39;
/// `UNIT_TO_METER` (Quake units to metres).
const UNIT_TO_METER: f32 = 0.0254;
/// `UNIT_TO_FEET` (Quake units to feet).
const UNIT_TO_FEET: f32 = 0.083_333_3;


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

/// Parses `CG_SpawnVector2D` text (`"x y"`).
#[must_use]
pub fn parse_vec2(s: &str) -> Option<Vec2> {
    let mut it = s.split_whitespace().map(|t| t.parse::<f32>().ok());
    Some(Vec2::new(it.next()??, it.next()??))
}

/// Worldspawn `mapcoordsmins` (top-left) / `mapcoordsmaxs` (bottom-right) in world XY.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MapCoords {
    /// Top-left world corner of the `_cc` image.
    pub mins: Vec2,
    /// Bottom-right world corner of the `_cc` image.
    pub maxs: Vec2,
}

impl Default for MapCoords {
    /// `CG_SpawnVector2D` defaults (`"-128 128"` / `"128 -128"`).
    fn default() -> Self {
        Self {
            mins: Vec2::new(-128.0, 128.0),
            maxs: Vec2::new(128.0, -128.0),
        }
    }
}

impl MapCoords {
    /// Rejects degenerate (zero-area) coordinates.
    #[must_use]
    pub fn new(mins: Vec2, maxs: Vec2) -> Option<Self> {
        ((maxs.x - mins.x).abs() > 1e-3 && (maxs.y - mins.y).abs() > 1e-3)
            .then_some(Self { mins, maxs })
    }

    /// Reads both worldspawn keys (`cg.mapcoordsValid` requires both).
    #[must_use]
    pub fn from_worldspawn(mins: Option<&str>, maxs: Option<&str>) -> Option<Self> {
        Self::new(parse_vec2(mins?)?, parse_vec2(maxs?)?)
    }

    /// North-up square bounding box (20% margin) around `points`, for maps without mapcoords.
    #[must_use]
    pub fn from_points(points: impl IntoIterator<Item = Vec2>) -> Option<Self> {
        let (mut lo, mut hi) = (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN));
        let mut any = false;
        for p in points {
            lo = lo.min(p);
            hi = hi.max(p);
            any = true;
        }
        if !any {
            return None;
        }
        let half = ((hi - lo).max_element() * 1.2).max(512.0) * 0.5;
        let c = (lo + hi) * 0.5;
        Self::new(
            Vec2::new(c.x - half, c.y + half),
            Vec2::new(c.x + half, c.y - half),
        )
    }

    /// `cg.mapcoordsScale` (signed reciprocal extent).
    #[must_use]
    pub fn scale(&self) -> Vec2 {
        Vec2::ONE / (self.maxs - self.mins)
    }

    /// World XY → normalized map / texture coordinates (`0..1`, `v` down).
    #[must_use]
    pub fn world_to_norm(&self, p: Vec2) -> Vec2 {
        (p - self.mins) * self.scale()
    }

    /// `BG_InitLocations` grid for these coordinates.
    #[must_use]
    pub fn location_grid(&self) -> LocationGrid {
        LocationGrid::new(&etgold_cgame::locations::MapCoords {
            mins: self.mins,
            maxs: self.maxs,
        })
    }
}

/// Location names for the current map plus the grid fallback.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LocationTable {
    /// Named areas.
    pub locations: Vec<MapLocation>,
    /// Grid coordinates fallback (needs map coordinates).
    pub grid: Option<LocationGrid>,
}

impl LocationTable {
    /// Closest named area (`CG_GetLocation`, without the PVS test).
    #[must_use]
    pub fn nearest(&self, origin: Vec3) -> Option<&MapLocation> {
        self.locations.iter().min_by(|a, b| {
            a.origin
                .distance_squared(origin)
                .total_cmp(&b.origin.distance_squared(origin))
        })
    }

    /// Grid cell text, or empty without map coordinates.
    #[must_use]
    pub fn grid_cell(&self, origin: Vec3) -> String {
        self.grid
            .map(|g| g.cell(origin.x, origin.y))
            .unwrap_or_default()
    }

    /// `CG_BuildLocationString(…, LOC_FTEAM)` for a `cg_locations` value.
    #[must_use]
    pub fn describe(&self, origin: Vec3, loc_flags: i32, max_chars: usize) -> String {
        if loc_flags & LOC_FTEAM == 0 {
            return self.grid_cell(origin);
        }
        let mut valid = true;
        let mut text = self
            .nearest(origin)
            .filter(|l| l.name.chars().count() > 1)
            .map_or_else(|| "Unknown".to_owned(), |l| l.name.clone());
        if text == "Unknown" && loc_flags & LOC_KEEPUNKNOWN == 0 {
            text = format!("({})", self.grid_cell(origin));
            valid = false;
        }
        if max_chars > 0 && text.chars().count() > max_chars {
            text = text.chars().take(max_chars).collect();
        }
        if loc_flags & LOC_SHOWCOORDS != 0 && valid {
            text.push_str(&format!(" ({})", self.grid_cell(origin)));
        }
        text
    }
}

/// `target_location` entities (`message` + `origin`) from a BSP entity lump.
#[must_use]
pub fn target_locations(entities: &[etgold_bsp::BspEntity]) -> Vec<MapLocation> {
    entities
        .iter()
        .filter(|e| e.classname() == Some("target_location"))
        .filter_map(|e| {
            let name = e.get("message")?.trim();
            (!name.is_empty()).then(|| MapLocation {
                origin: e.origin().unwrap_or(Vec3::ZERO),
                name: name.to_owned(),
            })
        })
        .collect()
}

/// `cgs.rawmapname` from a map request / serverinfo name (`maps/Oasis.bsp` → `oasis`).
#[must_use]
pub fn raw_map_name(name: &str) -> String {
    let lower = name.trim().replace('\\', "/").to_ascii_lowercase();
    let base = lower.rsplit('/').next().unwrap_or(&lower);
    base.strip_suffix(".bsp").unwrap_or(base).to_owned()
}

/// Per-map command map assets.
#[derive(Resource, Default)]
pub struct CommandMapData {
    /// `rawmapname` the data was loaded for.
    pub map_name: String,
    /// Worldspawn map coordinates (`None` = map has none; icons use a bounding-box fallback).
    pub coords: Option<MapCoords>,
    /// `levelshots/<map>_cc` image.
    pub levelshot: Option<UiVfsImage>,
    /// Area names for fireteam / chat locations.
    pub locations: LocationTable,
    /// Icon art keyed by [`MAP_ICON_PATHS`] entry.
    pub icons: HashMap<&'static str, UiVfsImage>,
    bsp_key: Option<usize>,
    vfs_key: Option<usize>,
}

impl CommandMapData {
    /// Map coordinates, or a bounding box around the spawn points and objectives.
    #[must_use]
    pub fn effective_coords(&self, state: &CGameState) -> Option<MapCoords> {
        self.coords.or_else(|| {
            MapCoords::from_points(
                state
                    .spawn_points
                    .values()
                    .filter_map(|s| s.origin)
                    .chain(state.objectives.values().map(|o| o.origin))
                    .filter(|o| *o != Vec3::ZERO)
                    .map(Vec3::truncate),
            )
        })
    }
}

/// Reloads [`CommandMapData`] when the server map, the loaded BSP, or the mounted VFS changes.
pub fn load_command_map_system(
    session: Res<ClientGameSession>,
    loaded: Option<Res<LoadedMapAssets>>,
    vfs: Option<Res<MapVfsResource>>,
    mut images: ResMut<Assets<Image>>,
    mut ui_images: ResMut<UiVfsImages>,
    mut data: ResMut<CommandMapData>,
) {
    let vfs_key = vfs.as_ref().map(|v| Arc::as_ptr(&v.vfs) as usize);
    if vfs_key != data.vfs_key {
        data.vfs_key = vfs_key;
        data.icons.clear();
        data.map_name.clear();
        data.bsp_key = None;
        if let Some(v) = &vfs {
            // Shared with the HUD / popups through `UiVfsImages` (decoded once).
            for &path in MAP_ICON_PATHS {
                if let Some(img) = ensure_ui_image(v, path, &mut images, &mut ui_images) {
                    data.icons.insert(path, img);
                }
            }
        }
    }

    let bsp = loaded.as_ref().and_then(|l| l.bsp.clone());
    let bsp_key = bsp.as_ref().map(|b| Arc::as_ptr(b) as usize);
    let server_map = &session.cgame.state.match_info.map_name;
    let map_name = if server_map.is_empty() {
        loaded
            .as_ref()
            .and_then(|l| l.map_name.as_deref())
            .map(raw_map_name)
            .unwrap_or_default()
    } else {
        raw_map_name(server_map)
    };
    if map_name == data.map_name && bsp_key == data.bsp_key {
        return;
    }
    data.map_name = map_name.clone();
    data.bsp_key = bsp_key;
    data.coords = None;
    data.levelshot = None;
    data.locations = LocationTable::default();
    if map_name.is_empty() {
        return;
    }

    if let Some(ws) = bsp.as_ref().and_then(|b| b.worldspawn()) {
        data.coords = MapCoords::from_worldspawn(ws.get("mapcoordsmins"), ws.get("mapcoordsmaxs"));
    }
    data.locations.grid = data.coords.as_ref().map(MapCoords::location_grid);

    let Some(v) = &vfs else {
        return;
    };
    for candidate in [
        format!("levelshots/{map_name}_cc"),
        format!("levelshots/{map_name}_0_cc"),
    ] {
        if let Some(img) = load_command_map_image(&v.vfs, &candidate, &mut images) {
            data.levelshot = Some(img);
            break;
        }
    }
    let file = ["_loc_local.dat", "_loc_override.dat", "_loc.dat"]
        .iter()
        .find_map(|suffix| v.vfs.read_text(&format!("maps/{map_name}{suffix}")).ok());
    data.locations.locations = match file {
        Some(text) => parse_location_file(&text),
        None => bsp
            .as_ref()
            .map(|b| target_locations(&b.entities))
            .unwrap_or_default(),
    };
    info!(
        map = %map_name,
        mapcoords = data.coords.is_some(),
        levelshot = data.levelshot.is_some(),
        locations = data.locations.locations.len(),
        "command map assets loaded"
    );
}

/// Compass / automap toggles (`ToggleAutoMap`, `+mapexpand`).
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutomapState {
    /// `ToggleAutoMap`: compass minimap shown.
    pub visible: bool,
    /// `+mapexpand` held: expanded automap shown.
    pub expanded: bool,
}

impl Default for AutomapState {
    fn default() -> Self {
        Self {
            visible: true,
            expanded: false,
        }
    }
}

/// `CG_AdjustAutomapZoom`: ×/÷ 1.2 within [`AUTOMAP_ZOOM_MIN`]..[`AUTOMAP_ZOOM_MAX`].
#[must_use]
pub fn adjust_automap_zoom(zoom: f32, zoom_in: bool) -> f32 {
    let z = if zoom.is_finite() && zoom > 0.0 {
        zoom
    } else {
        AUTOMAP_ZOOM_DEFAULT
    };
    if zoom_in {
        (z * 1.2).min(AUTOMAP_ZOOM_MAX)
    } else {
        (z / 1.2).max(AUTOMAP_ZOOM_MIN)
    }
}

/// Cgame-local automap commands (`+mapexpand` / `-mapexpand` are built-in local commands).
pub const AUTOMAP_COMMANDS: &[(&str, &str)] = &[
    ("ToggleAutoMap", "Toggles the compass minimap."),
    ("MapZoomIn", "Zooms the compass minimap in."),
    ("MapZoomOut", "Zooms the compass minimap out."),
];

/// Registers a dispatch-only command, replacing any forward-to-server stub of the same name.
pub fn register_local_command(reg: &mut CommandRegistry, name: &str, desc: &str) {
    reg.remove(name);
    reg.add_local(name, desc);
}

/// `Startup`: automap commands and cvars.
pub fn register_automap_system(
    registry: Option<ResMut<CommandRegistry>>,
    mut cvars: ResMut<CvarStore>,
) {
    if let Some(mut reg) = registry {
        for (name, desc) in AUTOMAP_COMMANDS {
            register_local_command(&mut reg, name, desc);
        }
    }
    let reg = &mut cvars.0;
    let _ = reg.register("cg_automapZoom", "5.159", CvarFlags::ARCHIVE);
    let _ = reg.register("cg_drawCompass", "1", CvarFlags::ARCHIVE);
    let _ = reg.register("cg_compassStyle", "80", CvarFlags::ARCHIVE);
    let _ = reg.register("cg_compassIconsEdgeScale", "0.75", CvarFlags::ARCHIVE);
    let _ = reg.register("cg_drawSpawnpoints", "1", CvarFlags::ARCHIVE);
}

/// Applies `ToggleAutoMap`, `MapZoomIn` / `MapZoomOut` and `+mapexpand` / `-mapexpand`.
pub fn handle_automap_commands_system(
    mut reader: MessageReader<LocalCommandEvent>,
    mut automap: ResMut<AutomapState>,
    mut cvars: ResMut<CvarStore>,
) {
    for ev in reader.read() {
        match ev.name().as_str() {
            "toggleautomap" => automap.visible = !automap.visible,
            "+mapexpand" => automap.expanded = true,
            "-mapexpand" => automap.expanded = false,
            name @ ("mapzoomin" | "mapzoomout") => {
                let z = cvars
                    .0
                    .get_f32("cg_automapZoom")
                    .unwrap_or(AUTOMAP_ZOOM_DEFAULT);
                let z = adjust_automap_zoom(z, name == "mapzoomin");
                let _ = cvars.0.set("cg_automapZoom", &format!("{z:.6}"));
            }
            _ => {}
        }
    }
}

/// Bevy plugin: map asset loading, automap commands/cvars.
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

#[cfg(test)]
mod tests;
