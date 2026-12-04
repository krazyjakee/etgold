//! ETGold World (`.egw`) large-scale map manifest and `EHF1` 16-bit heightfield format.
//!
//! This module is 100% pure Rust (Bevy-free) and preserves native id Tech 3 **right-handed
//! Z-up `f32`** Quake units (`glam::Vec3`) across all coordinates, bounds, tiles, brushes,
//! instances, and heightfield normals.

use std::collections::BTreeMap;
use std::fmt;

use etgold_vfs::{Vfs, normalize_vfs_path};
use glam::Vec3;
use serde::{Deserialize, Serialize};

mod binary;

pub use binary::{
    EGWBIN_MAGIC, EGWBIN_VERSION, EgwBinarySidecar, MAX_EGWBIN_BYTES, MAX_EGWBIN_STRING_BYTES,
};

/// Supported ETGold World (`.egw`) manifest schema version.
pub const EGW_FORMAT_VERSION: u32 = 1;

/// Hard absolute coordinate bound (`±65_536.0` Quake units) enforced on all `.egw` manifests.
pub const EGW_HARD_COORD_BOUND: f32 = 65_536.0;

/// Recommended absolute coordinate bound (`±40_000.0` Quake units) for optimal `f32` precision.
pub const EGW_RECOMMENDED_COORD_BOUND: f32 = 40_000.0;

/// Maximum accepted `.egw` manifest size in bytes (32 MiB): room for hand-written or community
/// manifests that keep their brushes inline. ETGold's pack writers move instances and collision
/// brushes into the binary `.egwbin` sidecar ([`EgwBinarySidecar`], [`MAX_EGWBIN_BYTES`]), so their
/// TOML stays small.
pub const MAX_EGW_MANIFEST_BYTES: usize = 32 * 1024 * 1024;

/// Maximum number of terrain heightfield tiles per `.egw` world.
pub const MAX_EGW_TILES: usize = 256;

/// Maximum width or height (in height samples) of a single `EHF1` heightfield tile.
pub const MAX_EGW_TILE_RESOLUTION: u32 = 1025;

/// Maximum number of instanced static props per `.egw` world.
pub const MAX_EGW_INSTANCES: usize = 32_768;

/// Maximum number of LOD entries per [`EgwInstance`].
pub const MAX_EGW_LODS_PER_INSTANCE: usize = 6;

/// Maximum total number of convex collision brushes across world and inline models.
pub const MAX_EGW_BRUSHES: usize = 65_536;

/// Maximum number of clipping planes per [`EgwCollisionBrush`].
pub const MAX_EGW_PLANES_PER_BRUSH: usize = 64;

/// Maximum number of inline brush submodels (`*1`, `*2`, ...) per `.egw` world.
pub const MAX_EGW_INLINE_MODELS: usize = 1024;

/// Maximum number of area-portal regions per `.egw` world.
pub const MAX_EGW_PORTAL_AREAS: usize = 256;

/// Maximum number of embedded IBSP interior prefabs per `.egw` world.
pub const MAX_EGW_PREFABS: usize = 256;

/// Maximum number of strategic territory regions per `.egw` world.
pub const MAX_EGW_TERRITORIES: usize = 128;

/// Maximum number of irradiance probe cells in an [`EgwProbeVolume`].
pub const MAX_EGW_PROBE_CELLS: usize = 65_536;

/// Magic header bytes for binary 16-bit ETGold Heightfield (`EHF1`) tile files.
///
/// Binary layout (all little-endian):
/// - `[0..4]`: magic `"EHF1"`
/// - `[4..8]`: `u32` width (`2..=MAX_EGW_TILE_RESOLUTION`)
/// - `[8..12]`: `u32` height (`2..=MAX_EGW_TILE_RESOLUTION`)
/// - `[12..16]`: `f32` `min_z`
/// - `[16..20]`: `f32` `max_z`
/// - `[20..]`: `width * height` little-endian `u16` normalized height samples
pub const EHF_MAGIC: [u8; 4] = *b"EHF1";

/// Fixed byte length of the `EHF1` binary header (`4 + 4 + 4 + 4 + 4 = 20` bytes).
const EHF_HEADER_BYTES: usize = 20;

/// Maximum number of territory graph edges accepted per manifest.
const MAX_EGW_TERRITORY_LINKS: usize = MAX_EGW_TERRITORIES * 8;

/// Maximum number of interior lightmap paths accepted per manifest.
const MAX_EGW_INTERIOR_LIGHTMAPS: usize = 2048;

/// Maximum number of material references accepted per manifest.
const MAX_EGW_MATERIALS: usize = 8192;

/// Maximum number of procedural GPU grass layers accepted per `.egw` manifest.
pub const MAX_EGW_GRASS_LAYERS: usize = 32;

/// Maximum number of terrain splat material layers per tile.
pub const MAX_EGW_MATERIAL_LAYERS_PER_TILE: usize = 16;

/// Errors returned while loading, parsing, validating, or serializing `.egw` manifests and `EHF1`
/// heightfield tiles.
#[derive(Debug, thiserror::Error)]
pub enum EgwError {
    /// Input manifest exceeds [`MAX_EGW_MANIFEST_BYTES`].
    #[error("EGW manifest exceeds maximum size of {MAX_EGW_MANIFEST_BYTES} bytes")]
    TooLarge,

    /// Manifest `version` does not equal [`EGW_FORMAT_VERSION`].
    #[error("unsupported EGW format version (expected {EGW_FORMAT_VERSION})")]
    UnsupportedVersion,

    /// Manifest TOML syntax, UTF-8, VFS read, or serialization failure.
    #[error("EGW manifest parse error: {0}")]
    Parse(String),

    /// A manifest collection or resolution exceeds its hard safety cap.
    #[error("EGW limit exceeded: {0}")]
    LimitExceeded(String),

    /// A coordinate, bound, or plane distance is non-finite, inverted, or exceeds
    /// `±EGW_HARD_COORD_BOUND`.
    #[error("EGW coordinate out of bounds: {0}")]
    OutOfBounds(String),

    /// An `EHF1` heightfield header, payload length, or tile resolution is invalid.
    #[error("invalid EGW heightfield: {0}")]
    InvalidHeightfield(String),
}

fn default_instance_scale() -> f32 {
    1.0
}

fn default_portal_area() -> i32 {
    -1
}

/// Top-level ETGold World (`.egw`) manifest describing a large-scale Z-up world.
///
/// Scalar and primitive-array fields are declared before nested tables and array-of-table fields
/// to guarantee clean, valid TOML serialization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwManifest {
    /// Format version (must equal [`EGW_FORMAT_VERSION`]).
    pub version: u32,
    /// Human-readable map/world name.
    pub name: String,
    /// World-space Z-up minimum coordinate bound (`[x, y, z]`).
    pub world_mins: [f32; 3],
    /// World-space Z-up maximum coordinate bound (`[x, y, z]`).
    pub world_maxs: [f32; 3],
    /// Optional VFS path to a navigation mesh asset.
    #[serde(default)]
    pub navmesh_path: Option<String>,
    /// Optional VFS path to a world-aligned grass density/edge/moisture mask (`R`=growth, `G`=edge,
    /// `B`=moisture).
    #[serde(default)]
    pub grass_mask_path: Option<String>,
    /// Raw id Tech 3 entity definition block (same format as IBSP Lump 0).
    #[serde(default)]
    pub entity_string: String,
    /// Undirected strategic supply/capture links between [`EgwTerritoryRegion::id`] pairs.
    #[serde(default)]
    pub territory_links: Vec<(String, String)>,
    /// VFS paths to baked interior lightmap textures.
    #[serde(default)]
    pub interior_lightmaps: Vec<String>,
    /// Primary directional sun and ambient lighting settings.
    #[serde(default)]
    pub sun: EgwSunLight,
    /// Optional volumetric irradiance probe grid for indirect lighting.
    #[serde(default)]
    pub probe_volume: Option<EgwProbeVolume>,
    /// Optional 2D command map / minimap projection metadata.
    #[serde(default)]
    pub command_map: Option<EgwCommandMap>,
    /// Terrain heightfield tiles covering the outdoor landscape.
    #[serde(default)]
    pub tiles: Vec<EgwHeightfieldTile>,
    /// Instanced static props (buildings, foliage, cover) with optional LODs and HLOD clustering.
    #[serde(default)]
    pub instances: Vec<EgwInstance>,
    /// Static world convex collision brushes.
    #[serde(default)]
    pub collision_brushes: Vec<EgwCollisionBrush>,
    /// Inline brush submodels (`*1`, `*2`, ...) for doors, movers, and constructibles.
    #[serde(default)]
    pub inline_models: Vec<EgwInlineModel>,
    /// Area-portal regions used for indoor/outdoor visibility culling.
    #[serde(default)]
    pub portal_areas: Vec<EgwPortalArea>,
    /// Embedded IBSP interior prefabs placed in world space.
    #[serde(default)]
    pub bsp_prefabs: Vec<EgwBspPrefab>,
    /// Strategic territory / sector regions for large-scale game modes.
    #[serde(default)]
    pub territories: Vec<EgwTerritoryRegion>,
    /// Material definitions supporting KTX2 (BC7/BC5) with TGA/PNG/JPG fallbacks.
    #[serde(default)]
    pub materials: Vec<EgwMaterialRef>,
    /// Procedural GPU-instanced ground grass and ground-cover layers.
    #[serde(default)]
    pub grass_layers: Vec<EgwGrassLayer>,
}

/// Metadata for a single terrain heightfield tile in an [`EgwManifest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwHeightfieldTile {
    /// World-space XY minimum corner of the tile (`[x, y]`).
    pub origin_xy: [f32; 2],
    /// Side length of the square tile along X and Y in Quake units.
    pub tile_size: f32,
    /// Sample grid width/height (`2..=MAX_EGW_TILE_RESOLUTION`).
    pub resolution: u32,
    /// Minimum Z elevation mapped to sample value `0`.
    pub min_z: f32,
    /// Maximum Z elevation mapped to sample value `u16::MAX`.
    pub max_z: f32,
    /// VFS path to the binary `EHF1` heightfield payload.
    pub height_path: String,
    /// Optional VFS path to a terrain material splat map.
    #[serde(default)]
    pub splat_path: Option<String>,
    /// Combined id Tech 3 `SURF_*` flags reported on terrain collisions.
    #[serde(default)]
    pub surface_flags: u32,
    /// Ordered material names referenced by the splat map channels.
    #[serde(default)]
    pub material_layers: Vec<String>,
    /// Optional per-splat-layer id Tech 3 `SURF_*` flags (`0..material_layers.len()`).
    ///
    /// When omitted or empty, terrain collisions inherit [`EgwMaterialRef::surface_flags`] (when
    /// any referenced layer specifies non-zero flags) or fall back to [`Self::surface_flags`].
    #[serde(default)]
    pub layer_surface_flags: Vec<u32>,
}

/// Instanced static model placement in native Z-up world coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwInstance {
    /// VFS path to the primary (LOD0) model asset.
    pub model_path: String,
    /// World-space Z-up position (`[x, y, z]`).
    pub origin: [f32; 3],
    /// Euler orientation `[pitch, yaw, roll]` in degrees.
    #[serde(default)]
    pub angles_deg: [f32; 3],
    /// Uniform positive scale factor.
    #[serde(default = "default_instance_scale")]
    pub scale: f32,
    /// Optional hierarchical LOD cluster identifier.
    #[serde(default)]
    pub hlod_cluster: Option<u32>,
    /// Whether this instance contributes to gameplay line-of-sight occlusion.
    #[serde(default)]
    pub gameplay_occluder: bool,
    /// Area-portal region ID (`-1` for outdoor / unassigned).
    #[serde(default = "default_portal_area")]
    pub portal_area: i32,
    /// Distance-ordered LOD replacement meshes.
    #[serde(default)]
    pub lod_models: Vec<EgwLodEntry>,
}

/// Single distance-switched LOD mesh entry on an [`EgwInstance`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwLodEntry {
    /// Maximum view distance (in Quake units) at which this LOD is active.
    pub max_distance: f32,
    /// VFS path to the LOD model asset.
    pub model_path: String,
}

/// Single outward-facing clipping plane on an [`EgwCollisionBrush`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwBrushPlane {
    /// Outward unit plane normal in Z-up space.
    pub normal: [f32; 3],
    /// Signed plane distance (`normal.dot(p) == dist`).
    pub dist: f32,
    /// Combined id Tech 3 `SURF_*` flags for this brush face.
    #[serde(default)]
    pub surface_flags: u32,
}

/// Convex collision brush defined by an axial bounding box and outward half-space planes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwCollisionBrush {
    /// Conservative axial minimum bound (`[x, y, z]`).
    pub mins: [f32; 3],
    /// Conservative axial maximum bound (`[x, y, z]`).
    pub maxs: [f32; 3],
    /// Combined id Tech 3 `CONTENTS_*` bitmask.
    pub contents: u32,
    /// Outward-facing clipping planes bounding this convex solid.
    #[serde(default)]
    pub planes: Vec<EgwBrushPlane>,
}

/// Inline brush submodel (`*1`, `*2`, ...) stored in an [`EgwManifest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwInlineModel {
    /// Local-space axial minimum bound (`[x, y, z]`).
    pub mins: [f32; 3],
    /// Local-space axial maximum bound (`[x, y, z]`).
    pub maxs: [f32; 3],
    /// Convex collision brushes belonging to this submodel.
    #[serde(default)]
    pub brushes: Vec<EgwCollisionBrush>,
}

/// Area-portal volume for indoor/outdoor visibility partitioning.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwPortalArea {
    /// Zero-based portal area index (`0..MAX_EGW_PORTAL_AREAS`).
    pub area_id: i32,
    /// World-space Z-up minimum bound of the portal area volume.
    pub mins: [f32; 3],
    /// World-space Z-up maximum bound of the portal area volume.
    pub maxs: [f32; 3],
    /// Area IDs connected to this area via initially open portals.
    #[serde(default)]
    pub connected_areas: Vec<i32>,
}

/// Embedded IBSP interior prefab placed inside an `.egw` world.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwBspPrefab {
    /// VFS path to the `.bsp` interior prefab.
    pub bsp_path: String,
    /// World-space Z-up placement origin.
    pub origin: [f32; 3],
    /// Euler orientation `[pitch, yaw, roll]` in degrees.
    #[serde(default)]
    pub angles_deg: [f32; 3],
    /// Portal area ID assigned to this interior (`-1` if unassigned).
    #[serde(default = "default_portal_area")]
    pub portal_area: i32,
}

/// Primary directional sunlight and ambient sky illumination parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwSunLight {
    /// World-space Z-up direction vector of incoming sunlight.
    pub direction: [f32; 3],
    /// Linear RGB sun light color.
    pub color: [f32; 3],
    /// Non-negative sun light intensity multiplier.
    pub intensity: f32,
    /// Linear RGB ambient fill color.
    pub ambient: [f32; 3],
}

impl Default for EgwSunLight {
    fn default() -> Self {
        Self {
            direction: [0.3, -0.4, -0.866_025_4],
            color: [1.0, 0.96, 0.9],
            intensity: 1.0,
            ambient: [0.2, 0.22, 0.26],
        }
    }
}

/// Volumetric irradiance probe grid covering part or all of an `.egw` world.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwProbeVolume {
    /// World-space Z-up minimum corner of the probe grid.
    pub mins: [f32; 3],
    /// World-space Z-up maximum corner of the probe grid.
    pub maxs: [f32; 3],
    /// Positive cell spacing along `[x, y, z]` in Quake units.
    pub cell_size: [f32; 3],
    /// Optional VFS path to pre-baked probe spherical-harmonics data.
    #[serde(default)]
    pub probe_data_path: Option<String>,
}

/// 2D command-map / overhead tactical map projection bounds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwCommandMap {
    /// VFS path to the command map texture.
    pub image_path: String,
    /// World-space XY minimum corner mapped to UV `(0, 0)`.
    pub world_mins_xy: [f32; 2],
    /// World-space XY maximum corner mapped to UV `(1, 1)`.
    pub world_maxs_xy: [f32; 2],
}

/// Strategic territory / sector volume used by large-scale objective modes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwTerritoryRegion {
    /// Unique non-empty territory identifier.
    pub id: String,
    /// Display name for HUD and command map labels.
    pub name: String,
    /// World-space Z-up minimum bound of the territory.
    pub mins: [f32; 3],
    /// World-space Z-up maximum bound of the territory.
    pub maxs: [f32; 3],
    /// Optional team name (`"allies"`, `"axis"`, etc.) if this territory is a permanent HQ.
    #[serde(default)]
    pub is_hq_team: Option<String>,
}

/// Material texture reference supporting KTX2 (BC7/BC5) with TGA/PNG/JPG fallbacks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwMaterialRef {
    /// Logical material name referenced by terrain layers or models.
    pub name: String,
    /// Optional VFS path to BC7/KTX2 albedo texture.
    #[serde(default)]
    pub ktx2_path: Option<String>,
    /// Required albedo image: a VFS path to a TGA/PNG/JPG file, an extension-less stock texture
    /// name (`textures/temperate_sd/grass_dense1` resolves `.tga` / `.jpg` like id Tech 3), or a
    /// Q3 shader name whose first image stage is used (#138).
    pub fallback_path: String,
    /// Optional VFS path to BC5/KTX2 normal map texture.
    #[serde(default)]
    pub normal_ktx2_path: Option<String>,
    /// Optional VFS path to TGA/PNG/JPG fallback normal map texture.
    #[serde(default)]
    pub normal_fallback_path: Option<String>,
    /// Optional VFS path to BC7/KTX2 packed ORM (`R = AO`, `G = roughness`, `B = metallic`) map.
    #[serde(default)]
    pub orm_ktx2_path: Option<String>,
    /// Optional VFS path to TGA/PNG/JPG fallback packed ORM or grayscale roughness (`_r`) map.
    #[serde(default)]
    pub orm_fallback_path: Option<String>,
    /// Optional id Tech 3 `SURF_*` flags applied when this material is sampled as a terrain layer.
    #[serde(default)]
    pub surface_flags: u32,
    /// Optional world size (Quake units) of one texture repeat when this material tiles across
    /// terrain. `None` keeps the renderer default (about 384 units). Must lie in
    /// [`MIN_EGW_MATERIAL_UV_WORLD_SIZE`]`..=`[`MAX_EGW_MATERIAL_UV_WORLD_SIZE`]; a 512² texture at
    /// 256 units matches stock ET's 2 texels per unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uv_world_size: Option<f32>,
}

/// Smallest accepted [`EgwMaterialRef::uv_world_size`] (Quake units per texture repeat).
pub const MIN_EGW_MATERIAL_UV_WORLD_SIZE: f32 = 32.0;
/// Largest accepted [`EgwMaterialRef::uv_world_size`] (Quake units per texture repeat).
pub const MAX_EGW_MATERIAL_UV_WORLD_SIZE: f32 = 4096.0;

/// Maximum `material_weights` entries per grass layer.
pub const MAX_EGW_GRASS_MATERIAL_WEIGHTS: usize = 64;
/// Maximum crossed alpha cards per grass clump.
pub const MAX_EGW_GRASS_CARDS: u32 = 4;
/// Default crossed alpha cards per grass clump (a 3-card star).
pub const DEFAULT_EGW_GRASS_CARDS: u32 = 3;
/// Default grass alpha-test cutoff.
pub const DEFAULT_EGW_GRASS_ALPHA_CUTOFF: f32 = 0.32;
/// Lowest grass alpha cutoff the grass shader honours.
pub const MIN_EGW_GRASS_ALPHA_CUTOFF: f32 = 0.15;
/// Default grass perceptual roughness.
pub const DEFAULT_EGW_GRASS_ROUGHNESS: f32 = 0.90;
/// Default grass clump-base brightness multiplier (fake ground occlusion).
pub const DEFAULT_EGW_GRASS_BASE_SHADE: f32 = 0.62;
/// Default fraction of `max_distance` where grass starts sinking/fading out.
pub const DEFAULT_EGW_GRASS_FADE_START: f32 = 0.62;

fn default_grass_density() -> f32 {
    4.0
}
fn default_grass_min_z() -> f32 {
    -EGW_HARD_COORD_BOUND
}
fn default_grass_max_z() -> f32 {
    EGW_HARD_COORD_BOUND
}
fn default_grass_min_normal_z() -> f32 {
    0.75
}
fn default_grass_max_normal_z() -> f32 {
    1.0
}
fn default_grass_width_range() -> [f32; 2] {
    [24.0, 42.0]
}
fn default_grass_height_range() -> [f32; 2] {
    [16.0, 28.0]
}
fn default_grass_patch_scale() -> f32 {
    1200.0
}
fn default_grass_patch_threshold() -> f32 {
    -0.25
}
fn default_grass_max_distance() -> f32 {
    3600.0
}
fn default_grass_tint() -> [f32; 3] {
    [1.0, 1.0, 1.0]
}
fn default_grass_wind_strength() -> f32 {
    1.0
}
fn default_grass_cards() -> u32 {
    DEFAULT_EGW_GRASS_CARDS
}
fn default_grass_alpha_cutoff() -> f32 {
    DEFAULT_EGW_GRASS_ALPHA_CUTOFF
}
fn default_grass_roughness() -> f32 {
    DEFAULT_EGW_GRASS_ROUGHNESS
}
fn default_grass_base_shade() -> f32 {
    DEFAULT_EGW_GRASS_BASE_SHADE
}
fn default_grass_fade_start() -> f32 {
    DEFAULT_EGW_GRASS_FADE_START
}

/// Procedural GPU-instanced ground grass / plant layer rendered over `.egw` terrain tiles.
///
/// Placement is driven entirely by map data: terrain material names, elevation/slope bounds,
/// noise patches and the optional world `grass_mask_path`. The client assumes nothing about which
/// splat channel holds which material.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwGrassLayer {
    /// Logical layer name (`"meadow_grass"`, `"alpine_heather"`, `"river_reeds"`, ...).
    pub name: String,
    /// VFS texture or Q3 shader path (`"models/foliage/grassfoliage1"`, ...).
    pub texture_path: String,
    /// Target clumps per `128 × 128` Quake-unit cell at full weight.
    #[serde(default = "default_grass_density")]
    pub density: f32,
    /// Minimum Z elevation in native id Tech 3 Z-up space.
    #[serde(default = "default_grass_min_z")]
    pub min_z: f32,
    /// Maximum Z elevation in native id Tech 3 Z-up space.
    #[serde(default = "default_grass_max_z")]
    pub max_z: f32,
    /// Minimum terrain surface normal `z` (`cos(max_slope)`).
    #[serde(default = "default_grass_min_normal_z")]
    pub min_normal_z: f32,
    /// Maximum terrain surface normal `z`.
    #[serde(default = "default_grass_max_normal_z")]
    pub max_normal_z: f32,
    /// Minimum/maximum clump width in Quake units.
    #[serde(default = "default_grass_width_range")]
    pub width_range: [f32; 2],
    /// Minimum/maximum clump height in Quake units.
    #[serde(default = "default_grass_height_range")]
    pub height_range: [f32; 2],
    /// World-space noise patch scale in Quake units.
    #[serde(default = "default_grass_patch_scale")]
    pub patch_scale: f32,
    /// Noise threshold in `[-1, 1]` above which patches form (`-1.0` = everywhere).
    #[serde(default = "default_grass_patch_threshold")]
    pub patch_threshold: f32,
    /// Edge/verge boost from the `G` channel of `grass_mask_path` (or splat transitions).
    #[serde(default)]
    pub edge_bias: f32,
    /// Moisture/shelter bias from the `B` channel (`> 0` riverbanks/hollows, `< 0` dry ridges).
    #[serde(default)]
    pub moisture_bias: f32,
    /// Maximum draw distance in Quake units (clamped by client hardware tier).
    #[serde(default = "default_grass_max_distance")]
    pub max_distance: f32,
    /// Linear/sRGB tint multiplied at blade base (`[r, g, b]`).
    #[serde(default = "default_grass_tint")]
    pub tint_base: [f32; 3],
    /// Linear/sRGB tint multiplied at blade tip (`[r, g, b]`).
    #[serde(default = "default_grass_tint")]
    pub tint_tip: [f32; 3],
    /// GPU wind sway strength multiplier (`1.0` = standard foliage sway).
    #[serde(default = "default_grass_wind_strength")]
    pub wind_strength: f32,
    /// Deterministic layer seed offset for clump jitter & variant variation.
    #[serde(default)]
    pub seed: u64,
    /// Crossed alpha cards per clump (`1` = single card, `2` = X, `3` = star, `4` = dense star).
    #[serde(default = "default_grass_cards")]
    pub cards: u32,
    /// Alpha-test cutoff for the card texture (`0.15..=0.95`).
    #[serde(default = "default_grass_alpha_cutoff")]
    pub alpha_cutoff: f32,
    /// PBR perceptual roughness (`0..=1`).
    #[serde(default = "default_grass_roughness")]
    pub roughness: f32,
    /// Brightness multiplier at the clump base, faking ground occlusion (`0..=1`, `1` = none).
    #[serde(default = "default_grass_base_shade")]
    pub base_shade: f32,
    /// Fraction of `max_distance` where clumps start sinking into the ground (`0..1`).
    #[serde(default = "default_grass_fade_start")]
    pub fade_start: f32,
    /// Affinity per terrain material name, e.g. `{ "terrain/grass" = 1.0, "terrain/dirt" = 0.2 }`.
    ///
    /// Names refer to the tile's `material_layers` (or the manifest `materials` order when a tile
    /// lists none), so the splat channel order is irrelevant. Materials not listed get `0`.
    /// Empty = grow on every terrain material.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub material_weights: BTreeMap<String, f32>,
}

impl EgwGrassLayer {
    /// Layer with `name`/`texture_path` and every other field at its schema default.
    #[must_use]
    pub fn with_defaults(name: impl Into<String>, texture_path: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            texture_path: texture_path.into(),
            density: default_grass_density(),
            min_z: default_grass_min_z(),
            max_z: default_grass_max_z(),
            min_normal_z: default_grass_min_normal_z(),
            max_normal_z: default_grass_max_normal_z(),
            width_range: default_grass_width_range(),
            height_range: default_grass_height_range(),
            patch_scale: default_grass_patch_scale(),
            patch_threshold: default_grass_patch_threshold(),
            edge_bias: 0.0,
            moisture_bias: 0.0,
            max_distance: default_grass_max_distance(),
            tint_base: default_grass_tint(),
            tint_tip: default_grass_tint(),
            wind_strength: default_grass_wind_strength(),
            seed: 0,
            cards: default_grass_cards(),
            alpha_cutoff: default_grass_alpha_cutoff(),
            roughness: default_grass_roughness(),
            base_shade: default_grass_base_shade(),
            fade_start: default_grass_fade_start(),
            material_weights: BTreeMap::new(),
        }
    }

    /// Validate this layer as `grass_layers[idx]` (same rules as [`EgwManifest::validate`]).
    pub fn validate(&self, idx: usize) -> Result<(), EgwError> {
        validate_grass_layer(idx, self)
    }
}

/// Supported `.egwsurf` brush-surface companion schema version.
pub const EGW_SURFACE_FORMAT_VERSION: u32 = 1;

/// Maximum accepted `.egwsurf` companion size in bytes (4 MiB).
pub const MAX_EGW_SURFACE_BYTES: usize = 4 * 1024 * 1024;

/// Maximum textured brush faces in one `.egwsurf` companion.
pub const MAX_EGW_SURFACE_FACES: usize = 65_536;

/// Maximum shader / texture name length on a textured brush face (`MAX_QPATH - 1`).
pub const MAX_EGW_SHADER_NAME_LEN: usize = 63;

/// One textured face of a world collision brush in an [`EgwSurfaceTable`].
///
/// Texture coordinates follow the Quake 3 `.map` projection baked into texel units: a world-space
/// Z-up point `p` on the face maps to texel `(s, t) = (dot(p, s.xyz) + s.w, dot(p, t.xyz) + t.w)`;
/// renderers divide by the texture's width / height.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwBrushFace {
    /// Index into [`EgwManifest::collision_brushes`].
    pub brush: u32,
    /// Index into that brush's [`EgwCollisionBrush::planes`].
    pub plane: u32,
    /// Q3 shader or extension-less texture name (`textures/town_wall/town_c38a`).
    pub shader: String,
    /// Texel-space S projection `[x, y, z, offset]`.
    pub s: [f32; 4],
    /// Texel-space T projection `[x, y, z, offset]`.
    pub t: [f32; 4],
}

/// Render-only brush surfaces of an ETGold World, stored beside the manifest as
/// `maps/<name>.egwsurf` (TOML, #138).
///
/// Collision brushes carry only planes and flags; this companion names the Q3 shader and texture
/// projection of every *drawn* world brush face so `.egw` brushes render like id Tech 3 world
/// geometry. Brushes without entries keep the renderer's default material; servers never need it.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct EgwSurfaceTable {
    /// Format version (must equal [`EGW_SURFACE_FORMAT_VERSION`]).
    pub version: u32,
    /// Textured world brush faces.
    #[serde(default)]
    pub faces: Vec<EgwBrushFace>,
}

impl EgwSurfaceTable {
    /// VFS path of the companion of map `map_name` (`maps/<name>.egwsurf`).
    #[must_use]
    pub fn vfs_path(map_name: &str) -> String {
        let egw = resolve_egw_vfs_path(map_name);
        let stem = egw.strip_suffix(".egw").unwrap_or(&egw);
        format!("{stem}.egwsurf")
    }

    /// Parse and validate a companion from TOML text (size, version, caps, finite projections,
    /// shader names).
    pub fn parse(text: &str) -> Result<Self, EgwError> {
        if text.len() > MAX_EGW_SURFACE_BYTES {
            return Err(EgwError::TooLarge);
        }
        let table: Self = toml::from_str(text).map_err(|err| EgwError::Parse(err.to_string()))?;
        table.validate()?;
        Ok(table)
    }

    /// Serialize to TOML.
    pub fn to_toml_string(&self) -> Result<String, EgwError> {
        toml::to_string_pretty(self).map_err(|err| EgwError::Parse(err.to_string()))
    }

    /// Load the companion of `map_name` from `vfs`: `None` when the map has none, `Some(Err)`
    /// when it exists but is invalid.
    pub fn load_from_vfs(vfs: &Vfs, map_name: &str) -> Option<Result<Self, EgwError>> {
        let path = Self::vfs_path(map_name);
        if !vfs.exists(&path) {
            return None;
        }
        Some(
            vfs.read_bytes(&path)
                .map_err(|err| EgwError::Parse(format!("failed to read '{path}': {err}")))
                .and_then(|bytes| {
                    if bytes.len() > MAX_EGW_SURFACE_BYTES {
                        return Err(EgwError::TooLarge);
                    }
                    let text = std::str::from_utf8(&bytes)
                        .map_err(|err| EgwError::Parse(format!("'{path}' is not UTF-8: {err}")))?;
                    Self::parse(text)
                }),
        )
    }

    /// Validate version, caps, shader names and projections.
    pub fn validate(&self) -> Result<(), EgwError> {
        if self.version != EGW_SURFACE_FORMAT_VERSION {
            return Err(EgwError::UnsupportedVersion);
        }
        if self.faces.len() > MAX_EGW_SURFACE_FACES {
            return Err(EgwError::LimitExceeded(format!(
                "surface faces {} exceed limit ({MAX_EGW_SURFACE_FACES})",
                self.faces.len()
            )));
        }
        for (idx, face) in self.faces.iter().enumerate() {
            let name = face.shader.trim();
            if name.is_empty() || name.len() > MAX_EGW_SHADER_NAME_LEN {
                return Err(EgwError::Parse(format!(
                    "faces[{idx}].shader must be 1..={MAX_EGW_SHADER_NAME_LEN} characters"
                )));
            }
            validate_vfs_path(Field(Indexed("faces", idx), "shader"), name)?;
            if !face.s.iter().chain(face.t.iter()).all(|v| v.is_finite()) {
                return Err(EgwError::OutOfBounds(format!(
                    "faces[{idx}] texture projection is not finite"
                )));
            }
        }
        Ok(())
    }

    /// Faces whose brush / plane index exists in `manifest` (stale entries are dropped).
    pub fn faces_for<'a>(
        &'a self,
        manifest: &'a EgwManifest,
    ) -> impl Iterator<Item = &'a EgwBrushFace> + 'a {
        self.faces.iter().filter(|f| {
            manifest
                .collision_brushes
                .get(f.brush as usize)
                .is_some_and(|b| (f.plane as usize) < b.planes.len())
        })
    }
}

/// Supported `.egwsky` scaled 3D skybox vista companion schema version (#147).
pub const EGW_SKYBOX_3D_FORMAT_VERSION: u32 = 1;

/// Maximum accepted `.egwsky` companion size in bytes (64 KiB).
pub const MAX_EGW_SKYBOX_3D_BYTES: usize = 64 * 1024;

/// Default camera parallax ratio (`1:16`, Source Engine `sky_camera` default) for `.egwsky`.
pub const DEFAULT_EGW_SKYBOX_3D_SCALE: f32 = 0.0625;

const fn default_skybox_3d_version() -> u32 {
    EGW_SKYBOX_3D_FORMAT_VERSION
}

const fn default_skybox_3d_scale() -> f32 {
    DEFAULT_EGW_SKYBOX_3D_SCALE
}

/// Optional linear atmospheric haze inside a scaled 3D skybox vista camera (#147).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EgwSkybox3dFog {
    /// Linear or sRGB haze colour in `0.0..=1.0` per channel.
    pub color: [f32; 3],
    /// Fog start distance in miniature vista Quake units (`>= 0.0`).
    pub near: f32,
    /// Fog end distance in miniature vista Quake units (`> near`).
    pub far: f32,
}

/// Render-only scaled 3D skybox vista companion stored beside the manifest as
/// `maps/<name>.egwsky` (TOML, #147).
///
/// Mirrors the render-only [`EgwSurfaceTable`] (`maps/<name>.egwsurf`) convention: servers never
/// need it, and classic W:ET `props_skyportal` / `CS_SKYBOXORG` maps stay unaffected.
///
/// Scalar and array fields precede the optional `fog` table so TOML serialization stays valid.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwSkybox3d {
    /// Format version (must equal [`EGW_SKYBOX_3D_FORMAT_VERSION`]).
    #[serde(default = "default_skybox_3d_version")]
    pub version: u32,
    /// VFS path to a visual-only `.glb` miniature vista mesh, or empty for brush-only sky rooms.
    #[serde(default)]
    pub model: String,
    /// Camera parallax ratio (`0.0..=1.0`; `0.0` = rotation-only, `0.0625` = 1:16).
    #[serde(default = "default_skybox_3d_scale")]
    pub scale: f32,
    /// Reference center in playable Z-up world space (`[x, y, z]`).
    #[serde(default)]
    pub world_origin: [f32; 3],
    /// Corresponding center in miniature Z-up vista space (`[x, y, z]`).
    #[serde(default)]
    pub portal_origin: [f32; 3],
    /// Optional Euler orientation offset `[pitch, yaw, roll]` in ET degrees.
    #[serde(default)]
    pub rotation_deg: [f32; 3],
    /// Optional miniature near clip plane override (`> 0.0`).
    #[serde(default)]
    pub clip_near: Option<f32>,
    /// Optional miniature far clip plane override (`> clip_near`).
    #[serde(default)]
    pub clip_far: Option<f32>,
    /// Optional linear atmospheric haze blending the playable horizon into the vista.
    #[serde(default)]
    pub fog: Option<EgwSkybox3dFog>,
}

impl EgwSkybox3d {
    /// VFS path of the scaled 3D skybox companion for `map_name` (`maps/<name>.egwsky`).
    #[must_use]
    pub fn vfs_path(map_name: &str) -> String {
        let egw = resolve_egw_vfs_path(map_name);
        let stem = egw.strip_suffix(".egw").unwrap_or(&egw);
        format!("{stem}.egwsky")
    }

    /// Parse and strictly validate a `.egwsky` companion from TOML text.
    pub fn parse(text: &str) -> Result<Self, EgwError> {
        if text.len() > MAX_EGW_SKYBOX_3D_BYTES {
            return Err(EgwError::TooLarge);
        }
        let skybox: Self = toml::from_str(text).map_err(|err| EgwError::Parse(err.to_string()))?;
        skybox.validate()?;
        Ok(skybox)
    }

    /// Serialize to pretty TOML.
    pub fn to_toml_string(&self) -> Result<String, EgwError> {
        toml::to_string_pretty(self).map_err(|err| EgwError::Parse(err.to_string()))
    }

    /// Load the `.egwsky` companion of `map_name` from `vfs`: `None` when absent, `Some(Err)`
    /// when present but invalid.
    pub fn load_from_vfs(vfs: &Vfs, map_name: &str) -> Option<Result<Self, EgwError>> {
        let path = Self::vfs_path(map_name);
        if !vfs.exists(&path) {
            return None;
        }
        Some(
            vfs.read_bytes(&path)
                .map_err(|err| EgwError::Parse(format!("failed to read '{path}': {err}")))
                .and_then(|bytes| {
                    if bytes.len() > MAX_EGW_SKYBOX_3D_BYTES {
                        return Err(EgwError::TooLarge);
                    }
                    let text = std::str::from_utf8(&bytes)
                        .map_err(|err| EgwError::Parse(format!("'{path}' is not UTF-8: {err}")))?;
                    Self::parse(text)
                }),
        )
    }

    /// Validate version, parallax scale, bounds, optional `.glb` model path, fog, and clip planes.
    pub fn validate(&self) -> Result<(), EgwError> {
        if self.version != EGW_SKYBOX_3D_FORMAT_VERSION {
            return Err(EgwError::UnsupportedVersion);
        }
        let model = self.model.trim();
        if !model.is_empty() {
            validate_vfs_path("skybox_3d.model", model)?;
            let is_glb = model.len() >= 4
                && model.as_bytes()[model.len() - 4..].eq_ignore_ascii_case(b".glb");
            if !is_glb {
                return Err(EgwError::Parse(format!(
                    "skybox_3d.model '{model}' must reference a .glb asset"
                )));
            }
        }
        if !self.scale.is_finite() || !(0.0..=1.0).contains(&self.scale) {
            return Err(EgwError::OutOfBounds(format!(
                "skybox_3d.scale must be finite in 0.0..=1.0, got {}",
                self.scale
            )));
        }
        validate_vec3_bound("skybox_3d.world_origin", self.world_origin)?;
        validate_vec3_bound("skybox_3d.portal_origin", self.portal_origin)?;
        validate_vec3_finite("skybox_3d.rotation_deg", self.rotation_deg)?;
        if let Some(near) = self.clip_near
            && (!near.is_finite() || near <= 0.0)
        {
            return Err(EgwError::OutOfBounds(format!(
                "skybox_3d.clip_near must be finite and > 0.0, got {near}"
            )));
        }
        if let Some(far) = self.clip_far {
            let min_far = self.clip_near.unwrap_or(0.0);
            if !far.is_finite() || far <= min_far {
                return Err(EgwError::OutOfBounds(format!(
                    "skybox_3d.clip_far must be finite and > clip_near ({min_far}), got {far}"
                )));
            }
        }
        if let Some(fog) = self.fog {
            if !fog
                .color
                .iter()
                .all(|&c| c.is_finite() && (0.0..=1.0).contains(&c))
            {
                return Err(EgwError::OutOfBounds(
                    "skybox_3d.fog.color channels must be finite in 0.0..=1.0".to_owned(),
                ));
            }
            if !fog.near.is_finite() || fog.near < 0.0 {
                return Err(EgwError::OutOfBounds(format!(
                    "skybox_3d.fog.near must be finite and >= 0.0, got {}",
                    fog.near
                )));
            }
            if !fog.far.is_finite() || fog.far <= fog.near {
                return Err(EgwError::OutOfBounds(format!(
                    "skybox_3d.fog.far ({}) must be finite and > fog.near ({})",
                    fog.far, fog.near
                )));
            }
        }
        Ok(())
    }
}

/// Magic header bytes for binary ETGold Probe Volume (`EPV1`) payloads (#154).
///
/// Binary layout (all little-endian):
/// - `[0..4]`: magic `"EPV1"`
/// - `[4..8]`: `u32` version (`1`)
/// - `[8..20]`: `[f32; 3]` `mins` (Z-up Quake units)
/// - `[20..32]`: `[f32; 3]` `cell_size` (positive Quake units)
/// - `[32..44]`: `[u32; 3]` `dims` (`[nx, ny, nz]`, `1 <= nx * ny * nz <= MAX_EGW_PROBE_CELLS`)
/// - `[44..48]`: `u32` reserved flags (`0`)
/// - `[48..]`: `nx * ny * nz` cells, each 16 bytes (`f32 sky_visibility`, `[f32; 3] irradiance`)
pub const EPV_MAGIC: [u8; 4] = *b"EPV1";

/// Supported `EPV1` binary probe payload version.
pub const EPV_VERSION: u32 = 1;

const EPV_HEADER_BYTES: usize = 48;
const EPV_CELL_BYTES: usize = 16;
const MAX_EPV_BYTES: usize = EPV_HEADER_BYTES + MAX_EGW_PROBE_CELLS * EPV_CELL_BYTES;

/// Single decoded irradiance & sky-visibility probe cell from an `EPV1` payload (#154).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EgwProbeCell {
    /// Fraction of upper-hemisphere sky rays reaching open sky (`0.0..=1.0`).
    pub sky_visibility: f32,
    /// Accumulated linear RGB local/indirect light irradiance.
    pub irradiance: [f32; 3],
}

impl Default for EgwProbeCell {
    fn default() -> Self {
        Self {
            sky_visibility: 1.0,
            irradiance: [0.0, 0.0, 0.0],
        }
    }
}

/// Decoded 3D interior lighting probe grid (`EPV1`) in native Z-up Quake units (#154).
#[derive(Debug, Clone, PartialEq)]
pub struct EgwProbeGrid {
    /// World-space Z-up minimum corner of the probe grid.
    pub mins: [f32; 3],
    /// World-space Z-up maximum corner of the probe grid (`mins + dims * cell_size`).
    pub maxs: [f32; 3],
    /// Positive cell spacing along `[x, y, z]` in Quake units.
    pub cell_size: [f32; 3],
    /// Grid dimensions `[nx, ny, nz]` (`1 <= nx * ny * nz <= MAX_EGW_PROBE_CELLS`).
    pub dims: [u32; 3],
    /// Flat `[z][y][x]` row-major probe cells.
    pub cells: Vec<EgwProbeCell>,
}

impl EgwProbeGrid {
    /// Canonical VFS path of the baked `EPV1` probe payload for `map_name`
    /// (`maps/<name>/probes.epv1`).
    #[must_use]
    pub fn vfs_path(map_name: &str) -> String {
        let egw = resolve_egw_vfs_path(map_name);
        let stem = egw.strip_suffix(".egw").unwrap_or(&egw);
        format!("{stem}/probes.epv1")
    }

    /// Look up cell `(ix, iy, iz)` safely (`None` if out of bounds).
    #[inline]
    #[must_use]
    pub fn get(&self, ix: u32, iy: u32, iz: u32) -> Option<EgwProbeCell> {
        if ix >= self.dims[0] || iy >= self.dims[1] || iz >= self.dims[2] {
            return None;
        }
        let idx = ((iz as usize) * (self.dims[1] as usize) + (iy as usize))
            * (self.dims[0] as usize)
            + (ix as usize);
        self.cells.get(idx).copied()
    }

    /// Trilinearly sample this probe grid at native id Tech 3 Z-up `world_pos_et`.
    #[must_use]
    pub fn sample(&self, world_pos_et: Vec3) -> EgwProbeCell {
        if self.cells.is_empty() || !world_pos_et.is_finite() {
            return EgwProbeCell::default();
        }
        let nx = self.dims[0].max(1);
        let ny = self.dims[1].max(1);
        let nz = self.dims[2].max(1);

        let fx =
            ((world_pos_et.x - self.mins[0]) / self.cell_size[0] - 0.5).clamp(0.0, (nx - 1) as f32);
        let fy =
            ((world_pos_et.y - self.mins[1]) / self.cell_size[1] - 0.5).clamp(0.0, (ny - 1) as f32);
        let fz =
            ((world_pos_et.z - self.mins[2]) / self.cell_size[2] - 0.5).clamp(0.0, (nz - 1) as f32);

        let x0 = fx.floor() as u32;
        let y0 = fy.floor() as u32;
        let z0 = fz.floor() as u32;
        let x1 = (x0 + 1).min(nx - 1);
        let y1 = (y0 + 1).min(ny - 1);
        let z1 = (z0 + 1).min(nz - 1);

        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;
        let tz = fz - z0 as f32;

        let mut sky = 0.0_f32;
        let mut irr = [0.0_f32; 3];
        for (dz, wz) in [(z0, 1.0 - tz), (z1, tz)] {
            for (dy, wy) in [(y0, 1.0 - ty), (y1, ty)] {
                for (dx, wx) in [(x0, 1.0 - tx), (x1, tx)] {
                    let w = wx * wy * wz;
                    let cell = self.get(dx, dy, dz).unwrap_or_default();
                    sky += cell.sky_visibility * w;
                    irr[0] += cell.irradiance[0] * w;
                    irr[1] += cell.irradiance[1] * w;
                    irr[2] += cell.irradiance[2] * w;
                }
            }
        }

        EgwProbeCell {
            sky_visibility: sky.clamp(0.0, 1.0),
            irradiance: [irr[0].max(0.0), irr[1].max(0.0), irr[2].max(0.0)],
        }
    }

    /// Encode this probe grid into the binary `EPV1` format.
    pub fn encode_epv1(&self) -> Result<Vec<u8>, EgwError> {
        let cell_count = checked_epv_cell_count(self.dims)?;
        if self.cells.len() != cell_count {
            return Err(EgwError::Parse(format!(
                "EPV1 cell buffer len {} does not match dims {:?} ({cell_count})",
                self.cells.len(),
                self.dims
            )));
        }
        validate_epv_grid_geometry(self.mins, self.cell_size)?;

        let mut out = Vec::with_capacity(EPV_HEADER_BYTES + cell_count * EPV_CELL_BYTES);
        out.extend_from_slice(&EPV_MAGIC);
        out.extend_from_slice(&EPV_VERSION.to_le_bytes());
        for v in self.mins {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in self.cell_size {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for d in self.dims {
            out.extend_from_slice(&d.to_le_bytes());
        }
        out.extend_from_slice(&0u32.to_le_bytes());

        for cell in &self.cells {
            let sky = if cell.sky_visibility.is_finite() {
                cell.sky_visibility.clamp(0.0, 1.0)
            } else {
                0.0
            };
            out.extend_from_slice(&sky.to_le_bytes());
            for c in cell.irradiance {
                let clean = if c.is_finite() { c.max(0.0) } else { 0.0 };
                out.extend_from_slice(&clean.to_le_bytes());
            }
        }
        Ok(out)
    }

    /// Decode and strictly validate a binary `EPV1` probe payload without panicking or OOM.
    pub fn decode_epv1(bytes: &[u8]) -> Result<Self, EgwError> {
        if bytes.len() > MAX_EPV_BYTES {
            return Err(EgwError::LimitExceeded(format!(
                "EPV1 payload size {} exceeds maximum ({MAX_EPV_BYTES})",
                bytes.len()
            )));
        }
        if bytes.len() < EPV_HEADER_BYTES {
            return Err(EgwError::Parse(format!(
                "truncated EPV1 header: expected at least {EPV_HEADER_BYTES} bytes, got {}",
                bytes.len()
            )));
        }
        if bytes[0..4] != EPV_MAGIC {
            return Err(EgwError::Parse("invalid EPV1 magic bytes".to_owned()));
        }
        let version = read_u32_le(bytes, 4);
        if version != EPV_VERSION {
            return Err(EgwError::UnsupportedVersion);
        }
        let mins = [
            read_f32_le(bytes, 8),
            read_f32_le(bytes, 12),
            read_f32_le(bytes, 16),
        ];
        let cell_size = [
            read_f32_le(bytes, 20),
            read_f32_le(bytes, 24),
            read_f32_le(bytes, 28),
        ];
        let dims = [
            read_u32_le(bytes, 32),
            read_u32_le(bytes, 36),
            read_u32_le(bytes, 40),
        ];
        let flags = read_u32_le(bytes, 44);
        if flags != 0 {
            return Err(EgwError::Parse(format!(
                "unsupported non-zero EPV1 flags 0x{flags:08x}"
            )));
        }

        validate_epv_grid_geometry(mins, cell_size)?;
        let cell_count = checked_epv_cell_count(dims)?;
        let maxs = [
            mins[0] + (dims[0] as f32) * cell_size[0],
            mins[1] + (dims[1] as f32) * cell_size[1],
            mins[2] + (dims[2] as f32) * cell_size[2],
        ];
        validate_vec3_bound("epv1.maxs", maxs)?;

        let expected_bytes = EPV_HEADER_BYTES
            .checked_add(
                cell_count
                    .checked_mul(EPV_CELL_BYTES)
                    .ok_or_else(|| EgwError::LimitExceeded("EPV1 byte size overflow".to_owned()))?,
            )
            .ok_or_else(|| EgwError::LimitExceeded("EPV1 byte size overflow".to_owned()))?;
        if bytes.len() != expected_bytes {
            return Err(EgwError::Parse(format!(
                "EPV1 payload size mismatch: expected {expected_bytes} bytes, got {}",
                bytes.len()
            )));
        }

        let mut cells = Vec::with_capacity(cell_count);
        let mut offset = EPV_HEADER_BYTES;
        for _ in 0..cell_count {
            let sky_visibility = read_f32_le(bytes, offset);
            let r = read_f32_le(bytes, offset + 4);
            let g = read_f32_le(bytes, offset + 8);
            let b = read_f32_le(bytes, offset + 12);
            offset += EPV_CELL_BYTES;
            if !sky_visibility.is_finite() || !r.is_finite() || !g.is_finite() || !b.is_finite() {
                return Err(EgwError::OutOfBounds(
                    "non-finite float in EPV1 probe cell".to_owned(),
                ));
            }
            cells.push(EgwProbeCell {
                sky_visibility: sky_visibility.clamp(0.0, 1.0),
                irradiance: [r.max(0.0), g.max(0.0), b.max(0.0)],
            });
        }

        Ok(Self {
            mins,
            maxs,
            cell_size,
            dims,
            cells,
        })
    }

    /// Load and decode an `EPV1` probe payload from `vfs` at `path`.
    pub fn load_from_vfs(vfs: &Vfs, path: &str) -> Result<Self, EgwError> {
        validate_vfs_path("probe_data_path", path)?;
        let bytes = vfs
            .read_bytes(path)
            .map_err(|err| EgwError::Parse(format!("failed to read '{path}': {err}")))?;
        Self::decode_epv1(&bytes)
    }
}

/// Magic header bytes for binary ETGold Cutout Mask (`ECM1`) heightfield tile sidecars (#154).
///
/// Binary layout (all little-endian):
/// - `[0..4]`: magic `"ECM1"`
/// - `[4..8]`: `u32` version (`1`)
/// - `[8..12]`: `u32` `cells_x` (`1..=MAX_EGW_CUTOUT_CELLS_DIM`)
/// - `[12..16]`: `u32` `cells_y` (`1..=MAX_EGW_CUTOUT_CELLS_DIM`)
/// - `[16..]`: `(cells_x * cells_y).div_ceil(8)` bit-packed LSB-first mask bytes (`1` = cutout)
pub const ECM_MAGIC: [u8; 4] = *b"ECM1";

/// Supported `ECM1` binary cutout mask version.
pub const ECM_VERSION: u32 = 1;

/// Maximum cutout cell dimension along X or Y (`MAX_EGW_TILE_RESOLUTION - 1`).
pub const MAX_EGW_CUTOUT_CELLS_DIM: u32 = MAX_EGW_TILE_RESOLUTION - 1;

const ECM_HEADER_BYTES: usize = 16;

/// Compact bit-packed per-tile heightfield cutout mask (`ECM1`) for punching underground bunker
/// and tunnel entrances cleanly through terrain rendering and collision (#154).
///
/// Bit `1` marks a punched-out hole cell; bit `0` marks a solid terrain cell. Stored beside a
/// tile's `EHF1` payload at [`Self::vfs_path_for_tile`] (`maps/<map>/tile_<i>.ecm1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgwHeightfieldCutoutMask {
    cells_x: u32,
    cells_y: u32,
    bits: Vec<u8>,
}

impl EgwHeightfieldCutoutMask {
    /// Allocate an all-solid (zero cutout holes) mask for `(cells_x, cells_y)` terrain cells.
    pub fn new(cells_x: u32, cells_y: u32) -> Result<Self, EgwError> {
        let byte_len = validated_ecm_bit_bytes(cells_x, cells_y)?;
        Ok(Self {
            cells_x,
            cells_y,
            bits: vec![0u8; byte_len],
        })
    }

    /// Derive the canonical companion `.ecm1` VFS path for a tile's `height_path`
    /// (e.g. `"maps/valley/tile_0.ehf"` -> `"maps/valley/tile_0.ecm1"`).
    #[must_use]
    pub fn vfs_path_for_tile(height_path: &str) -> String {
        let trimmed = height_path.trim().replace('\\', "/");
        let bytes = trimmed.as_bytes();
        let stem = if bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".ehf") {
            &trimmed[..trimmed.len() - 4]
        } else {
            &trimmed
        };
        format!("{stem}.ecm1")
    }

    /// Load the optional `.ecm1` companion mask for `tile` from `vfs`: `None` when no sidecar
    /// exists, `Some(Err)` when present but malformed.
    pub fn load_for_tile_from_vfs(
        vfs: &Vfs,
        tile: &EgwHeightfieldTile,
    ) -> Option<Result<Self, EgwError>> {
        let path = Self::vfs_path_for_tile(&tile.height_path);
        if !vfs.exists(&path) {
            return None;
        }
        Some(
            vfs.read_bytes(&path)
                .map_err(|err| EgwError::Parse(format!("failed to read '{path}': {err}")))
                .and_then(|bytes| Self::decode_ecm1(&bytes)),
        )
    }

    /// Number of terrain cells along X.
    #[inline]
    #[must_use]
    pub const fn cells_x(&self) -> u32 {
        self.cells_x
    }

    /// Number of terrain cells along Y.
    #[inline]
    #[must_use]
    pub const fn cells_y(&self) -> u32 {
        self.cells_y
    }

    /// Returns `true` when cell `(cx, cy)` is punched out (`false` for out-of-bounds indices).
    #[inline]
    #[must_use]
    pub fn is_cell_cutout(&self, cx: u32, cy: u32) -> bool {
        if cx >= self.cells_x || cy >= self.cells_y {
            return false;
        }
        let bit_idx = (cy as usize) * (self.cells_x as usize) + (cx as usize);
        (self.bits[bit_idx >> 3] & (1u8 << (bit_idx & 7))) != 0
    }

    /// Mark cell `(cx, cy)` as punched (`true`) or solid (`false`); ignores out-of-bounds cells.
    #[inline]
    pub fn set_cell_cutout(&mut self, cx: u32, cy: u32, cutout: bool) {
        if cx >= self.cells_x || cy >= self.cells_y {
            return;
        }
        let bit_idx = (cy as usize) * (self.cells_x as usize) + (cx as usize);
        let byte = &mut self.bits[bit_idx >> 3];
        let bit = 1u8 << (bit_idx & 7);
        if cutout {
            *byte |= bit;
        } else {
            *byte &= !bit;
        }
    }

    /// Number of cells marked as punched cutouts.
    #[must_use]
    pub fn cutout_cell_count(&self) -> usize {
        self.bits.iter().map(|&b| b.count_ones() as usize).sum()
    }

    /// Returns `true` when zero cells are punched out.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bits.iter().all(|&b| b == 0)
    }

    /// Encode this mask into the compact binary `ECM1` format.
    #[must_use]
    pub fn encode_ecm1(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(ECM_HEADER_BYTES + self.bits.len());
        out.extend_from_slice(&ECM_MAGIC);
        out.extend_from_slice(&ECM_VERSION.to_le_bytes());
        out.extend_from_slice(&self.cells_x.to_le_bytes());
        out.extend_from_slice(&self.cells_y.to_le_bytes());
        out.extend_from_slice(&self.bits);
        out
    }

    /// Decode and strictly validate a binary `ECM1` cutout mask without panicking or OOM.
    pub fn decode_ecm1(bytes: &[u8]) -> Result<Self, EgwError> {
        if bytes.len() < ECM_HEADER_BYTES {
            return Err(EgwError::InvalidHeightfield(format!(
                "truncated ECM1 header: expected at least {ECM_HEADER_BYTES} bytes, got {}",
                bytes.len()
            )));
        }
        if bytes[0..4] != ECM_MAGIC {
            return Err(EgwError::InvalidHeightfield(
                "invalid ECM1 magic bytes".to_owned(),
            ));
        }
        let version = read_u32_le(bytes, 4);
        if version != ECM_VERSION {
            return Err(EgwError::UnsupportedVersion);
        }
        let cells_x = read_u32_le(bytes, 8);
        let cells_y = read_u32_le(bytes, 12);
        let expected_bit_bytes = validated_ecm_bit_bytes(cells_x, cells_y)?;
        let expected_len = ECM_HEADER_BYTES
            .checked_add(expected_bit_bytes)
            .ok_or_else(|| EgwError::LimitExceeded("ECM1 payload length overflow".to_owned()))?;
        if bytes.len() != expected_len {
            return Err(EgwError::InvalidHeightfield(format!(
                "ECM1 payload size mismatch: expected {expected_len} bytes, got {}",
                bytes.len()
            )));
        }

        let mut bits = bytes[ECM_HEADER_BYTES..].to_vec();
        let total_bits = (cells_x as usize) * (cells_y as usize);
        let rem_bits = total_bits & 7;
        if rem_bits != 0
            && let Some(last) = bits.last_mut()
        {
            *last &= (1u8 << rem_bits) - 1;
        }

        Ok(Self {
            cells_x,
            cells_y,
            bits,
        })
    }
}

fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn read_f32_le(bytes: &[u8], offset: usize) -> f32 {
    f32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn validate_epv_grid_geometry(mins: [f32; 3], cell_size: [f32; 3]) -> Result<(), EgwError> {
    validate_vec3_bound("epv1.mins", mins)?;
    for (axis, &step) in cell_size.iter().enumerate() {
        if !step.is_finite() || step <= 0.0 {
            return Err(EgwError::OutOfBounds(format!(
                "epv1.cell_size[{axis}] must be finite and positive, got {step}"
            )));
        }
    }
    Ok(())
}

fn checked_epv_cell_count(dims: [u32; 3]) -> Result<usize, EgwError> {
    if dims[0] == 0 || dims[1] == 0 || dims[2] == 0 {
        return Err(EgwError::Parse(format!(
            "EPV1 dims {dims:?} must all be >= 1"
        )));
    }
    let total = (dims[0] as usize)
        .checked_mul(dims[1] as usize)
        .and_then(|v| v.checked_mul(dims[2] as usize))
        .ok_or_else(|| EgwError::LimitExceeded("EPV1 probe cell count overflow".to_owned()))?;
    if total > MAX_EGW_PROBE_CELLS {
        return Err(EgwError::LimitExceeded(format!(
            "EPV1 probe cell count {total} exceeds MAX_EGW_PROBE_CELLS ({MAX_EGW_PROBE_CELLS})"
        )));
    }
    Ok(total)
}

fn validated_ecm_bit_bytes(cells_x: u32, cells_y: u32) -> Result<usize, EgwError> {
    if cells_x == 0
        || cells_y == 0
        || cells_x > MAX_EGW_CUTOUT_CELLS_DIM
        || cells_y > MAX_EGW_CUTOUT_CELLS_DIM
    {
        return Err(EgwError::InvalidHeightfield(format!(
            "ECM1 cutout dims {cells_x}x{cells_y} outside 1..={MAX_EGW_CUTOUT_CELLS_DIM}"
        )));
    }
    let total_bits = (cells_x as usize)
        .checked_mul(cells_y as usize)
        .ok_or_else(|| EgwError::LimitExceeded("ECM1 cutout bit count overflow".to_owned()))?;
    Ok(total_bits.div_ceil(8))
}

/// Decoded 16-bit heightfield sample grid (`EHF1` binary payload).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwHeightfieldTileData {
    /// Number of height samples along the X axis (`2..=MAX_EGW_TILE_RESOLUTION`).
    pub width: u32,
    /// Number of height samples along the Y axis (`2..=MAX_EGW_TILE_RESOLUTION`).
    pub height: u32,
    /// Minimum Z elevation mapped to sample value `0`.
    pub min_z: f32,
    /// Maximum Z elevation mapped to sample value `u16::MAX`.
    pub max_z: f32,
    /// Row-major (`y * width + x`) 16-bit normalized height samples.
    pub samples: Vec<u16>,
}

impl EgwHeightfieldTileData {
    /// Encode this heightfield tile into the binary `EHF1` format.
    #[must_use]
    pub fn encode_ehf(&self) -> Vec<u8> {
        let cap = EHF_HEADER_BYTES.saturating_add(self.samples.len().saturating_mul(2));
        let mut out = Vec::with_capacity(cap);
        out.extend_from_slice(&EHF_MAGIC);
        out.extend_from_slice(&self.width.to_le_bytes());
        out.extend_from_slice(&self.height.to_le_bytes());
        out.extend_from_slice(&self.min_z.to_le_bytes());
        out.extend_from_slice(&self.max_z.to_le_bytes());
        for &sample in &self.samples {
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
    }

    /// Decode and strictly validate a binary `EHF1` heightfield payload without panicking or OOM.
    pub fn decode_ehf(bytes: &[u8]) -> Result<Self, EgwError> {
        if bytes.len() < EHF_HEADER_BYTES {
            return Err(EgwError::InvalidHeightfield(format!(
                "truncated EHF1 header: expected at least {EHF_HEADER_BYTES} bytes, got {}",
                bytes.len()
            )));
        }

        if bytes[0..4] != EHF_MAGIC {
            return Err(EgwError::InvalidHeightfield(format!(
                "invalid EHF1 magic bytes: {:?}",
                &bytes[0..4]
            )));
        }

        let width = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let height = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let min_z = f32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        let max_z = f32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);

        if !(2..=MAX_EGW_TILE_RESOLUTION).contains(&width)
            || !(2..=MAX_EGW_TILE_RESOLUTION).contains(&height)
        {
            return Err(EgwError::InvalidHeightfield(format!(
                "invalid EHF1 dimensions {width}x{height} (must be 2..={MAX_EGW_TILE_RESOLUTION})"
            )));
        }

        if !is_valid_coord(min_z) || !is_valid_coord(max_z) || min_z > max_z {
            return Err(EgwError::InvalidHeightfield(format!(
                "invalid EHF1 elevation bounds [{min_z}, {max_z}]"
            )));
        }

        let sample_count = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| EgwError::InvalidHeightfield("EHF1 sample count overflow".to_owned()))?;
        let payload_bytes = sample_count
            .checked_mul(2)
            .ok_or_else(|| EgwError::InvalidHeightfield("EHF1 byte length overflow".to_owned()))?;
        let expected_bytes = EHF_HEADER_BYTES
            .checked_add(payload_bytes)
            .ok_or_else(|| EgwError::InvalidHeightfield("EHF1 total size overflow".to_owned()))?;

        if bytes.len() != expected_bytes {
            return Err(EgwError::InvalidHeightfield(format!(
                "EHF1 size mismatch: expected {expected_bytes} bytes ({width}x{height}), got {}",
                bytes.len()
            )));
        }

        let mut samples = Vec::with_capacity(sample_count);
        for chunk in bytes[EHF_HEADER_BYTES..expected_bytes].as_chunks::<2>().0 {
            samples.push(u16::from_le_bytes(*chunk));
        }

        Ok(Self {
            width,
            height,
            min_z,
            max_z,
            samples,
        })
    }

    /// Return the decoded Z elevation at integer grid coordinates `(x, y)` (clamped to bounds).
    #[inline]
    #[must_use]
    pub fn grid_height(&self, x: usize, y: usize) -> f32 {
        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 || self.samples.is_empty() {
            return self.min_z;
        }
        let cx = x.min(w - 1);
        let cy = y.min(h - 1);
        let Some(idx) = cy.checked_mul(w).and_then(|row| row.checked_add(cx)) else {
            return self.min_z;
        };
        let Some(&raw) = self.samples.get(idx) else {
            return self.min_z;
        };
        self.min_z + (f32::from(raw) / f32::from(u16::MAX)) * (self.max_z - self.min_z)
    }

    /// Bilinearly sample the world-space Z elevation at normalized tile coordinates `(u, v)`
    /// clamped to `[0.0, 1.0]`.
    #[must_use]
    pub fn sample_height_at_uv(&self, u: f32, v: f32) -> f32 {
        let w = self.width as usize;
        let h = self.height as usize;
        let Some(required) = w.checked_mul(h) else {
            return self.min_z;
        };
        if w == 0 || h == 0 || self.samples.len() < required {
            return self.min_z;
        }

        let u_clamped = if u.is_finite() {
            u.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let v_clamped = if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        };

        let max_x = w - 1;
        let max_y = h - 1;
        let fx = u_clamped * (max_x as f32);
        let fy = v_clamped * (max_y as f32);

        let x0 = (fx.floor() as usize).min(max_x);
        let y0 = (fy.floor() as usize).min(max_y);
        let x1 = (x0 + 1).min(max_x);
        let y1 = (y0 + 1).min(max_y);

        let tx = (fx - x0 as f32).clamp(0.0, 1.0);
        let ty = (fy - y0 as f32).clamp(0.0, 1.0);

        let h00 = self.grid_height(x0, y0);
        let h10 = self.grid_height(x1, y0);
        let h01 = self.grid_height(x0, y1);
        let h11 = self.grid_height(x1, y1);

        let hx0 = h00 + (h10 - h00) * tx;
        let hx1 = h01 + (h11 - h01) * tx;
        hx0 + (hx1 - hx0) * ty
    }

    /// Estimate the upward-facing unit surface normal in right-handed Z-up space at normalized
    /// tile coordinates `(u, v)` for a tile of world width/height `tile_size`.
    #[must_use]
    pub fn sample_normal_at_uv(&self, u: f32, v: f32, tile_size: f32) -> Vec3 {
        if self.width < 2 || self.height < 2 || !tile_size.is_finite() || tile_size <= 0.0 {
            return Vec3::Z;
        }

        let u_clamped = if u.is_finite() {
            u.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let v_clamped = if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        };

        let du = 1.0 / (self.width - 1) as f32;
        let dv = 1.0 / (self.height - 1) as f32;
        let u_lo = (u_clamped - du).max(0.0);
        let u_hi = (u_clamped + du).min(1.0);
        let v_lo = (v_clamped - dv).max(0.0);
        let v_hi = (v_clamped + dv).min(1.0);

        let dx = (u_hi - u_lo) * tile_size;
        let dy = (v_hi - v_lo) * tile_size;

        let dh_dx = if dx > 0.0 {
            (self.sample_height_at_uv(u_hi, v_clamped) - self.sample_height_at_uv(u_lo, v_clamped))
                / dx
        } else {
            0.0
        };
        let dh_dy = if dy > 0.0 {
            (self.sample_height_at_uv(u_clamped, v_hi) - self.sample_height_at_uv(u_clamped, v_lo))
                / dy
        } else {
            0.0
        };

        let normal = Vec3::new(-dh_dx, -dh_dy, 1.0).normalize_or_zero();
        if normal == Vec3::ZERO {
            Vec3::Z
        } else {
            normal
        }
    }
}

impl EgwManifest {
    /// Parse and strictly validate an `.egw` TOML manifest from text.
    ///
    /// Enforces [`MAX_EGW_MANIFEST_BYTES`], [`EGW_FORMAT_VERSION`], all `MAX_EGW_*` resource
    /// caps, finite coordinates within `±EGW_HARD_COORD_BOUND`, non-inverted AABBs, and safe
    /// relative VFS asset paths.
    pub fn parse(text: &str) -> Result<Self, EgwError> {
        if text.len() > MAX_EGW_MANIFEST_BYTES {
            return Err(EgwError::TooLarge);
        }

        let manifest: Self =
            toml::from_str(text).map_err(|err| EgwError::Parse(err.to_string()))?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Serialize this manifest to a TOML string.
    pub fn to_manifest_string(&self) -> Result<String, EgwError> {
        toml::to_string_pretty(self).map_err(|err| EgwError::Parse(err.to_string()))
    }

    /// Load and parse an `.egw` manifest from a mounted [`Vfs`].
    ///
    /// Accepts either a bare map name (`"open_valley"` -> `"maps/open_valley.egw"`) or an
    /// explicit VFS path (`"maps/open_valley.egw"` or `"maps/open_valley"`).
    ///
    /// When the binary sidecar [`Self::sidecar_vfs_path`] (`maps/<name>.egwbin`) exists, its
    /// instances and collision brushes are merged in ahead of any TOML-inline entries (see
    /// [`Self::parse_with_sidecar`]).
    pub fn load_from_vfs(vfs: &Vfs, map_name: &str) -> Result<Self, EgwError> {
        let vfs_path = resolve_egw_vfs_path(map_name);
        let bytes = vfs
            .read_bytes(&vfs_path)
            .map_err(|err| EgwError::Parse(format!("failed to read '{vfs_path}': {err}")))?;
        if bytes.len() > MAX_EGW_MANIFEST_BYTES {
            return Err(EgwError::TooLarge);
        }
        let text = std::str::from_utf8(&bytes).map_err(|err| {
            EgwError::Parse(format!("manifest '{vfs_path}' is not valid UTF-8: {err}"))
        })?;
        let sidecar_path = Self::sidecar_vfs_path(&vfs_path);
        let sidecar = if vfs.exists(&sidecar_path) {
            Some(vfs.read_bytes(&sidecar_path).map_err(|err| {
                EgwError::Parse(format!("failed to read '{sidecar_path}': {err}"))
            })?)
        } else {
            None
        };
        Self::parse_with_sidecar(text, sidecar.as_deref())
    }

    /// Returns `true` if world bounds or placed world geometry exceed
    /// `±EGW_RECOMMENDED_COORD_BOUND` (`±40_000.0` Quake units).
    #[must_use]
    pub fn exceeds_recommended_bounds(&self) -> bool {
        if self
            .world_mins
            .iter()
            .chain(self.world_maxs.iter())
            .any(|&c| c.abs() > EGW_RECOMMENDED_COORD_BOUND)
        {
            return true;
        }
        if self.tiles.iter().any(|t| {
            t.origin_xy[0].abs() > EGW_RECOMMENDED_COORD_BOUND
                || t.origin_xy[1].abs() > EGW_RECOMMENDED_COORD_BOUND
                || (t.origin_xy[0] + t.tile_size).abs() > EGW_RECOMMENDED_COORD_BOUND
                || (t.origin_xy[1] + t.tile_size).abs() > EGW_RECOMMENDED_COORD_BOUND
                || t.min_z.abs() > EGW_RECOMMENDED_COORD_BOUND
                || t.max_z.abs() > EGW_RECOMMENDED_COORD_BOUND
        }) {
            return true;
        }
        if self.instances.iter().any(|inst| {
            inst.origin
                .iter()
                .any(|&c| c.abs() > EGW_RECOMMENDED_COORD_BOUND)
        }) {
            return true;
        }
        self.collision_brushes.iter().any(|b| {
            b.mins
                .iter()
                .chain(b.maxs.iter())
                .any(|&c| c.abs() > EGW_RECOMMENDED_COORD_BOUND)
        })
    }

    /// Resolve effective per-splat-layer `SURF_*` flags for `tile` (#153).
    ///
    /// Returns an empty `Vec` when neither `tile.layer_surface_flags` nor any referenced
    /// [`EgwMaterialRef::surface_flags`] specifies per-layer flags, signalling callers to use
    /// `tile.surface_flags` uniformly.
    ///
    /// When per-layer flags are present:
    /// - Explicit `tile.layer_surface_flags[i]` takes precedence (including `0` for default
    ///   stone/concrete footsteps).
    /// - Remaining channels inherit [`EgwMaterialRef::surface_flags`] from the material named by
    ///   `tile.material_layers[i]` (or `self.materials[i]` when `tile.material_layers` is empty).
    #[must_use]
    pub fn resolve_tile_layer_surface_flags(&self, tile: &EgwHeightfieldTile) -> Vec<u32> {
        let mat_flags: Vec<u32> = if tile.material_layers.is_empty() {
            self.materials
                .iter()
                .take(MAX_EGW_MATERIAL_LAYERS_PER_TILE)
                .map(|m| m.surface_flags)
                .collect()
        } else {
            tile.material_layers
                .iter()
                .take(MAX_EGW_MATERIAL_LAYERS_PER_TILE)
                .map(|name| {
                    self.materials
                        .iter()
                        .find(|m| m.name == *name)
                        .map_or(0, |m| m.surface_flags)
                })
                .collect()
        };

        let has_material_flags = mat_flags.iter().any(|&f| f != 0);
        if tile.layer_surface_flags.is_empty() && !has_material_flags {
            return Vec::new();
        }

        let mat_len = if has_material_flags {
            mat_flags.len()
        } else {
            0
        };
        let len = tile
            .layer_surface_flags
            .len()
            .max(mat_len)
            .min(MAX_EGW_MATERIAL_LAYERS_PER_TILE);
        let mut resolved = Vec::with_capacity(len);
        for i in 0..len {
            if let Some(&flags) = tile.layer_surface_flags.get(i) {
                resolved.push(flags);
            } else if has_material_flags {
                resolved.push(mat_flags.get(i).copied().unwrap_or(tile.surface_flags));
            } else {
                resolved.push(tile.surface_flags);
            }
        }
        resolved
    }

    /// Terrain material names bound to `tile`'s splat channels `R, G, B, A` (at most 4).
    ///
    /// Mirrors the terrain renderer: channel `i` is `tile.material_layers[i]`, or
    /// `self.materials[i]` when the tile lists none.
    #[must_use]
    pub fn tile_splat_channel_materials<'a>(
        &'a self,
        tile: &'a EgwHeightfieldTile,
    ) -> Vec<&'a str> {
        if tile.material_layers.is_empty() {
            self.materials
                .iter()
                .take(4)
                .map(|m| m.name.as_str())
                .collect()
        } else {
            tile.material_layers
                .iter()
                .take(4)
                .map(String::as_str)
                .collect()
        }
    }

    /// Number of splat channels the terrain renderer blends on `tile` (`1..=4`).
    #[must_use]
    pub fn tile_splat_channel_count(&self, tile: &EgwHeightfieldTile) -> usize {
        self.tile_splat_channel_materials(tile).len().clamp(1, 4)
    }

    /// Per-splat-channel affinity of grass `layer` on `tile`, resolved by terrain material name.
    ///
    /// Channels beyond [`Self::tile_splat_channel_count`] get `0`. An empty
    /// [`EgwGrassLayer::material_weights`] grows on every blended channel (`1.0`).
    #[must_use]
    pub fn grass_channel_weights(
        &self,
        layer: &EgwGrassLayer,
        tile: &EgwHeightfieldTile,
    ) -> [f32; 4] {
        let names = self.tile_splat_channel_materials(tile);
        let active = names.len().clamp(1, 4);
        std::array::from_fn(|i| {
            if i >= active {
                0.0
            } else if layer.material_weights.is_empty() {
                1.0
            } else {
                names
                    .get(i)
                    .and_then(|name| layer.material_weights.get(*name))
                    .copied()
                    .unwrap_or(0.0)
            }
        })
    }

    /// Validate all structural, numeric, cap, and path safety invariants on this manifest.
    pub fn validate(&self) -> Result<(), EgwError> {
        if self.version != EGW_FORMAT_VERSION {
            return Err(EgwError::UnsupportedVersion);
        }

        if self.name.trim().is_empty() {
            return Err(EgwError::Parse(
                "manifest name must not be empty".to_owned(),
            ));
        }

        validate_bounds3("world", self.world_mins, self.world_maxs)?;
        validate_sun(&self.sun)?;

        if let Some(pv) = &self.probe_volume {
            validate_probe_volume(pv)?;
        }

        if let Some(cm) = &self.command_map {
            validate_vfs_path("command_map.image_path", &cm.image_path)?;
            validate_bounds2("command_map", cm.world_mins_xy, cm.world_maxs_xy)?;
        }

        if let Some(navmesh) = &self.navmesh_path {
            validate_vfs_path("navmesh_path", navmesh)?;
        }
        if let Some(grass_mask) = &self.grass_mask_path {
            validate_vfs_path("grass_mask_path", grass_mask)?;
        }

        if self.tiles.len() > MAX_EGW_TILES {
            return Err(EgwError::LimitExceeded(format!(
                "tile count {} exceeds MAX_EGW_TILES ({MAX_EGW_TILES})",
                self.tiles.len()
            )));
        }
        for (idx, tile) in self.tiles.iter().enumerate() {
            validate_tile(idx, tile)?;
        }

        if self.instances.len() > MAX_EGW_INSTANCES {
            return Err(EgwError::LimitExceeded(format!(
                "instance count {} exceeds MAX_EGW_INSTANCES ({MAX_EGW_INSTANCES})",
                self.instances.len()
            )));
        }
        for (idx, inst) in self.instances.iter().enumerate() {
            validate_instance(idx, inst)?;
        }

        if self.collision_brushes.len() > MAX_EGW_BRUSHES {
            return Err(EgwError::LimitExceeded(format!(
                "collision_brushes count {} exceeds MAX_EGW_BRUSHES ({MAX_EGW_BRUSHES})",
                self.collision_brushes.len()
            )));
        }
        let mut total_brushes = self.collision_brushes.len();
        for (idx, brush) in self.collision_brushes.iter().enumerate() {
            validate_brush(Indexed("collision_brushes", idx), brush)?;
        }

        if self.inline_models.len() > MAX_EGW_INLINE_MODELS {
            return Err(EgwError::LimitExceeded(format!(
                "inline_models count {} exceeds MAX_EGW_INLINE_MODELS ({MAX_EGW_INLINE_MODELS})",
                self.inline_models.len()
            )));
        }
        for (idx, model) in self.inline_models.iter().enumerate() {
            let inline = Indexed("inline_models", idx);
            validate_bounds3(inline, model.mins, model.maxs)?;
            total_brushes = total_brushes
                .checked_add(model.brushes.len())
                .ok_or_else(|| EgwError::LimitExceeded("total brush count overflow".to_owned()))?;
            if total_brushes > MAX_EGW_BRUSHES {
                return Err(EgwError::LimitExceeded(format!(
                    "total brush count {total_brushes} exceeds MAX_EGW_BRUSHES ({MAX_EGW_BRUSHES})"
                )));
            }
            for (b_idx, brush) in model.brushes.iter().enumerate() {
                validate_brush(SubIndexed(inline, "brushes", b_idx), brush)?;
            }
        }

        if self.portal_areas.len() > MAX_EGW_PORTAL_AREAS {
            return Err(EgwError::LimitExceeded(format!(
                "portal_areas count {} exceeds MAX_EGW_PORTAL_AREAS ({MAX_EGW_PORTAL_AREAS})",
                self.portal_areas.len()
            )));
        }
        for (idx, area) in self.portal_areas.iter().enumerate() {
            validate_portal_area(idx, area)?;
        }

        if self.bsp_prefabs.len() > MAX_EGW_PREFABS {
            return Err(EgwError::LimitExceeded(format!(
                "bsp_prefabs count {} exceeds MAX_EGW_PREFABS ({MAX_EGW_PREFABS})",
                self.bsp_prefabs.len()
            )));
        }
        for (idx, prefab) in self.bsp_prefabs.iter().enumerate() {
            let base = Indexed("bsp_prefabs", idx);
            validate_vfs_path(Field(base, "bsp_path"), &prefab.bsp_path)?;
            validate_vec3_bound(Field(base, "origin"), prefab.origin)?;
            validate_vec3_finite(Field(base, "angles_deg"), prefab.angles_deg)?;
        }

        if self.territories.len() > MAX_EGW_TERRITORIES {
            return Err(EgwError::LimitExceeded(format!(
                "territories count {} exceeds MAX_EGW_TERRITORIES ({MAX_EGW_TERRITORIES})",
                self.territories.len()
            )));
        }
        for (idx, territory) in self.territories.iter().enumerate() {
            if territory.id.trim().is_empty() || territory.name.trim().is_empty() {
                return Err(EgwError::Parse(format!(
                    "territories[{idx}] id and name must not be empty"
                )));
            }
            let label = Indexed("territories", idx);
            validate_bounds3(label, territory.mins, territory.maxs)?;
        }

        if self.territory_links.len() > MAX_EGW_TERRITORY_LINKS {
            return Err(EgwError::LimitExceeded(format!(
                "territory_links count {} exceeds limit ({MAX_EGW_TERRITORY_LINKS})",
                self.territory_links.len()
            )));
        }
        for (idx, (a, b)) in self.territory_links.iter().enumerate() {
            if a.trim().is_empty() || b.trim().is_empty() {
                return Err(EgwError::Parse(format!(
                    "territory_links[{idx}] endpoints must not be empty"
                )));
            }
        }

        if self.interior_lightmaps.len() > MAX_EGW_INTERIOR_LIGHTMAPS {
            return Err(EgwError::LimitExceeded(format!(
                "interior_lightmaps count {} exceeds limit ({MAX_EGW_INTERIOR_LIGHTMAPS})",
                self.interior_lightmaps.len()
            )));
        }
        for (idx, lm) in self.interior_lightmaps.iter().enumerate() {
            validate_vfs_path(Indexed("interior_lightmaps", idx), lm)?;
        }

        if self.materials.len() > MAX_EGW_MATERIALS {
            return Err(EgwError::LimitExceeded(format!(
                "materials count {} exceeds limit ({MAX_EGW_MATERIALS})",
                self.materials.len()
            )));
        }
        for (idx, mat) in self.materials.iter().enumerate() {
            validate_material(idx, mat)?;
        }

        if self.grass_layers.len() > MAX_EGW_GRASS_LAYERS {
            return Err(EgwError::LimitExceeded(format!(
                "grass_layers count {} exceeds limit ({MAX_EGW_GRASS_LAYERS})",
                self.grass_layers.len()
            )));
        }
        for (idx, layer) in self.grass_layers.iter().enumerate() {
            validate_grass_layer(idx, layer)?;
        }

        Ok(())
    }
}

fn resolve_egw_vfs_path(map_name: &str) -> String {
    let trimmed = map_name.trim().replace('\\', "/");
    let bytes = trimmed.as_bytes();
    let has_egw_ext = bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".egw");

    if trimmed.contains('/') {
        if has_egw_ext {
            trimmed
        } else {
            format!("{trimmed}.egw")
        }
    } else if has_egw_ext {
        format!("maps/{trimmed}")
    } else {
        format!("maps/{trimmed}.egw")
    }
}

/// Zero-allocation structured label formatting `"{name}[{idx}]"` on error paths only.
#[derive(Clone, Copy)]
struct Indexed(&'static str, usize);

impl fmt::Display for Indexed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}[{}]", self.0, self.1)
    }
}

/// Zero-allocation structured label formatting `"{parent}.{field}"` on error paths only.
#[derive(Clone, Copy)]
struct Field<L>(L, &'static str);

impl<L: fmt::Display> fmt::Display for Field<L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.0, self.1)
    }
}

/// Zero-allocation structured label formatting `"{parent}.{name}[{idx}]"` on error paths only.
#[derive(Clone, Copy)]
struct SubIndexed<L>(L, &'static str, usize);

impl<L: fmt::Display> fmt::Display for SubIndexed<L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}[{}]", self.0, self.1, self.2)
    }
}

fn is_valid_coord(v: f32) -> bool {
    v.is_finite() && (-EGW_HARD_COORD_BOUND..=EGW_HARD_COORD_BOUND).contains(&v)
}

fn validate_vec3_finite(label: impl fmt::Display, v: [f32; 3]) -> Result<(), EgwError> {
    if v.iter().all(|c| c.is_finite()) {
        Ok(())
    } else {
        Err(EgwError::OutOfBounds(format!(
            "{label} contains non-finite value: {v:?}"
        )))
    }
}

fn validate_vec3_bound(label: impl fmt::Display, v: [f32; 3]) -> Result<(), EgwError> {
    if v.iter().all(|&c| is_valid_coord(c)) {
        Ok(())
    } else {
        Err(EgwError::OutOfBounds(format!(
            "{label} {v:?} exceeds hard coordinate bound ±{EGW_HARD_COORD_BOUND}"
        )))
    }
}

fn validate_bounds3(
    label: impl fmt::Display + Copy,
    mins: [f32; 3],
    maxs: [f32; 3],
) -> Result<(), EgwError> {
    validate_vec3_bound(Field(label, "mins"), mins)?;
    validate_vec3_bound(Field(label, "maxs"), maxs)?;
    for axis in 0..3 {
        if mins[axis] > maxs[axis] {
            return Err(EgwError::OutOfBounds(format!(
                "{label} has inverted bounds on axis {axis}: {} > {}",
                mins[axis], maxs[axis]
            )));
        }
    }
    Ok(())
}

fn validate_bounds2(
    label: impl fmt::Display,
    mins: [f32; 2],
    maxs: [f32; 2],
) -> Result<(), EgwError> {
    for axis in 0..2 {
        if !is_valid_coord(mins[axis]) || !is_valid_coord(maxs[axis]) {
            return Err(EgwError::OutOfBounds(format!(
                "{label} 2D bounds exceed hard coordinate bound ±{EGW_HARD_COORD_BOUND}"
            )));
        }
        if mins[axis] > maxs[axis] {
            return Err(EgwError::OutOfBounds(format!(
                "{label} has inverted 2D bounds on axis {axis}: {} > {}",
                mins[axis], maxs[axis]
            )));
        }
    }
    Ok(())
}

fn validate_vfs_path(field: impl fmt::Display, path: &str) -> Result<(), EgwError> {
    normalize_vfs_path(path).map_err(|err| EgwError::Parse(format!("invalid {field}: {err}")))?;
    Ok(())
}

fn validate_sun(sun: &EgwSunLight) -> Result<(), EgwError> {
    validate_vec3_finite("sun.direction", sun.direction)?;
    validate_vec3_finite("sun.color", sun.color)?;
    validate_vec3_finite("sun.ambient", sun.ambient)?;
    if !sun.intensity.is_finite() || sun.intensity < 0.0 {
        return Err(EgwError::OutOfBounds(format!(
            "sun.intensity must be finite and non-negative, got {}",
            sun.intensity
        )));
    }
    if Vec3::from_array(sun.direction).length_squared() <= 1e-12 {
        return Err(EgwError::OutOfBounds(
            "sun.direction must be non-zero".to_owned(),
        ));
    }
    Ok(())
}

fn validate_probe_volume(pv: &EgwProbeVolume) -> Result<(), EgwError> {
    validate_bounds3("probe_volume", pv.mins, pv.maxs)?;
    let mut total_cells: usize = 1;
    for axis in 0..3 {
        let step = pv.cell_size[axis];
        if !step.is_finite() || step <= 0.0 {
            return Err(EgwError::OutOfBounds(format!(
                "probe_volume.cell_size[{axis}] must be finite and positive, got {step}"
            )));
        }
        let span = pv.maxs[axis] - pv.mins[axis];
        let count_f = (span / step).ceil().max(1.0);
        if !count_f.is_finite() || count_f > MAX_EGW_PROBE_CELLS as f32 {
            return Err(EgwError::LimitExceeded(format!(
                "probe_volume cell count exceeds MAX_EGW_PROBE_CELLS ({MAX_EGW_PROBE_CELLS})"
            )));
        }
        total_cells = total_cells.checked_mul(count_f as usize).ok_or_else(|| {
            EgwError::LimitExceeded(format!(
                "probe_volume cell count exceeds MAX_EGW_PROBE_CELLS ({MAX_EGW_PROBE_CELLS})"
            ))
        })?;
        if total_cells > MAX_EGW_PROBE_CELLS {
            return Err(EgwError::LimitExceeded(format!(
                "probe_volume cells {total_cells} exceed limit ({MAX_EGW_PROBE_CELLS})"
            )));
        }
    }
    if let Some(path) = &pv.probe_data_path {
        validate_vfs_path("probe_volume.probe_data_path", path)?;
    }
    Ok(())
}

fn validate_tile(idx: usize, tile: &EgwHeightfieldTile) -> Result<(), EgwError> {
    let base = Indexed("tiles", idx);
    if !tile.tile_size.is_finite() || tile.tile_size <= 0.0 {
        return Err(EgwError::OutOfBounds(format!(
            "tiles[{idx}].tile_size must be finite and positive, got {}",
            tile.tile_size
        )));
    }
    let max_x = tile.origin_xy[0] + tile.tile_size;
    let max_y = tile.origin_xy[1] + tile.tile_size;
    validate_bounds2(base, tile.origin_xy, [max_x, max_y])?;

    if tile.resolution > MAX_EGW_TILE_RESOLUTION {
        return Err(EgwError::LimitExceeded(format!(
            "tiles[{idx}].resolution {} exceeds limit ({MAX_EGW_TILE_RESOLUTION})",
            tile.resolution
        )));
    }
    if tile.resolution < 2 {
        return Err(EgwError::InvalidHeightfield(format!(
            "tiles[{idx}].resolution {} must be at least 2",
            tile.resolution
        )));
    }

    if !is_valid_coord(tile.min_z) || !is_valid_coord(tile.max_z) || tile.min_z > tile.max_z {
        return Err(EgwError::OutOfBounds(format!(
            "tiles[{idx}] elevation bounds [{}, {}] are invalid",
            tile.min_z, tile.max_z
        )));
    }

    validate_vfs_path(Field(base, "height_path"), &tile.height_path)?;
    if let Some(splat) = &tile.splat_path {
        validate_vfs_path(Field(base, "splat_path"), splat)?;
    }
    if tile.material_layers.len() > MAX_EGW_MATERIAL_LAYERS_PER_TILE {
        return Err(EgwError::LimitExceeded(format!(
            "tiles[{idx}].material_layers {} exceeds limit ({MAX_EGW_MATERIAL_LAYERS_PER_TILE})",
            tile.material_layers.len()
        )));
    }
    for (layer_idx, layer) in tile.material_layers.iter().enumerate() {
        if layer.trim().is_empty() {
            return Err(EgwError::Parse(format!(
                "tiles[{idx}].material_layers[{layer_idx}] must not be empty"
            )));
        }
    }
    if tile.layer_surface_flags.len() > MAX_EGW_MATERIAL_LAYERS_PER_TILE {
        return Err(EgwError::LimitExceeded(format!(
            "tiles[{idx}].layer_surface_flags {} exceeds limit ({MAX_EGW_MATERIAL_LAYERS_PER_TILE})",
            tile.layer_surface_flags.len()
        )));
    }
    Ok(())
}

fn validate_instance(idx: usize, inst: &EgwInstance) -> Result<(), EgwError> {
    let base = Indexed("instances", idx);
    validate_vfs_path(Field(base, "model_path"), &inst.model_path)?;
    validate_vec3_bound(Field(base, "origin"), inst.origin)?;
    validate_vec3_finite(Field(base, "angles_deg"), inst.angles_deg)?;
    if !inst.scale.is_finite() || inst.scale <= 0.0 {
        return Err(EgwError::OutOfBounds(format!(
            "instances[{idx}].scale must be finite and positive, got {}",
            inst.scale
        )));
    }
    if inst.lod_models.len() > MAX_EGW_LODS_PER_INSTANCE {
        return Err(EgwError::LimitExceeded(format!(
            "instances[{idx}].lod_models {} exceeds limit ({MAX_EGW_LODS_PER_INSTANCE})",
            inst.lod_models.len()
        )));
    }
    for (lod_idx, lod) in inst.lod_models.iter().enumerate() {
        if !lod.max_distance.is_finite() || lod.max_distance <= 0.0 {
            return Err(EgwError::OutOfBounds(format!(
                "instances[{idx}].lod_models[{lod_idx}].max_distance must be finite and positive"
            )));
        }
        let lod_path = Field(SubIndexed(base, "lod_models", lod_idx), "model_path");
        validate_vfs_path(lod_path, &lod.model_path)?;
    }
    Ok(())
}

fn validate_brush(
    label: impl fmt::Display + Copy,
    brush: &EgwCollisionBrush,
) -> Result<(), EgwError> {
    validate_bounds3(label, brush.mins, brush.maxs)?;
    if brush.planes.len() > MAX_EGW_PLANES_PER_BRUSH {
        return Err(EgwError::LimitExceeded(format!(
            "{label}.planes count {} exceeds MAX_EGW_PLANES_PER_BRUSH ({MAX_EGW_PLANES_PER_BRUSH})",
            brush.planes.len()
        )));
    }
    // A diagonal plane at (±EGW_HARD_COORD_BOUND, ±EGW_HARD_COORD_BOUND, ±EGW_HARD_COORD_BOUND)
    // has distance up to sqrt(3) * EGW_HARD_COORD_BOUND (< 2.0 * EGW_HARD_COORD_BOUND).
    let max_plane_dist = EGW_HARD_COORD_BOUND * 2.0;
    for (p_idx, plane) in brush.planes.iter().enumerate() {
        let normal_label = Field(SubIndexed(label, "planes", p_idx), "normal");
        validate_vec3_finite(normal_label, plane.normal)?;
        if Vec3::from_array(plane.normal).length_squared() <= 1e-12 {
            return Err(EgwError::OutOfBounds(format!(
                "{label}.planes[{p_idx}].normal must be non-zero"
            )));
        }
        if !plane.dist.is_finite() || !(-max_plane_dist..=max_plane_dist).contains(&plane.dist) {
            return Err(EgwError::OutOfBounds(format!(
                "{label}.planes[{p_idx}].dist {} is out of bounds",
                plane.dist
            )));
        }
    }
    Ok(())
}

fn validate_portal_area(idx: usize, area: &EgwPortalArea) -> Result<(), EgwError> {
    let max_area = MAX_EGW_PORTAL_AREAS as i32;
    if !(0..max_area).contains(&area.area_id) {
        return Err(EgwError::OutOfBounds(format!(
            "portal_areas[{idx}].area_id {} out of range 0..{max_area}",
            area.area_id
        )));
    }
    validate_bounds3(Indexed("portal_areas", idx), area.mins, area.maxs)?;
    if area.connected_areas.len() > MAX_EGW_PORTAL_AREAS {
        return Err(EgwError::LimitExceeded(format!(
            "portal_areas[{idx}].connected_areas exceeds limit ({MAX_EGW_PORTAL_AREAS})"
        )));
    }
    for &connected in &area.connected_areas {
        if !(0..max_area).contains(&connected) {
            return Err(EgwError::OutOfBounds(format!(
                "portal_areas[{idx}] connected area {connected} out of range 0..{max_area}"
            )));
        }
    }
    Ok(())
}

fn validate_material(idx: usize, mat: &EgwMaterialRef) -> Result<(), EgwError> {
    let base = Indexed("materials", idx);
    if mat.name.trim().is_empty() {
        return Err(EgwError::Parse(format!(
            "materials[{idx}].name must not be empty"
        )));
    }
    validate_vfs_path(Field(base, "fallback_path"), &mat.fallback_path)?;
    if let Some(p) = &mat.ktx2_path {
        validate_vfs_path(Field(base, "ktx2_path"), p)?;
    }
    if let Some(p) = &mat.normal_ktx2_path {
        validate_vfs_path(Field(base, "normal_ktx2_path"), p)?;
    }
    if let Some(p) = &mat.normal_fallback_path {
        validate_vfs_path(Field(base, "normal_fallback_path"), p)?;
    }
    if let Some(p) = &mat.orm_ktx2_path {
        validate_vfs_path(Field(base, "orm_ktx2_path"), p)?;
    }
    if let Some(p) = &mat.orm_fallback_path {
        validate_vfs_path(Field(base, "orm_fallback_path"), p)?;
    }
    if let Some(size) = mat.uv_world_size
        && !(MIN_EGW_MATERIAL_UV_WORLD_SIZE..=MAX_EGW_MATERIAL_UV_WORLD_SIZE).contains(&size)
    {
        return Err(EgwError::OutOfBounds(format!(
            "materials[{idx}].uv_world_size must be finite in \
             [{MIN_EGW_MATERIAL_UV_WORLD_SIZE}, {MAX_EGW_MATERIAL_UV_WORLD_SIZE}], got {size}"
        )));
    }
    Ok(())
}

fn validate_grass_layer(idx: usize, layer: &EgwGrassLayer) -> Result<(), EgwError> {
    if layer.name.trim().is_empty() {
        return Err(EgwError::Parse(format!(
            "grass_layers[{idx}].name must not be empty"
        )));
    }
    let base = Indexed("grass_layers", idx);
    validate_vfs_path(Field(base, "texture_path"), &layer.texture_path)?;
    if !layer.density.is_finite() || !(0.0..=64.0).contains(&layer.density) {
        return Err(EgwError::OutOfBounds(format!(
            "grass_layers[{idx}].density must be finite in [0, 64], got {}",
            layer.density
        )));
    }
    if !layer.min_z.is_finite() || !layer.max_z.is_finite() || layer.min_z > layer.max_z {
        return Err(EgwError::OutOfBounds(format!(
            "grass_layers[{idx}] elevation bounds [{}, {}] are invalid",
            layer.min_z, layer.max_z
        )));
    }
    if !layer.min_normal_z.is_finite()
        || !layer.max_normal_z.is_finite()
        || layer.min_normal_z > layer.max_normal_z
        || layer.min_normal_z < -1.0
        || layer.max_normal_z > 1.0
    {
        return Err(EgwError::OutOfBounds(format!(
            "grass_layers[{idx}] normal_z bounds [{}, {}] are invalid",
            layer.min_normal_z, layer.max_normal_z
        )));
    }
    for (label, range) in [
        ("width_range", layer.width_range),
        ("height_range", layer.height_range),
    ] {
        if !range[0].is_finite() || !range[1].is_finite() || range[0] <= 0.0 || range[0] > range[1]
        {
            return Err(EgwError::OutOfBounds(format!(
                "grass_layers[{idx}].{label} {range:?} is invalid"
            )));
        }
    }
    if !layer.patch_scale.is_finite() || layer.patch_scale <= 0.0 {
        return Err(EgwError::OutOfBounds(format!(
            "grass_layers[{idx}].patch_scale must be finite and positive"
        )));
    }
    if !layer.max_distance.is_finite() || layer.max_distance <= 0.0 {
        return Err(EgwError::OutOfBounds(format!(
            "grass_layers[{idx}].max_distance must be finite and positive"
        )));
    }
    if !layer.wind_strength.is_finite() || layer.wind_strength < 0.0 {
        return Err(EgwError::OutOfBounds(format!(
            "grass_layers[{idx}].wind_strength must be finite and non-negative"
        )));
    }
    if !layer.edge_bias.is_finite()
        || !layer.moisture_bias.is_finite()
        || !layer.patch_threshold.is_finite()
    {
        return Err(EgwError::OutOfBounds(format!(
            "grass_layers[{idx}] contains invalid biases"
        )));
    }
    if layer.material_weights.len() > MAX_EGW_GRASS_MATERIAL_WEIGHTS {
        return Err(EgwError::LimitExceeded(format!(
            "grass_layers[{idx}].material_weights count {} exceeds limit \
             ({MAX_EGW_GRASS_MATERIAL_WEIGHTS})",
            layer.material_weights.len()
        )));
    }
    for (name, weight) in &layer.material_weights {
        if name.trim().is_empty() || !weight.is_finite() || *weight < 0.0 {
            return Err(EgwError::OutOfBounds(format!(
                "grass_layers[{idx}].material_weights[{name:?}] = {weight} is invalid \
                 (needs a material name and a finite weight >= 0)"
            )));
        }
    }
    if !(1..=MAX_EGW_GRASS_CARDS).contains(&layer.cards) {
        return Err(EgwError::OutOfBounds(format!(
            "grass_layers[{idx}].cards must be in 1..={MAX_EGW_GRASS_CARDS}, got {}",
            layer.cards
        )));
    }
    for (label, value, lo, hi) in [
        (
            "alpha_cutoff",
            layer.alpha_cutoff,
            MIN_EGW_GRASS_ALPHA_CUTOFF,
            0.95,
        ),
        ("roughness", layer.roughness, 0.0, 1.0),
        ("base_shade", layer.base_shade, 0.0, 1.0),
        ("fade_start", layer.fade_start, 0.0, 0.99),
    ] {
        if !value.is_finite() || !(lo..=hi).contains(&value) {
            return Err(EgwError::OutOfBounds(format!(
                "grass_layers[{idx}].{label} must be in [{lo}, {hi}], got {value}"
            )));
        }
    }
    validate_vec3_finite(Field(base, "tint_base"), layer.tint_base)?;
    validate_vec3_finite(Field(base, "tint_tip"), layer.tint_tip)?;
    Ok(())
}

impl crate::BspMap {
    /// Geometry-free IBSP stand-in for an ETGold World so BSP-keyed client systems (cgame map
    /// entities, spawn lookup, loading-state gates) run unchanged on `.egw` maps (#58).
    ///
    /// Carries the manifest's entity string and the clip-model bounds of `EgwCollisionWorld`
    /// (`*0` = world bounds, `*1..` = inline brush models); faces, brushes, PVS and lightgrid stay
    /// empty — collision comes from the EGW world and rendering from the terrain/prop meshes.
    #[must_use]
    pub fn from_egw_manifest(manifest: &EgwManifest) -> Self {
        use crate::types::{
            BSP_MAGIC, BSP_VERSION, BspModel, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
        };
        let mut entities = crate::parse_entities(&manifest.entity_string).unwrap_or_else(|err| {
            tracing::warn!(map = %manifest.name, %err, "malformed .egw entity string");
            Vec::new()
        });
        if let Some(cm) = &manifest.command_map {
            // W:ET worldspawn `mapcoordsmins` is top-left (min X, max Y) and `mapcoordsmaxs` is
            // bottom-right (max X, min Y) so North (+Y) maps to the top of the command map.
            let mins_str = format!("{} {}", cm.world_mins_xy[0], cm.world_maxs_xy[1]);
            let maxs_str = format!("{} {}", cm.world_maxs_xy[0], cm.world_mins_xy[1]);
            if let Some(ws) = entities
                .iter_mut()
                .find(|e| e.classname() == Some("worldspawn"))
            {
                if !ws
                    .properties
                    .keys()
                    .any(|k| k.eq_ignore_ascii_case("mapcoordsmins"))
                {
                    ws.properties.insert("mapcoordsmins".to_owned(), mins_str);
                }
                if !ws
                    .properties
                    .keys()
                    .any(|k| k.eq_ignore_ascii_case("mapcoordsmaxs"))
                {
                    ws.properties.insert("mapcoordsmaxs".to_owned(), maxs_str);
                }
            } else {
                let mut properties = std::collections::HashMap::new();
                properties.insert("classname".to_owned(), "worldspawn".to_owned());
                properties.insert("mapcoordsmins".to_owned(), mins_str);
                properties.insert("mapcoordsmaxs".to_owned(), maxs_str);
                entities.insert(0, crate::BspEntity { properties });
            }
        }
        let model = |mins: [f32; 3], maxs: [f32; 3]| {
            let (lo, hi) = (Vec3::from_array(mins), Vec3::from_array(maxs));
            BspModel {
                mins: lo.min(hi),
                maxs: lo.max(hi),
                first_face: 0,
                num_faces: 0,
                first_brush: 0,
                num_brushes: 0,
            }
        };
        let mut models = Vec::with_capacity(1 + manifest.inline_models.len());
        models.push(model(manifest.world_mins, manifest.world_maxs));
        models.extend(manifest.inline_models.iter().map(|m| model(m.mins, m.maxs)));
        Self {
            header: crate::types::BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities,
            shaders: Vec::new(),
            planes: Vec::new(),
            nodes: Vec::new(),
            leaves: Vec::new(),
            leaf_faces: Vec::new(),
            leaf_brushes: Vec::new(),
            models,
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid::empty(),
            vis_data: BspVisData::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bsp_stand_in_carries_entities_and_world_and_inline_model_bounds() {
        let mut manifest = sample_manifest();
        manifest.entity_string = "{\n\"classname\" \"worldspawn\"\n}\n{\n\"classname\" \"vehicle_spawn\"\n\"origin\" \"1 2 3\"\n}\n".to_owned();
        manifest.inline_models = vec![EgwInlineModel {
            mins: [64.0, 0.0, 0.0],
            maxs: [0.0, 32.0, 16.0],
            brushes: Vec::new(),
        }];
        let bsp = crate::BspMap::from_egw_manifest(&manifest);
        assert_eq!(bsp.entities.len(), 2);
        assert_eq!(bsp.models.len(), 2);
        assert_eq!(bsp.models[0].mins, Vec3::from_array(manifest.world_mins));
        assert_eq!(bsp.models[0].maxs, Vec3::from_array(manifest.world_maxs));
        // Inverted authored bounds are normalised like `EgwCollisionWorld` does.
        assert_eq!(bsp.models[1].mins, Vec3::new(0.0, 0.0, 0.0));
        assert_eq!(bsp.models[1].maxs, Vec3::new(64.0, 32.0, 16.0));
        assert!(bsp.faces.is_empty() && bsp.brushes.is_empty() && bsp.leaves.is_empty());
    }

    #[test]
    fn bsp_stand_in_populates_worldspawn_mapcoords_from_command_map() {
        // Case 1: worldspawn without mapcoords gets populated from manifest.command_map.
        let manifest = sample_manifest();
        let bsp = crate::BspMap::from_egw_manifest(&manifest);
        let ws = bsp.worldspawn().expect("worldspawn present");
        assert_eq!(ws.get("mapcoordsmins"), Some("-16384 16384"));
        assert_eq!(ws.get("mapcoordsmaxs"), Some("16384 -16384"));

        // Case 2: empty entity_string synthesizes a worldspawn entity carrying mapcoords.
        let mut empty_ent_manifest = sample_manifest();
        empty_ent_manifest.entity_string.clear();
        let bsp_empty = crate::BspMap::from_egw_manifest(&empty_ent_manifest);
        let ws_empty = bsp_empty.worldspawn().expect("synthesized worldspawn");
        assert_eq!(ws_empty.get("mapcoordsmins"), Some("-16384 16384"));
        assert_eq!(ws_empty.get("mapcoordsmaxs"), Some("16384 -16384"));

        // Case 3: explicit mapcoords already authored in entity_string are preserved.
        let mut custom = sample_manifest();
        custom.entity_string = concat!(
            "{\n\"classname\" \"worldspawn\"\n",
            "\"mapcoordsmins\" \"-100 100\"\n",
            "\"mapcoordsmaxs\" \"100 -100\"\n}\n",
        )
        .to_owned();
        let bsp_custom = crate::BspMap::from_egw_manifest(&custom);
        let ws_custom = bsp_custom.worldspawn().expect("custom worldspawn");
        assert_eq!(ws_custom.get("mapcoordsmins"), Some("-100 100"));
        assert_eq!(ws_custom.get("mapcoordsmaxs"), Some("100 -100"));
    }

    fn sample_manifest() -> EgwManifest {
        EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "test_valley".to_owned(),
            world_mins: [-16_384.0, -16_384.0, -512.0],
            world_maxs: [16_384.0, 16_384.0, 4_096.0],
            navmesh_path: Some("maps/test_valley.nav".to_owned()),
            grass_mask_path: Some("maps/test_valley/grass_mask.tga".to_owned()),
            entity_string: "{\n\"classname\" \"worldspawn\"\n}\n".to_owned(),
            territory_links: vec![("hq_allies".to_owned(), "bridge".to_owned())],
            interior_lightmaps: vec!["maps/test_valley/lm_0000.tga".to_owned()],
            sun: EgwSunLight::default(),
            probe_volume: Some(EgwProbeVolume {
                mins: [-1024.0, -1024.0, 0.0],
                maxs: [1024.0, 1024.0, 512.0],
                cell_size: [256.0, 256.0, 128.0],
                probe_data_path: Some("maps/test_valley/probes.bin".to_owned()),
            }),
            command_map: Some(EgwCommandMap {
                image_path: "levelshots/test_valley_cc.tga".to_owned(),
                world_mins_xy: [-16_384.0, -16_384.0],
                world_maxs_xy: [16_384.0, 16_384.0],
            }),
            tiles: vec![EgwHeightfieldTile {
                origin_xy: [-4096.0, -4096.0],
                tile_size: 8192.0,
                resolution: 65,
                min_z: -128.0,
                max_z: 1024.0,
                height_path: "maps/test_valley/tile_0_0.ehf".to_owned(),
                splat_path: Some("maps/test_valley/tile_0_0_splat.png".to_owned()),
                surface_flags: 0x0010_0000,
                material_layers: vec!["grass".to_owned(), "rock".to_owned()],
                layer_surface_flags: vec![0x0008_0000, 0x0100_0000],
            }],
            instances: vec![EgwInstance {
                model_path: "models/mapobjects/barn.glb".to_owned(),
                origin: [128.0, -256.0, 64.0],
                angles_deg: [0.0, 90.0, 0.0],
                scale: 1.0,
                hlod_cluster: Some(3),
                gameplay_occluder: true,
                portal_area: 0,
                lod_models: vec![EgwLodEntry {
                    max_distance: 2048.0,
                    model_path: "models/mapobjects/barn_lod1.glb".to_owned(),
                }],
            }],
            collision_brushes: vec![EgwCollisionBrush {
                mins: [0.0, 0.0, 0.0],
                maxs: [64.0, 64.0, 128.0],
                contents: 1,
                planes: vec![
                    EgwBrushPlane {
                        normal: [1.0, 0.0, 0.0],
                        dist: 64.0,
                        surface_flags: 0,
                    },
                    EgwBrushPlane {
                        normal: [-1.0, 0.0, 0.0],
                        dist: 0.0,
                        surface_flags: 0,
                    },
                ],
            }],
            inline_models: vec![EgwInlineModel {
                mins: [-32.0, -8.0, 0.0],
                maxs: [32.0, 8.0, 96.0],
                brushes: vec![EgwCollisionBrush {
                    mins: [-32.0, -8.0, 0.0],
                    maxs: [32.0, 8.0, 96.0],
                    contents: 1,
                    planes: vec![EgwBrushPlane {
                        normal: [0.0, 0.0, 1.0],
                        dist: 96.0,
                        surface_flags: 0,
                    }],
                }],
            }],
            portal_areas: vec![
                EgwPortalArea {
                    area_id: 0,
                    mins: [-512.0, -512.0, 0.0],
                    maxs: [0.0, 512.0, 256.0],
                    connected_areas: vec![1],
                },
                EgwPortalArea {
                    area_id: 1,
                    mins: [0.0, -512.0, 0.0],
                    maxs: [512.0, 512.0, 256.0],
                    connected_areas: vec![0],
                },
            ],
            bsp_prefabs: vec![EgwBspPrefab {
                bsp_path: "maps/prefabs/bunker.bsp".to_owned(),
                origin: [512.0, 256.0, 0.0],
                angles_deg: [0.0, 180.0, 0.0],
                portal_area: 1,
            }],
            territories: vec![
                EgwTerritoryRegion {
                    id: "hq_allies".to_owned(),
                    name: "Allied HQ".to_owned(),
                    mins: [-4000.0, -1000.0, -100.0],
                    maxs: [-2000.0, 1000.0, 500.0],
                    is_hq_team: Some("allies".to_owned()),
                },
                EgwTerritoryRegion {
                    id: "bridge".to_owned(),
                    name: "Stone Bridge".to_owned(),
                    mins: [-500.0, -500.0, -100.0],
                    maxs: [500.0, 500.0, 500.0],
                    is_hq_team: None,
                },
            ],
            materials: vec![EgwMaterialRef {
                name: "grass".to_owned(),
                ktx2_path: Some("textures/terrain/grass.ktx2".to_owned()),
                fallback_path: "textures/terrain/grass.tga".to_owned(),
                normal_ktx2_path: Some("textures/terrain/grass_n.ktx2".to_owned()),
                normal_fallback_path: Some("textures/terrain/grass_n.png".to_owned()),
                orm_ktx2_path: Some("textures/terrain/grass_orm.ktx2".to_owned()),
                orm_fallback_path: Some("textures/terrain/grass_orm.png".to_owned()),
                surface_flags: 0x0008_0000,
                uv_world_size: None,
            }],
            grass_layers: vec![EgwGrassLayer {
                min_z: -128.0,
                max_z: 1024.0,
                edge_bias: 0.25,
                seed: 42,
                cards: 2,
                material_weights: BTreeMap::from([("grass".to_owned(), 1.0)]),
                ..EgwGrassLayer::with_defaults("meadow", "models/foliage/grassfoliage1")
            }],
        }
    }

    #[test]
    fn grass_weights_resolve_by_material_name_not_channel_order() {
        let manifest = sample_manifest();
        let mut tile = manifest.tiles[0].clone();
        let layer = &manifest.grass_layers[0];
        // `grass` is channel R here, then moved to channel B: affinity follows the name.
        assert_eq!(
            manifest.grass_channel_weights(layer, &tile),
            [1.0, 0.0, 0.0, 0.0]
        );
        tile.material_layers = vec!["snow".to_owned(), "rock".to_owned(), "grass".to_owned()];
        assert_eq!(
            manifest.grass_channel_weights(layer, &tile),
            [0.0, 0.0, 1.0, 0.0]
        );
        assert_eq!(manifest.tile_splat_channel_count(&tile), 3);

        // Empty weights grow on every channel the terrain actually blends.
        let anywhere = EgwGrassLayer::with_defaults("anywhere", "models/foliage/grassfoliage1");
        assert_eq!(
            manifest.grass_channel_weights(&anywhere, &tile),
            [1.0, 1.0, 1.0, 0.0]
        );

        // Tiles without `material_layers` bind channels to the manifest `materials` order.
        tile.material_layers.clear();
        assert_eq!(manifest.tile_splat_channel_materials(&tile), vec!["grass"]);
        assert_eq!(
            manifest.grass_channel_weights(layer, &tile),
            [1.0, 0.0, 0.0, 0.0]
        );
    }

    #[test]
    fn rejects_invalid_grass_layer_look_and_weights() {
        let mut bad_cards = sample_manifest();
        bad_cards.grass_layers[0].cards = 0;
        assert!(bad_cards.validate().is_err());

        let mut bad_cutoff = sample_manifest();
        bad_cutoff.grass_layers[0].alpha_cutoff = 0.01;
        assert!(bad_cutoff.validate().is_err());

        let mut bad_weight = sample_manifest();
        bad_weight.grass_layers[0]
            .material_weights
            .insert("rock".to_owned(), -1.0);
        assert!(bad_weight.validate().is_err());
    }

    #[test]
    fn round_trip_parse_and_serialize_manifest() {
        let original = sample_manifest();
        assert!(!original.exceeds_recommended_bounds());

        let toml_text = original
            .to_manifest_string()
            .expect("manifest must serialize to TOML");
        let reparsed = EgwManifest::parse(&toml_text).expect("serialized TOML must parse");
        assert_eq!(reparsed, original);
    }

    #[test]
    fn rejects_hard_coord_bound_and_flags_recommended_bounds() {
        let mut recommended = sample_manifest();
        recommended.world_maxs = [50_000.0, 16_384.0, 4_096.0];
        assert!(recommended.exceeds_recommended_bounds());
        let text = recommended
            .to_manifest_string()
            .expect("within hard bound must serialize");
        assert!(EgwManifest::parse(&text).is_ok());

        let mut oob = sample_manifest();
        oob.world_maxs = [EGW_HARD_COORD_BOUND + 1.0, 1000.0, 1000.0];
        let oob_text = oob.to_manifest_string().expect("serialize oob");
        assert!(matches!(
            EgwManifest::parse(&oob_text),
            Err(EgwError::OutOfBounds(_))
        ));

        let mut neg_oob = sample_manifest();
        neg_oob.world_mins = [-EGW_HARD_COORD_BOUND - 0.5, -1000.0, -100.0];
        let neg_text = neg_oob.to_manifest_string().expect("serialize neg oob");
        assert!(matches!(
            EgwManifest::parse(&neg_text),
            Err(EgwError::OutOfBounds(_))
        ));
    }

    #[test]
    fn rejects_version_size_and_cap_violations() {
        // Oversized manifest
        let huge = "a".repeat(MAX_EGW_MANIFEST_BYTES + 1);
        assert!(matches!(EgwManifest::parse(&huge), Err(EgwError::TooLarge)));

        // Wrong version
        let mut bad_ver = sample_manifest();
        bad_ver.version = 2;
        let bad_ver_text = bad_ver.to_manifest_string().expect("serialize");
        assert!(matches!(
            EgwManifest::parse(&bad_ver_text),
            Err(EgwError::UnsupportedVersion)
        ));

        // Tile resolution cap
        let mut bad_res = sample_manifest();
        bad_res.tiles[0].resolution = MAX_EGW_TILE_RESOLUTION + 1;
        let bad_res_text = bad_res.to_manifest_string().expect("serialize");
        assert!(matches!(
            EgwManifest::parse(&bad_res_text),
            Err(EgwError::LimitExceeded(_))
        ));

        // LODs per instance cap
        let mut bad_lods = sample_manifest();
        bad_lods.instances[0].lod_models = (0..=MAX_EGW_LODS_PER_INSTANCE)
            .map(|i| EgwLodEntry {
                max_distance: 100.0 * (i as f32 + 1.0),
                model_path: format!("models/lod_{i}.glb"),
            })
            .collect();
        let bad_lods_text = bad_lods.to_manifest_string().expect("serialize");
        assert!(matches!(
            EgwManifest::parse(&bad_lods_text),
            Err(EgwError::LimitExceeded(_))
        ));

        // Planes per brush cap
        let mut bad_planes = sample_manifest();
        bad_planes.collision_brushes[0].planes = (0..=MAX_EGW_PLANES_PER_BRUSH)
            .map(|_| EgwBrushPlane {
                normal: [0.0, 0.0, 1.0],
                dist: 1.0,
                surface_flags: 0,
            })
            .collect();
        let bad_planes_text = bad_planes.to_manifest_string().expect("serialize");
        assert!(matches!(
            EgwManifest::parse(&bad_planes_text),
            Err(EgwError::LimitExceeded(_))
        ));

        // Probe volume cell cap
        let mut bad_probes = sample_manifest();
        bad_probes.probe_volume = Some(EgwProbeVolume {
            mins: [0.0, 0.0, 0.0],
            maxs: [4096.0, 4096.0, 4096.0],
            cell_size: [16.0, 16.0, 16.0],
            probe_data_path: None,
        });
        let bad_probes_text = bad_probes.to_manifest_string().expect("serialize");
        assert!(matches!(
            EgwManifest::parse(&bad_probes_text),
            Err(EgwError::LimitExceeded(_))
        ));

        // Unsafe traversal path rejected
        let mut bad_path = sample_manifest();
        bad_path.tiles[0].height_path = "../secrets/tile.ehf".to_owned();
        let bad_path_text = bad_path.to_manifest_string().expect("serialize");
        assert!(matches!(
            EgwManifest::parse(&bad_path_text),
            Err(EgwError::Parse(_))
        ));
    }

    #[test]
    fn ehf1_encode_decode_bilinear_sampling_and_corrupt_rejection() {
        // 3x3 heightfield sloping uniformly upward along +X from z=0 to z=256 over tile_size=512
        // (slope dh/dx = 0.5, dh/dy = 0.0).
        let samples = vec![
            0_u16,
            u16::MAX / 2,
            u16::MAX,
            0,
            u16::MAX / 2,
            u16::MAX,
            0,
            u16::MAX / 2,
            u16::MAX,
        ];
        let tile = EgwHeightfieldTileData {
            width: 3,
            height: 3,
            min_z: 0.0,
            max_z: 256.0,
            samples,
        };

        let encoded = tile.encode_ehf();
        assert_eq!(&encoded[0..4], &EHF_MAGIC);
        assert_eq!(encoded.len(), 20 + 9 * 2);

        let decoded = EgwHeightfieldTileData::decode_ehf(&encoded).expect("valid EHF1 must decode");
        assert_eq!(decoded, tile);

        // Bilinear height checks
        assert!((decoded.sample_height_at_uv(0.0, 0.5) - 0.0).abs() < 1e-2);
        assert!((decoded.sample_height_at_uv(0.25, 0.5) - 64.0).abs() < 1e-2);
        assert!((decoded.sample_height_at_uv(0.5, 0.5) - 128.0).abs() < 1e-2);
        assert!((decoded.sample_height_at_uv(1.0, 0.5) - 256.0).abs() < 1e-2);

        // Surface normal on slope z = 0.5 * x should be (-0.5, 0.0, 1.0).normalize()
        let expected_n = Vec3::new(-0.5, 0.0, 1.0).normalize();
        let sampled_n = decoded.sample_normal_at_uv(0.5, 0.5, 512.0);
        assert!(
            (sampled_n - expected_n).length() < 1e-3,
            "expected normal {expected_n:?}, got {sampled_n:?}"
        );
        assert!(sampled_n.z > 0.0);

        // Reject truncated header
        assert!(matches!(
            EgwHeightfieldTileData::decode_ehf(&encoded[..10]),
            Err(EgwError::InvalidHeightfield(_))
        ));

        // Reject truncated payload
        assert!(matches!(
            EgwHeightfieldTileData::decode_ehf(&encoded[..encoded.len() - 2]),
            Err(EgwError::InvalidHeightfield(_))
        ));

        // Reject bad magic
        let mut bad_magic = encoded.clone();
        bad_magic[0..4].copy_from_slice(b"NOPE");
        assert!(matches!(
            EgwHeightfieldTileData::decode_ehf(&bad_magic),
            Err(EgwError::InvalidHeightfield(_))
        ));

        // Reject excessive resolution (OOM defense)
        let mut huge_res = encoded.clone();
        huge_res[4..8].copy_from_slice(&(MAX_EGW_TILE_RESOLUTION + 1).to_le_bytes());
        assert!(matches!(
            EgwHeightfieldTileData::decode_ehf(&huge_res),
            Err(EgwError::InvalidHeightfield(_))
        ));

        // Reject inverted min_z > max_z
        let mut bad_z = encoded;
        bad_z[12..16].copy_from_slice(&500.0_f32.to_le_bytes());
        bad_z[16..20].copy_from_slice(&100.0_f32.to_le_bytes());
        assert!(matches!(
            EgwHeightfieldTileData::decode_ehf(&bad_z),
            Err(EgwError::InvalidHeightfield(_))
        ));
    }

    #[test]
    fn surface_table_round_trips_and_rejects_bad_faces() {
        let face = EgwBrushFace {
            brush: 0,
            plane: 4,
            shader: "textures/town_wall/town_c38a".to_owned(),
            s: [2.0, 0.0, 0.0, 16.0],
            t: [0.0, -2.0, 0.0, 0.0],
        };
        let table = EgwSurfaceTable {
            version: EGW_SURFACE_FORMAT_VERSION,
            faces: vec![face.clone()],
        };
        let text = table.to_toml_string().expect("serialize");
        assert_eq!(EgwSurfaceTable::parse(&text).expect("parse"), table);
        assert_eq!(
            EgwSurfaceTable::vfs_path("iron_valley"),
            "maps/iron_valley.egwsurf"
        );
        assert_eq!(
            EgwSurfaceTable::vfs_path("maps/iron_valley.egw"),
            "maps/iron_valley.egwsurf"
        );

        let mut bad = table.clone();
        bad.faces[0].shader = "x".repeat(MAX_EGW_SHADER_NAME_LEN + 1);
        assert!(bad.validate().is_err());
        bad.faces[0].shader = "/abs/path".to_owned();
        assert!(bad.validate().is_err());
        bad.faces[0] = EgwBrushFace {
            s: [f32::NAN, 0.0, 0.0, 0.0],
            ..face
        };
        assert!(bad.validate().is_err());
        bad.version = 99;
        assert!(matches!(bad.validate(), Err(EgwError::UnsupportedVersion)));
        assert!(matches!(
            EgwSurfaceTable::parse(&" ".repeat(MAX_EGW_SURFACE_BYTES + 1)),
            Err(EgwError::TooLarge)
        ));
    }

    #[test]
    fn parses_legacy_manifest_without_layer_surface_flags_or_orm_paths() {
        let legacy_toml = r#"
version = 1
name = "legacy_valley"
world_mins = [-4096.0, -4096.0, -128.0]
world_maxs = [4096.0, 4096.0, 1024.0]

[[tiles]]
origin_xy = [-4096.0, -4096.0]
tile_size = 8192.0
resolution = 17
min_z = -64.0
max_z = 512.0
height_path = "maps/legacy_valley/tile_0.ehf"
splat_path = "maps/legacy_valley/tile_0_splat.png"
surface_flags = 524288
material_layers = ["grass", "rock"]

[[materials]]
name = "grass"
fallback_path = "textures/terrain/grass.tga"
"#;
        let parsed = EgwManifest::parse(legacy_toml).expect("legacy manifest must still parse");
        assert!(parsed.tiles[0].layer_surface_flags.is_empty());
        assert_eq!(parsed.materials[0].surface_flags, 0);
        assert!(parsed.materials[0].orm_ktx2_path.is_none());
        assert!(parsed.materials[0].orm_fallback_path.is_none());
        let resolved = parsed.resolve_tile_layer_surface_flags(&parsed.tiles[0]);
        assert!(resolved.is_empty());
    }

    #[test]
    fn validates_layer_surface_flags_and_material_orm_paths() {
        let mut too_many = sample_manifest();
        too_many.tiles[0].layer_surface_flags = vec![0; MAX_EGW_MATERIAL_LAYERS_PER_TILE + 1];
        let err = too_many.validate();
        assert!(matches!(err, Err(EgwError::LimitExceeded(_))));

        let mut bad_orm_ktx2 = sample_manifest();
        bad_orm_ktx2.materials[0].orm_ktx2_path = Some("../escape_orm.ktx2".to_owned());
        let err = bad_orm_ktx2.validate();
        assert!(matches!(err, Err(EgwError::Parse(_))));

        let mut bad_orm_fallback = sample_manifest();
        bad_orm_fallback.materials[0].orm_fallback_path = Some("/abs/orm.png".to_owned());
        let err = bad_orm_fallback.validate();
        assert!(matches!(err, Err(EgwError::Parse(_))));
    }

    #[test]
    fn validates_material_uv_world_size_range_and_keeps_old_manifests_loading() {
        let mut sized = sample_manifest();
        sized.materials[0].uv_world_size = Some(256.0);
        assert!(sized.validate().is_ok());
        for bad in [0.0, 31.0, 4097.0, f32::NAN, f32::INFINITY, -256.0] {
            let mut m = sample_manifest();
            m.materials[0].uv_world_size = Some(bad);
            assert!(
                matches!(m.validate(), Err(EgwError::OutOfBounds(_))),
                "{bad}"
            );
        }

        let toml = "name = \"grass\"\nfallback_path = \"textures/terrain/grass.tga\"\n";
        let legacy: EgwMaterialRef = toml::from_str(toml).expect("legacy material parses");
        assert_eq!(legacy.uv_world_size, None);
        let sized: EgwMaterialRef =
            toml::from_str(&format!("{toml}uv_world_size = 224.0\n")).expect("sized parses");
        assert_eq!(sized.uv_world_size, Some(224.0));
    }

    #[test]
    fn resolves_tile_layer_surface_flags_with_explicit_material_and_fallback_precedence() {
        const GRASS: u32 = 0x0008_0000;
        const GRAVEL: u32 = 0x0010_0000;
        const SNOW: u32 = 0x0040_0000;

        let mut manifest = sample_manifest();
        manifest.materials = vec![
            EgwMaterialRef {
                name: "grass".to_owned(),
                ktx2_path: None,
                fallback_path: "textures/terrain/grass.tga".to_owned(),
                normal_ktx2_path: None,
                normal_fallback_path: None,
                orm_ktx2_path: None,
                orm_fallback_path: None,
                surface_flags: GRASS,
                uv_world_size: None,
            },
            EgwMaterialRef {
                name: "rock".to_owned(),
                ktx2_path: None,
                fallback_path: "textures/terrain/rock.tga".to_owned(),
                normal_ktx2_path: None,
                normal_fallback_path: None,
                orm_ktx2_path: None,
                orm_fallback_path: None,
                surface_flags: 0,
                uv_world_size: None,
            },
            EgwMaterialRef {
                name: "snow".to_owned(),
                ktx2_path: None,
                fallback_path: "textures/terrain/snow.tga".to_owned(),
                normal_ktx2_path: None,
                normal_fallback_path: None,
                orm_ktx2_path: None,
                orm_fallback_path: None,
                surface_flags: SNOW,
                uv_world_size: None,
            },
        ];
        manifest.tiles[0].material_layers =
            vec!["grass".to_owned(), "rock".to_owned(), "snow".to_owned()];

        // 1. Inherit material surface flags when tile.layer_surface_flags is empty (preserving `0`
        //    for rock so it stays FOOTSTEP_NORMAL).
        manifest.tiles[0].layer_surface_flags.clear();
        assert_eq!(
            manifest.resolve_tile_layer_surface_flags(&manifest.tiles[0]),
            vec![GRASS, 0, SNOW]
        );

        // 2. Explicit tile.layer_surface_flags overrides matching indices (including explicit `0`),
        //    while remaining channels inherit from materials.
        manifest.tiles[0].layer_surface_flags = vec![GRAVEL, 0];
        assert_eq!(
            manifest.resolve_tile_layer_surface_flags(&manifest.tiles[0]),
            vec![GRAVEL, 0, SNOW]
        );

        // 3. When neither tile nor materials declare per-layer flags, returns empty so callers fall
        //    back to `tile.surface_flags`.
        manifest.tiles[0].layer_surface_flags.clear();
        for mat in &mut manifest.materials {
            mat.surface_flags = 0;
        }
        let resolved = manifest.resolve_tile_layer_surface_flags(&manifest.tiles[0]);
        assert!(resolved.is_empty());
    }

    #[test]
    fn skybox_3d_companion_round_trips_and_rejects_invalid_configs() {
        let sky = EgwSkybox3d {
            version: EGW_SKYBOX_3D_FORMAT_VERSION,
            model: "models/iron_valley/vista_mountains.glb".to_owned(),
            scale: 0.0625,
            world_origin: [0.0, 0.0, 0.0],
            portal_origin: [128.0, -64.0, 32.0],
            rotation_deg: [0.0, 90.0, 0.0],
            clip_near: Some(1.0),
            clip_far: Some(16_384.0),
            fog: Some(EgwSkybox3dFog {
                color: [0.55, 0.62, 0.70],
                near: 400.0,
                far: 4_800.0,
            }),
        };
        let toml_text = sky.to_toml_string().expect("serialize .egwsky");
        let parsed = EgwSkybox3d::parse(&toml_text).expect("parse .egwsky");
        assert_eq!(parsed, sky);
        assert_eq!(
            EgwSkybox3d::vfs_path("iron_valley"),
            "maps/iron_valley.egwsky"
        );
        assert_eq!(
            EgwSkybox3d::vfs_path("maps/iron_valley.egw"),
            "maps/iron_valley.egwsky"
        );

        let mut bad = sky.clone();
        bad.scale = 1.5;
        assert!(matches!(bad.validate(), Err(EgwError::OutOfBounds(_))));

        let mut bad_ext = sky.clone();
        bad_ext.model = "models/vista.md3".to_owned();
        assert!(matches!(bad_ext.validate(), Err(EgwError::Parse(_))));

        let mut bad_fog = sky.clone();
        bad_fog.fog = Some(EgwSkybox3dFog {
            color: [0.5, 0.5, 0.5],
            near: 1000.0,
            far: 500.0,
        });
        assert!(matches!(bad_fog.validate(), Err(EgwError::OutOfBounds(_))));

        let mut bad_clip = sky;
        bad_clip.clip_near = Some(200.0);
        bad_clip.clip_far = Some(100.0);
        assert!(matches!(bad_clip.validate(), Err(EgwError::OutOfBounds(_))));
    }

    #[test]
    fn epv1_probe_grid_round_trips_samples_and_rejects_corrupt_inputs() {
        let grid = EgwProbeGrid {
            mins: [0.0, 0.0, 0.0],
            maxs: [256.0, 256.0, 128.0],
            cell_size: [128.0, 128.0, 128.0],
            dims: [2, 2, 1],
            cells: vec![
                EgwProbeCell {
                    sky_visibility: 0.0,
                    irradiance: [1.0, 0.5, 0.25],
                },
                EgwProbeCell {
                    sky_visibility: 1.0,
                    irradiance: [0.0, 0.0, 0.0],
                },
                EgwProbeCell {
                    sky_visibility: 0.0,
                    irradiance: [1.0, 0.5, 0.25],
                },
                EgwProbeCell {
                    sky_visibility: 1.0,
                    irradiance: [0.0, 0.0, 0.0],
                },
            ],
        };
        assert_eq!(
            EgwProbeGrid::vfs_path("iron_valley"),
            "maps/iron_valley/probes.epv1"
        );
        let encoded = grid.encode_epv1().expect("encode EPV1");
        let decoded = EgwProbeGrid::decode_epv1(&encoded).expect("decode EPV1");
        assert_eq!(decoded, grid);

        // Midpoint between x=64 (sky=0) and x=192 (sky=1) interpolates to ~0.5.
        let mid = decoded.sample(Vec3::new(128.0, 128.0, 64.0));
        assert!((mid.sky_visibility - 0.5).abs() < 1e-5);
        assert!((mid.irradiance[0] - 0.5).abs() < 1e-5);

        // Reject truncated / bad magic / oversized dims without OOM.
        assert!(EgwProbeGrid::decode_epv1(&encoded[..12]).is_err());
        assert!(EgwProbeGrid::decode_epv1(&encoded[..encoded.len() - 4]).is_err());
        let mut bad_magic = encoded.clone();
        bad_magic[0] = b'X';
        assert!(EgwProbeGrid::decode_epv1(&bad_magic).is_err());
        let mut huge = encoded;
        huge[32..36].copy_from_slice(&1024u32.to_le_bytes());
        huge[36..40].copy_from_slice(&1024u32.to_le_bytes());
        huge[40..44].copy_from_slice(&1024u32.to_le_bytes());
        assert!(matches!(
            EgwProbeGrid::decode_epv1(&huge),
            Err(EgwError::LimitExceeded(_))
        ));
    }

    #[test]
    fn ecm1_cutout_mask_round_trips_maps_paths_and_rejects_corrupt_inputs() {
        let mut mask = EgwHeightfieldCutoutMask::new(8, 8).expect("create mask");
        mask.set_cell_cutout(3, 2, true);
        mask.set_cell_cutout(4, 3, true);
        assert_eq!(mask.cutout_cell_count(), 2);
        assert!(!mask.is_empty());
        assert!(mask.is_cell_cutout(3, 2));
        assert!(!mask.is_cell_cutout(0, 0));
        assert!(!mask.is_cell_cutout(99, 99));

        assert_eq!(
            EgwHeightfieldCutoutMask::vfs_path_for_tile("maps/valley/tile_0.ehf"),
            "maps/valley/tile_0.ecm1"
        );

        let encoded = mask.encode_ecm1();
        let decoded = EgwHeightfieldCutoutMask::decode_ecm1(&encoded).expect("decode ECM1");
        assert_eq!(decoded, mask);

        // Reject truncated / bad magic / oversized dims without OOM.
        assert!(EgwHeightfieldCutoutMask::decode_ecm1(&encoded[..8]).is_err());
        assert!(EgwHeightfieldCutoutMask::decode_ecm1(&encoded[..encoded.len() - 1]).is_err());
        let mut bad_magic = encoded.clone();
        bad_magic[0] = b'Z';
        assert!(EgwHeightfieldCutoutMask::decode_ecm1(&bad_magic).is_err());
        let mut huge = encoded;
        huge[8..12].copy_from_slice(&(MAX_EGW_CUTOUT_CELLS_DIM + 1).to_le_bytes());
        assert!(EgwHeightfieldCutoutMask::decode_ecm1(&huge).is_err());
    }
}
