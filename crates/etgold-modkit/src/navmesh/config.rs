use std::path::PathBuf;

use etgold_bsp::navmesh::NavPolyRef;
use etgold_physics::{
    CONTENTS_DONOTENTER, CONTENTS_LAVA, CONTENTS_PLAYERCLIP, CONTENTS_SLIME, CONTENTS_SOLID,
    CROUCH_MAXS, CROUCH_MINS, STAND_MAXS, STAND_MINS,
};
use glam::Vec3;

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
/// Default upper bound on the automatic navmesh tile size (Quake units) when inheriting large
/// heightfield tiles: 12288-unit terrain tiles split into 3x3 nav tiles of 4096 units, so the
/// per-axis cell cap yields 64-unit cells that resolve walls ~28 units and thicker (192-unit cells
/// smeared whole revetment walls and building sides into walkable polygons).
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

pub(super) const MASK_WALKABLE_SOLID: u32 = CONTENTS_SOLID | CONTENTS_PLAYERCLIP;
pub(super) const MASK_HAZARD_CONTENTS: u32 = CONTENTS_LAVA | CONTENTS_SLIME | CONTENTS_DONOTENTER;
pub(super) const MAX_LAYERS_PER_COLUMN: usize = 8;
pub(super) const MAX_CLEARANCE_RADIUS: f32 = 1024.0;
/// Quantization scale (1/16 Quake unit) for deterministic per-tile vertex deduplication.
pub(super) const VERT_QUANT_SCALE: f32 = 16.0;
/// Cardinal neighbor direction offsets: `0 = S (-Y)`, `1 = E (+X)`, `2 = N (+Y)`, `3 = W (-X)`.
pub(super) const DIR_OFFSETS: [(isize, isize); 4] = [(0, -1), (1, 0), (0, 1), (-1, 0)];
/// Opposite cardinal direction index (`S<->N`, `E<->W`).
pub(super) const DIR_OPPOSITE: [usize; 4] = [2, 3, 0, 1];

/// Offline navmesh baking parameters (all dimensions in id Tech 3 Z-up Quake units).
#[derive(Debug, Clone, PartialEq)]
pub struct NavBakeConfig {
    /// Target horizontal cell spacing (default `32.0`).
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
    pub(super) fn validate(&self) -> Result<(), String> {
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
        if !self.max_auto_tile_size.is_finite() || self.max_auto_tile_size < 64.0 {
            return Err(format!(
                "max_auto_tile_size must be finite and >= 64, got {}",
                self.max_auto_tile_size
            ));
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

/// Summary metrics returned by [`super::bake_nav_for_pack`].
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

#[derive(Debug, Clone, Copy)]
pub(super) struct TileGridSpec {
    pub(super) origin_xy: [f32; 2],
    pub(super) tile_size: f32,
    pub(super) cols: usize,
    pub(super) rows: usize,
    pub(super) cells_per_tile: usize,
    pub(super) cell_size: f32,
    pub(super) min_z: f32,
    pub(super) max_z: f32,
}

#[derive(Debug, Clone)]
pub(super) struct CellSpan {
    pub(super) z: f32,
    pub(super) rest_z: f32,
    pub(super) normal: Vec3,
    pub(super) area_flags: u32,
    pub(super) clearance_radius: f32,
    pub(super) neighbors: [Option<usize>; 4],
    pub(super) poly: Option<NavPolyRef>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct PolyRect {
    pub(super) tile_idx: usize,
    pub(super) poly_idx: usize,
    pub(super) tx: usize,
    pub(super) ty: usize,
    pub(super) lx: usize,
    pub(super) ly: usize,
    pub(super) w: usize,
    pub(super) h: usize,
    pub(super) first_span_offset: usize,
}
