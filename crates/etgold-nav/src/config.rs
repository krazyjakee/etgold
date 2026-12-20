use std::path::PathBuf;
use std::time::{Duration, Instant};

use etgold_bsp::navmesh::{MAX_NAV_TILES, NavMeshError, NavPolyRef};
use etgold_physics::{
    CONTENTS_DONOTENTER, CONTENTS_LAVA, CONTENTS_PLAYERCLIP, CONTENTS_SLIME, CONTENTS_SOLID,
    CROUCH_MAXS, CROUCH_MINS, PRONE_MAXS, PRONE_MINS, STAND_MAXS, STAND_MINS,
};
use glam::Vec3;

/// Default W:ET infantry collision hull half-width (`±18.0` XY).
pub const DEFAULT_AGENT_RADIUS: f32 = STAND_MAXS.x;
/// Default W:ET standing player hull height (`72.0` Quake units, `z: -24..+48`).
pub const DEFAULT_AGENT_HEIGHT: f32 = STAND_MAXS.z - STAND_MINS.z;
/// Default W:ET crouching player hull height (`48.0` Quake units, `z: -24..+24`).
pub const DEFAULT_AGENT_CROUCH_HEIGHT: f32 = CROUCH_MAXS.z - CROUCH_MINS.z;
/// Default W:ET prone player hull height (`40.0` Quake units, `z: -24..+16`).
pub const DEFAULT_AGENT_PRONE_HEIGHT: f32 = PRONE_MAXS.z - PRONE_MINS.z;
/// Exact id Tech 3 / W:ET stair step-up height (`STEPSIZE = 18.0`).
pub const DEFAULT_STEP_HEIGHT: f32 = 18.0;
/// Exact id Tech 3 / W:ET minimum walkable ground normal Z (`MIN_WALK_NORMAL = 0.7`, ~45.5°).
pub const DEFAULT_MIN_WALK_NORMAL: f32 = 0.7;
/// Default horizontal rasterization cell spacing in Quake units for `.egw` terrain worlds.
pub const DEFAULT_CELL_SIZE: f32 = 32.0;
/// Default horizontal rasterization cell spacing in Quake units for offline IBSP v47 `.bsp` bakes.
pub const DEFAULT_BSP_CELL_SIZE: f32 = 24.0;
/// Fallback tile size for brush-only worlds without terrain heightfield tiles.
pub const DEFAULT_NAV_TILE_SIZE: f32 = 1024.0;
/// Default cap on rasterization cells per tile axis (bounds compile time on 4k/8k tiles).
pub const DEFAULT_MAX_CELLS_PER_TILE_AXIS: usize = 64;
/// Default upper bound on the automatic navmesh tile size (Quake units) when inheriting large
/// heightfield tiles: 12288-unit terrain tiles split into 3x3 nav tiles of 4096 units, so the
/// per-axis cell cap yields 64-unit cells that resolve walls ~28 units and thicker.
pub const DEFAULT_MAX_AUTO_TILE_SIZE: f32 = 4096.0;
/// Default minimum horizontal obstacle clearance (Quake units) for `NAV_AREA_ROAD_VEHICLE`.
/// Sized so 3-cell (~200u) bridge lanes on 64u-cell terrain worlds (`18 + 64 = 82u`) still qualify.
pub const DEFAULT_VEHICLE_CLEARANCE: f32 = 80.0;
/// Default minimum surface normal Z for `NAV_AREA_ROAD_VEHICLE`.
pub const DEFAULT_VEHICLE_MIN_NORMAL: f32 = 0.85;
/// Default maximum safe ledge drop height emitted as a one-way `NAV_AREA_DROP` off-mesh link.
pub const DEFAULT_MAX_DROP_HEIGHT: f32 = 192.0;
/// Default maximum jump/stair step emitted as a bidirectional `NAV_AREA_STAIR` off-mesh link.
pub const DEFAULT_MAX_STAIR_LINK_HEIGHT: f32 = 42.0;

/// Default hard cap on rasterized XY columns for offline baking (`1024 * 1024`, enabling 64u
/// cells across 65,536×65,536 ETGold worlds).
pub const DEFAULT_MAX_TOTAL_COLUMNS: usize = 1_048_576;
/// Default hard cap on total walkable cell spans across all columns.
pub const DEFAULT_MAX_TOTAL_SPANS: usize = 2_097_152;
/// Default hard cap on total emitted polygons across all tiles.
pub const DEFAULT_MAX_TOTAL_POLYS: usize = 262_144;

/// Server on-demand auto-bake hard cap on rasterized XY columns.
pub const SERVER_AUTOBAKE_MAX_COLUMNS: usize = 131_072;
/// Server on-demand auto-bake hard cap on total walkable cell spans.
pub const SERVER_AUTOBAKE_MAX_SPANS: usize = 262_144;
/// Server on-demand auto-bake hard cap on total emitted polygons.
pub const SERVER_AUTOBAKE_MAX_POLYS: usize = 65_536;
/// Server on-demand auto-bake wall-clock budget in milliseconds (15 seconds).
pub const SERVER_AUTOBAKE_MAX_TIME_MS: u64 = 15_000;

pub(crate) const MASK_WALKABLE_SOLID: u32 = CONTENTS_SOLID | CONTENTS_PLAYERCLIP;
pub(crate) const MASK_HAZARD_CONTENTS: u32 = CONTENTS_LAVA | CONTENTS_SLIME | CONTENTS_DONOTENTER;
pub(crate) const MAX_LAYERS_PER_COLUMN: usize = 8;
pub(crate) const MAX_BSP_LAYERS_PER_COLUMN: usize = 12;
pub(crate) const MAX_CLEARANCE_RADIUS: f32 = 1024.0;
/// Quantization scale (1/16 Quake unit) for deterministic per-tile vertex deduplication.
pub(crate) const VERT_QUANT_SCALE: f32 = 16.0;
/// Cardinal neighbor direction offsets: `0 = S (-Y)`, `1 = E (+X)`, `2 = N (+Y)`, `3 = W (-X)`.
pub(crate) const DIR_OFFSETS: [(isize, isize); 4] = [(0, -1), (1, 0), (0, 1), (-1, 0)];
/// Opposite cardinal direction index (`S<->N`, `E<->W`).
pub(crate) const DIR_OPPOSITE: [usize; 4] = [2, 3, 0, 1];

/// Errors returned while baking an `ENAV1` navigation mesh.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NavBakeError {
    /// One or more [`NavBakeConfig`] or [`NavBakeBudget`] parameters were invalid.
    #[error("invalid navmesh bake config: {0}")]
    InvalidConfig(String),
    /// Input map geometry or metadata was inconsistent.
    #[error("invalid navmesh bake input: {0}")]
    InvalidInput(String),
    /// Baking exceeded [`NavBakeBudget::max_bake_time_ms`].
    #[error("navmesh bake exceeded time budget ({elapsed_ms} ms > {limit_ms} ms)")]
    TimeBudgetExceeded {
        /// Elapsed wall-clock milliseconds when aborted.
        elapsed_ms: u64,
        /// Configured wall-clock budget in milliseconds.
        limit_ms: u64,
    },
    /// The resulting navmesh failed [`etgold_bsp::navmesh::EgwNavMesh::validate`].
    #[error("baked navmesh failed validation: {0}")]
    Validation(#[from] NavMeshError),
}

/// Strict voxel, span, polygon, and wall-clock resource caps preventing untrusted or huge
/// community `.bsp` / `.egw` maps from OOMing or stalling the baker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NavBakeBudget {
    /// Hard cap on total rasterized XY columns (`global_cols * global_rows`). Maps exceeding this
    /// cap at the requested `cell_size` are coarsened deterministically.
    pub max_total_columns: usize,
    /// Hard cap on total walkable cell spans retained across all columns.
    pub max_total_spans: usize,
    /// Hard cap on total polygons emitted across all tiles.
    pub max_total_polys: usize,
    /// Wall-clock deadline in milliseconds (`0` disables the wall-clock deadline for deterministic
    /// offline CLI bakes).
    pub max_bake_time_ms: u64,
}

impl Default for NavBakeBudget {
    fn default() -> Self {
        Self {
            max_total_columns: DEFAULT_MAX_TOTAL_COLUMNS,
            max_total_spans: DEFAULT_MAX_TOTAL_SPANS,
            max_total_polys: DEFAULT_MAX_TOTAL_POLYS,
            max_bake_time_ms: 0,
        }
    }
}

impl NavBakeBudget {
    /// Tight bounded resource budget used for on-demand dedicated-server `.bsp` auto-baking so
    /// untrusted community maps can never OOM or stall map load.
    #[must_use]
    pub const fn server_autobake() -> Self {
        Self {
            max_total_columns: SERVER_AUTOBAKE_MAX_COLUMNS,
            max_total_spans: SERVER_AUTOBAKE_MAX_SPANS,
            max_total_polys: SERVER_AUTOBAKE_MAX_POLYS,
            max_bake_time_ms: SERVER_AUTOBAKE_MAX_TIME_MS,
        }
    }

    pub(crate) fn validate(&self) -> Result<(), NavBakeError> {
        if self.max_total_columns < 16 {
            return Err(NavBakeError::InvalidConfig(format!(
                "budget.max_total_columns must be >= 16, got {}",
                self.max_total_columns
            )));
        }
        if self.max_total_spans == 0 {
            return Err(NavBakeError::InvalidConfig(
                "budget.max_total_spans must be > 0".to_owned(),
            ));
        }
        if self.max_total_polys == 0 {
            return Err(NavBakeError::InvalidConfig(
                "budget.max_total_polys must be > 0".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Lightweight wall-clock deadline tracker checked at coarse intervals during baking.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BakeDeadline {
    start: Instant,
    limit: Option<Duration>,
}

impl BakeDeadline {
    pub(crate) fn start(max_bake_time_ms: u64) -> Self {
        Self {
            start: Instant::now(),
            limit: (max_bake_time_ms > 0).then(|| Duration::from_millis(max_bake_time_ms)),
        }
    }

    #[inline]
    pub(crate) fn check(&self) -> Result<(), NavBakeError> {
        if let Some(limit) = self.limit {
            let elapsed = self.start.elapsed();
            if elapsed > limit {
                return Err(NavBakeError::TimeBudgetExceeded {
                    elapsed_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
                    limit_ms: u64::try_from(limit.as_millis()).unwrap_or(u64::MAX),
                });
            }
        }
        Ok(())
    }
}

/// Offline / on-demand navmesh baking parameters (all dimensions in id Tech 3 Z-up Quake units).
#[derive(Debug, Clone, PartialEq)]
pub struct NavBakeConfig {
    /// Target horizontal cell spacing (default `32.0` for `.egw`, `24.0` for offline `.bsp`).
    pub cell_size: f32,
    /// Optional explicit square tile size override (defaults to heightfield tile size or `1024.0`).
    pub tile_size: Option<f32>,
    /// Cap on sampling cells per tile axis (default `64`).
    pub max_cells_per_tile_axis: usize,
    /// Upper bound on the automatic tile size when [`Self::tile_size`] is `None`: larger
    /// heightfield tiles are split evenly into nav tiles no bigger than this (default `4096.0`).
    pub max_auto_tile_size: f32,
    /// Player hull radius (`18.0` in W:ET).
    pub agent_radius: f32,
    /// Standing player hull height (`72.0` in W:ET).
    pub agent_height: f32,
    /// Crouching player hull height (`48.0` in W:ET).
    pub agent_crouch_height: f32,
    /// Prone player hull height (`40.0` in W:ET).
    pub agent_prone_height: f32,
    /// Climbable step height (`STEPSIZE = 18.0` in W:ET).
    pub max_step_height: f32,
    /// Minimum Z component of a walkable floor normal (`MIN_WALK_NORMAL = 0.7` in W:ET).
    pub min_walk_normal: f32,
    /// Minimum obstacle clearance radius required to set `NAV_AREA_ROAD_VEHICLE`.
    pub vehicle_clearance_radius: f32,
    /// Minimum surface normal Z required to set `NAV_AREA_ROAD_VEHICLE`.
    pub vehicle_min_normal: f32,
    /// Maximum vertical drop emitted as a one-way `NAV_AREA_DROP` off-mesh link.
    pub max_drop_height: f32,
    /// Maximum vertical gap emitted as a bidirectional `NAV_AREA_STAIR` off-mesh link.
    pub max_stair_link_height: f32,
    /// Maximum planar height error allowed when merging cells into a convex quad.
    pub merge_max_height_err: f32,
    /// Minimum normal dot product allowed when merging cells into a convex quad.
    pub merge_min_normal_dot: f32,
    /// Maximum merged rectangle length (in cells) along X or Y.
    pub max_merged_rect_cells: usize,
    /// Strict voxel, span, polygon, and wall-clock caps.
    pub budget: NavBakeBudget,
}

impl Default for NavBakeConfig {
    fn default() -> Self {
        Self {
            cell_size: DEFAULT_CELL_SIZE,
            tile_size: None,
            max_cells_per_tile_axis: DEFAULT_MAX_CELLS_PER_TILE_AXIS,
            max_auto_tile_size: DEFAULT_MAX_AUTO_TILE_SIZE,
            agent_radius: DEFAULT_AGENT_RADIUS,
            agent_height: DEFAULT_AGENT_HEIGHT,
            agent_crouch_height: DEFAULT_AGENT_CROUCH_HEIGHT,
            agent_prone_height: DEFAULT_AGENT_PRONE_HEIGHT,
            max_step_height: DEFAULT_STEP_HEIGHT,
            min_walk_normal: DEFAULT_MIN_WALK_NORMAL,
            vehicle_clearance_radius: DEFAULT_VEHICLE_CLEARANCE,
            vehicle_min_normal: DEFAULT_VEHICLE_MIN_NORMAL,
            max_drop_height: DEFAULT_MAX_DROP_HEIGHT,
            max_stair_link_height: DEFAULT_MAX_STAIR_LINK_HEIGHT,
            merge_max_height_err: 4.0,
            merge_min_normal_dot: 0.985,
            max_merged_rect_cells: 16,
            budget: NavBakeBudget::default(),
        }
    }
}

impl NavBakeConfig {
    /// Recommended offline IBSP v47 `.bsp` baking profile (`24u` cell spacing, `1024u` tiles,
    /// exact W:ET standing/crouch/prone hull dimensions, deterministic unlimited wall-clock).
    #[must_use]
    pub fn for_bsp() -> Self {
        Self {
            cell_size: DEFAULT_BSP_CELL_SIZE,
            tile_size: None,
            max_auto_tile_size: 1024.0,
            max_cells_per_tile_axis: 64,
            ..Self::default()
        }
    }

    /// Bounded on-demand IBSP v47 `.bsp` baking profile for dedicated-server auto-baking.
    #[must_use]
    pub fn for_server_bsp_autobake() -> Self {
        Self {
            cell_size: DEFAULT_CELL_SIZE,
            tile_size: None,
            max_auto_tile_size: 1024.0,
            max_cells_per_tile_axis: 48,
            budget: NavBakeBudget::server_autobake(),
            ..Self::default()
        }
    }

    /// Validate all configuration and budget parameters.
    pub fn validate(&self) -> Result<(), NavBakeError> {
        if !self.cell_size.is_finite() || self.cell_size <= 0.0 {
            return Err(NavBakeError::InvalidConfig(format!(
                "cell_size must be finite and positive, got {}",
                self.cell_size
            )));
        }
        if let Some(ts) = self.tile_size
            && (!ts.is_finite() || ts <= 0.0)
        {
            return Err(NavBakeError::InvalidConfig(format!(
                "tile_size must be finite and positive, got {ts}"
            )));
        }
        if !self.max_auto_tile_size.is_finite() || self.max_auto_tile_size < 64.0 {
            return Err(NavBakeError::InvalidConfig(format!(
                "max_auto_tile_size must be finite and >= 64, got {}",
                self.max_auto_tile_size
            )));
        }
        if self.max_cells_per_tile_axis < 4 {
            return Err(NavBakeError::InvalidConfig(format!(
                "max_cells_per_tile_axis must be >= 4, got {}",
                self.max_cells_per_tile_axis
            )));
        }
        if !self.agent_radius.is_finite() || self.agent_radius <= 0.0 {
            return Err(NavBakeError::InvalidConfig(format!(
                "agent_radius must be finite and positive, got {}",
                self.agent_radius
            )));
        }
        if !self.agent_height.is_finite() || self.agent_height <= 0.0 {
            return Err(NavBakeError::InvalidConfig(format!(
                "agent_height must be finite and positive, got {}",
                self.agent_height
            )));
        }
        if !self.agent_crouch_height.is_finite()
            || self.agent_crouch_height <= 0.0
            || self.agent_crouch_height > self.agent_height
        {
            return Err(NavBakeError::InvalidConfig(format!(
                "agent_crouch_height {} must be in (0, agent_height={}]",
                self.agent_crouch_height, self.agent_height
            )));
        }
        if !self.agent_prone_height.is_finite()
            || self.agent_prone_height <= 0.0
            || self.agent_prone_height > self.agent_crouch_height
        {
            return Err(NavBakeError::InvalidConfig(format!(
                "agent_prone_height {} must be in (0, agent_crouch_height={}]",
                self.agent_prone_height, self.agent_crouch_height
            )));
        }
        if !self.max_step_height.is_finite() || self.max_step_height < 0.0 {
            return Err(NavBakeError::InvalidConfig(format!(
                "max_step_height must be finite and non-negative, got {}",
                self.max_step_height
            )));
        }
        if !self.min_walk_normal.is_finite()
            || self.min_walk_normal <= 0.0
            || self.min_walk_normal > 1.0
        {
            return Err(NavBakeError::InvalidConfig(format!(
                "min_walk_normal must be in (0, 1], got {}",
                self.min_walk_normal
            )));
        }
        self.budget.validate()?;
        Ok(())
    }
}

/// Summary metrics returned by file-level navmesh baking entry points.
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
    /// Number of off-mesh traversal links (ladders, stairs, drops, jump pads, teleports, doors).
    pub offmesh_link_count: usize,
    /// Encoded `.egwnav` payload size in bytes.
    pub byte_size: usize,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct TileGridSpec {
    pub(crate) origin_xy: [f32; 2],
    pub(crate) tile_size: f32,
    pub(crate) cols: usize,
    pub(crate) rows: usize,
    pub(crate) cells_per_tile: usize,
    pub(crate) cell_size: f32,
    pub(crate) min_z: f32,
    pub(crate) max_z: f32,
}

impl TileGridSpec {
    /// Fit the tile count first, then coarsen cells before growing tiles again.
    pub(crate) fn fit_budget(
        config: &NavBakeConfig,
        origin_xy: [f32; 2],
        span_xy: [f32; 2],
        mut tile_size: f32,
        min_z: f32,
        max_z: f32,
    ) -> Self {
        let dimensions =
            |size: f32| span_xy.map(|span| ((span / size) - 1e-4).ceil().max(1.0) as usize);
        let [mut cols, mut rows] = dimensions(tile_size);
        while cols.saturating_mul(rows) > MAX_NAV_TILES {
            tile_size *= 2.0;
            [cols, rows] = dimensions(tile_size);
        }

        let mut cells_per_tile = (tile_size / config.cell_size)
            .round()
            .clamp(4.0, config.max_cells_per_tile_axis as f32)
            as usize;
        while cols
            .saturating_mul(cells_per_tile)
            .saturating_mul(rows.saturating_mul(cells_per_tile))
            > config.budget.max_total_columns
        {
            if cells_per_tile > 4 {
                cells_per_tile = (cells_per_tile / 2).max(4);
            } else {
                tile_size *= 2.0;
                [cols, rows] = dimensions(tile_size);
                if cols == 1 && rows == 1 {
                    break;
                }
            }
        }

        Self {
            origin_xy,
            tile_size,
            cols,
            rows,
            cells_per_tile,
            cell_size: tile_size / cells_per_tile as f32,
            min_z,
            max_z,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CellSpan {
    pub(crate) z: f32,
    pub(crate) rest_z: f32,
    pub(crate) normal: Vec3,
    pub(crate) area_flags: u32,
    pub(crate) clearance_radius: f32,
    pub(crate) neighbors: [Option<usize>; 4],
    pub(crate) poly: Option<NavPolyRef>,
}

/// Flat CSR storage for per-column [`CellSpan`]s, replacing `Vec<Vec<CellSpan>>` to eliminate
/// up to a million per-column heap allocations during navmesh baking.
pub(crate) struct SpanColumns {
    offsets: Vec<u32>,
    spans: Vec<CellSpan>,
}

impl SpanColumns {
    pub(crate) fn with_capacity(num_cols: usize, estimated_spans: usize) -> Self {
        let mut offsets = Vec::with_capacity(num_cols.saturating_add(1));
        offsets.push(0);
        Self {
            offsets,
            spans: Vec::with_capacity(estimated_spans),
        }
    }

    #[inline]
    pub(crate) fn push_column_drain(&mut self, col_spans: &mut Vec<CellSpan>) {
        self.spans.extend(col_spans.drain(..));
        self.offsets.push(self.spans.len() as u32);
    }

    #[inline]
    pub(crate) fn push_empty_column(&mut self) {
        self.offsets.push(self.spans.len() as u32);
    }

    #[inline]
    pub(crate) fn total_spans(&self) -> usize {
        self.spans.len()
    }

    #[inline]
    pub(crate) fn col_range(&self, col_idx: usize) -> std::ops::Range<usize> {
        self.offsets[col_idx] as usize..self.offsets[col_idx + 1] as usize
    }

    #[inline]
    pub(crate) fn col_len(&self, col_idx: usize) -> usize {
        (self.offsets[col_idx + 1] - self.offsets[col_idx]) as usize
    }

    #[inline]
    pub(crate) fn is_col_empty(&self, col_idx: usize) -> bool {
        self.offsets[col_idx] == self.offsets[col_idx + 1]
    }

    #[inline]
    pub(crate) fn col(&self, col_idx: usize) -> &[CellSpan] {
        let lo = self.offsets[col_idx] as usize;
        let hi = self.offsets[col_idx + 1] as usize;
        &self.spans[lo..hi]
    }

    #[inline]
    pub(crate) fn col_mut(&mut self, col_idx: usize) -> &mut [CellSpan] {
        let lo = self.offsets[col_idx] as usize;
        let hi = self.offsets[col_idx + 1] as usize;
        &mut self.spans[lo..hi]
    }

    #[inline]
    pub(crate) fn flat_index(&self, col_idx: usize, local_span: usize) -> usize {
        self.offsets[col_idx] as usize + local_span
    }

    #[inline]
    pub(crate) fn span(&self, flat_idx: usize) -> &CellSpan {
        &self.spans[flat_idx]
    }

    #[inline]
    pub(crate) fn span_mut(&mut self, flat_idx: usize) -> &mut CellSpan {
        &mut self.spans[flat_idx]
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PolyRect {
    pub(crate) tile_idx: usize,
    pub(crate) poly_idx: usize,
    pub(crate) tx: usize,
    pub(crate) ty: usize,
    pub(crate) lx: usize,
    pub(crate) ly: usize,
    pub(crate) w: usize,
    pub(crate) h: usize,
    pub(crate) first_span_offset: usize,
}
