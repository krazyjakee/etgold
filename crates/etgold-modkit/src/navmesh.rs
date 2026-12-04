//! Offline tiled navigation mesh (`.egwnav` / `ENAV1`) baker for ETGold Worlds (issue #155).
//!
//! Rasterizes `.egw` terrain heightfields, worldspawn collision brushes, and compiled `col_*`
//! prop hulls via [`EgwCollisionWorld`] using exact id Tech 3 / W:ET agent dimensions, producing
//! deterministic, bounded tiled convex polygons with intra-tile/cross-tile portal links,
//! per-polygon obstacle clearance radii, and off-mesh ladder/stair/drop links.
//!
//! This module is 100% pure Rust (Bevy-free) and preserves native id Tech 3 **right-handed
//! Z-up `f32`** Quake units throughout.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use etgold_bsp::MAX_EGWBIN_BYTES;
use etgold_bsp::navmesh::{
    ENAV_FORMAT_VERSION, EgwNavMesh, MAX_NAV_LINKS_PER_TILE, MAX_NAV_OFFMESH_LINKS,
    MAX_NAV_POLYS_PER_TILE, MAX_NAV_TILES, MAX_NAV_VERTS_PER_TILE, NAV_AREA_CROUCH,
    NAV_AREA_DOORWAY, NAV_AREA_DROP, NAV_AREA_LADDER, NAV_AREA_ROAD_VEHICLE, NAV_AREA_STAIR,
    NAV_AREA_WALKABLE, NAV_AREA_WATER, NavLink, NavOffMeshLink, NavPoly, NavPolyRef, NavTile,
};
use etgold_bsp::{
    EGW_HARD_COORD_BOUND, EgwCollisionBrush, EgwHeightfieldTileData, EgwManifest,
    MAX_EGW_MANIFEST_BYTES, parse_entities,
};
use etgold_physics::{
    CONTENTS_DONOTENTER, CONTENTS_LAVA, CONTENTS_PLAYERCLIP, CONTENTS_SLIME, CONTENTS_SOLID,
    CONTENTS_WATER, CROUCH_MAXS, CROUCH_MINS, CollisionWorld, EgwCollisionWorld,
    EgwHeightfieldData, STAND_MAXS, STAND_MINS, SURF_LADDER, SURF_SKY,
};
use glam::Vec3;

use crate::{EntrySource, MANIFEST_FILE, ModkitError, io_err};

/// Default W:ET infantry collision hull half-width (`±18.0` XY).
pub const DEFAULT_AGENT_RADIUS: f32 = STAND_MAXS.x;
/// Default W:ET standing player hull height (`72.0` Quake units, `z: -24..+48`).
pub const DEFAULT_AGENT_HEIGHT: f32 = STAND_MAXS.z - STAND_MINS.z;
/// Default W:ET crouching player hull height (`48.0` Quake units, `z: -24..+24`).
pub const DEFAULT_AGENT_CROUCH_HEIGHT: f32 = CROUCH_MAXS.z - CROUCH_MINS.z;
/// Exact id Tech 3 / W:ET stair step-up height (`STEPSIZE = 18.0`).
pub const DEFAULT_STEP_HEIGHT: f32 = 18.0;
/// Exact id Tech 3 / W:ET minimum walkable ground normal Z (`MIN_WALK_NORMAL = 0.7`, ~45.5°).
pub const DEFAULT_MIN_WALK_NORMAL: f32 = 0.7;
/// Default horizontal rasterization cell spacing in Quake units.
pub const DEFAULT_CELL_SIZE: f32 = 32.0;
/// Fallback tile size for brush-only worlds without terrain heightfield tiles.
pub const DEFAULT_NAV_TILE_SIZE: f32 = 1024.0;
/// Default cap on rasterization cells per tile axis (bounds compile time on 4k/8k tiles).
pub const DEFAULT_MAX_CELLS_PER_TILE_AXIS: usize = 64;
/// Default minimum horizontal obstacle clearance (Quake units) for [`NAV_AREA_ROAD_VEHICLE`].
pub const DEFAULT_VEHICLE_CLEARANCE: f32 = 96.0;
/// Default minimum surface normal Z for [`NAV_AREA_ROAD_VEHICLE`].
pub const DEFAULT_VEHICLE_MIN_NORMAL: f32 = 0.85;
/// Default maximum safe ledge drop height emitted as a one-way [`NAV_AREA_DROP`] off-mesh link.
pub const DEFAULT_MAX_DROP_HEIGHT: f32 = 192.0;
/// Default maximum jump/stair step emitted as a bidirectional [`NAV_AREA_STAIR`] off-mesh link.
pub const DEFAULT_MAX_STAIR_LINK_HEIGHT: f32 = 42.0;

/// Solid mask blocking player movement and defining walkable floors/obstacles.
const MASK_WALKABLE_SOLID: u32 = CONTENTS_SOLID | CONTENTS_PLAYERCLIP;
/// Hazard / do-not-enter contents mask excluded from walkable navigation polygons.
const MASK_HAZARD_CONTENTS: u32 = CONTENTS_LAVA | CONTENTS_SLIME | CONTENTS_DONOTENTER;
/// Maximum stacked walkable floor layers discovered in a single vertical XY column.
const MAX_LAYERS_PER_COLUMN: usize = 8;
/// Maximum clearance distance tracked by the 2D distance transform (Quake units).
const MAX_CLEARANCE_RADIUS: f32 = 1024.0;
/// Quantization scale (1/16 Quake unit) for deterministic per-tile vertex deduplication.
const VERT_QUANT_SCALE: f32 = 16.0;
/// Cardinal neighbor direction offsets: `0 = S (-Y)`, `1 = E (+X)`, `2 = N (+Y)`, `3 = W (-X)`.
const DIR_OFFSETS: [(isize, isize); 4] = [(0, -1), (1, 0), (0, 1), (-1, 0)];
/// Opposite cardinal direction index (`S<->N`, `E<->W`).
const DIR_OPPOSITE: [usize; 4] = [2, 3, 0, 1];

/// Offline navmesh baking parameters (all dimensions in id Tech 3 Z-up Quake units).
#[derive(Debug, Clone, PartialEq)]
pub struct NavBakeConfig {
    /// Target horizontal cell spacing (default `32.0`).
    pub cell_size: f32,
    /// Optional explicit square tile size override (defaults to heightfield tile size or `1024.0`).
    pub tile_size: Option<f32>,
    /// Cap on sampling cells per tile axis (default `64`).
    pub max_cells_per_tile_axis: usize,
    /// Player hull radius (`18.0` in W:ET).
    pub agent_radius: f32,
    /// Standing player hull height (`72.0` in W:ET).
    pub agent_height: f32,
    /// Crouching player hull height (`48.0` in W:ET).
    pub agent_crouch_height: f32,
    /// Climbable step height (`STEPSIZE = 18.0` in W:ET).
    pub max_step_height: f32,
    /// Minimum Z component of a walkable floor normal (`MIN_WALK_NORMAL = 0.7` in W:ET).
    pub min_walk_normal: f32,
    /// Minimum obstacle clearance radius required to set [`NAV_AREA_ROAD_VEHICLE`].
    pub vehicle_clearance_radius: f32,
    /// Minimum surface normal Z required to set [`NAV_AREA_ROAD_VEHICLE`].
    pub vehicle_min_normal: f32,
    /// Maximum vertical drop emitted as a one-way [`NAV_AREA_DROP`] off-mesh link.
    pub max_drop_height: f32,
    /// Maximum vertical gap emitted as a bidirectional [`NAV_AREA_STAIR`] off-mesh link.
    pub max_stair_link_height: f32,
    /// Maximum planar height error allowed when merging cells into a convex quad.
    pub merge_max_height_err: f32,
    /// Minimum normal dot product allowed when merging cells into a convex quad.
    pub merge_min_normal_dot: f32,
    /// Maximum merged rectangle length (in cells) along X or Y.
    pub max_merged_rect_cells: usize,
}

impl Default for NavBakeConfig {
    fn default() -> Self {
        Self {
            cell_size: DEFAULT_CELL_SIZE,
            tile_size: None,
            max_cells_per_tile_axis: DEFAULT_MAX_CELLS_PER_TILE_AXIS,
            agent_radius: DEFAULT_AGENT_RADIUS,
            agent_height: DEFAULT_AGENT_HEIGHT,
            agent_crouch_height: DEFAULT_AGENT_CROUCH_HEIGHT,
            max_step_height: DEFAULT_STEP_HEIGHT,
            min_walk_normal: DEFAULT_MIN_WALK_NORMAL,
            vehicle_clearance_radius: DEFAULT_VEHICLE_CLEARANCE,
            vehicle_min_normal: DEFAULT_VEHICLE_MIN_NORMAL,
            max_drop_height: DEFAULT_MAX_DROP_HEIGHT,
            max_stair_link_height: DEFAULT_MAX_STAIR_LINK_HEIGHT,
            merge_max_height_err: 4.0,
            merge_min_normal_dot: 0.985,
            max_merged_rect_cells: 16,
        }
    }
}

impl NavBakeConfig {
    fn validate(&self) -> Result<(), String> {
        if !self.cell_size.is_finite() || self.cell_size <= 0.0 {
            return Err(format!(
                "cell_size must be finite and positive, got {}",
                self.cell_size
            ));
        }
        if let Some(ts) = self.tile_size
            && (!ts.is_finite() || ts <= 0.0)
        {
            return Err(format!("tile_size must be finite and positive, got {ts}"));
        }
        if self.max_cells_per_tile_axis < 4 {
            return Err(format!(
                "max_cells_per_tile_axis must be >= 4, got {}",
                self.max_cells_per_tile_axis
            ));
        }
        if !self.agent_radius.is_finite() || self.agent_radius <= 0.0 {
            return Err(format!(
                "agent_radius must be finite and positive, got {}",
                self.agent_radius
            ));
        }
        if !self.agent_height.is_finite() || self.agent_height <= 0.0 {
            return Err(format!(
                "agent_height must be finite and positive, got {}",
                self.agent_height
            ));
        }
        if !self.agent_crouch_height.is_finite()
            || self.agent_crouch_height <= 0.0
            || self.agent_crouch_height > self.agent_height
        {
            return Err(format!(
                "agent_crouch_height {} must be in (0, agent_height={}]",
                self.agent_crouch_height, self.agent_height
            ));
        }
        if !self.max_step_height.is_finite() || self.max_step_height < 0.0 {
            return Err(format!(
                "max_step_height must be finite and non-negative, got {}",
                self.max_step_height
            ));
        }
        if !self.min_walk_normal.is_finite()
            || self.min_walk_normal <= 0.0
            || self.min_walk_normal > 1.0
        {
            return Err(format!(
                "min_walk_normal must be in (0, 1], got {}",
                self.min_walk_normal
            ));
        }
        Ok(())
    }
}

/// Summary metrics returned by [`bake_nav_for_pack`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavBakeReport {
    /// Output `.egwnav` file written to disk.
    pub out_path: PathBuf,
    /// Map stem that was baked.
    pub map_name: String,
    /// Number of tiles written to the navmesh.
    pub tile_count: usize,
    /// Total number of convex walkable polygons across all tiles.
    pub poly_count: usize,
    /// Total number of directed neighbour portal links across all tiles.
    pub link_count: usize,
    /// Number of directed portal links crossing between distinct tiles.
    pub cross_tile_link_count: usize,
    /// Number of off-mesh traversal links (ladders, stairs, drops, doorways).
    pub offmesh_link_count: usize,
    /// Encoded `.egwnav` payload size in bytes.
    pub byte_size: usize,
}

/// Tile grid geometry calculated for a world before rasterization.
#[derive(Debug, Clone, Copy)]
struct TileGridSpec {
    origin_xy: [f32; 2],
    tile_size: f32,
    cols: usize,
    rows: usize,
    cells_per_tile: usize,
    cell_size: f32,
    min_z: f32,
    max_z: f32,
}

/// One walkable surface layer discovered at a rasterization cell `(gx, gy)`.
#[derive(Debug, Clone)]
struct CellSpan {
    z: f32,
    rest_z: f32,
    normal: Vec3,
    area_flags: u32,
    clearance_radius: f32,
    /// Connected neighbor span index in each cardinal direction (`0=S, 1=E, 2=N, 3=W`).
    neighbors: [Option<usize>; 4],
    /// Assigned polygon reference once merged.
    poly: Option<NavPolyRef>,
}

/// Merged rectangular polygon metadata tracked until portal links are generated.
#[derive(Debug, Clone, Copy)]
struct PolyRect {
    tile_idx: usize,
    poly_idx: usize,
    tx: usize,
    ty: usize,
    lx: usize,
    ly: usize,
    w: usize,
    h: usize,
    /// Flattened `(dy * w + dx) -> span_idx` indices for border edge lookup.
    first_span_offset: usize,
}

/// Deterministically bake a tiled [`EgwNavMesh`] (`ENAV1`) from an `.egw` manifest and its
/// decoded `EHF1` heightfield tiles using [`EgwCollisionWorld`].
///
/// # Errors
/// Returns an error string if the configuration or inputs are invalid or fail navmesh validation.
pub fn bake_navmesh(
    manifest: &EgwManifest,
    heightfields: &[EgwHeightfieldTileData],
    config: &NavBakeConfig,
) -> Result<EgwNavMesh, String> {
    config.validate()?;
    if manifest.tiles.len() != heightfields.len() {
        return Err(format!(
            "manifest declares {} tiles but {} heightfields were supplied",
            manifest.tiles.len(),
            heightfields.len()
        ));
    }

    let paired_tiles: Vec<EgwHeightfieldData> = manifest
        .tiles
        .iter()
        .cloned()
        .zip(heightfields.iter().cloned())
        .map(|(tile, data)| EgwHeightfieldData::new(tile, data))
        .collect();
    let world = EgwCollisionWorld::from_manifest(manifest, paired_tiles);

    let Some(grid) = compute_tile_grid(manifest, config) else {
        let empty = EgwNavMesh {
            version: ENAV_FORMAT_VERSION,
            origin_xy: [manifest.world_mins[0], manifest.world_mins[1]],
            tile_size: config.tile_size.unwrap_or(DEFAULT_NAV_TILE_SIZE),
            grid_dims: [0, 0],
            agent_radius: config.agent_radius,
            agent_height: config.agent_height,
            agent_crouch_height: config.agent_crouch_height,
            max_step_height: config.max_step_height,
            world_mins: Vec3::from_array(manifest.world_mins),
            world_maxs: Vec3::from_array(manifest.world_maxs),
            tiles: Vec::new(),
            offmesh_links: Vec::new(),
        };
        empty.validate().map_err(|e| e.to_string())?;
        return Ok(empty);
    };

    let global_cols = grid.cols * grid.cells_per_tile;
    let global_rows = grid.rows * grid.cells_per_tile;
    let total_cells = global_cols * global_rows;

    // Build a lightweight per-tile index of solid brushes to accelerate column & edge queries.
    let tile_brushes = index_brushes_by_tile(manifest, &grid, config.agent_radius + grid.cell_size);
    let door_volumes = collect_doorway_volumes(manifest);

    // Stage 1: Multi-layer vertical column sampling across all global cells.
    let mut columns: Vec<Vec<CellSpan>> = Vec::with_capacity(total_cells);
    for gy in 0..global_rows {
        let ty = gy / grid.cells_per_tile;
        let wy = grid.origin_xy[1] + (gy as f32 + 0.5) * grid.cell_size;
        for gx in 0..global_cols {
            let tx = gx / grid.cells_per_tile;
            let wx = grid.origin_xy[0] + (gx as f32 + 0.5) * grid.cell_size;
            let brushes_in_tile = &tile_brushes[ty * grid.cols + tx];
            let spans = sample_column(
                &world,
                manifest,
                heightfields,
                brushes_in_tile,
                &door_volumes,
                wx,
                wy,
                grid.min_z,
                grid.max_z,
                config,
            );
            columns.push(spans);
        }
    }

    // Stage 2: Symmetric 4-way neighbor graph over cell spans.
    connect_span_neighbors(
        &world,
        manifest,
        &tile_brushes,
        &grid,
        global_cols,
        global_rows,
        config,
        &mut columns,
    );

    // Stage 3: Multi-source BFS obstacle distance transform (per-cell clearance radius) +
    // vehicle road tagging.
    compute_clearance_and_vehicle_flags(&grid, global_cols, global_rows, config, &mut columns);

    // Stage 4: Per-tile greedy convex rectangle merging into `NavTile` polygons and vertices.
    let (mut tiles, poly_rects, rect_spans) =
        build_tiles_from_spans(&grid, global_cols, config, &mut columns);

    // Stage 5: Intra-tile and cross-tile portal link construction from merged polygon borders.
    build_portal_links(
        &grid,
        global_cols,
        &columns,
        &poly_rects,
        &rect_spans,
        &mut tiles,
    );

    // Compute tight world bounds across generated tiles (fallback to manifest bounds if empty).
    let (world_mins, world_maxs) = compute_nav_world_bounds(manifest, &tiles);

    let mut mesh = EgwNavMesh {
        version: ENAV_FORMAT_VERSION,
        origin_xy: grid.origin_xy,
        tile_size: grid.tile_size,
        grid_dims: [grid.cols as u16, grid.rows as u16],
        agent_radius: config.agent_radius,
        agent_height: config.agent_height,
        agent_crouch_height: config.agent_crouch_height,
        max_step_height: config.max_step_height,
        world_mins,
        world_maxs,
        tiles,
        offmesh_links: Vec::new(),
    };

    // Stage 6: Off-mesh links (`SURF_LADDER` brush faces + steep stairs / safe ledge drops).
    let mut offmesh_links = Vec::new();
    collect_ladder_offmesh_links(manifest, &mesh, grid.cell_size, config, &mut offmesh_links);
    collect_step_and_drop_offmesh_links(
        &world,
        &grid,
        global_cols,
        global_rows,
        &columns,
        config,
        &mut offmesh_links,
    );
    offmesh_links.truncate(MAX_NAV_OFFMESH_LINKS);
    mesh.offmesh_links = offmesh_links;

    mesh.validate().map_err(|e| e.to_string())?;
    Ok(mesh)
}

/// Bakes and encodes the `.egwnav` binary for a compiled world, updating `manifest.navmesh_path`
/// and returning `(vfs_path, bytes)` ready to add to a `.pk3` or loose build.
///
/// # Errors
/// Returns [`ModkitError::Content`] if heightfield decoding, baking, or encoding fails.
pub fn bake_nav_for_compiled_world(
    manifest: &mut EgwManifest,
    heightfield_files: &[(String, Vec<u8>)],
    config: &NavBakeConfig,
) -> Result<(String, Vec<u8>), ModkitError> {
    let mut heightfields = Vec::with_capacity(manifest.tiles.len());
    for tile in &manifest.tiles {
        let target_lower = tile.height_path.to_ascii_lowercase();
        let (_, ehf_bytes) = heightfield_files
            .iter()
            .find(|(p, _)| p.to_ascii_lowercase() == target_lower)
            .ok_or_else(|| {
                ModkitError::Content(format!(
                    "missing compiled EHF1 heightfield '{}' while baking navmesh",
                    tile.height_path
                ))
            })?;
        let decoded = EgwHeightfieldTileData::decode_ehf(ehf_bytes).map_err(|e| {
            ModkitError::Content(format!("invalid EHF1 '{}': {e}", tile.height_path))
        })?;
        heightfields.push(decoded);
    }

    let mesh = bake_navmesh(manifest, &heightfields, config).map_err(ModkitError::Content)?;
    let bytes = mesh
        .encode()
        .map_err(|e| ModkitError::Content(format!("encode navmesh: {e}")))?;
    let vfs_path = EgwNavMesh::vfs_path(&manifest.name);
    manifest.navmesh_path = Some(vfs_path.clone());
    Ok((vfs_path, bytes))
}

/// Bake a `.egwnav` navigation mesh for a `[world]` pack directory, built-in world directory
/// (`maps/tank_arena`, `maps/iron_valley`), or standalone `.egw` manifest file using default
/// W:ET agent parameters and write it to `out_path`.
///
/// # Errors
/// Returns [`ModkitError`] if loading, baking, encoding, or writing fails.
pub fn bake_nav_for_pack(pack_dir: &Path, out_path: &Path) -> Result<NavBakeReport, ModkitError> {
    bake_nav_for_pack_with_config(pack_dir, out_path, &NavBakeConfig::default())
}

/// Same as [`bake_nav_for_pack`] with custom [`NavBakeConfig`] baking parameters.
///
/// # Errors
/// Returns [`ModkitError`] if loading, baking, encoding, or writing fails.
pub fn bake_nav_for_pack_with_config(
    pack_dir: &Path,
    out_path: &Path,
    config: &NavBakeConfig,
) -> Result<NavBakeReport, ModkitError> {
    let (manifest, heightfields) = load_world_inputs(pack_dir)?;
    let mesh = bake_navmesh(&manifest, &heightfields, config).map_err(ModkitError::Content)?;
    let bytes = mesh
        .encode()
        .map_err(|e| ModkitError::Content(format!("encode navmesh: {e}")))?;

    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(io_err(parent))?;
    }
    fs::write(out_path, &bytes).map_err(io_err(out_path))?;

    let mut cross_tile_link_count = 0usize;
    for (tile_idx, tile) in mesh.tiles.iter().enumerate() {
        for link in &tile.links {
            if usize::from(link.target.tile_idx) != tile_idx {
                cross_tile_link_count += 1;
            }
        }
    }

    Ok(NavBakeReport {
        out_path: out_path.to_owned(),
        map_name: manifest.name.clone(),
        tile_count: mesh.tiles.len(),
        poly_count: mesh.total_polys(),
        link_count: mesh.total_links(),
        cross_tile_link_count,
        offmesh_link_count: mesh.offmesh_links.len(),
        byte_size: bytes.len(),
    })
}

fn load_world_inputs(
    pack_or_egw: &Path,
) -> Result<(EgwManifest, Vec<EgwHeightfieldTileData>), ModkitError> {
    if pack_or_egw.is_file() {
        let meta = fs::metadata(pack_or_egw).map_err(io_err(pack_or_egw))?;
        if meta.len() > MAX_EGW_MANIFEST_BYTES as u64 {
            return Err(ModkitError::Content(format!(
                "'{}' exceeds MAX_EGW_MANIFEST_BYTES ({MAX_EGW_MANIFEST_BYTES})",
                pack_or_egw.display()
            )));
        }
        let text = fs::read_to_string(pack_or_egw).map_err(io_err(pack_or_egw))?;
        // Binary instance/brush sidecar beside the manifest (`maps/<map>.egwbin`).
        let sidecar_path = pack_or_egw.with_extension("egwbin");
        let sidecar = if sidecar_path.is_file() {
            let len = fs::metadata(&sidecar_path)
                .map_err(io_err(&sidecar_path))?
                .len();
            if len > MAX_EGWBIN_BYTES as u64 {
                return Err(ModkitError::Content(format!(
                    "'{}' exceeds MAX_EGWBIN_BYTES ({MAX_EGWBIN_BYTES})",
                    sidecar_path.display()
                )));
            }
            Some(fs::read(&sidecar_path).map_err(io_err(&sidecar_path))?)
        } else {
            None
        };
        let manifest = EgwManifest::parse_with_sidecar(&text, sidecar.as_deref())
            .map_err(|e| ModkitError::Content(format!("parse '{}': {e}", pack_or_egw.display())))?;
        let parent = pack_or_egw.parent().unwrap_or_else(|| Path::new("."));
        let root = if parent
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("maps"))
        {
            parent.parent().unwrap_or(parent)
        } else {
            parent
        };
        let mut heightfields = Vec::with_capacity(manifest.tiles.len());
        for tile in &manifest.tiles {
            let hf_path = root.join(&tile.height_path);
            let bytes = fs::read(&hf_path).map_err(io_err(&hf_path))?;
            let decoded = EgwHeightfieldTileData::decode_ehf(&bytes).map_err(|e| {
                ModkitError::Content(format!("invalid EHF1 '{}': {e}", hf_path.display()))
            })?;
            heightfields.push(decoded);
        }
        return Ok((manifest, heightfields));
    }

    let manifest_path = pack_or_egw.join(MANIFEST_FILE);
    if manifest_path.exists() {
        let (pack_manifest, contents) = crate::assemble_pack_contents(pack_or_egw)?;
        let world = pack_manifest.world.as_ref().ok_or_else(|| {
            ModkitError::Content(format!(
                "{} does not define a [world] table",
                manifest_path.display()
            ))
        })?;
        let egw_key = format!("maps/{}.egw", world.map);
        let egw_bytes = read_contents_ci(&contents.files, &egw_key)?;
        let egw_text = std::str::from_utf8(&egw_bytes)
            .map_err(|e| ModkitError::Content(format!("'{egw_key}' is not UTF-8: {e}")))?;
        let sidecar_key = EgwManifest::sidecar_vfs_path(&world.map);
        let sidecar = if contents
            .files
            .keys()
            .any(|k| k.eq_ignore_ascii_case(&sidecar_key))
        {
            Some(read_contents_ci(&contents.files, &sidecar_key)?)
        } else {
            None
        };
        let manifest = EgwManifest::parse_with_sidecar(egw_text, sidecar.as_deref())
            .map_err(|e| ModkitError::Content(format!("invalid compiled '{egw_key}': {e}")))?;
        let mut heightfields = Vec::with_capacity(manifest.tiles.len());
        for tile in &manifest.tiles {
            let bytes = read_contents_ci(&contents.files, &tile.height_path)?;
            let decoded = EgwHeightfieldTileData::decode_ehf(&bytes).map_err(|e| {
                ModkitError::Content(format!("invalid EHF1 '{}': {e}", tile.height_path))
            })?;
            heightfields.push(decoded);
        }
        return Ok((manifest, heightfields));
    }

    if let Some(name) = pack_or_egw
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|name| crate::world::BUILTIN_WORLDS.contains(name))
    {
        let compiled = match name {
            "tank_arena" => crate::world::compile_tank_arena().map_err(ModkitError::Content)?,
            "iron_valley" => crate::showcase::compile_iron_valley_from(Some(pack_or_egw))
                .map_err(ModkitError::Content)?,
            _ => unreachable!(),
        };
        let mut heightfields = Vec::with_capacity(compiled.manifest.tiles.len());
        for tile in &compiled.manifest.tiles {
            let target_lower = tile.height_path.to_ascii_lowercase();
            let (_, bytes) = compiled
                .heightfield_files
                .iter()
                .find(|(p, _)| p.to_ascii_lowercase() == target_lower)
                .ok_or_else(|| {
                    ModkitError::Content(format!(
                        "missing compiled heightfield '{}'",
                        tile.height_path
                    ))
                })?;
            let decoded = EgwHeightfieldTileData::decode_ehf(bytes).map_err(|e| {
                ModkitError::Content(format!("invalid EHF1 '{}': {e}", tile.height_path))
            })?;
            heightfields.push(decoded);
        }
        return Ok((compiled.manifest, heightfields));
    }

    let _ = fs::read_to_string(&manifest_path).map_err(io_err(&manifest_path))?;
    Err(ModkitError::Content(format!(
        "unsupported world input '{}'",
        pack_or_egw.display()
    )))
}

fn read_contents_ci(
    files: &BTreeMap<String, EntrySource>,
    target: &str,
) -> Result<Vec<u8>, ModkitError> {
    let lower = target.to_ascii_lowercase();
    let (_, src) = files
        .iter()
        .find(|(k, _)| k.to_ascii_lowercase() == lower)
        .ok_or_else(|| ModkitError::Content(format!("missing packaged file '{target}'")))?;
    match src {
        EntrySource::Bytes(bytes) => Ok(bytes.clone()),
        EntrySource::File(path) => fs::read(path).map_err(io_err(path)),
    }
}

fn compute_tile_grid(manifest: &EgwManifest, config: &NavBakeConfig) -> Option<TileGridSpec> {
    if manifest.tiles.is_empty() && manifest.collision_brushes.is_empty() {
        return None;
    }

    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut min_z = f32::INFINITY;
    let mut max_z = f32::NEG_INFINITY;

    let mut tile_origin_anchor: Option<[f32; 2]> = None;
    let mut default_tile_size = DEFAULT_NAV_TILE_SIZE;

    for tile in &manifest.tiles {
        min_x = min_x.min(tile.origin_xy[0]);
        min_y = min_y.min(tile.origin_xy[1]);
        max_x = max_x.max(tile.origin_xy[0] + tile.tile_size);
        max_y = max_y.max(tile.origin_xy[1] + tile.tile_size);
        min_z = min_z.min(tile.min_z);
        max_z = max_z.max(tile.max_z);
        match tile_origin_anchor {
            None => {
                tile_origin_anchor = Some(tile.origin_xy);
                default_tile_size = tile.tile_size;
            }
            Some(ref mut anchor) => {
                anchor[0] = anchor[0].min(tile.origin_xy[0]);
                anchor[1] = anchor[1].min(tile.origin_xy[1]);
                default_tile_size = default_tile_size.min(tile.tile_size);
            }
        }
    }

    for brush in &manifest.collision_brushes {
        if (brush.contents & MASK_WALKABLE_SOLID) == 0 {
            continue;
        }
        min_x = min_x.min(brush.mins[0].min(brush.maxs[0]));
        min_y = min_y.min(brush.mins[1].min(brush.maxs[1]));
        max_x = max_x.max(brush.mins[0].max(brush.maxs[0]));
        max_y = max_y.max(brush.mins[1].max(brush.maxs[1]));
        min_z = min_z.min(brush.mins[2].min(brush.maxs[2]));
        max_z = max_z.max(brush.mins[2].max(brush.maxs[2]));
    }

    if !(min_x.is_finite()
        && min_y.is_finite()
        && max_x.is_finite()
        && max_y.is_finite()
        && min_z.is_finite()
        && max_z.is_finite())
    {
        return None;
    }

    let mut tile_size = config.tile_size.unwrap_or(default_tile_size).max(64.0);

    // Align grid origin to heightfield tile origins so navmesh tile boundaries coincide cleanly
    // with terrain tile boundaries.
    let origin_xy = if let Some(anchor) = tile_origin_anchor {
        let shift_x = ((anchor[0] - min_x) / tile_size).ceil().max(0.0);
        let shift_y = ((anchor[1] - min_y) / tile_size).ceil().max(0.0);
        [
            anchor[0] - shift_x * tile_size,
            anchor[1] - shift_y * tile_size,
        ]
    } else {
        [min_x, min_y]
    };

    let span_x = (max_x - origin_xy[0]).max(tile_size);
    let span_y = (max_y - origin_xy[1]).max(tile_size);
    let mut cols = ((span_x / tile_size) - 1e-4).ceil().max(1.0) as usize;
    let mut rows = ((span_y / tile_size) - 1e-4).ceil().max(1.0) as usize;
    while cols.saturating_mul(rows) > MAX_NAV_TILES {
        tile_size *= 2.0;
        cols = ((span_x / tile_size) - 1e-4).ceil().max(1.0) as usize;
        rows = ((span_y / tile_size) - 1e-4).ceil().max(1.0) as usize;
    }

    let cells_per_tile = (tile_size / config.cell_size)
        .round()
        .clamp(4.0, config.max_cells_per_tile_axis as f32) as usize;
    let cell_size = tile_size / cells_per_tile as f32;

    Some(TileGridSpec {
        origin_xy,
        tile_size,
        cols,
        rows,
        cells_per_tile,
        cell_size,
        min_z,
        max_z,
    })
}

fn index_brushes_by_tile(manifest: &EgwManifest, grid: &TileGridSpec, pad: f32) -> Vec<Vec<usize>> {
    let mut out = vec![Vec::new(); grid.cols * grid.rows];
    for (idx, brush) in manifest.collision_brushes.iter().enumerate() {
        if (brush.contents & MASK_WALKABLE_SOLID) == 0 {
            continue;
        }
        let bmin_x = brush.mins[0].min(brush.maxs[0]) - pad;
        let bmax_x = brush.mins[0].max(brush.maxs[0]) + pad;
        let bmin_y = brush.mins[1].min(brush.maxs[1]) - pad;
        let bmax_y = brush.mins[1].max(brush.maxs[1]) + pad;

        let tx0 = (((bmin_x - grid.origin_xy[0]) / grid.tile_size).floor() as isize)
            .clamp(0, grid.cols as isize - 1) as usize;
        let tx1 = (((bmax_x - grid.origin_xy[0]) / grid.tile_size).floor() as isize)
            .clamp(0, grid.cols as isize - 1) as usize;
        let ty0 = (((bmin_y - grid.origin_xy[1]) / grid.tile_size).floor() as isize)
            .clamp(0, grid.rows as isize - 1) as usize;
        let ty1 = (((bmax_y - grid.origin_xy[1]) / grid.tile_size).floor() as isize)
            .clamp(0, grid.rows as isize - 1) as usize;

        if bmax_x < grid.origin_xy[0]
            || bmin_x > grid.origin_xy[0] + grid.cols as f32 * grid.tile_size
            || bmax_y < grid.origin_xy[1]
            || bmin_y > grid.origin_xy[1] + grid.rows as f32 * grid.tile_size
        {
            continue;
        }
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                out[ty * grid.cols + tx].push(idx);
            }
        }
    }
    out
}

fn collect_doorway_volumes(manifest: &EgwManifest) -> Vec<(Vec3, Vec3)> {
    let Ok(entities) = parse_entities(&manifest.entity_string) else {
        return Vec::new();
    };
    let mut volumes = Vec::new();
    for ent in &entities {
        let Some(classname) = ent.classname() else {
            continue;
        };
        if !classname.eq_ignore_ascii_case("func_door")
            && !classname.eq_ignore_ascii_case("func_door_rotating")
        {
            continue;
        }
        let Some(model_idx) = ent.inline_model_index() else {
            continue;
        };
        if model_idx == 0 {
            continue;
        }
        let Some(inline) = manifest.inline_models.get(model_idx - 1) else {
            continue;
        };
        let origin = ent.origin().unwrap_or(Vec3::ZERO);
        let lo = Vec3::from_array(inline.mins).min(Vec3::from_array(inline.maxs)) + origin;
        let hi = Vec3::from_array(inline.mins).max(Vec3::from_array(inline.maxs)) + origin;
        volumes.push((lo, hi));
    }
    volumes
}

fn sample_terrain_height_at(
    manifest: &EgwManifest,
    heightfields: &[EgwHeightfieldTileData],
    wx: f32,
    wy: f32,
) -> Option<f32> {
    for (tile, data) in manifest.tiles.iter().zip(heightfields) {
        let min_x = tile.origin_xy[0];
        let min_y = tile.origin_xy[1];
        let max_x = min_x + tile.tile_size;
        let max_y = min_y + tile.tile_size;
        if wx >= min_x && wx <= max_x && wy >= min_y && wy <= max_y {
            let u = (wx - min_x) / tile.tile_size;
            let v = (wy - min_y) / tile.tile_size;
            return Some(data.sample_height_at_uv(u, v));
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn sample_column(
    world: &EgwCollisionWorld,
    manifest: &EgwManifest,
    heightfields: &[EgwHeightfieldTileData],
    tile_brush_indices: &[usize],
    door_volumes: &[(Vec3, Vec3)],
    wx: f32,
    wy: f32,
    min_world_z: f32,
    max_world_z: f32,
    config: &NavBakeConfig,
) -> Vec<CellSpan> {
    let mut spans: Vec<CellSpan> = Vec::new();
    let hull_r = config.agent_radius;
    let step_h = config.max_step_height;
    let top_z = max_world_z + config.agent_height + 32.0;
    let bot_z = min_world_z - 32.0;

    // Gather candidate air re-entry Z elevations under any brush overlapping `(wx, wy)`.
    let mut has_column_brush = false;
    let mut resume_zs: Vec<f32> = Vec::new();
    for &b_idx in tile_brush_indices {
        let b = &manifest.collision_brushes[b_idx];
        let bx0 = b.mins[0].min(b.maxs[0]);
        let bx1 = b.mins[0].max(b.maxs[0]);
        let by0 = b.mins[1].min(b.maxs[1]);
        let by1 = b.mins[1].max(b.maxs[1]);
        if wx >= bx0 - 1.0 && wx <= bx1 + 1.0 && wy >= by0 - 1.0 && wy <= by1 + 1.0 {
            has_column_brush = true;
            let bz0 = b.mins[2].min(b.maxs[2]);
            resume_zs.push(bz0 - 1.0);
        }
    }

    if has_column_brush && let Some(tz) = sample_terrain_height_at(manifest, heightfields, wx, wy) {
        resume_zs.push(tz + config.agent_crouch_height + 2.0);
    }
    resume_zs.sort_by(|a, b| b.total_cmp(a));
    resume_zs.dedup_by(|a, b| (*a - *b).abs() < 1.0);

    let foot_mins = Vec3::new(-hull_r, -hull_r, 0.0);
    let foot_maxs = Vec3::new(hull_r, hull_r, 2.0);

    let mut probe_z = top_z;
    for _ in 0..MAX_LAYERS_PER_COLUMN {
        if probe_z <= bot_z + 1.0 {
            break;
        }
        let ray = world.box_trace(
            Vec3::new(wx, wy, probe_z),
            Vec3::new(wx, wy, bot_z),
            Vec3::ZERO,
            Vec3::ZERO,
            0,
            MASK_WALKABLE_SOLID,
        );

        let hit_z = if ray.start_solid || ray.all_solid || ray.fraction >= 1.0 {
            None
        } else {
            Some(ray.end_pos.z)
        };

        if let Some(floor_z) = hit_z {
            let normal = ray.plane_normal.normalize_or_zero();
            let walkable_surface = normal.z >= config.min_walk_normal
                && (ray.surface_flags & SURF_SKY) == 0
                && (ray.contents & CONTENTS_DONOTENTER) == 0;
            let dup = spans
                .iter()
                .any(|s| (s.z - floor_z).abs() < config.agent_crouch_height * 0.5);

            if walkable_surface && !dup {
                let foot = world.box_trace(
                    Vec3::new(wx, wy, floor_z + step_h + 2.0),
                    Vec3::new(wx, wy, floor_z - 2.0),
                    foot_mins,
                    foot_maxs,
                    0,
                    MASK_WALKABLE_SOLID,
                );
                if !foot.start_solid
                    && !foot.all_solid
                    && foot.fraction < 1.0
                    && foot.end_pos.z <= floor_z + step_h + 1.0
                {
                    let rest_z = foot.end_pos.z;
                    let up_end_z = rest_z + (config.agent_height - 2.0).max(2.0);
                    let up = world.box_trace(
                        Vec3::new(wx, wy, rest_z + 0.5),
                        Vec3::new(wx, wy, up_end_z),
                        foot_mins,
                        foot_maxs,
                        0,
                        MASK_WALKABLE_SOLID,
                    );
                    if !up.start_solid && !up.all_solid {
                        let ceiling_z = up.end_pos.z + 2.0;
                        let headroom = ceiling_z - rest_z;
                        let mut area_flags = if headroom >= config.agent_height - 1.0 {
                            NAV_AREA_WALKABLE
                        } else if headroom >= config.agent_crouch_height - 1.0 {
                            NAV_AREA_WALKABLE | NAV_AREA_CROUCH
                        } else {
                            0
                        };

                        if area_flags != 0 {
                            let sample_pt = Vec3::new(wx, wy, floor_z + 4.0);
                            let contents = world.point_contents(sample_pt, 0);
                            if (contents & MASK_HAZARD_CONTENTS) == 0 {
                                if (contents & CONTENTS_WATER) != 0 {
                                    area_flags |= NAV_AREA_WATER;
                                }
                                if in_any_door_volume(door_volumes, wx, wy, floor_z, config) {
                                    area_flags |= NAV_AREA_DOORWAY;
                                }
                                spans.push(CellSpan {
                                    z: floor_z,
                                    rest_z,
                                    normal,
                                    area_flags,
                                    clearance_radius: config.agent_radius,
                                    neighbors: [None; 4],
                                    poly: None,
                                });
                            }
                        }
                    }
                }
            }

            if !has_column_brush {
                break;
            }
            if let Some(next_z) = find_next_air_z(world, wx, wy, floor_z, bot_z, &resume_zs, config)
            {
                probe_z = next_z;
            } else {
                break;
            }
        } else {
            if !has_column_brush {
                break;
            }
            if let Some(next_z) = find_next_air_z(world, wx, wy, probe_z, bot_z, &resume_zs, config)
            {
                probe_z = next_z;
            } else {
                break;
            }
        }
    }

    // Sort spans bottom-to-top deterministically.
    spans.sort_by(|a, b| a.z.total_cmp(&b.z));
    spans
}

fn find_next_air_z(
    world: &EgwCollisionWorld,
    wx: f32,
    wy: f32,
    below_z: f32,
    bot_z: f32,
    resume_zs: &[f32],
    config: &NavBakeConfig,
) -> Option<f32> {
    for &cand in resume_zs {
        if cand < below_z - 1.0 && cand > bot_z + 1.0 {
            let contents = world.point_contents(Vec3::new(wx, wy, cand), 0);
            if (contents & MASK_WALKABLE_SOLID) == 0 {
                return Some(cand);
            }
        }
    }
    let fallback = below_z - config.agent_crouch_height * 0.5;
    if fallback > bot_z + 1.0 {
        let contents = world.point_contents(Vec3::new(wx, wy, fallback), 0);
        if (contents & MASK_WALKABLE_SOLID) == 0 {
            return Some(fallback);
        }
    }
    None
}

fn in_any_door_volume(
    door_volumes: &[(Vec3, Vec3)],
    wx: f32,
    wy: f32,
    floor_z: f32,
    config: &NavBakeConfig,
) -> bool {
    let pad = config.agent_radius * 0.5;
    for &(lo, hi) in door_volumes {
        if wx >= lo.x - pad
            && wx <= hi.x + pad
            && wy >= lo.y - pad
            && wy <= hi.y + pad
            && floor_z <= hi.z
            && floor_z + config.agent_height >= lo.z
        {
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn connect_span_neighbors(
    world: &EgwCollisionWorld,
    manifest: &EgwManifest,
    tile_brushes: &[Vec<usize>],
    grid: &TileGridSpec,
    global_cols: usize,
    global_rows: usize,
    config: &NavBakeConfig,
    columns: &mut [Vec<CellSpan>],
) {
    let sin_max = (1.0 - config.min_walk_normal * config.min_walk_normal)
        .max(0.0)
        .sqrt();
    let max_slope_tan = sin_max / config.min_walk_normal;
    let max_slope_dz = config.max_step_height + grid.cell_size * max_slope_tan + 2.0;

    // Check only East (+X, dir 1) and North (+Y, dir 2) pairs and wire links symmetrically.
    for gy in 0..global_rows {
        let wy = grid.origin_xy[1] + (gy as f32 + 0.5) * grid.cell_size;
        for gx in 0..global_cols {
            let wx = grid.origin_xy[0] + (gx as f32 + 0.5) * grid.cell_size;
            let idx_a = gy * global_cols + gx;
            if columns[idx_a].is_empty() {
                continue;
            }
            for dir in [1_usize, 2_usize] {
                let (dx, dy) = DIR_OFFSETS[dir];
                let nx = gx as isize + dx;
                let ny = gy as isize + dy;
                if nx < 0 || ny < 0 || nx >= global_cols as isize || ny >= global_rows as isize {
                    continue;
                }
                let nx = nx as usize;
                let ny = ny as usize;
                let idx_b = ny * global_cols + nx;
                if columns[idx_b].is_empty() {
                    continue;
                }
                let nwx = grid.origin_xy[0] + (nx as f32 + 0.5) * grid.cell_size;
                let nwy = grid.origin_xy[1] + (ny as f32 + 0.5) * grid.cell_size;
                let pair_has_brush = pair_overlaps_any_brush(
                    manifest,
                    tile_brushes,
                    grid,
                    gx,
                    gy,
                    nx,
                    ny,
                    wx,
                    wy,
                    nwx,
                    nwy,
                    config.agent_radius,
                );

                let a_count = columns[idx_a].len();
                let opp = DIR_OPPOSITE[dir];

                for sa in 0..a_count {
                    let span_a = &columns[idx_a][sa];
                    let mut best_sb: Option<(usize, f32)> = None;
                    for (sb, span_b) in columns[idx_b].iter().enumerate() {
                        if span_b.neighbors[opp].is_some() {
                            continue;
                        }
                        if !spans_vertically_connectable(
                            span_a,
                            span_b,
                            nwx - wx,
                            nwy - wy,
                            config.max_step_height,
                            max_slope_dz,
                        ) {
                            continue;
                        }
                        let dz = (span_a.z - span_b.z).abs();
                        if best_sb.is_none_or(|(_, best_dz)| dz < best_dz) {
                            best_sb = Some((sb, dz));
                        }
                    }

                    if let Some((sb, _)) = best_sb {
                        let span_a = &columns[idx_a][sa];
                        let span_b = &columns[idx_b][sb];
                        let passable = !pair_has_brush
                            || horizontal_step_clear(
                                world, wx, wy, nwx, nwy, span_a, span_b, config,
                            );
                        if passable {
                            columns[idx_a][sa].neighbors[dir] = Some(sb);
                            columns[idx_b][sb].neighbors[opp] = Some(sa);
                        }
                    }
                }
            }
        }
    }
}

fn spans_vertically_connectable(
    a: &CellSpan,
    b: &CellSpan,
    dx: f32,
    dy: f32,
    step_h: f32,
    max_slope_dz: f32,
) -> bool {
    let dz = (b.z - a.z).abs();
    if dz <= step_h + 0.5 {
        return true;
    }
    if dz > max_slope_dz {
        return false;
    }
    // Extrapolate each surface plane across (dx, dy) to distinguish smooth walkable ramps
    // from vertical ledges taller than STEPSIZE.
    let pred_b_from_a = a.z - (a.normal.x * dx + a.normal.y * dy) / a.normal.z.max(0.1);
    let pred_a_from_b = b.z + (b.normal.x * dx + b.normal.y * dy) / b.normal.z.max(0.1);
    let err = (b.z - pred_b_from_a).abs().min((a.z - pred_a_from_b).abs());
    err <= step_h + 0.5
}

#[allow(clippy::too_many_arguments)]
fn pair_overlaps_any_brush(
    manifest: &EgwManifest,
    tile_brushes: &[Vec<usize>],
    grid: &TileGridSpec,
    gx: usize,
    gy: usize,
    nx: usize,
    ny: usize,
    wx: f32,
    wy: f32,
    nwx: f32,
    nwy: f32,
    hull_r: f32,
) -> bool {
    let min_x = wx.min(nwx) - hull_r;
    let max_x = wx.max(nwx) + hull_r;
    let min_y = wy.min(nwy) - hull_r;
    let max_y = wy.max(nwy) + hull_r;

    let t_a = (gy / grid.cells_per_tile) * grid.cols + (gx / grid.cells_per_tile);
    let t_b = (ny / grid.cells_per_tile) * grid.cols + (nx / grid.cells_per_tile);

    for &b_idx in &tile_brushes[t_a] {
        let b = &manifest.collision_brushes[b_idx];
        if b.maxs[0].max(b.mins[0]) >= min_x
            && b.mins[0].min(b.maxs[0]) <= max_x
            && b.maxs[1].max(b.mins[1]) >= min_y
            && b.mins[1].min(b.maxs[1]) <= max_y
        {
            return true;
        }
    }
    if t_b != t_a {
        for &b_idx in &tile_brushes[t_b] {
            let b = &manifest.collision_brushes[b_idx];
            if b.maxs[0].max(b.mins[0]) >= min_x
                && b.mins[0].min(b.maxs[0]) <= max_x
                && b.maxs[1].max(b.mins[1]) >= min_y
                && b.mins[1].min(b.maxs[1]) <= max_y
            {
                return true;
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn horizontal_step_clear(
    world: &EgwCollisionWorld,
    wx: f32,
    wy: f32,
    nwx: f32,
    nwy: f32,
    a: &CellSpan,
    b: &CellSpan,
    config: &NavBakeConfig,
) -> bool {
    let r = (config.agent_radius - 1.0).max(1.0);
    let test_h = (config.agent_crouch_height - 4.0).max(8.0);
    let mins = Vec3::new(-r, -r, 0.0);
    let maxs = Vec3::new(r, r, test_h);

    // 1. Direct slope-aligned sweep between resting heights.
    let direct = world.box_trace(
        Vec3::new(wx, wy, a.rest_z + 1.5),
        Vec3::new(nwx, nwy, b.rest_z + 1.5),
        mins,
        maxs,
        0,
        MASK_WALKABLE_SOLID,
    );
    if !direct.start_solid && !direct.all_solid && direct.fraction >= 1.0 {
        return true;
    }

    // 2. Step-up horizontal sweep (id Tech 3 STEPSIZE stair/curb climb).
    if (a.rest_z - b.rest_z).abs() <= config.max_step_height + 2.0 {
        let hi_z = a.rest_z.max(b.rest_z) + 1.5;
        let stepped = world.box_trace(
            Vec3::new(wx, wy, hi_z),
            Vec3::new(nwx, nwy, hi_z),
            mins,
            maxs,
            0,
            MASK_WALKABLE_SOLID,
        );
        if !stepped.start_solid && !stepped.all_solid && stepped.fraction >= 1.0 {
            return true;
        }
    }

    false
}

fn compute_clearance_and_vehicle_flags(
    grid: &TileGridSpec,
    global_cols: usize,
    global_rows: usize,
    config: &NavBakeConfig,
    columns: &mut [Vec<CellSpan>],
) {
    let mut dist_steps: Vec<Vec<u16>> = columns
        .iter()
        .map(|col| vec![u16::MAX; col.len()])
        .collect();
    let mut queue: VecDeque<(usize, usize, usize)> = VecDeque::new();

    for gy in 0..global_rows {
        for gx in 0..global_cols {
            let idx = gy * global_cols + gx;
            for (s_idx, span) in columns[idx].iter().enumerate() {
                let is_boundary = span.neighbors.iter().any(Option::is_none);
                if is_boundary {
                    dist_steps[idx][s_idx] = 0;
                    queue.push_back((gx, gy, s_idx));
                }
            }
        }
    }

    while let Some((gx, gy, s_idx)) = queue.pop_front() {
        let idx = gy * global_cols + gx;
        let cur = dist_steps[idx][s_idx];
        let next = cur.saturating_add(1);
        let neighbors = columns[idx][s_idx].neighbors;
        for (dir, maybe_nb) in neighbors.iter().enumerate() {
            let Some(nb_span) = *maybe_nb else {
                continue;
            };
            let (dx, dy) = DIR_OFFSETS[dir];
            let nx = (gx as isize + dx) as usize;
            let ny = (gy as isize + dy) as usize;
            let n_idx = ny * global_cols + nx;
            if next < dist_steps[n_idx][nb_span] {
                dist_steps[n_idx][nb_span] = next;
                queue.push_back((nx, ny, nb_span));
            }
        }
    }

    for (col, steps_col) in columns.iter_mut().zip(&dist_steps) {
        for (span, &steps) in col.iter_mut().zip(steps_col) {
            let extra = if steps == u16::MAX {
                MAX_CLEARANCE_RADIUS
            } else {
                f32::from(steps) * grid.cell_size
            };
            let clearance = (config.agent_radius + extra).min(MAX_CLEARANCE_RADIUS);
            span.clearance_radius = clearance;

            let vehicle_ok = (span.area_flags & (NAV_AREA_CROUCH | NAV_AREA_WATER)) == 0
                && span.normal.z >= config.vehicle_min_normal
                && clearance >= config.vehicle_clearance_radius;
            if vehicle_ok {
                span.area_flags |= NAV_AREA_ROAD_VEHICLE;
            }
        }
    }
}

fn can_merge_span(
    seed: &CellSpan,
    cand: &CellSpan,
    dx_world: f32,
    dy_world: f32,
    cell_size: f32,
    config: &NavBakeConfig,
) -> bool {
    if cand.poly.is_some() || cand.area_flags != seed.area_flags {
        return false;
    }
    if cand.normal.dot(seed.normal) < config.merge_min_normal_dot {
        return false;
    }
    let expected_z =
        seed.z - (seed.normal.x * dx_world + seed.normal.y * dy_world) / seed.normal.z.max(0.1);
    if (cand.z - expected_z).abs() > config.merge_max_height_err {
        return false;
    }
    (cand.clearance_radius - seed.clearance_radius).abs() <= cell_size * 2.0
}

fn build_tiles_from_spans(
    grid: &TileGridSpec,
    global_cols: usize,
    config: &NavBakeConfig,
    columns: &mut [Vec<CellSpan>],
) -> (Vec<NavTile>, Vec<PolyRect>, Vec<usize>) {
    let mut tiles = Vec::with_capacity(grid.cols * grid.rows);
    let mut poly_rects = Vec::new();
    let mut rect_spans = Vec::new();
    let cpt = grid.cells_per_tile;
    let max_rect = config.max_merged_rect_cells.max(1);

    for ty in 0..grid.rows {
        for tx in 0..grid.cols {
            let tile_idx = tiles.len();
            let tile_ox = grid.origin_xy[0] + tx as f32 * grid.tile_size;
            let tile_oy = grid.origin_xy[1] + ty as f32 * grid.tile_size;

            let mut verts: Vec<Vec3> = Vec::new();
            let mut vert_map: BTreeMap<(i32, i32, i32), u16> = BTreeMap::new();
            let mut polys: Vec<NavPoly> = Vec::new();

            for ly in 0..cpt {
                let gy = ty * cpt + ly;
                for lx in 0..cpt {
                    let gx = tx * cpt + lx;
                    let cell_idx = gy * global_cols + gx;
                    let span_count = columns[cell_idx].len();

                    for seed_s in 0..span_count {
                        if columns[cell_idx][seed_s].poly.is_some() {
                            continue;
                        }
                        if polys.len() >= MAX_NAV_POLYS_PER_TILE
                            || verts.len() + 4 > MAX_NAV_VERTS_PER_TILE
                        {
                            break;
                        }

                        let seed = columns[cell_idx][seed_s].clone();

                        // Extend right (+X, dir 1) inside this tile.
                        let mut first_row = vec![seed_s];
                        while first_row.len() < max_rect && lx + first_row.len() < cpt {
                            let prev_gx = gx + first_row.len() - 1;
                            let prev_s = *first_row.last().expect("non-empty row");
                            let prev_col = gy * global_cols + prev_gx;
                            let Some(east_s) = columns[prev_col][prev_s].neighbors[1] else {
                                break;
                            };
                            let cand = &columns[gy * global_cols + prev_gx + 1][east_s];
                            let dx_w = first_row.len() as f32 * grid.cell_size;
                            if !can_merge_span(&seed, cand, dx_w, 0.0, grid.cell_size, config) {
                                break;
                            }
                            first_row.push(east_s);
                        }
                        let w = first_row.len();

                        // Extend up (+Y, dir 2) inside this tile.
                        let mut rows_spans: Vec<Vec<usize>> = vec![first_row];
                        while rows_spans.len() < max_rect && ly + rows_spans.len() < cpt {
                            let prev_gy = gy + rows_spans.len() - 1;
                            let next_gy = prev_gy + 1;
                            let prev_row = rows_spans.last().expect("non-empty rows");
                            let dy_w = rows_spans.len() as f32 * grid.cell_size;
                            let mut cand_row: Vec<usize> = Vec::with_capacity(w);
                            let mut row_ok = true;

                            for (dx_i, &prev_s) in prev_row.iter().enumerate() {
                                let cur_gx = gx + dx_i;
                                let prev_col = prev_gy * global_cols + cur_gx;
                                let Some(north_s) = columns[prev_col][prev_s].neighbors[2] else {
                                    row_ok = false;
                                    break;
                                };
                                if dx_i > 0 {
                                    let left_s = cand_row[dx_i - 1];
                                    let left_col = next_gy * global_cols + cur_gx - 1;
                                    if columns[left_col][left_s].neighbors[1] != Some(north_s) {
                                        row_ok = false;
                                        break;
                                    }
                                }
                                let cand = &columns[next_gy * global_cols + cur_gx][north_s];
                                let dx_w = dx_i as f32 * grid.cell_size;
                                if !can_merge_span(&seed, cand, dx_w, dy_w, grid.cell_size, config)
                                {
                                    row_ok = false;
                                    break;
                                }
                                cand_row.push(north_s);
                            }

                            if !row_ok {
                                break;
                            }
                            rows_spans.push(cand_row);
                        }
                        let h = rows_spans.len();

                        let poly_idx = polys.len();
                        let poly_ref = NavPolyRef::new(tile_idx as u16, poly_idx as u16);
                        let first_span_offset = rect_spans.len();

                        let mut normal_sum = Vec3::ZERO;
                        let mut min_clearance = f32::INFINITY;
                        for (dy_i, row) in rows_spans.iter().enumerate() {
                            let cur_gy = gy + dy_i;
                            for (dx_i, &s_idx) in row.iter().enumerate() {
                                let cur_gx = gx + dx_i;
                                let span = &mut columns[cur_gy * global_cols + cur_gx][s_idx];
                                span.poly = Some(poly_ref);
                                normal_sum += span.normal;
                                min_clearance = min_clearance.min(span.clearance_radius);
                                rect_spans.push(s_idx);
                            }
                        }

                        // Compute 4 corner vertices (CCW viewed from +Z: SW, SE, NE, NW).
                        let x0 = tile_ox + lx as f32 * grid.cell_size;
                        let x1 = tile_ox + (lx + w) as f32 * grid.cell_size;
                        let y0 = tile_oy + ly as f32 * grid.cell_size;
                        let y1 = tile_oy + (ly + h) as f32 * grid.cell_size;
                        let half = grid.cell_size * 0.5;

                        let ne_col = (gy + h - 1) * global_cols + gx + w - 1;
                        let s_sw = &columns[gy * global_cols + gx][rows_spans[0][0]];
                        let s_se = &columns[gy * global_cols + gx + w - 1][rows_spans[0][w - 1]];
                        let s_ne = &columns[ne_col][rows_spans[h - 1][w - 1]];
                        let s_nw = &columns[(gy + h - 1) * global_cols + gx][rows_spans[h - 1][0]];

                        let z00 = extrapolate_corner_z(s_sw, -half, -half, config.max_step_height);
                        let z10 = extrapolate_corner_z(s_se, half, -half, config.max_step_height);
                        let z11 = extrapolate_corner_z(s_ne, half, half, config.max_step_height);
                        let z01 = extrapolate_corner_z(s_nw, -half, half, config.max_step_height);

                        let corners = [
                            Vec3::new(x0, y0, z00),
                            Vec3::new(x1, y0, z10),
                            Vec3::new(x1, y1, z11),
                            Vec3::new(x0, y1, z01),
                        ];
                        let mut poly_verts = Vec::with_capacity(4);
                        for c in corners {
                            let v_idx = intern_vertex(&mut verts, &mut vert_map, c);
                            poly_verts.push(v_idx);
                        }

                        let mins = corners[0].min(corners[1]).min(corners[2]).min(corners[3]);
                        let maxs = corners[0].max(corners[1]).max(corners[2]).max(corners[3]);
                        let center = (corners[0] + corners[1] + corners[2] + corners[3]) * 0.25;
                        let mut normal = normal_sum.normalize_or_zero();
                        if normal.z <= 0.0 {
                            normal = Vec3::Z;
                        }

                        polys.push(NavPoly {
                            verts: poly_verts,
                            mins,
                            maxs,
                            center,
                            normal,
                            area_flags: seed.area_flags,
                            clearance_radius: min_clearance,
                            first_link: 0,
                            link_count: 0,
                        });
                        poly_rects.push(PolyRect {
                            tile_idx,
                            poly_idx,
                            tx,
                            ty,
                            lx,
                            ly,
                            w,
                            h,
                            first_span_offset,
                        });
                    }
                }
            }

            let (tile_mins, tile_maxs) = if polys.is_empty() {
                let tile_mx = tile_ox + grid.tile_size;
                let tile_my = tile_oy + grid.tile_size;
                (
                    Vec3::new(tile_ox, tile_oy, grid.min_z),
                    Vec3::new(tile_mx, tile_my, grid.max_z),
                )
            } else {
                let mut tmin = Vec3::splat(f32::INFINITY);
                let mut tmax = Vec3::splat(f32::NEG_INFINITY);
                for p in &polys {
                    tmin = tmin.min(p.mins);
                    tmax = tmax.max(p.maxs);
                }
                (tmin, tmax)
            };

            tiles.push(NavTile {
                tx: tx as u16,
                ty: ty as u16,
                mins: tile_mins,
                maxs: tile_maxs,
                verts,
                polys,
                links: Vec::new(),
            });
        }
    }

    (tiles, poly_rects, rect_spans)
}

#[inline]
fn extrapolate_corner_z(span: &CellSpan, dx: f32, dy: f32, max_delta: f32) -> f32 {
    let dz = -(span.normal.x * dx + span.normal.y * dy) / span.normal.z.max(0.1);
    let clamped = dz.clamp(-max_delta, max_delta);
    (span.z + clamped).clamp(-EGW_HARD_COORD_BOUND, EGW_HARD_COORD_BOUND)
}

fn intern_vertex(
    verts: &mut Vec<Vec3>,
    map: &mut BTreeMap<(i32, i32, i32), u16>,
    pos: Vec3,
) -> u16 {
    let key = (
        (pos.x * VERT_QUANT_SCALE).round() as i32,
        (pos.y * VERT_QUANT_SCALE).round() as i32,
        (pos.z * VERT_QUANT_SCALE).round() as i32,
    );
    if let Some(&idx) = map.get(&key) {
        return idx;
    }
    let idx = verts.len() as u16;
    verts.push(Vec3::new(
        key.0 as f32 / VERT_QUANT_SCALE,
        key.1 as f32 / VERT_QUANT_SCALE,
        key.2 as f32 / VERT_QUANT_SCALE,
    ));
    map.insert(key, idx);
    idx
}

fn build_portal_links(
    grid: &TileGridSpec,
    global_cols: usize,
    columns: &[Vec<CellSpan>],
    poly_rects: &[PolyRect],
    rect_spans: &[usize],
    tiles: &mut [NavTile],
) {
    let cpt = grid.cells_per_tile;
    for rect in poly_rects {
        let tile = &mut tiles[rect.tile_idx];
        let self_ref = NavPolyRef::new(rect.tile_idx as u16, rect.poly_idx as u16);
        let first_link = tile.links.len() as u32;
        let gx0 = rect.tx * cpt + rect.lx;
        let gy0 = rect.ty * cpt + rect.ly;
        let base = rect.first_span_offset;

        // Edge 0: South (-Y, dir = 0), iterating dx = 0..w along y = gy0.
        emit_edge_portals(
            0,
            rect.w,
            |i| {
                let s_idx = rect_spans[base + i];
                let gx = gx0 + i;
                neighbor_poly_and_z(columns, global_cols, gx, gy0, s_idx, 0)
            },
            |run_lo, run_hi, z_lo, z_hi| {
                let y = grid.origin_xy[1] + gy0 as f32 * grid.cell_size;
                let x_lo = grid.origin_xy[0] + (gx0 + run_lo) as f32 * grid.cell_size;
                let x_hi = grid.origin_xy[0] + (gx0 + run_hi) as f32 * grid.cell_size;
                // Crossing South (-Y): Left is +X, Right is -X.
                (Vec3::new(x_hi, y, z_hi), Vec3::new(x_lo, y, z_lo))
            },
            self_ref,
            &mut tile.links,
        );

        // Edge 1: East (+X, dir = 1), iterating dy = 0..h along x = gx0 + w - 1.
        emit_edge_portals(
            1,
            rect.h,
            |i| {
                let s_idx = rect_spans[base + i * rect.w + (rect.w - 1)];
                let gx = gx0 + rect.w - 1;
                let gy = gy0 + i;
                neighbor_poly_and_z(columns, global_cols, gx, gy, s_idx, 1)
            },
            |run_lo, run_hi, z_lo, z_hi| {
                let x = grid.origin_xy[0] + (gx0 + rect.w) as f32 * grid.cell_size;
                let y_lo = grid.origin_xy[1] + (gy0 + run_lo) as f32 * grid.cell_size;
                let y_hi = grid.origin_xy[1] + (gy0 + run_hi) as f32 * grid.cell_size;
                // Crossing East (+X): Left is +Y, Right is -Y.
                (Vec3::new(x, y_hi, z_hi), Vec3::new(x, y_lo, z_lo))
            },
            self_ref,
            &mut tile.links,
        );

        // Edge 2: North (+Y, dir = 2), iterating dx = 0..w along y = gy0 + h - 1.
        emit_edge_portals(
            2,
            rect.w,
            |i| {
                let s_idx = rect_spans[base + (rect.h - 1) * rect.w + i];
                let gx = gx0 + i;
                let gy = gy0 + rect.h - 1;
                neighbor_poly_and_z(columns, global_cols, gx, gy, s_idx, 2)
            },
            |run_lo, run_hi, z_lo, z_hi| {
                let y = grid.origin_xy[1] + (gy0 + rect.h) as f32 * grid.cell_size;
                let x_lo = grid.origin_xy[0] + (gx0 + run_lo) as f32 * grid.cell_size;
                let x_hi = grid.origin_xy[0] + (gx0 + run_hi) as f32 * grid.cell_size;
                // Crossing North (+Y): Left is -X, Right is +X.
                (Vec3::new(x_lo, y, z_lo), Vec3::new(x_hi, y, z_hi))
            },
            self_ref,
            &mut tile.links,
        );

        // Edge 3: West (-X, dir = 3), iterating dy = 0..h along x = gx0.
        emit_edge_portals(
            3,
            rect.h,
            |i| {
                let s_idx = rect_spans[base + i * rect.w];
                let gy = gy0 + i;
                neighbor_poly_and_z(columns, global_cols, gx0, gy, s_idx, 3)
            },
            |run_lo, run_hi, z_lo, z_hi| {
                let x = grid.origin_xy[0] + gx0 as f32 * grid.cell_size;
                let y_lo = grid.origin_xy[1] + (gy0 + run_lo) as f32 * grid.cell_size;
                let y_hi = grid.origin_xy[1] + (gy0 + run_hi) as f32 * grid.cell_size;
                // Crossing West (-X): Left is -Y, Right is +Y.
                (Vec3::new(x, y_lo, z_lo), Vec3::new(x, y_hi, z_hi))
            },
            self_ref,
            &mut tile.links,
        );

        let added = tile.links.len() - first_link as usize;
        let poly = &mut tile.polys[rect.poly_idx];
        poly.first_link = first_link;
        poly.link_count = u16::try_from(added).unwrap_or(u16::MAX);
    }
}

fn neighbor_poly_and_z(
    columns: &[Vec<CellSpan>],
    global_cols: usize,
    gx: usize,
    gy: usize,
    s_idx: usize,
    dir: usize,
) -> Option<(NavPolyRef, f32)> {
    let span = &columns[gy * global_cols + gx][s_idx];
    let nb_s = span.neighbors[dir]?;
    let (dx, dy) = DIR_OFFSETS[dir];
    let nx = (gx as isize + dx) as usize;
    let ny = (gy as isize + dy) as usize;
    let nb = &columns[ny * global_cols + nx][nb_s];
    let target = nb.poly?;
    Some((target, (span.z + nb.z) * 0.5))
}

fn emit_edge_portals(
    edge: u8,
    len: usize,
    mut sample: impl FnMut(usize) -> Option<(NavPolyRef, f32)>,
    mut make_endpoints: impl FnMut(usize, usize, f32, f32) -> (Vec3, Vec3),
    self_ref: NavPolyRef,
    links: &mut Vec<NavLink>,
) {
    let mut i = 0;
    while i < len {
        let Some((target, z_start)) = sample(i) else {
            i += 1;
            continue;
        };
        if target == self_ref {
            i += 1;
            continue;
        }
        let run_lo = i;
        let mut z_end = z_start;
        i += 1;
        while i < len {
            let Some((next_target, next_z)) = sample(i) else {
                break;
            };
            if next_target != target {
                break;
            }
            z_end = next_z;
            i += 1;
        }
        if links.len() >= MAX_NAV_LINKS_PER_TILE {
            return;
        }
        let (portal_left, portal_right) = make_endpoints(run_lo, i, z_start, z_end);
        links.push(NavLink {
            target,
            edge,
            portal_left,
            portal_right,
        });
    }
}

fn compute_nav_world_bounds(manifest: &EgwManifest, tiles: &[NavTile]) -> (Vec3, Vec3) {
    let mut mins = Vec3::splat(f32::INFINITY);
    let mut maxs = Vec3::splat(f32::NEG_INFINITY);
    for tile in tiles {
        mins = mins.min(tile.mins);
        maxs = maxs.max(tile.maxs);
    }
    if mins.is_finite() && maxs.is_finite() {
        (mins, maxs)
    } else {
        (
            Vec3::from_array(manifest.world_mins),
            Vec3::from_array(manifest.world_maxs),
        )
    }
}

fn collect_ladder_offmesh_links(
    manifest: &EgwManifest,
    mesh: &EgwNavMesh,
    cell_size: f32,
    config: &NavBakeConfig,
    out: &mut Vec<NavOffMeshLink>,
) {
    let attach_dist = (cell_size * 2.5 + config.agent_radius).max(64.0);
    let stand_offset = config.agent_radius + 8.0;

    for brush in &manifest.collision_brushes {
        for (p_idx, plane) in brush.planes.iter().enumerate() {
            if (plane.surface_flags & SURF_LADDER) == 0 {
                continue;
            }
            let normal = Vec3::from_array(plane.normal).normalize_or_zero();
            if normal == Vec3::ZERO || normal.z.abs() >= 0.35 {
                continue;
            }
            let face_verts = clip_brush_face(brush, p_idx);
            if face_verts.len() < 3 {
                continue;
            }
            let mut z_bot = f32::INFINITY;
            let mut z_top = f32::NEG_INFINITY;
            let mut sum_xy = Vec3::ZERO;
            for &v in &face_verts {
                z_bot = z_bot.min(v.z);
                z_top = z_top.max(v.z);
                sum_xy += Vec3::new(v.x, v.y, 0.0);
            }
            if z_top - z_bot < config.max_step_height {
                continue;
            }
            let center_xy = sum_xy / face_verts.len() as f32;
            let n_xy = Vec3::new(normal.x, normal.y, 0.0).normalize_or_zero();
            if n_xy == Vec3::ZERO {
                continue;
            }

            let bot_probe = Vec3::new(
                center_xy.x + n_xy.x * stand_offset,
                center_xy.y + n_xy.y * stand_offset,
                z_bot,
            );
            let (start, start_poly) =
                snap_endpoint_near_z(mesh, bot_probe, z_bot, attach_dist, config.agent_height);

            // Top dismount: prefer stepping onto ledge behind the ladder face, falling back to
            // a landing platform in front of the ladder face.
            let top_behind = Vec3::new(
                center_xy.x - n_xy.x * stand_offset,
                center_xy.y - n_xy.y * stand_offset,
                z_top,
            );
            let top_front = Vec3::new(
                center_xy.x + n_xy.x * stand_offset,
                center_xy.y + n_xy.y * stand_offset,
                z_top,
            );
            let top_hit =
                find_poly_near_z(mesh, top_behind, z_top, attach_dist, config.agent_height);
            let (end, end_poly) = if let Some((p_ref, pt)) = top_hit {
                (pt, Some(p_ref))
            } else {
                snap_endpoint_near_z(mesh, top_front, z_top, attach_dist, config.agent_height)
            };

            let duplicate = out.iter().any(|existing| {
                (existing.area_flags & NAV_AREA_LADDER) != 0
                    && existing.start.distance(start) < config.agent_radius
                    && existing.end.distance(end) < config.agent_radius
            });
            if !duplicate && out.len() < MAX_NAV_OFFMESH_LINKS {
                out.push(NavOffMeshLink {
                    start,
                    end,
                    radius: config.agent_radius,
                    area_flags: NAV_AREA_LADDER,
                    bidirectional: true,
                    start_poly,
                    end_poly,
                });
            }
        }
    }
}

fn find_poly_near_z(
    mesh: &EgwNavMesh,
    probe: Vec3,
    target_z: f32,
    max_dist: f32,
    max_z_err: f32,
) -> Option<(NavPolyRef, Vec3)> {
    let (p_ref, closest, _) = mesh.find_nearest_poly(probe, max_dist)?;
    if (closest.z - target_z).abs() <= max_z_err {
        Some((p_ref, closest))
    } else {
        None
    }
}

fn snap_endpoint_near_z(
    mesh: &EgwNavMesh,
    probe: Vec3,
    target_z: f32,
    max_dist: f32,
    max_z_err: f32,
) -> (Vec3, Option<NavPolyRef>) {
    match find_poly_near_z(mesh, probe, target_z, max_dist, max_z_err) {
        Some((p_ref, pt)) => (pt, Some(p_ref)),
        None => (probe, None),
    }
}

/// Reconstruct the world-space convex polygon for face `face_idx` of `brush` by clipping a large
/// quad on that plane against every other plane and axial bound of `brush`.
fn clip_brush_face(brush: &EgwCollisionBrush, face_idx: usize) -> Vec<Vec3> {
    let Some(face_plane) = brush.planes.get(face_idx) else {
        return Vec::new();
    };
    let raw_n = Vec3::from_array(face_plane.normal);
    let len = raw_n.length();
    if !len.is_finite() || len <= 1e-6 {
        return Vec::new();
    }
    let n = raw_n / len;
    let d = face_plane.dist / len;

    let ref_axis = if n.z.abs() < 0.9 { Vec3::Z } else { Vec3::X };
    let u = ref_axis.cross(n).normalize_or_zero();
    let v = n.cross(u);
    let origin = n * d;
    let extent = EGW_HARD_COORD_BOUND;

    let mut poly = vec![
        origin + (-u - v) * extent,
        origin + (u - v) * extent,
        origin + (u + v) * extent,
        origin + (-u + v) * extent,
    ];

    for (i, plane) in brush.planes.iter().enumerate() {
        if i == face_idx {
            continue;
        }
        let pn = Vec3::from_array(plane.normal);
        let plen = pn.length();
        if !plen.is_finite() || plen <= 1e-6 {
            continue;
        }
        poly = clip_polygon_halfspace(&poly, pn / plen, plane.dist / plen);
        if poly.len() < 3 {
            return Vec::new();
        }
    }

    // Also clip against the brush's conservative axial bounds for safety.
    let lo = Vec3::from_array(brush.mins).min(Vec3::from_array(brush.maxs));
    let hi = Vec3::from_array(brush.mins).max(Vec3::from_array(brush.maxs));
    let axial = [
        (Vec3::NEG_X, -lo.x),
        (Vec3::X, hi.x),
        (Vec3::NEG_Y, -lo.y),
        (Vec3::Y, hi.y),
        (Vec3::NEG_Z, -lo.z),
        (Vec3::Z, hi.z),
    ];
    for (an, ad) in axial {
        if an.dot(n).abs() > 0.9999 {
            continue;
        }
        poly = clip_polygon_halfspace(&poly, an, ad);
        if poly.len() < 3 {
            return Vec::new();
        }
    }
    poly
}

fn clip_polygon_halfspace(poly: &[Vec3], normal: Vec3, dist: f32) -> Vec<Vec3> {
    const EPS: f32 = 1e-3;
    if poly.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(poly.len() + 1);
    let count = poly.len();
    for i in 0..count {
        let a = poly[i];
        let b = poly[(i + 1) % count];
        let da = normal.dot(a) - dist;
        let db = normal.dot(b) - dist;
        let a_in = da <= EPS;
        let b_in = db <= EPS;
        if a_in {
            out.push(a);
        }
        if a_in != b_in {
            let denom = da - db;
            if denom.abs() > 1e-12 {
                let t = (da / denom).clamp(0.0, 1.0);
                out.push(a + (b - a) * t);
            }
        }
    }
    out
}

fn collect_step_and_drop_offmesh_links(
    world: &EgwCollisionWorld,
    grid: &TileGridSpec,
    global_cols: usize,
    global_rows: usize,
    columns: &[Vec<CellSpan>],
    config: &NavBakeConfig,
    out: &mut Vec<NavOffMeshLink>,
) {
    if out.len() >= MAX_NAV_OFFMESH_LINKS {
        return;
    }
    let mut emitted_pairs: BTreeSet<(NavPolyRef, NavPolyRef)> = BTreeSet::new();
    let r = (config.agent_radius - 1.0).max(1.0);
    let test_h = (config.agent_crouch_height - 4.0).max(8.0);
    let mins = Vec3::new(-r, -r, 0.0);
    let maxs = Vec3::new(r, r, test_h);

    for gy in 0..global_rows {
        let wy = grid.origin_xy[1] + (gy as f32 + 0.5) * grid.cell_size;
        for gx in 0..global_cols {
            let wx = grid.origin_xy[0] + (gx as f32 + 0.5) * grid.cell_size;
            let idx = gy * global_cols + gx;
            for span in &columns[idx] {
                let Some(src_poly) = span.poly else {
                    continue;
                };
                for (dir, &(dx, dy)) in DIR_OFFSETS.iter().enumerate() {
                    if span.neighbors[dir].is_some() {
                        continue;
                    }
                    let nx = gx as isize + dx;
                    let ny = gy as isize + dy;
                    if nx < 0 || ny < 0 || nx >= global_cols as isize || ny >= global_rows as isize
                    {
                        continue;
                    }
                    let n_idx = (ny as usize) * global_cols + (nx as usize);
                    let nwx = grid.origin_xy[0] + (nx as f32 + 0.5) * grid.cell_size;
                    let nwy = grid.origin_xy[1] + (ny as f32 + 0.5) * grid.cell_size;

                    for nb in &columns[n_idx] {
                        let Some(dst_poly) = nb.poly else {
                            continue;
                        };
                        if dst_poly == src_poly {
                            continue;
                        }
                        let dz = span.z - nb.z;
                        if dz <= config.max_step_height + 0.5 || dz > config.max_drop_height {
                            continue;
                        }
                        if !emitted_pairs.insert((src_poly, dst_poly)) {
                            continue;
                        }

                        // Ensure the agent can step horizontally off the high ledge into air above
                        // the landing cell without hitting an intervening wall.
                        let clear = world.box_trace(
                            Vec3::new(wx, wy, span.rest_z + 2.0),
                            Vec3::new(nwx, nwy, span.rest_z + 2.0),
                            mins,
                            maxs,
                            0,
                            MASK_WALKABLE_SOLID,
                        );
                        if clear.start_solid || clear.all_solid || clear.fraction < 1.0 {
                            continue;
                        }

                        let (area_flags, bidirectional) = if dz <= config.max_stair_link_height {
                            (NAV_AREA_STAIR, true)
                        } else {
                            (NAV_AREA_DROP, false)
                        };
                        out.push(NavOffMeshLink {
                            start: Vec3::new(wx, wy, span.z),
                            end: Vec3::new(nwx, nwy, nb.z),
                            radius: config.agent_radius,
                            area_flags,
                            bidirectional,
                            start_poly: Some(src_poly),
                            end_poly: Some(dst_poly),
                        });
                        if out.len() >= MAX_NAV_OFFMESH_LINKS {
                            return;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use etgold_bsp::{EGW_FORMAT_VERSION, EgwBrushPlane, EgwHeightfieldTile, EgwSunLight};

    use super::*;

    fn axis_box_brush(
        mins: [f32; 3],
        maxs: [f32; 3],
        contents: u32,
        face_flags: [u32; 6],
    ) -> EgwCollisionBrush {
        // Order: -X, +X, -Y, +Y, -Z, +Z.
        let planes = vec![
            EgwBrushPlane {
                normal: [-1.0, 0.0, 0.0],
                dist: -mins[0],
                surface_flags: face_flags[0],
            },
            EgwBrushPlane {
                normal: [1.0, 0.0, 0.0],
                dist: maxs[0],
                surface_flags: face_flags[1],
            },
            EgwBrushPlane {
                normal: [0.0, -1.0, 0.0],
                dist: -mins[1],
                surface_flags: face_flags[2],
            },
            EgwBrushPlane {
                normal: [0.0, 1.0, 0.0],
                dist: maxs[1],
                surface_flags: face_flags[3],
            },
            EgwBrushPlane {
                normal: [0.0, 0.0, -1.0],
                dist: -mins[2],
                surface_flags: face_flags[4],
            },
            EgwBrushPlane {
                normal: [0.0, 0.0, 1.0],
                dist: maxs[2],
                surface_flags: face_flags[5],
            },
        ];
        EgwCollisionBrush {
            mins,
            maxs,
            contents,
            planes,
        }
    }

    /// Build a walkable sloped ramp ascending along `+X` from `(x[0], z[0])` to `(x[1], z[1])`.
    fn ramp_brush_pos_x(x: [f32; 2], y: [f32; 2], z: [f32; 2]) -> EgwCollisionBrush {
        let [x0, x1] = x;
        let [y0, y1] = y;
        let [z0, z1] = z;
        let rise = z1 - z0;
        let run = x1 - x0;
        let top_n = Vec3::new(-rise, 0.0, run).normalize();
        let top_d = top_n.dot(Vec3::new(x0, y0, z0));
        EgwCollisionBrush {
            mins: [x0, y0, z0.min(z1) - 16.0],
            maxs: [x1, y1, z0.max(z1)],
            contents: CONTENTS_SOLID,
            planes: vec![
                EgwBrushPlane {
                    normal: [-1.0, 0.0, 0.0],
                    dist: -x0,
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [1.0, 0.0, 0.0],
                    dist: x1,
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [0.0, -1.0, 0.0],
                    dist: -y0,
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [0.0, 1.0, 0.0],
                    dist: y1,
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [0.0, 0.0, -1.0],
                    dist: -(z0.min(z1) - 16.0),
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [0.0, 0.0, 1.0],
                    dist: z0.max(z1),
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: top_n.to_array(),
                    dist: top_d,
                    surface_flags: 0,
                },
            ],
        }
    }

    fn synthetic_2x2_world() -> (EgwManifest, Vec<EgwHeightfieldTileData>) {
        // 2x2 flat terrain covering [0..1024, 0..1024] at z = 0 (each tile 512x512).
        let mut tiles = Vec::new();
        let mut heightfields = Vec::new();
        for ty in 0..2 {
            for tx in 0..2 {
                tiles.push(EgwHeightfieldTile {
                    origin_xy: [tx as f32 * 512.0, ty as f32 * 512.0],
                    tile_size: 512.0,
                    resolution: 5,
                    min_z: -32.0,
                    max_z: 32.0,
                    height_path: format!("maps/test_nav/tile_{tx}_{ty}.ehf"),
                    splat_path: None,
                    surface_flags: 0,
                    material_layers: Vec::new(),
                    layer_surface_flags: Vec::new(),
                });
                heightfields.push(EgwHeightfieldTileData {
                    width: 5,
                    height: 5,
                    min_z: -32.0,
                    max_z: 32.0,
                    // Midpoint sample ~32768 -> z = 0.0.
                    samples: vec![32768; 25],
                });
            }
        }

        // 1. Tall solid obstacle brush (`col_*`) sitting on tile (0, 0): [128..256, 128..256, 0..128].
        let obstacle = axis_box_brush(
            [128.0, 128.0, 0.0],
            [256.0, 256.0, 128.0],
            CONTENTS_SOLID,
            [0; 6],
        );

        // 2. Walkable ramp + elevated bridge crossing the X=512 tile seam into tile (1, 0):
        //    - Ramp: x = 288..448, y = 256..384, z = 0 -> 96 (slope ~31 deg, normal.z ~0.857).
        //    - Bridge deck: x = 448..704, y = 256..384, z = 80..96 (80u clear headroom beneath!).
        let ramp = ramp_brush_pos_x([288.0, 448.0], [256.0, 384.0], [0.0, 96.0]);
        let bridge_deck = axis_box_brush(
            [448.0, 256.0, 80.0],
            [704.0, 384.0, 96.0],
            CONTENTS_SOLID,
            [0; 6],
        );

        // 3. Elevated platform with a SURF_LADDER face on its West (-X) side in tile (1, 1):
        //    Platform: [704..832, 640..768, 0..128], West face flagged SURF_LADDER.
        let ladder_tower = axis_box_brush(
            [704.0, 640.0, 0.0],
            [832.0, 768.0, 128.0],
            CONTENTS_SOLID,
            [SURF_LADDER, 0, 0, 0, 0, 0],
        );

        let manifest = EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "test_nav".to_owned(),
            world_mins: [0.0, 0.0, -64.0],
            world_maxs: [1024.0, 1024.0, 256.0],
            navmesh_path: None,
            grass_mask_path: None,
            entity_string: String::new(),
            territory_links: Vec::new(),
            interior_lightmaps: Vec::new(),
            sun: EgwSunLight::default(),
            probe_volume: None,
            command_map: None,
            tiles,
            instances: Vec::new(),
            collision_brushes: vec![obstacle, ramp, bridge_deck, ladder_tower],
            inline_models: Vec::new(),
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: Vec::new(),
            materials: Vec::new(),
            grass_layers: Vec::new(),
        };

        (manifest, heightfields)
    }

    #[test]
    fn bakes_2x2_world_with_cross_tile_links_obstacles_bridge_ladder_and_determinism() {
        let (manifest, heightfields) = synthetic_2x2_world();
        let config = NavBakeConfig::default();

        let mesh_a = bake_navmesh(&manifest, &heightfields, &config).expect("bake navmesh A");
        let mesh_b = bake_navmesh(&manifest, &heightfields, &config).expect("bake navmesh B");

        // Determinism: two bakes produce byte-identical ENAV1 output.
        let bytes_a = mesh_a.encode().expect("encode A");
        let bytes_b = mesh_b.encode().expect("encode B");
        assert_eq!(bytes_a, bytes_b, "baked .egwnav must be byte-deterministic");

        let decoded = EgwNavMesh::decode(&bytes_a).expect("decode round-trip");
        assert_eq!(decoded.grid_dims, [2, 2]);
        assert_eq!(decoded.tiles.len(), 4);
        assert!(decoded.total_polys() > 4);

        // Cross-tile connectivity: BFS over NavPolyRef graph from tile (0, 0) open ground
        // reaches open ground in all 4 tiles (0,0), (1,0), (0,1), (1,1).
        let (start_ref, _, _) = decoded
            .find_nearest_poly(Vec3::new(64.0, 64.0, 0.0), 48.0)
            .expect("start poly on tile (0,0)");
        let mut visited = BTreeSet::new();
        let mut queue = VecDeque::new();
        visited.insert(start_ref);
        queue.push_back(start_ref);
        let mut cross_tile_edges = 0usize;
        while let Some(cur) = queue.pop_front() {
            for link in decoded.poly_links(cur) {
                if link.target.tile_idx != cur.tile_idx {
                    cross_tile_edges += 1;
                }
                if visited.insert(link.target) {
                    queue.push_back(link.target);
                }
            }
        }
        assert!(cross_tile_edges > 0, "must emit cross-tile portal links");
        let reached_tiles: BTreeSet<u16> = visited.iter().map(|r| r.tile_idx).collect();
        assert_eq!(
            reached_tiles.len(),
            4,
            "all 4 tiles must be graph-connected"
        );

        // Obstacle avoidance: inside the obstacle footprint [128..256, 128..256] at ground z = 0,
        // there must be NO walkable ground polygon (only roof at z = 128 far above).
        let near_inside = decoded.find_nearest_poly(Vec3::new(192.0, 192.0, 0.0), 48.0);
        assert!(
            near_inside.is_none(),
            "solid obstacle interior at z=0 must not have walkable ground"
        );

        // Clearance radius: open terrain far from obstacles has larger clearance than cells right
        // next to the obstacle brush.
        let (near_obs_ref, _, _) = decoded
            .find_nearest_poly(Vec3::new(96.0, 192.0, 0.0), 48.0)
            .expect("poly beside obstacle");
        let (open_ref, _, _) = decoded
            .find_nearest_poly(Vec3::new(256.0, 768.0, 0.0), 48.0)
            .expect("poly in open field");
        let (_, near_obs_poly) = decoded.get_poly(near_obs_ref).expect("near obs poly");
        let (_, open_poly) = decoded.get_poly(open_ref).expect("open poly");
        assert!(
            open_poly.clearance_radius > near_obs_poly.clearance_radius,
            "open field clearance ({}) should exceed obstacle-adjacent clearance ({})",
            open_poly.clearance_radius,
            near_obs_poly.clearance_radius
        );

        // Multi-layer bridge: both bridge deck (z ~ 96) AND terrain underneath (z ~ 0) exist at
        // (576, 320), AND the ramp connects ground to the bridge deck across the tile border.
        let (deck_ref, deck_pt, _) = decoded
            .find_nearest_poly(Vec3::new(576.0, 320.0, 96.0), 32.0)
            .expect("walkable bridge deck at z=96");
        assert!((deck_pt.z - 96.0).abs() < 4.0);
        let (_, under_pt, _) = decoded
            .find_nearest_poly(Vec3::new(576.0, 320.0, 0.0), 32.0)
            .expect("walkable ground underneath bridge at z=0");
        assert!(under_pt.z.abs() < 4.0);
        assert!(
            visited.contains(&deck_ref),
            "elevated bridge deck must be reachable from ground via walkable ramp"
        );

        // Ladder off-mesh link emitted for the SURF_LADDER West face of the tower.
        let ladder = decoded
            .offmesh_links
            .iter()
            .find(|l| (l.area_flags & NAV_AREA_LADDER) != 0)
            .expect("SURF_LADDER face must emit a ladder off-mesh link");
        assert!(ladder.bidirectional);
        assert!(ladder.end.z > ladder.start.z + 64.0);
        assert!(ladder.start_poly.is_some());
        assert!(ladder.end_poly.is_some());
    }

    #[test]
    fn crouch_tunnel_sets_crouch_flag_and_rejects_impassable_low_ceiling() {
        let tiles = vec![EgwHeightfieldTile {
            origin_xy: [0.0, 0.0],
            tile_size: 512.0,
            resolution: 3,
            min_z: -16.0,
            max_z: 16.0,
            height_path: "maps/crouch/t0.ehf".to_owned(),
            splat_path: None,
            surface_flags: 0,
            material_layers: Vec::new(),
            layer_surface_flags: Vec::new(),
        }];
        let heightfields = vec![EgwHeightfieldTileData {
            width: 3,
            height: 3,
            min_z: -16.0,
            max_z: 16.0,
            samples: vec![32768; 9],
        }];

        // Crouch ceiling: bottom at z = 56 (48 <= 56 < 72).
        let crouch_roof = axis_box_brush(
            [64.0, 64.0, 56.0],
            [192.0, 192.0, 88.0],
            CONTENTS_SOLID,
            [0; 6],
        );
        // Too-low ceiling: bottom at z = 32 (< 48).
        let blocked_roof = axis_box_brush(
            [320.0, 64.0, 32.0],
            [448.0, 192.0, 64.0],
            CONTENTS_SOLID,
            [0; 6],
        );

        let manifest = EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "crouch_test".to_owned(),
            world_mins: [0.0, 0.0, -32.0],
            world_maxs: [512.0, 512.0, 128.0],
            navmesh_path: None,
            grass_mask_path: None,
            entity_string: String::new(),
            territory_links: Vec::new(),
            interior_lightmaps: Vec::new(),
            sun: EgwSunLight::default(),
            probe_volume: None,
            command_map: None,
            tiles,
            instances: Vec::new(),
            collision_brushes: vec![crouch_roof, blocked_roof],
            inline_models: Vec::new(),
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: Vec::new(),
            materials: Vec::new(),
            grass_layers: Vec::new(),
        };

        let mesh = bake_navmesh(&manifest, &heightfields, &NavBakeConfig::default())
            .expect("bake crouch world");

        let (crouch_ref, crouch_pt, _) = mesh
            .find_nearest_poly(Vec3::new(128.0, 128.0, 0.0), 24.0)
            .expect("crouch tunnel must be walkable");
        assert!(crouch_pt.z.abs() < 4.0);
        let (_, crouch_poly) = mesh.get_poly(crouch_ref).expect("crouch poly");
        assert_ne!(crouch_poly.area_flags & NAV_AREA_CROUCH, 0);

        // Under the 32u-high roof, floor at z = 0 must NOT be walkable.
        let blocked = mesh.find_nearest_poly(Vec3::new(384.0, 128.0, 0.0), 24.0);
        assert!(blocked.is_none(), "32u low gap must be rejected");
    }
}
