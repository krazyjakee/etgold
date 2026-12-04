use std::collections::BTreeMap;

use etgold_vfs::Vfs;
use serde::{Deserialize, Serialize};

use super::validation::{
    Field, Indexed, SubIndexed, validate_bounds2, validate_bounds3, validate_brush,
    validate_grass_layer, validate_instance, validate_material, validate_portal_area,
    validate_probe_volume, validate_sun, validate_tile, validate_vec3_bound, validate_vec3_finite,
    validate_vfs_path,
};

/// Supported ETGold World (`.egw`) manifest schema version.
pub const EGW_FORMAT_VERSION: u32 = 1;

/// Hard absolute coordinate bound (`±65_536.0` Quake units) enforced on all `.egw` manifests.
pub const EGW_HARD_COORD_BOUND: f32 = 65_536.0;

/// Recommended absolute coordinate bound (`±40_000.0` Quake units) for optimal `f32` precision.
pub const EGW_RECOMMENDED_COORD_BOUND: f32 = 40_000.0;

/// Maximum accepted `.egw` manifest size in bytes (32 MiB): room for large worlds whose prop
/// `col_*` collision compiles to thousands of brushes (Iron Valley exceeds 16 MiB).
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
    /// Q3 shader name whose first image stage is used.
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

    /// Resolve effective per-splat-layer `SURF_*` flags for `tile`.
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

pub(super) fn resolve_egw_vfs_path(map_name: &str) -> String {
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
