//! W:ET command map & automap (#94, ET:Legacy `cg_commandmap.c`, `cg_locations.c`).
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
use std::hash::{Hash, Hasher};
use std::sync::{Arc, LazyLock};

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_cgame::{CGameModule, CGameState, MapEntityInfo, Team as CgTeam, map_entity_type};
use etgold_cvar::{CmdArgs, CvarFlags};
use glam::{Vec2, Vec3};

use crate::bridge::ClientGameSession;
use crate::cmd::{CmdContext, CommandRegistry, LocalCommandEvent};
use crate::render::{LoadedMapAssets, MapVfsResource};
use crate::ui::state::CvarStore;
use crate::ui::theme::egui_colors;
use crate::ui::vfs_assets::{UiVfsImage, UiVfsImages, ensure_ui_image, load_command_map_image};

/// `AUTOMAP_ZOOM`: default `cg_automapZoom`.
pub const AUTOMAP_ZOOM_DEFAULT: f32 = 5.159;
/// `CG_AdjustAutomapZoom` upper bound (`~1.2^11`).
pub const AUTOMAP_ZOOM_MAX: f32 = 7.43;
/// `CG_AdjustAutomapZoom` lower bound (`M_SQRT2 * 0.5`).
pub const AUTOMAP_ZOOM_MIN: f32 = std::f32::consts::SQRT_2 * 0.5;
/// `FLAGSIZE_NORMAL`: spawn flag size (and click box) on the limbo command map, in 640x480 units.
pub const FLAGSIZE_NORMAL: f32 = 32.0;
/// `ET_PLAYER` entity type.
const ET_PLAYER: i32 = 1;
/// `persEnum_t::PERS_TEAM`.
const PERS_TEAM: usize = 3;

/// `cg_locations` bit: show location names in the fireteam overlay (`LOC_FTEAM`).
pub const LOC_FTEAM: i32 = 1;
/// `cg_locations` bit: keep `Unknown` instead of falling back to grid coordinates.
pub const LOC_KEEPUNKNOWN: i32 = 8;
/// `cg_locations` bit: append grid coordinates to location names.
pub const LOC_SHOWCOORDS: i32 = 16;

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

    /// Normalized map coordinates → world XY.
    #[must_use]
    pub fn norm_to_world(&self, n: Vec2) -> Vec2 {
        self.mins + n * (self.maxs - self.mins)
    }
}

/// `BG_InitLocations` / `BG_GetLocationString` grid (`"B,3"` coordinates).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocationGrid {
    step: Vec2,
    start: Vec2,
}

impl LocationGrid {
    /// Builds the 1200-unit grid, shrunk so the map spans at least 7 cells per axis.
    #[must_use]
    pub fn new(coords: &MapCoords) -> Self {
        let w = coords.maxs.x - coords.mins.x;
        let h = coords.mins.y - coords.maxs.y;
        let mut step = Vec2::splat(1200.0);
        while w / step.x < 7.0 && step.x > 50.0 {
            step.x -= 50.0;
        }
        while h / step.y < 7.0 && step.y > 50.0 {
            step.y -= 50.0;
        }
        let (fx, fy) = (w / step.x, h / step.y);
        Self {
            step,
            start: Vec2::new(
                coords.mins.x + 0.5 * ((fx - fx.trunc()) * step.x),
                coords.mins.y - 0.5 * ((fy - fy.trunc()) * step.y),
            ),
        }
    }

    /// `BG_GetLocationString`.
    #[must_use]
    pub fn cell(&self, p: Vec2) -> String {
        let x = (((p.x - self.start.x) / self.step.x) as i32).max(0);
        let y = (((self.start.y - p.y) / self.step.y) as i32).max(0);
        let letter = char::from(b'A'.saturating_add(x.min(57) as u8));
        format!("{letter},{y}")
    }
}

/// One named map area (`location_t`).
#[derive(Debug, Clone, PartialEq)]
pub struct MapLocation {
    /// World origin.
    pub origin: Vec3,
    /// Area name (may contain color codes).
    pub name: String,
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
            .map(|g| g.cell(origin.truncate()))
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

/// Parses an ET:Legacy `maps/<map>_loc*.dat` file (`CG_LoadLocations`): `x y z description`
/// lines, `//` and `/* */` comments at line starts, and `@` to repeat the previous name.
#[must_use]
pub fn parse_location_file(text: &str) -> Vec<MapLocation> {
    let mut out = Vec::new();
    let mut message = String::new();
    let mut in_block = false;
    for line in text.lines() {
        if in_block {
            in_block = !line.contains("*/");
            continue;
        }
        if line.starts_with("//") || line.trim().is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("/*") {
            in_block = !rest.contains("*/");
            continue;
        }
        let mut parts = line.splitn(4, ' ');
        let mut coord = || parts.next().map_or(0, etgold_cgame::objectives::c_atoi);
        let (x, y, z) = (coord(), coord(), coord());
        let desc: String = parts
            .next()
            .unwrap_or("")
            .chars()
            .filter(|&c| c != '"')
            .collect();
        if desc != "@" {
            message = desc;
        }
        if (x != 0 || y != 0 || z != 0) && !message.is_empty() {
            out.push(MapLocation {
                origin: Vec3::new(x as f32, y as f32, z as f32),
                name: message.clone(),
            });
        }
    }
    out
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
            // Shared with the HUD / hazards / popups through `UiVfsImages` (decoded once).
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
    data.locations.grid = data.coords.as_ref().map(LocationGrid::new);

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
        .find_map(|suffix| v.vfs.read_string(&format!("maps/{map_name}{suffix}")).ok());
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

fn cmd_dispatch_local(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    ctx.dispatched.push(args.clone());
}

/// Registers a dispatch-only command, replacing any forward-to-server stub of the same name.
pub fn register_local_command(reg: &mut CommandRegistry, name: &str, desc: &str) {
    reg.remove(name);
    reg.add(name, desc, cmd_dispatch_local);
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

// ---------------------------------------------------------------------------------------------
// Projection & clipping
// ---------------------------------------------------------------------------------------------

/// World XY → screen pixels for one map view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MapProjection {
    /// Screen position of [`Self::center_world`].
    pub center_px: Vec2,
    /// World point drawn at the view centre.
    pub center_world: Vec2,
    /// Signed screen pixels per world unit along world X / Y (Y is negative for north-up).
    pub scale: Vec2,
    /// Screen rotation in radians (positive = clockwise on a y-down screen).
    pub rotation: f32,
}

impl MapProjection {
    /// The whole map stretched onto `min..min + size` (`CG_DrawMap` without a scissor).
    #[must_use]
    pub fn full_map(coords: &MapCoords, min: Vec2, size: Vec2) -> Self {
        Self {
            center_px: min + size * 0.5,
            center_world: (coords.mins + coords.maxs) * 0.5,
            scale: size / (coords.maxs - coords.mins),
            rotation: 0.0,
        }
    }

    /// `CG_DrawAutoMap`: centred on `player`, `hypot(w, h) * zoom` pixels per map width, rotated
    /// so the view yaw points up unless `north_up`.
    #[must_use]
    pub fn automap(
        coords: &MapCoords,
        center_px: Vec2,
        size: Vec2,
        player: Vec2,
        zoom: f32,
        yaw_deg: f32,
        north_up: bool,
    ) -> Self {
        let px_per_map = size.length() * zoom;
        Self {
            center_px,
            center_world: player,
            scale: Vec2::splat(px_per_map) / (coords.maxs - coords.mins),
            rotation: if north_up {
                0.0
            } else {
                compass_rotation_deg(yaw_deg).to_radians()
            },
        }
    }

    /// World XY → screen pixel.
    #[must_use]
    pub fn world_to_screen(&self, p: Vec2) -> Vec2 {
        self.center_px
            + rotate(
                self.world_dir_to_screen_unrotated(p - self.center_world),
                self.rotation,
            )
    }

    /// Screen pixel → world XY.
    #[must_use]
    pub fn screen_to_world(&self, px: Vec2) -> Vec2 {
        let s = rotate(px - self.center_px, -self.rotation);
        self.center_world + s / self.scale
    }

    /// Screen-space direction (not normalized) of a world-space direction.
    #[must_use]
    pub fn world_dir_to_screen(&self, d: Vec2) -> Vec2 {
        rotate(self.world_dir_to_screen_unrotated(d), self.rotation)
    }

    fn world_dir_to_screen_unrotated(&self, d: Vec2) -> Vec2 {
        d * self.scale
    }
}

/// Map rotation for a rotating compass: `yaw - 90` (`CG_RotateMapEntCoordinatePoint`).
#[must_use]
pub fn compass_rotation_deg(yaw_deg: f32) -> f32 {
    yaw_deg - 90.0
}

/// Rotates a y-down screen vector clockwise by `rad`.
#[must_use]
pub fn rotate(v: Vec2, rad: f32) -> Vec2 {
    let (s, c) = rad.sin_cos();
    Vec2::new(v.x * c - v.y * s, v.x * s + v.y * c)
}

/// Sutherland–Hodgman clip of a convex `(screen, uv)` polygon to `0 <= u, v <= 1`, so the map
/// image is never smeared outside its own extent.
#[must_use]
pub fn clip_to_unit_uv(poly: &[(Vec2, Vec2)]) -> Vec<(Vec2, Vec2)> {
    let mut out = Vec::new();
    clip_to_unit_uv_into(poly, &mut out, &mut Vec::new());
    out
}

/// [`clip_to_unit_uv`] into reusable buffers: the result lands in `out`, `tmp` is ping-pong
/// scratch (no per-call allocation once both have grown).
pub fn clip_to_unit_uv_into(
    poly: &[(Vec2, Vec2)],
    out: &mut Vec<(Vec2, Vec2)>,
    tmp: &mut Vec<(Vec2, Vec2)>,
) {
    let planes: [(usize, f32, bool); 4] = [
        (0, 0.0, true),
        (0, 1.0, false),
        (1, 0.0, true),
        (1, 1.0, false),
    ];
    out.clear();
    out.extend_from_slice(poly);
    for (axis, bound, keep_greater) in planes {
        let inside = |uv: Vec2| {
            if keep_greater {
                uv[axis] >= bound
            } else {
                uv[axis] <= bound
            }
        };
        std::mem::swap(out, tmp);
        out.clear();
        let input = &*tmp;
        let n = input.len();
        for i in 0..n {
            let cur = input[i];
            let prev = input[(i + n - 1) % n];
            let (ci, pi) = (inside(cur.1), inside(prev.1));
            if ci != pi {
                let t = (bound - prev.1[axis]) / (cur.1[axis] - prev.1[axis]);
                out.push((prev.0.lerp(cur.0, t), prev.1.lerp(cur.1, t)));
            }
            if ci {
                out.push(cur);
            }
        }
        if out.is_empty() {
            break;
        }
    }
}

/// Spawn flag hit test (`CG_CommandCentreSpawnPointClick`): first flag whose `half`-sized box
/// contains `click`.
#[must_use]
pub fn hit_spawn(flags: &[(u8, Vec2)], click: Vec2, half: f32) -> Option<u8> {
    flags
        .iter()
        .find(|(_, p)| (click - *p).abs().max_element() <= half)
        .map(|(id, _)| *id)
}

// ---------------------------------------------------------------------------------------------
// Icons
// ---------------------------------------------------------------------------------------------

/// Kind of command map / compass icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapIconKind {
    /// Teammate (`ME_PLAYER`).
    Teammate,
    /// Teammate in the local fireteam.
    FireteamMate,
    /// Local player (arrow).
    LocalPlayer,
    /// Wounded teammate waiting for a medic (`ME_PLAYER_REVIVE`).
    Revive,
    /// Disguised covert ops (`ME_PLAYER_DISGUISED`).
    Disguised,
    /// Objective carrier (`ME_PLAYER_OBJECTIVE`).
    ObjectiveCarrier,
    /// Constructible (`ME_CONSTRUCT`).
    Construct,
    /// Destructible / planted explosive (`ME_DESTRUCT*`).
    Destruct,
    /// Spotted landmine (`ME_LANDMINE`).
    Landmine,
    /// Escort vehicle (`ME_TANK*`).
    Tank,
    /// Command map marker (`ME_COMMANDMAP_MARKER`).
    Marker,
    /// Spawn flag.
    SpawnFlag,
    /// Objective (`CS_OID_DATA`).
    Objective,
    /// Own mortar shell impact (`CG_DrawMortarMarker`).
    MortarImpact,
    /// Own mortar shell that left the map (half alpha).
    MortarImpactOutOfMap,
}

impl MapIconKind {
    /// Stock art for this icon, if any.
    #[must_use]
    pub fn art_path(self, team: CgTeam) -> Option<&'static str> {
        let axis = team == CgTeam::Axis;
        Some(match self {
            Self::SpawnFlag if axis => "gfx/limbo/cm_flagaxis",
            Self::SpawnFlag => "gfx/limbo/cm_flagallied",
            Self::Construct if axis => "gfx/limbo/cm_constaxis",
            Self::Construct => "gfx/limbo/cm_constallied",
            Self::Destruct => "gfx/limbo/cm_dynamite",
            Self::Tank => "gfx/limbo/cm_churchill",
            Self::Landmine if axis => "sprites/landmine_axis",
            Self::Landmine => "sprites/landmine_allied",
            Self::Revive => "sprites/cm_medic_revive",
            Self::MortarImpact | Self::MortarImpactOutOfMap => MORTAR_HIT_ICON,
            _ => return None,
        })
    }

    /// Procedural glyph when art is missing.
    #[must_use]
    pub const fn glyph(self) -> &'static str {
        match self {
            Self::Teammate | Self::FireteamMate | Self::Disguised | Self::LocalPlayer => "",
            Self::Revive => "+",
            Self::ObjectiveCarrier | Self::Objective => "O",
            Self::Construct => "C",
            Self::Destruct => "D",
            Self::Landmine => "M",
            Self::Tank => "T",
            Self::Marker => "!",
            Self::SpawnFlag => "S",
            Self::MortarImpact | Self::MortarImpactOutOfMap => "X",
        }
    }

    /// Icon size relative to the base icon size.
    #[must_use]
    pub const fn size_factor(self) -> f32 {
        match self {
            Self::Teammate | Self::FireteamMate | Self::Disguised | Self::Revive => 1.0,
            Self::LocalPlayer => 1.4,
            Self::Landmine => 1.2,
            Self::ObjectiveCarrier => 1.5,
            // `MARKSIZE` 16 against the 5-unit automap icon.
            Self::MortarImpact | Self::MortarImpactOutOfMap => 3.2,
            _ => 2.4,
        }
    }

    /// Whether the compass keeps this icon on its rim when it is out of range.
    #[must_use]
    pub const fn clamps_to_edge(self) -> bool {
        matches!(
            self,
            Self::Construct
                | Self::Destruct
                | Self::Tank
                | Self::Marker
                | Self::ObjectiveCarrier
                | Self::Objective
        )
    }
}

/// One icon to draw on a map view.
#[derive(Debug, Clone, PartialEq)]
pub struct MapIcon {
    /// World position (XY).
    pub world: Vec2,
    /// Icon kind.
    pub kind: MapIconKind,
    /// Owning team.
    pub team: CgTeam,
    /// Label (spawn names, objective names), empty for none.
    pub label: String,
    /// View yaw in degrees (players).
    pub yaw: Option<f32>,
    /// Spawn id for [`MapIconKind::SpawnFlag`].
    pub spawn_id: Option<u8>,
    /// Highlighted (selected spawn / selected buddy).
    pub selected: bool,
}

impl MapIcon {
    /// `CG_DrawMortarMarker` icon for `marker` (rotated by the fire yaw).
    #[must_use]
    pub fn mortar_impact(marker: &crate::ui::hud_extras::MortarImpactMarker, team: CgTeam) -> Self {
        let kind = if marker.out_of_map {
            MapIconKind::MortarImpactOutOfMap
        } else {
            MapIconKind::MortarImpact
        };
        let mut icon = Self::new(marker.pos.truncate(), kind, team);
        icon.yaw = Some(marker.fire_yaw);
        icon
    }

    fn new(world: Vec2, kind: MapIconKind, team: CgTeam) -> Self {
        Self {
            world,
            kind,
            team,
            label: String::new(),
            yaw: None,
            spawn_id: None,
            selected: false,
        }
    }
}

/// `entnfo` entry → icon kind for a viewer on `viewer_team` (spectators see both teams).
/// Enemy entries and the local player (drawn separately) are skipped (`CG_DrawMap`).
#[must_use]
pub fn classify_map_entity(
    e: &MapEntityInfo,
    viewer_team: CgTeam,
    local_client: i32,
) -> Option<MapIconKind> {
    let spectator = matches!(viewer_team, CgTeam::Spectator | CgTeam::Free);
    if !spectator && e.team != viewer_team {
        return None;
    }
    let player = matches!(
        e.kind,
        map_entity_type::PLAYER
            | map_entity_type::PLAYER_REVIVE
            | map_entity_type::PLAYER_DISGUISED
            | map_entity_type::PLAYER_OBJECTIVE
    );
    if player && e.data == local_client {
        return None;
    }
    Some(match e.kind {
        map_entity_type::PLAYER => MapIconKind::Teammate,
        map_entity_type::PLAYER_REVIVE => MapIconKind::Revive,
        map_entity_type::PLAYER_DISGUISED => MapIconKind::Disguised,
        map_entity_type::PLAYER_OBJECTIVE => MapIconKind::ObjectiveCarrier,
        map_entity_type::CONSTRUCT => MapIconKind::Construct,
        map_entity_type::DESTRUCT | map_entity_type::DESTRUCT_2 => MapIconKind::Destruct,
        map_entity_type::LANDMINE => MapIconKind::Landmine,
        map_entity_type::TANK | map_entity_type::TANK_DEAD => MapIconKind::Tank,
        map_entity_type::COMMANDMAP_MARKER => MapIconKind::Marker,
        _ => return None,
    })
}

/// Live player positions & local view, gathered once per frame.
#[derive(Debug, Clone, Default)]
pub struct LiveMapView {
    /// Local client slot.
    pub local_client: i32,
    /// Local team from `playerState`.
    pub team: CgTeam,
    /// Predicted local origin.
    pub origin: Vec3,
    /// Predicted view yaw (degrees).
    pub yaw: f32,
    /// Exact player origins / yaws: interpolated entities, else `tinfo`.
    pub players: HashMap<i32, (Vec3, Option<f32>)>,
}

impl LiveMapView {
    /// Reads the predicted player state, interpolated entities and `tinfo`.
    #[must_use]
    pub fn from_session(session: &ClientGameSession) -> Self {
        let mut view = Self::default();
        view.refresh(session);
        view
    }

    /// [`Self::from_session`] in place, reusing the `players` map allocation every frame.
    pub fn refresh(&mut self, session: &ClientGameSession) {
        let cg = &session.cgame;
        let ps = cg.prediction.predicted_player_state();
        self.players.clear();
        self.players.extend(
            cg.state
                .team_info
                .values()
                .map(|t| (t.client_num, (t.location, None))),
        );
        for e in cg.interpolated_entities() {
            if e.e_type == ET_PLAYER {
                self.players
                    .insert(e.client_num, (e.origin, Some(e.angles.y)));
            }
        }
        self.local_client = ps.client_num;
        self.team = CgTeam::from_i32(ps.persistant.get(PERS_TEAM).copied().map_or(3, i32::from));
        self.origin = ps.origin;
        self.yaw = ps.viewangles.y;
    }
}

/// Builds the icon list for a map view: `entnfo` entities (players at their exact positions
/// when known, `fireteam` members highlighted), active spawn flags, and (for the limbo map)
/// objectives.
#[must_use]
pub fn collect_map_icons(
    state: &CGameState,
    live: &LiveMapView,
    fireteam: &[i32],
    include_spawns: bool,
    include_objectives: bool,
) -> Vec<MapIcon> {
    let mut icons = Vec::new();
    collect_map_icons_into(
        &mut icons,
        state,
        live,
        fireteam,
        include_spawns,
        include_objectives,
    );
    icons
}

/// Resets the next reusable icon slot (keeping its label allocation) or appends a new one.
fn next_icon<'a>(
    out: &'a mut Vec<MapIcon>,
    n: &mut usize,
    world: Vec2,
    kind: MapIconKind,
    team: CgTeam,
) -> &'a mut MapIcon {
    if *n < out.len() {
        let icon = &mut out[*n];
        icon.world = world;
        icon.kind = kind;
        icon.team = team;
        icon.label.clear();
        icon.yaw = None;
        icon.spawn_id = None;
        icon.selected = false;
    } else {
        out.push(MapIcon::new(world, kind, team));
    }
    *n += 1;
    &mut out[*n - 1]
}

/// [`collect_map_icons`] into a reused buffer (labels keep their capacity across frames).
pub fn collect_map_icons_into(
    out: &mut Vec<MapIcon>,
    state: &CGameState,
    live: &LiveMapView,
    fireteam: &[i32],
    include_spawns: bool,
    include_objectives: bool,
) {
    let spectator = matches!(live.team, CgTeam::Spectator | CgTeam::Free);
    let mut n = 0;
    if include_spawns {
        let selected = state.limbo.selected_spawn_point;
        for s in state.spawn_points.values() {
            let Some(origin) = s.origin else { continue };
            if !s.active || (!spectator && s.team != live.team) {
                continue;
            }
            let icon = next_icon(
                out,
                &mut n,
                origin.truncate(),
                MapIconKind::SpawnFlag,
                s.team,
            );
            icon.label.push_str(&s.name);
            icon.spawn_id = Some(s.index);
            icon.selected = s.index == selected;
        }
    }
    if include_objectives {
        for o in state.objectives.values().filter(|o| o.origin != Vec3::ZERO) {
            let icon = next_icon(
                out,
                &mut n,
                o.origin.truncate(),
                MapIconKind::Objective,
                o.owner,
            );
            icon.label.push_str(&o.name);
        }
    }
    for e in &state.map_entities {
        let Some(mut kind) = classify_map_entity(e, live.team, live.local_client) else {
            continue;
        };
        let icon = next_icon(out, &mut n, e.origin.truncate(), kind, e.team);
        icon.yaw = e.yaw.map(|y| y as f32);
        if kind == MapIconKind::Teammate
            || kind == MapIconKind::Disguised
            || kind == MapIconKind::Revive
        {
            if let Some((origin, yaw)) = live.players.get(&e.data) {
                icon.world = origin.truncate();
                icon.yaw = yaw.or(icon.yaw);
            }
            if kind == MapIconKind::Teammate && fireteam.contains(&e.data) {
                kind = MapIconKind::FireteamMate;
                icon.kind = kind;
            }
        }
    }
    let me = next_icon(
        out,
        &mut n,
        live.origin.truncate(),
        MapIconKind::LocalPlayer,
        live.team,
    );
    me.yaw = Some(live.yaw);
    out.truncate(n);
}

// ---------------------------------------------------------------------------------------------
// Painting
// ---------------------------------------------------------------------------------------------

/// egui textures for one frame.
#[derive(Debug, Clone, Default)]
pub struct MapTextures {
    /// `_cc` levelshot (only when mapcoords are valid).
    pub levelshot: Option<egui::TextureId>,
    /// Icon art by path.
    pub icons: HashMap<&'static str, egui::TextureId>,
    /// [`map_textures_signature`] of the data last synced (`None` = never synced).
    pub(crate) synced: Option<u64>,
}

/// Identity of the egui-relevant [`CommandMapData`] images (levelshot + icon handles), so
/// [`MapTextures::sync`] only rebuilds when the loaded art actually changes.
#[must_use]
pub fn map_textures_signature(data: &CommandMapData) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    data.coords
        .and(data.levelshot.as_ref())
        .map(|img| img.egui_handle.id())
        .hash(&mut h);
    data.icons.len().hash(&mut h);
    // `HashMap` iteration order is arbitrary: combine order-independently.
    let icons = data.icons.iter().fold(0_u64, |acc, (path, img)| {
        let mut ih = std::collections::hash_map::DefaultHasher::new();
        path.hash(&mut ih);
        img.egui_handle.id().hash(&mut ih);
        acc ^ ih.finish()
    });
    icons.hash(&mut h);
    h.finish()
}

impl MapTextures {
    /// `true` when `data`'s images differ from the last [`Self::sync`].
    #[must_use]
    pub fn needs_sync(&self, data: &CommandMapData) -> bool {
        self.synced != Some(map_textures_signature(data))
    }

    /// Updates this cache in place without reallocating the icon map, using read-only
    /// `image_id` lookups and weak handles on first registration. Early-outs while the
    /// [`CommandMapData`] images are unchanged.
    pub fn sync(&mut self, contexts: &mut EguiContexts, data: &CommandMapData) {
        let sig = map_textures_signature(data);
        if self.synced == Some(sig) {
            return;
        }
        self.synced = Some(sig);
        self.levelshot = data
            .coords
            .and(data.levelshot.as_ref())
            .map(|img| crate::ui::vfs_assets::register_egui_image(contexts, &img.egui_handle));
        self.icons.clear();
        for (&path, img) in &data.icons {
            self.icons.insert(
                path,
                crate::ui::vfs_assets::register_egui_image(contexts, &img.egui_handle),
            );
        }
    }

    /// Registers the loaded images with egui.
    pub fn register(contexts: &mut EguiContexts, data: &CommandMapData) -> Self {
        let mut out = Self::default();
        out.sync(contexts, data);
        out
    }
}

/// `MapShape::Circle` outline resolution (smooth perimeter at 1440p / 4K).
const CIRCLE_SEGMENTS: usize = 64;

/// Unit circle `(cos, sin)` for the 48-point map outline, computed once.
static UNIT_CIRCLE: LazyLock<[(f32, f32); CIRCLE_SEGMENTS]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let a = i as f32 / CIRCLE_SEGMENTS as f32 * std::f32::consts::TAU;
        (a.cos(), a.sin())
    })
});

/// Reusable per-view buffers for [`paint_map_background_with`] / [`paint_map_icons_with`].
#[derive(Debug, Default)]
pub struct MapPaintScratch {
    uv_poly: Vec<(Vec2, Vec2)>,
    clipped: Vec<(Vec2, Vec2)>,
    clip_tmp: Vec<(Vec2, Vec2)>,
    order: Vec<u32>,
    /// Spawn flag screen positions of the last [`paint_map_icons_with`] call.
    pub flags: Vec<(u8, Vec2)>,
}

/// Clip shape of a map view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MapShape {
    /// Round compass.
    Circle {
        /// Centre.
        center: egui::Pos2,
        /// Radius.
        radius: f32,
    },
    /// Square compass / full map.
    Rect(egui::Rect),
}

impl MapShape {
    fn polygon(self) -> Vec<egui::Pos2> {
        match self {
            Self::Circle { center, radius } => UNIT_CIRCLE
                .iter()
                .map(|&(c, s)| center + egui::vec2(c, s) * radius)
                .collect(),
            Self::Rect(r) => vec![
                r.left_top(),
                r.right_top(),
                r.right_bottom(),
                r.left_bottom(),
            ],
        }
    }

    /// Whether `p` lies inside the shape.
    #[must_use]
    pub fn contains(self, p: egui::Pos2) -> bool {
        match self {
            Self::Circle { center, radius } => p.distance(center) <= radius,
            Self::Rect(r) => r.contains(p),
        }
    }

    /// Pulls `p` onto the shape's rim (towards the centre), shrunk by `inset`.
    #[must_use]
    pub fn clamp(self, p: egui::Pos2, inset: f32) -> egui::Pos2 {
        match self {
            Self::Circle { center, radius } => {
                let d = p - center;
                let r = (radius - inset).max(0.0);
                if d.length() > r {
                    center + d.normalized() * r
                } else {
                    p
                }
            }
            Self::Rect(r) => r.shrink(inset).clamp(p),
        }
    }
}

fn pos(v: Vec2) -> egui::Pos2 {
    egui::pos2(v.x, v.y)
}

fn vec(p: egui::Pos2) -> Vec2 {
    Vec2::new(p.x, p.y)
}

/// Team accent colour.
#[must_use]
pub fn team_color(team: CgTeam) -> egui::Color32 {
    match team {
        CgTeam::Axis => egui_colors::ACCENT_CRIMSON,
        CgTeam::Allies => egui_colors::ACCENT_ALLIES,
        CgTeam::Spectator | CgTeam::Free => egui_colors::TEXT_MUTED,
    }
}

/// Draws the map background: black mask, the `_cc` image clipped to its own extent, or a
/// procedural grid when the levelshot / mapcoords are missing.
pub fn paint_map_background(
    painter: &egui::Painter,
    shape: MapShape,
    proj: &MapProjection,
    coords: Option<&MapCoords>,
    textures: &MapTextures,
    alpha: f32,
) {
    paint_map_background_with(
        painter,
        shape,
        proj,
        coords,
        textures,
        alpha,
        &mut MapPaintScratch::default(),
    );
}

/// [`paint_map_background`] reusing `scratch` for the UV polygon and clip buffers.
pub fn paint_map_background_with(
    painter: &egui::Painter,
    shape: MapShape,
    proj: &MapProjection,
    coords: Option<&MapCoords>,
    textures: &MapTextures,
    alpha: f32,
    scratch: &mut MapPaintScratch,
) {
    let a = (alpha.clamp(0.0, 1.0) * 255.0) as u8;
    let poly = shape.polygon();
    let textured = textures.levelshot.zip(coords);
    if let Some((_, coords)) = textured {
        scratch.uv_poly.clear();
        scratch.uv_poly.extend(
            poly.iter()
                .map(|p| (vec(*p), coords.world_to_norm(proj.screen_to_world(vec(*p))))),
        );
    }
    // The mask shape takes ownership of the outline (no clone needed).
    painter.add(egui::Shape::convex_polygon(
        poly,
        egui::Color32::from_rgba_unmultiplied(0x10, 0x14, 0x0f, a),
        egui::Stroke::NONE,
    ));
    if let Some((tex, _)) = textured {
        clip_to_unit_uv_into(
            &scratch.uv_poly,
            &mut scratch.clipped,
            &mut scratch.clip_tmp,
        );
        let clipped = &scratch.clipped;
        if clipped.len() >= 3 {
            let mut mesh = egui::Mesh::with_texture(tex);
            mesh.vertices.reserve(clipped.len());
            mesh.indices.reserve((clipped.len() - 2) * 3);
            let tint = egui::Color32::from_white_alpha(a);
            for (p, uv) in clipped {
                mesh.vertices.push(egui::epaint::Vertex {
                    pos: pos(*p),
                    uv: egui::pos2(uv.x, uv.y),
                    color: tint,
                });
            }
            for i in 1..(clipped.len() as u32 - 1) {
                mesh.add_triangle(0, i, i + 1);
            }
            painter.add(egui::Shape::mesh(mesh));
        }
        return;
    }
    // Procedural fallback grid (north-up only looks right; rotated views get the plain mask).
    if let (MapShape::Rect(r), true) = (shape, proj.rotation == 0.0) {
        let stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(0x25, 0x30, 0x22));
        for i in 1..8 {
            let t = i as f32 / 8.0;
            let x = r.left() + r.width() * t;
            let y = r.top() + r.height() * t;
            painter.line_segment([egui::pos2(x, r.top()), egui::pos2(x, r.bottom())], stroke);
            painter.line_segment([egui::pos2(r.left(), y), egui::pos2(r.right(), y)], stroke);
        }
    }
}

/// Draws the icons of a view; out-of-shape icons are culled, or pulled onto the rim scaled by
/// `edge_scale` when they [`MapIconKind::clamps_to_edge`]. Returns the spawn flag screen
/// positions for click tests.
#[allow(clippy::too_many_arguments)]
pub fn paint_map_icons(
    painter: &egui::Painter,
    shape: MapShape,
    proj: &MapProjection,
    textures: &MapTextures,
    icons: &[MapIcon],
    icon_px: f32,
    edge_scale: Option<f32>,
    labels: bool,
) -> Vec<(u8, Vec2)> {
    let mut scratch = MapPaintScratch::default();
    paint_map_icons_with(
        painter,
        shape,
        proj,
        textures,
        icons,
        icon_px,
        edge_scale,
        labels,
        &mut scratch,
    );
    scratch.flags
}

/// [`paint_map_icons`] reusing `scratch` for the draw order; spawn flag positions are left in
/// [`MapPaintScratch::flags`].
#[allow(clippy::too_many_arguments)]
pub fn paint_map_icons_with(
    painter: &egui::Painter,
    shape: MapShape,
    proj: &MapProjection,
    textures: &MapTextures,
    icons: &[MapIcon],
    icon_px: f32,
    edge_scale: Option<f32>,
    labels: bool,
    scratch: &mut MapPaintScratch,
) {
    scratch.flags.clear();
    // Draw order: objectives & entities, spawn flags, then players on top, local player last.
    let order = |k: MapIconKind| match k {
        MapIconKind::LocalPlayer => 3,
        MapIconKind::Teammate
        | MapIconKind::FireteamMate
        | MapIconKind::Disguised
        | MapIconKind::Revive => 2,
        MapIconKind::SpawnFlag => 1,
        _ => 0,
    };
    scratch.order.clear();
    scratch.order.extend(0..icons.len() as u32);
    // Stable sort, same order as sorting the icon references.
    scratch
        .order
        .sort_by_key(|&i| order(icons[i as usize].kind));
    for &i in &scratch.order {
        let icon = &icons[i as usize];
        let mut p = pos(proj.world_to_screen(icon.world));
        let mut size = icon_px * icon.kind.size_factor();
        if !shape.contains(p) {
            match edge_scale {
                Some(s) if icon.kind.clamps_to_edge() && s > 0.0 => {
                    size *= s;
                    p = shape.clamp(p, size * 0.5);
                }
                _ => continue,
            }
        }
        paint_icon(painter, proj, textures, p, icon, size);
        if let (Some(id), MapIconKind::SpawnFlag) = (icon.spawn_id, icon.kind) {
            scratch.flags.push((id, vec(p)));
        }
        if labels && !icon.label.is_empty() {
            painter.text(
                p + egui::vec2(0.0, size * 0.5 + 6.0),
                egui::Align2::CENTER_CENTER,
                etgold_cvar::strip_colors(&icon.label),
                egui::FontId::proportional(10.5),
                if icon.selected {
                    egui_colors::ACCENT_GOLD
                } else {
                    egui_colors::TEXT_PARCHMENT
                },
            );
        }
    }
}

fn paint_icon(
    painter: &egui::Painter,
    proj: &MapProjection,
    textures: &MapTextures,
    p: egui::Pos2,
    icon: &MapIcon,
    size: f32,
) {
    let color = match icon.kind {
        MapIconKind::FireteamMate => egui_colors::ACCENT_COMPATIBLE,
        MapIconKind::ObjectiveCarrier | MapIconKind::Objective => egui_colors::ACCENT_GOLD,
        MapIconKind::LocalPlayer => egui::Color32::WHITE,
        _ => team_color(icon.team),
    };
    if icon.selected {
        painter.circle_stroke(
            p,
            size * 0.65,
            egui::Stroke::new(2.0, egui_colors::ACCENT_GOLD),
        );
    }
    let mortar = matches!(
        icon.kind,
        MapIconKind::MortarImpact | MapIconKind::MortarImpactOutOfMap
    );
    let tint = if icon.kind == MapIconKind::MortarImpactOutOfMap {
        egui::Color32::from_white_alpha(128)
    } else {
        egui::Color32::WHITE
    };
    if let Some(tex) = icon
        .kind
        .art_path(icon.team)
        .and_then(|path| textures.icons.get(path))
    {
        let rect = egui::Rect::from_center_size(p, egui::vec2(size, size));
        if mortar {
            // `CG_DrawRotatedPic(..., .5 - (mortarFireAngles[YAW] + 45) / 360)`: the art
            // follows the fire direction on screen (+135 degrees maps north-up yaw 90 to 45).
            let yaw = icon.yaw.unwrap_or(0.0).to_radians();
            let dir = proj.world_dir_to_screen(Vec2::new(yaw.cos(), yaw.sin()));
            let angle = dir.y.atan2(dir.x) + 135_f32.to_radians();
            let mut mesh = egui::Mesh::with_texture(*tex);
            mesh.add_rect_with_uv(
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                tint,
            );
            mesh.rotate(egui::emath::Rot2::from_angle(angle), p);
            painter.add(egui::Shape::mesh(mesh));
            return;
        }
        painter.image(
            *tex,
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
        return;
    }
    match icon.kind {
        MapIconKind::LocalPlayer
        | MapIconKind::Teammate
        | MapIconKind::FireteamMate
        | MapIconKind::Disguised => {
            if let Some(yaw) = icon.yaw {
                let dir = proj
                    .world_dir_to_screen(Vec2::new(yaw.to_radians().cos(), yaw.to_radians().sin()));
                let dir = if dir.length_squared() > 0.0 {
                    dir.normalize()
                } else {
                    Vec2::NEG_Y
                };
                let side = Vec2::new(-dir.y, dir.x);
                let c = vec(p);
                let r = size * 0.6;
                painter.add(egui::Shape::convex_polygon(
                    vec![
                        pos(c + dir * r),
                        pos(c - dir * r * 0.6 + side * r * 0.7),
                        pos(c - dir * r * 0.6 - side * r * 0.7),
                    ],
                    color,
                    egui::Stroke::new(1.0, egui::Color32::BLACK),
                ));
            } else {
                painter.circle_filled(p, size * 0.5, color);
                painter.circle_stroke(p, size * 0.5, egui::Stroke::new(1.0, egui::Color32::BLACK));
            }
        }
        kind => {
            painter.circle_filled(p, size * 0.45, color.gamma_multiply(0.85));
            painter.circle_stroke(p, size * 0.45, egui::Stroke::new(1.0, egui::Color32::BLACK));
            painter.text(
                p,
                egui::Align2::CENTER_CENTER,
                kind.glyph(),
                egui::FontId::monospace((size * 0.55).max(7.0)),
                egui::Color32::WHITE,
            );
        }
    }
}

/// Limbo command map (`CG_DrawMap` interactive): whole map north-up, objectives, spawn flags and
/// teammates. Returns the clicked spawn id (`setspawnpt N`).
pub fn limbo_command_map(
    ui: &mut egui::Ui,
    size: egui::Vec2,
    coords: Option<&MapCoords>,
    textures: &MapTextures,
    icons: &[MapIcon],
) -> Option<u8> {
    limbo_command_map_with(
        ui,
        size,
        coords,
        textures,
        icons,
        &mut MapPaintScratch::default(),
    )
}

/// [`limbo_command_map`] reusing `scratch` across frames to avoid per-frame allocations.
pub fn limbo_command_map_with(
    ui: &mut egui::Ui,
    size: egui::Vec2,
    coords: Option<&MapCoords>,
    textures: &MapTextures,
    icons: &[MapIcon],
    scratch: &mut MapPaintScratch,
) -> Option<u8> {
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let painter = ui.painter_at(rect);
    let shape = MapShape::Rect(rect);
    let size_px = Vec2::new(rect.width(), rect.height());
    let Some(coords) = coords else {
        let proj = MapProjection::full_map(&MapCoords::default(), vec(rect.min), size_px);
        paint_map_background_with(&painter, shape, &proj, None, textures, 1.0, scratch);
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "No command map data",
            egui::FontId::proportional(13.0),
            egui_colors::TEXT_MUTED,
        );
        return None;
    };
    let proj = MapProjection::full_map(coords, vec(rect.min), size_px);
    paint_map_background_with(&painter, shape, &proj, Some(coords), textures, 1.0, scratch);
    let icon_px = (rect.width() / 352.0 * 6.0 * 2.0).max(8.0);
    paint_map_icons_with(
        &painter, shape, &proj, textures, icons, icon_px, None, true, scratch,
    );
    painter.rect_stroke(
        rect,
        2.0,
        egui::Stroke::new(1.5, egui_colors::BORDER_GUNMETAL),
        egui::StrokeKind::Inside,
    );
    let click = response
        .clicked()
        .then(|| response.interact_pointer_pos())
        .flatten()?;
    let half = FLAGSIZE_NORMAL * 0.5 * (rect.width() / 352.0).max(0.5);
    hit_spawn(&scratch.flags, vec(click), half)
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
mod tests {
    use super::*;

    fn oasis() -> MapCoords {
        MapCoords::from_worldspawn(Some("-4096 4096"), Some("4096 -4096")).unwrap()
    }

    #[test]
    fn mapcoords_project_world_to_map() {
        let c = oasis();
        assert_eq!(c.world_to_norm(Vec2::new(-4096.0, 4096.0)), Vec2::ZERO);
        assert_eq!(c.world_to_norm(Vec2::new(4096.0, -4096.0)), Vec2::ONE);
        assert_eq!(c.world_to_norm(Vec2::new(0.0, 0.0)), Vec2::splat(0.5));
        // North (+Y) is up (smaller v).
        assert!(c.world_to_norm(Vec2::new(0.0, 1000.0)).y < 0.5);
        let p = Vec2::new(1234.0, -567.0);
        assert!((c.norm_to_world(c.world_to_norm(p)) - p).length() < 1e-3);
    }

    #[test]
    fn mapcoords_require_both_keys_and_area() {
        assert!(MapCoords::from_worldspawn(Some("0 0"), None).is_none());
        assert!(MapCoords::from_worldspawn(Some("0 0"), Some("0 5")).is_none());
        assert_eq!(parse_vec2("12.5 -3"), Some(Vec2::new(12.5, -3.0)));
        assert_eq!(parse_vec2("12.5"), None);
    }

    #[test]
    fn full_map_projection_matches_cc_pixels() {
        // 352x352 command map: a teammate's world position lands on the image pixel the _cc
        // texture shows for that position (within one map pixel).
        let c = oasis();
        let proj = MapProjection::full_map(&c, Vec2::new(64.0, 23.0), Vec2::splat(352.0));
        let world = Vec2::new(1500.0, -2200.0);
        let screen = proj.world_to_screen(world);
        let uv = c.world_to_norm(world);
        let expected = Vec2::new(64.0, 23.0) + uv * 352.0;
        assert!((screen - expected).length() < 1.0);
        assert!((proj.screen_to_world(screen) - world).length() < 1e-2);
    }

    #[test]
    fn automap_centres_player_and_points_view_up() {
        let c = oasis();
        let player = Vec2::new(100.0, 200.0);
        let centre = Vec2::new(570.0, 66.0);
        // Facing east (yaw 0): a point east of the player is straight up on the compass.
        let proj = MapProjection::automap(&c, centre, Vec2::splat(100.0), player, 5.0, 0.0, false);
        assert!((proj.world_to_screen(player) - centre).length() < 1e-3);
        let east = proj.world_to_screen(player + Vec2::new(500.0, 0.0)) - centre;
        assert!(east.x.abs() < 1e-3 && east.y < 0.0);
        // Facing north (yaw 90): no rotation, north is up and east is right.
        let proj = MapProjection::automap(&c, centre, Vec2::splat(100.0), player, 5.0, 90.0, false);
        let north = proj.world_to_screen(player + Vec2::new(0.0, 500.0)) - centre;
        assert!(north.x.abs() < 1e-3 && north.y < 0.0);
        let east = proj.world_to_screen(player + Vec2::new(500.0, 0.0)) - centre;
        assert!(east.x > 0.0 && east.y.abs() < 1e-3);
        // Round trip under rotation.
        let proj = MapProjection::automap(&c, centre, Vec2::splat(100.0), player, 5.0, 37.0, false);
        let w = Vec2::new(-300.0, 450.0);
        assert!((proj.screen_to_world(proj.world_to_screen(w)) - w).length() < 1e-2);
    }

    #[test]
    fn zoom_steps_are_clamped() {
        assert!((adjust_automap_zoom(5.0, true) - 6.0).abs() < 1e-4);
        assert!((adjust_automap_zoom(6.0, false) - 5.0).abs() < 1e-4);
        assert_eq!(adjust_automap_zoom(7.4, true), AUTOMAP_ZOOM_MAX);
        assert_eq!(adjust_automap_zoom(0.71, false), AUTOMAP_ZOOM_MIN);
    }

    #[test]
    fn clipping_keeps_inside_polygon_and_trims_outside() {
        let inside = [
            (Vec2::new(0.0, 0.0), Vec2::new(0.2, 0.2)),
            (Vec2::new(10.0, 0.0), Vec2::new(0.8, 0.2)),
            (Vec2::new(10.0, 10.0), Vec2::new(0.8, 0.8)),
        ];
        assert_eq!(clip_to_unit_uv(&inside), inside.to_vec());
        let half_out = [
            (Vec2::new(0.0, 0.0), Vec2::new(-1.0, 0.5)),
            (Vec2::new(10.0, 0.0), Vec2::new(1.0, 0.5)),
            (Vec2::new(10.0, 10.0), Vec2::new(1.0, 0.6)),
            (Vec2::new(0.0, 10.0), Vec2::new(-1.0, 0.6)),
        ];
        let clipped = clip_to_unit_uv(&half_out);
        assert!(
            clipped
                .iter()
                .all(|(_, uv)| uv.x >= -1e-5 && uv.x <= 1.0 + 1e-5)
        );
        assert!(clipped.iter().any(|(p, _)| (p.x - 5.0).abs() < 1e-4));
        let all_out = [
            (Vec2::ZERO, Vec2::new(2.0, 2.0)),
            (Vec2::X, Vec2::new(3.0, 2.0)),
            (Vec2::Y, Vec2::new(3.0, 3.0)),
        ];
        assert!(clip_to_unit_uv(&all_out).is_empty());
    }

    #[test]
    fn spawn_click_hits_flag_box() {
        let flags = [(1u8, Vec2::new(100.0, 100.0)), (2, Vec2::new(200.0, 100.0))];
        assert_eq!(hit_spawn(&flags, Vec2::new(110.0, 92.0), 16.0), Some(1));
        assert_eq!(hit_spawn(&flags, Vec2::new(205.0, 100.0), 16.0), Some(2));
        assert_eq!(hit_spawn(&flags, Vec2::new(150.0, 100.0), 16.0), None);
    }

    fn ent(kind: i32, team: CgTeam, data: i32) -> MapEntityInfo {
        MapEntityInfo {
            kind,
            team,
            origin: Vec3::ZERO,
            yaw: None,
            data,
        }
    }

    #[test]
    fn icon_selection_follows_cg_drawmap_filters() {
        use map_entity_type as me;
        let a = CgTeam::Allies;
        assert_eq!(
            classify_map_entity(&ent(me::PLAYER, a, 3), a, 0),
            Some(MapIconKind::Teammate)
        );
        assert_eq!(
            classify_map_entity(&ent(me::PLAYER, a, 0), a, 0),
            None,
            "local player drawn separately"
        );
        assert_eq!(
            classify_map_entity(&ent(me::PLAYER, CgTeam::Axis, 3), a, 0),
            None,
            "enemy hidden"
        );
        assert_eq!(
            classify_map_entity(&ent(me::PLAYER, CgTeam::Axis, 3), CgTeam::Spectator, 0),
            Some(MapIconKind::Teammate)
        );
        assert_eq!(
            classify_map_entity(&ent(me::PLAYER_REVIVE, a, 4), a, 0),
            Some(MapIconKind::Revive)
        );
        assert_eq!(
            classify_map_entity(&ent(me::LANDMINE, a, 0), a, 9),
            Some(MapIconKind::Landmine)
        );
        assert_eq!(
            classify_map_entity(&ent(me::DESTRUCT_2, a, 0), a, 9),
            Some(MapIconKind::Destruct)
        );
        assert_eq!(
            classify_map_entity(&ent(me::TANK_DEAD, a, 0), a, 9),
            Some(MapIconKind::Tank)
        );
        assert_eq!(
            MapIconKind::SpawnFlag.art_path(CgTeam::Axis),
            Some("gfx/limbo/cm_flagaxis")
        );
        assert_eq!(
            MapIconKind::Landmine.art_path(a),
            Some("sprites/landmine_allied")
        );
        assert!(MapIconKind::Construct.clamps_to_edge() && !MapIconKind::Teammate.clamps_to_edge());
    }

    #[test]
    fn location_file_parses_comments_and_repeats() {
        let text = "// header\n/* block\nstill */\n100 200 30 \"Old City\"\n150 250 30 @\n0 0 0 Nowhere\n-50 60 7 Axis Depot\n";
        let locs = parse_location_file(text);
        assert_eq!(locs.len(), 3);
        assert_eq!(locs[0].name, "Old City");
        assert_eq!(locs[1].name, "Old City");
        assert_eq!(locs[1].origin, Vec3::new(150.0, 250.0, 30.0));
        assert_eq!(locs[2].name, "Axis Depot");
    }

    #[test]
    fn location_describe_uses_names_then_grid() {
        let c = oasis();
        let mut table = LocationTable {
            locations: vec![
                MapLocation {
                    origin: Vec3::new(0.0, 0.0, 0.0),
                    name: "Pump Station".into(),
                },
                MapLocation {
                    origin: Vec3::new(3000.0, 3000.0, 0.0),
                    name: "Old City".into(),
                },
            ],
            grid: Some(LocationGrid::new(&c)),
        };
        assert_eq!(
            table.describe(Vec3::new(2900.0, 2800.0, 0.0), 3, 0),
            "Old City"
        );
        assert_eq!(table.describe(Vec3::new(10.0, 10.0, 0.0), 3, 4), "Pump");
        assert!(
            table
                .describe(Vec3::new(10.0, 10.0, 0.0), LOC_FTEAM | LOC_SHOWCOORDS, 0)
                .starts_with("Pump Station (")
        );
        table.locations.clear();
        let grid = table.describe(Vec3::new(-4000.0, 4000.0, 0.0), 3, 0);
        assert_eq!(grid, "(A,0)");
        assert_eq!(
            table.describe(Vec3::ZERO, LOC_FTEAM | LOC_KEEPUNKNOWN, 0),
            "Unknown"
        );
        assert_eq!(table.describe(Vec3::new(-4000.0, 4000.0, 0.0), 0, 0), "A,0");
    }

    #[test]
    fn raw_map_name_strips_path_and_extension() {
        assert_eq!(raw_map_name("maps/Oasis.bsp"), "oasis");
        assert_eq!(raw_map_name("goldrush"), "goldrush");
    }

    #[test]
    fn clip_into_reuses_buffers_with_identical_output() {
        let half_out = [
            (Vec2::new(0.0, 0.0), Vec2::new(-1.0, 0.5)),
            (Vec2::new(10.0, 0.0), Vec2::new(1.0, 0.5)),
            (Vec2::new(10.0, 10.0), Vec2::new(1.0, 0.6)),
            (Vec2::new(0.0, 10.0), Vec2::new(-1.0, 0.6)),
        ];
        let (mut out, mut tmp) = (Vec::new(), Vec::new());
        for _ in 0..3 {
            clip_to_unit_uv_into(&half_out, &mut out, &mut tmp);
            assert_eq!(out, clip_to_unit_uv(&half_out));
        }
        let all_out = [
            (Vec2::ZERO, Vec2::new(2.0, 2.0)),
            (Vec2::X, Vec2::new(3.0, 2.0)),
            (Vec2::Y, Vec2::new(3.0, 3.0)),
        ];
        clip_to_unit_uv_into(&all_out, &mut out, &mut tmp);
        assert!(out.is_empty());
    }

    #[test]
    fn circle_outline_lut_matches_direct_trig() {
        let shape = MapShape::Circle {
            center: egui::pos2(10.0, 20.0),
            radius: 30.0,
        };
        let poly = shape.polygon();
        assert_eq!(poly.len(), CIRCLE_SEGMENTS);
        for (i, p) in poly.iter().enumerate() {
            let a = i as f32 / CIRCLE_SEGMENTS as f32 * std::f32::consts::TAU;
            assert_eq!(
                *p,
                egui::pos2(10.0, 20.0) + egui::vec2(a.cos(), a.sin()) * 30.0
            );
        }
    }

    #[test]
    fn collect_into_reuses_icons_and_matches_fresh_list() {
        use map_entity_type as me;
        let mut state = CGameState::new();
        state.map_entities.push(ent(me::PLAYER, CgTeam::Allies, 3));
        state
            .map_entities
            .push(ent(me::LANDMINE, CgTeam::Allies, 0));
        let mut live = LiveMapView {
            team: CgTeam::Allies,
            ..default()
        };
        live.players
            .insert(3, (Vec3::new(5.0, 6.0, 0.0), Some(90.0)));
        let mut buf = Vec::new();
        collect_map_icons_into(&mut buf, &state, &live, &[3], true, true);
        assert_eq!(buf, collect_map_icons(&state, &live, &[3], true, true));
        assert_eq!(buf[0].kind, MapIconKind::FireteamMate);
        // Fewer icons next frame: stale slots are dropped, kinds / positions refreshed.
        state.map_entities.pop();
        collect_map_icons_into(&mut buf, &state, &live, &[], true, true);
        assert_eq!(buf, collect_map_icons(&state, &live, &[], true, true));
        assert_eq!(buf.len(), 2);
        assert_eq!(buf[0].kind, MapIconKind::Teammate);
    }

    #[test]
    fn map_textures_sync_early_outs_until_art_changes() {
        let mut assets = Assets::<Image>::default();
        let mut data = CommandMapData::default();
        let compass = UiVfsImage::shared(assets.add(Image::default()), UVec2::ONE);
        data.icons.insert("gfx/2d/compass", compass);
        let mut textures = MapTextures::default();
        assert!(textures.needs_sync(&data), "never synced");
        textures.synced = Some(map_textures_signature(&data));
        assert!(
            !textures.needs_sync(&data),
            "unchanged data skips egui lookups"
        );

        // A levelshot without mapcoords is not drawn: no resync.
        let shot = UiVfsImage::shared(assets.add(Image::default()), UVec2::ONE);
        data.levelshot = Some(shot);
        assert!(!textures.needs_sync(&data));
        data.coords = Some(oasis());
        assert!(textures.needs_sync(&data));
        textures.synced = Some(map_textures_signature(&data));

        // New icon art (VFS remount / reload) resyncs.
        let ft = UiVfsImage::shared(assets.add(Image::default()), UVec2::ONE);
        data.icons.insert("sprites/fireteam", ft);
        assert!(textures.needs_sync(&data));
    }
}
