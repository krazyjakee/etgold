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
use etgold_cgame::bg_public::{ET_MISSILE, ET_PLAYER, ET_VEHICLE};
pub use etgold_cgame::locations::{
    LOC_FTEAM, LOC_KEEPUNKNOWN, LOC_SHOWCOORDS, LocationGrid, MapLocation, parse_location_file,
};
use etgold_cvar::CvarFlags;
use etgold_physics::pmove::PERS_TEAM;
use glam::{Vec2, Vec3};

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::raw_map_name;
use crate::cmd::{CommandRegistry, LocalCommandEvent};
use crate::render::{LoadedMapAssets, MapVfsResource};
use crate::ui::state::CvarStore;
use crate::ui::vfs_assets::{UiVfsImage, UiVfsImages, ensure_ui_image, load_command_map_image};

mod icons;
mod objectives;
mod paint;
mod projection;

pub use icons::{LiveMapView, MapIcon, MapIconKind, MapIconPriority, collect_map_icons_into};
pub use objectives::{
    PrimaryObjectiveSummary, TerritoryDirective, TerritoryObjectiveTarget, format_map_distance,
    primary_objective_summary, resolve_territory_objective,
};
pub use paint::{
    LimboMapClick, LimboMapFeedback, LimboRecentClick, MapPaintOptions, MapPaintScratch, MapShape,
    MapTextures, SPAWN_BANNER_SECS, SPAWN_RIPPLE_SECS, TerritoryLinkStyle,
    TerritoryOverlayPaintStats, classify_territory_link, limbo_command_map,
    limbo_command_map_interactive, limbo_command_map_with_territory, objective_breathe_alpha,
    paint_active_capture_zone_bar, paint_map_background, paint_map_icons, paint_territory_overlay,
    priority_accent_color, team_color, territory_link_stroke, territory_owner_color,
};
pub(crate) use paint::{paint_click_ripple_at, paint_spawn_reticle, paint_spawn_status_banner};
pub use projection::{MapProjection, compass_rotation_deg, rotate};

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
        let Some(named) = self
            .nearest(origin)
            .filter(|l| l.name.chars().count() > 1)
            .map(|l| l.name.clone())
        else {
            if loc_flags & LOC_KEEPUNKNOWN != 0 {
                return String::new();
            }
            let cell = self.grid_cell(origin);
            return if cell.is_empty() {
                String::new()
            } else {
                format!("({cell})")
            };
        };
        let mut text = named;
        if max_chars > 0 && text.chars().count() > max_chars {
            text = text.chars().take(max_chars).collect();
        }
        if loc_flags & LOC_SHOWCOORDS != 0 {
            let cell = self.grid_cell(origin);
            if !cell.is_empty() {
                text.push_str(&format!(" ({cell})"));
            }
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
    egw_key: Option<usize>,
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
        data.egw_key = None;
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
    let egw = loaded.as_ref().and_then(|l| l.egw.as_ref());
    let egw_key = egw.map(|e| Arc::as_ptr(e) as usize);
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
    if map_name == data.map_name && bsp_key == data.bsp_key && egw_key == data.egw_key {
        return;
    }
    data.map_name = map_name.clone();
    data.bsp_key = bsp_key;
    data.egw_key = egw_key;
    data.coords = None;
    data.levelshot = None;
    data.locations = LocationTable::default();
    if map_name.is_empty() {
        return;
    }

    let egw_cm = egw.and_then(|e| e.manifest.command_map.as_ref());
    if let Some(cm) = egw_cm {
        data.coords = MapCoords::new(
            Vec2::new(cm.world_mins_xy[0], cm.world_maxs_xy[1]),
            Vec2::new(cm.world_maxs_xy[0], cm.world_mins_xy[1]),
        );
    }
    if data.coords.is_none()
        && let Some(ws) = bsp.as_ref().and_then(|b| b.worldspawn())
    {
        data.coords = MapCoords::from_worldspawn(ws.get("mapcoordsmins"), ws.get("mapcoordsmaxs"));
    }
    data.locations.grid = data.coords.as_ref().map(MapCoords::location_grid);

    let Some(v) = &vfs else {
        return;
    };
    let mut levelshot_candidates = Vec::with_capacity(3);
    if let Some(cm) = egw_cm
        && !cm.image_path.is_empty()
    {
        levelshot_candidates.push(cm.image_path.clone());
    }
    levelshot_candidates.push(format!("levelshots/{map_name}_cc"));
    levelshot_candidates.push(format!("levelshots/{map_name}_0_cc"));
    for candidate in &levelshot_candidates {
        if let Some(img) = load_command_map_image(&v.vfs, candidate, &mut images) {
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

#[cfg(test)]
mod egw_tests {
    use std::fs;
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};

    use etgold_bsp::{EGW_FORMAT_VERSION, EgwCommandMap, EgwManifest, EgwSunLight};
    use etgold_vfs::{Vfs, VfsConfig};

    use super::*;
    use crate::render::egw_world::EgwWorldAssets;

    fn test_png_bytes(width: u32, height: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(width, height, image::Rgba([64, 128, 96, 255]));
        let mut cursor = std::io::Cursor::new(Vec::new());
        img.write_to(&mut cursor, image::ImageFormat::Png)
            .expect("encode png");
        cursor.into_inner()
    }

    fn test_egw_manifest(image_path: &str) -> EgwManifest {
        EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "test_egw_cm".to_owned(),
            world_mins: [-8192.0, -8192.0, -256.0],
            world_maxs: [8192.0, 8192.0, 2048.0],
            navmesh_path: None,
            grass_mask_path: None,
            entity_string: "{\n\"classname\" \"worldspawn\"\n}\n".to_owned(),
            territory_links: Vec::new(),
            interior_lightmaps: Vec::new(),
            sun: EgwSunLight::default(),
            probe_volume: None,
            command_map: Some(EgwCommandMap {
                image_path: image_path.to_owned(),
                world_mins_xy: [-8192.0, -8192.0],
                world_maxs_xy: [8192.0, 8192.0],
            }),
            tiles: Vec::new(),
            instances: Vec::new(),
            collision_brushes: Vec::new(),
            inline_models: Vec::new(),
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: Vec::new(),
            materials: Vec::new(),
            grass_layers: Vec::new(),
        }
    }

    #[test]
    fn load_command_map_system_uses_egw_command_map_image_and_falls_back_to_cc() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let root =
            std::env::temp_dir().join(format!("etgold_cm_egw_{}_{}", std::process::id(), nanos));
        let etmain = root.join("etmain");
        fs::create_dir_all(etmain.join("levelshots")).expect("create levelshots");
        fs::write(
            etmain.join("levelshots/custom_cm.png"),
            test_png_bytes(64, 64),
        )
        .expect("write custom cm");
        fs::write(
            etmain.join("levelshots/test_egw_cm_cc.png"),
            test_png_bytes(32, 32),
        )
        .expect("write fallback cm");
        let vfs = Arc::new(Vfs::mount(VfsConfig::new(&root, &root, "etmain")).expect("mount vfs"));

        // 1. Custom `cm.image_path` present in VFS is loaded and upscaled 2x (64 -> 128).
        let manifest = test_egw_manifest("levelshots/custom_cm.png");
        let mut app = App::new();
        app.init_resource::<Assets<Image>>()
            .init_resource::<UiVfsImages>()
            .init_resource::<CommandMapData>()
            .init_resource::<ClientGameSession>()
            .insert_resource(MapVfsResource {
                vfs: vfs.clone(),
                shaders: Arc::new(etgold_shader::ShaderLibrary::default()),
            })
            .insert_resource(LoadedMapAssets {
                map_name: Some("test_egw_cm".to_owned()),
                egw: Some(Arc::new(EgwWorldAssets {
                    manifest,
                    tiles: Vec::new(),
                })),
                ..Default::default()
            })
            .add_systems(Update, load_command_map_system);
        app.update();

        {
            let data = app.world().resource::<CommandMapData>();
            assert_eq!(
                data.coords,
                Some(MapCoords {
                    mins: Vec2::new(-8192.0, 8192.0),
                    maxs: Vec2::new(8192.0, -8192.0),
                })
            );
            let shot = data.levelshot.as_ref().expect("custom levelshot loaded");
            assert_eq!(shot.size, UVec2::new(128, 128));
            assert!(data.locations.grid.is_some());
        }

        // 2. Missing `cm.image_path` falls back cleanly to `levelshots/<map>_cc` (32 -> 64).
        let fallback_manifest = test_egw_manifest("levelshots/missing_cm.png");
        app.world_mut().resource_mut::<LoadedMapAssets>().egw = Some(Arc::new(EgwWorldAssets {
            manifest: fallback_manifest,
            tiles: Vec::new(),
        }));
        app.update();

        let data = app.world().resource::<CommandMapData>();
        let fallback_shot = data.levelshot.as_ref().expect("fallback levelshot loaded");
        assert_eq!(fallback_shot.size, UVec2::new(64, 64));

        let _ = fs::remove_dir_all(&root);
    }
}
