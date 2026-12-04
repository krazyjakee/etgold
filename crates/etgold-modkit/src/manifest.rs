//! `pack.toml` manifest (see `mods/README.md` for the reference).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use etgold_bsp::{
    EGW_HARD_COORD_BOUND, EgwSunLight, MAX_EGW_INSTANCES, MAX_EGW_LODS_PER_INSTANCE,
    MAX_EGW_TERRITORIES, MAX_EGW_TILE_RESOLUTION, MAX_EGW_TILES,
};
use serde::Deserialize;

use crate::ModkitError;

/// Default LOD1 view distance (in Quake units) when `lod1_model` omits `lod1_distance`.
pub const DEFAULT_WORLD_LOD1_DISTANCE: f32 = 4096.0;
/// Default return-to-battlefield grace period (seconds) for `[world.bounds]` out-of-bounds mode.
pub const DEFAULT_WORLD_BOUNDS_RETURN_TIMEOUT_SECS: f32 = 10.0;
/// Upper bound on `[world.bounds]` `return_timeout_secs` (seconds).
pub const MAX_WORLD_BOUNDS_RETURN_TIMEOUT_SECS: f32 = 120.0;

/// Maximum length of a `[world]` map stem (keeps `maps/<stem>/tile_255.ehf` under `MAX_QPATH`).
const MAX_WORLD_MAP_STEM_LEN: usize = 48;
/// Matches `etgold-bsp`'s internal material cap.
const MAX_WORLD_MATERIALS: usize = 8192;
/// Matches `etgold-bsp`'s internal per-tile material layer cap.
const MAX_WORLD_MATERIAL_LAYERS_PER_TILE: usize = 16;
/// Matches `etgold-bsp`'s internal territory link cap.
const MAX_WORLD_TERRITORY_LINKS: usize = MAX_EGW_TERRITORIES * 8;
/// Maximum custom data-driven vehicle definitions per `[world]` pack (`[[world.vehicles]]`).
pub const MAX_WORLD_VEHICLES: usize = 64;

/// Alias for [`Manifest`].
pub type PackManifest = Manifest;

/// Parsed `pack.toml`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// `[pack]` table.
    pub pack: PackInfo,
    /// Optional `[world]` table for data-driven ETGold World (`.egw`) map packs.
    #[serde(default)]
    pub world: Option<WorldSpec>,
    /// `[[model]]` entries.
    #[serde(default)]
    pub model: Vec<ModelEntry>,
}

/// `[pack]` table.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackInfo {
    /// Pack name: ASCII letters, digits, `_` and `-` (e.g. `zz_etgold_xmas`).
    pub name: String,
    /// Content version; the pk3 is named `<name>_v<version>.pk3`.
    pub version: u32,
}

/// Source forward axis (`face`), in glTF (`+Y` up) terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
pub enum Face {
    /// glTF `+X` (Blender `+X`).
    #[default]
    #[serde(rename = "+X")]
    PosX,
    /// glTF `-X` (Blender `-X`).
    #[serde(rename = "-X")]
    NegX,
    /// glTF `+Z`, glTF's own "front" (Blender `-Y`).
    #[serde(rename = "+Z")]
    PosZ,
    /// glTF `-Z` (Blender `+Y`).
    #[serde(rename = "-Z")]
    NegZ,
}

impl Face {
    /// Rotation about id Tech 3 `+Z` (radians, counter-clockwise from above) that turns this
    /// source axis into id Tech 3 `+X` (forward), after the glTF to id Tech 3 axis conversion
    /// `(x, y, z) -> (x, -z, y)`.
    #[must_use]
    pub fn yaw_to_forward(self) -> f32 {
        use std::f32::consts::{FRAC_PI_2, PI};
        match self {
            // glTF +X -> id +X.
            Self::PosX => 0.0,
            // glTF -X -> id -X.
            Self::NegX => PI,
            // glTF +Z -> id -Y: rotate +90 degrees to reach +X.
            Self::PosZ => FRAC_PI_2,
            // glTF -Z -> id +Y: rotate -90 degrees.
            Self::NegZ => -FRAC_PI_2,
        }
    }
}

/// Exported texture format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TextureFormat {
    /// Uncompressed 24/32-bit TGA (keeps alpha).
    #[default]
    Tga,
    /// Baseline JPEG, quality 90 (no alpha).
    Jpg,
}

impl TextureFormat {
    /// File extension.
    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            Self::Tga => "tga",
            Self::Jpg => "jpg",
        }
    }
}

/// `[[model]]` entry: one GLB converted to one MD3.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelEntry {
    /// GLB source, relative to the pack directory.
    pub src: PathBuf,
    /// MD3 path inside the pk3 (e.g. `models/multiplayer/medpack/medpack.md3`).
    pub out: String,
    /// Shader/texture name for the generated surfaces (no extension). A single-surface model
    /// uses it as is; with several surfaces each gets `<shader_prefix>_<surface>`.
    pub shader_prefix: String,
    /// Scale so the widest horizontal (X/Y) extent equals this, in game units.
    pub fit_width: Option<f32>,
    /// Scale so the vertical (Z) extent equals this, in game units. With `fit_width` too, the
    /// height is scaled independently (non-uniform); alone it scales uniformly.
    pub fit_height: Option<f32>,
    /// Source forward axis, turned to id Tech 3 `+X`.
    #[serde(default)]
    pub face: Face,
    /// Extra counter-clockwise rotation about `+Z` (degrees), after `face`.
    #[serde(default)]
    pub rotate_z_deg: f32,
    /// Translation in game units, applied last.
    #[serde(default)]
    pub offset: [f32; 3],
    /// Texture file format (`tga` or `jpg`).
    #[serde(default)]
    pub texture_format: TextureFormat,
    /// MD3 surface name for a single-surface model, instead of the glTF material name. Set it
    /// to the name stock `.skin` files map (e.g. `helmet`) when the model replaces a stock one.
    #[serde(default)]
    pub surface_name: Option<String>,
    /// Extra shader names defined with this model's texture: the names stock `.skin` files assign
    /// to the surface (e.g. `models/players/temperate/axis/medic/helmet`). Stock clients draw a
    /// skinned surface with the skin's shader, so without these they would show the stock
    /// image, or the default texture if the surface name is unknown to the skin.
    #[serde(default)]
    pub skin_shaders: Vec<String>,
}

/// Maximum length of `[world]` `title` (`longname` in `.arena`).
const MAX_WORLD_TITLE_LEN: usize = 128;
/// Maximum length of `[world]` `description` (`briefing` in `.arena`).
const MAX_WORLD_DESCRIPTION_LEN: usize = 2048;

fn default_instance_scale() -> f32 {
    1.0
}

fn default_portal_area() -> i32 {
    -1
}

fn default_tiles_per_side() -> u32 {
    1
}

fn default_scatter_spacing() -> f32 {
    128.0
}

fn default_scatter_max_slope_deg() -> f32 {
    35.0
}

fn default_scatter_scale_range() -> [f32; 2] {
    [1.0, 1.0]
}

fn default_scatter_density() -> f32 {
    1.0
}

fn default_scatter_clearance() -> f32 {
    96.0
}

fn default_scatter_weight() -> f32 {
    1.0
}

fn default_scatter_random_yaw() -> bool {
    true
}

fn default_bounds_return_timeout_secs() -> f32 {
    DEFAULT_WORLD_BOUNDS_RETURN_TIMEOUT_SECS
}

/// `[world]` table: data-driven ETGold World (`.egw`) compilation and packaging spec.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldSpec {
    /// Map stem (e.g. `my_valley` -> `maps/my_valley.egw`).
    pub map: String,
    /// Optional TrenchBroom `.map` source path relative to the pack directory.
    #[serde(default)]
    pub trenchbroom_map: Option<PathBuf>,
    /// Human-readable display title (`longname` in `scripts/<map>.arena`).
    #[serde(default)]
    pub title: Option<String>,
    /// Map briefing / description (`briefing` in `scripts/<map>.arena`).
    #[serde(default)]
    pub description: Option<String>,
    /// Supported gametypes (`type` in `scripts/<map>.arena`, defaults to `wolfmp wolfsw wolflms`).
    #[serde(default)]
    pub gametypes: Vec<String>,
    /// Axis respawn wave time in seconds (`axisRespawnTime` in `.arena`).
    #[serde(default)]
    pub axis_respawntime: Option<u32>,
    /// Allies respawn wave time in seconds (`alliedRespawnTime` in `.arena`).
    #[serde(default)]
    pub allied_respawntime: Option<u32>,
    /// Match timelimit in minutes (`timelimit` in `.arena`).
    #[serde(default)]
    pub timelimit: Option<u32>,
    /// Optional loading screen image path (`.tga`, `.jpg`, `.jpeg`, or `.png`) relative to the
    /// pack root; converted/packaged as `levelshots/<map>.tga`.
    #[serde(default)]
    pub levelshot: Option<PathBuf>,
    /// Directional sun and ambient lighting overrides (unspecified fields fall back to
    /// `worldspawn` keys, then [`EgwSunLight::default`]).
    #[serde(default)]
    pub sun: WorldSunSpec,
    /// Optional VFS path to the command map texture (e.g. `levelshots/my_valley_cc.tga`) or
    /// `"auto"` to synthesize a hill-shaded command map from heightfield tiles.
    #[serde(default)]
    pub command_map: Option<String>,
    /// World-space XY minimum corner (`[min_x, min_y]`) mapped to command map UV `(0, 0)`.
    #[serde(default)]
    pub command_map_mins: Option<[f32; 2]>,
    /// World-space XY maximum corner (`[max_x, max_y]`) mapped to command map UV `(1, 1)`.
    #[serde(default)]
    pub command_map_maxs: Option<[f32; 2]>,
    /// Bundle ETGold's built-in drivable vehicle `.glb` models (`models/vehicles/*.glb`).
    #[serde(default)]
    pub include_vehicles: bool,
    /// Custom data-driven vehicle definitions (`[[world.vehicles]]`, #168).
    ///
    /// `.vehicle.toml` files placed under `vehicles/` or `src/vehicles/` are also discovered
    /// automatically.
    #[serde(default)]
    pub vehicles: Vec<WorldVehicleSpec>,
    /// Emit a TrenchBroom terrain preview `.glb` covering all heightfield tiles.
    #[serde(default)]
    pub generate_preview_glb: bool,
    /// Permit stock W:ET `pak0.pk3` `.md3`/`.mdc` model paths under standard `models/...` prefixes.
    #[serde(default)]
    pub allow_stock_models: bool,
    /// Explicit stock/external VFS paths (or trailing-`/` prefixes) permitted without existing
    /// inside this pack.
    #[serde(default)]
    pub allow_stock_paths: Vec<String>,
    /// Compile-time stock-model `col_*` proxy `.glb` files keyed by target model VFS path.
    /// Proxies contribute convex collision brushes at build time and are never packaged.
    #[serde(default)]
    pub collision_proxies: BTreeMap<String, PathBuf>,
    /// Single large heightmap & optional splat mask auto-sliced into an `N × N` tile grid
    /// (`[world.heightmap]`, mutually exclusive with `[[world.tiles]]`).
    #[serde(default)]
    pub heightmap: Option<WorldHeightmapSpec>,
    /// Terrain heightfield tile definitions (`[[world.tiles]]`).
    #[serde(default)]
    pub tiles: Vec<WorldTileSpec>,
    /// Terrain and surface material references (`[[world.materials]]`).
    #[serde(default)]
    pub materials: Vec<WorldMaterialSpec>,
    /// Static prop placements (`[[world.instances]]` or `[[world.props]]`).
    #[serde(default, alias = "props")]
    pub instances: Vec<WorldInstanceSpec>,
    /// Declarative foliage and prop scatter rules (`[[world.scatter]]`).
    #[serde(default)]
    pub scatter: Vec<WorldScatterSpec>,
    /// Optional VFS path to a world-aligned grass mask (`R`=growth, `G`=edge, `B`=moisture).
    #[serde(default)]
    pub grass_mask: Option<String>,
    /// Optional world-aligned 1-bit/grayscale PNG terrain cutout mask relative to the pack root
    /// (`luma < 128` punches bunker/tunnel holes across overlapping tiles, #154).
    #[serde(default)]
    pub cutout_mask: Option<PathBuf>,
    /// Procedural GPU grass / ground-cover layers (`[[world.grass]]`).
    #[serde(default)]
    pub grass: Vec<WorldGrassSpec>,
    /// Optional playable-area boundary enforcement (`[world.bounds]`, #150).
    #[serde(default)]
    pub bounds: Option<WorldBoundsConfig>,
    /// Optional scaled 3D skybox vista (`[world.skybox_3d]`, #147).
    #[serde(default)]
    pub skybox_3d: Option<crate::skybox_3d::WorldSkybox3dConfig>,
    /// Optional turnkey water planes/volumes (`[[world.water]]`, #152).
    #[serde(default)]
    pub water: Vec<crate::water::WorldWaterConfig>,
    /// Optional strategic territory regions (`[[world.territories]]`).
    #[serde(default)]
    pub territories: Vec<WorldTerritorySpec>,
    /// Optional undirected strategic territory links (`[["axis_hq", "bridge"], ...]`).
    #[serde(default)]
    pub territory_links: Vec<[String; 2]>,
}

/// `[[world.vehicles]]` custom data-driven vehicle definition reference (#168).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldVehicleSpec {
    /// Relative path inside the pack to a `.vehicle.toml` definition file
    /// (e.g. `vehicles/willys_jeep.vehicle.toml`).
    #[serde(alias = "file", alias = "path", alias = "src")]
    pub definition: PathBuf,
}

/// Enforcement strategy for `[world.bounds]` playable-area boundaries (#150).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorldBoundsMode {
    /// Emit 4 invisible perimeter `CONTENTS_SOLID | CONTENTS_PLAYERCLIP` clip walls enclosing the
    /// inset playable XY rectangle so players and vehicles stop cleanly at the boundary.
    #[default]
    ClipWall,
    /// Enforce a soft return-to-battlefield countdown on `etgold-server` when crossing the inset
    /// playable XY rectangle (plus outer safety clip walls at the raw terrain edge when `inset > 0`
    /// so no entity can fall into the void during the countdown).
    OutOfBounds,
    /// Combine both: soft out-of-bounds return timer at the inset playable XY rectangle and hard
    /// perimeter clip walls at the outer terrain / playable boundary.
    Both,
}

impl WorldBoundsMode {
    /// Canonical lowercase identifier written to `worldspawn.egw_bounds_mode`.
    #[must_use]
    pub const fn as_worldspawn_str(self) -> &'static str {
        match self {
            Self::ClipWall => "clip_wall",
            Self::OutOfBounds => "out_of_bounds",
            Self::Both => "both",
        }
    }
}

/// `[world.bounds]` playable-area boundary configuration for open `.egw` worlds (#150).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldBoundsConfig {
    /// Boundary enforcement mode (`"clip_wall"`, `"out_of_bounds"`, or `"both"`).
    #[serde(default)]
    pub mode: WorldBoundsMode,
    /// Horizontal inward inset margin (Quake units, `>= 0.0`) from the terrain / explicit XY edge.
    #[serde(default)]
    pub inset: f32,
    /// Return-to-battlefield countdown duration in seconds (`(0.0, 120.0]`, defaults to `10.0`).
    #[serde(default = "default_bounds_return_timeout_secs")]
    pub return_timeout_secs: f32,
    /// Optional explicit outer XY minimum bound (`[min_x, min_y]`); must be paired with `maxs_xy`.
    #[serde(default)]
    pub mins_xy: Option<[f32; 2]>,
    /// Optional explicit outer XY maximum bound (`[max_x, max_y]`); must be paired with `mins_xy`.
    #[serde(default)]
    pub maxs_xy: Option<[f32; 2]>,
    /// Optional explicit bottom Z coordinate for generated perimeter clip walls.
    #[serde(default)]
    pub wall_height_min: Option<f32>,
    /// Optional explicit top Z coordinate for generated perimeter clip walls.
    #[serde(default)]
    pub wall_height_max: Option<f32>,
}

/// `[world.heightmap]` single-image heightmap & optional splat mask auto-sliced into an `N × N`
/// seamless grid of `EHF1` tiles (#141).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldHeightmapSpec {
    /// 16-bit grayscale PNG or raw little-endian `.r16` heightmap path relative to the pack root.
    pub image: PathBuf,
    /// World-space XY minimum corner (`[x, y]`) of the combined terrain footprint in Quake units.
    pub origin_xy: [f32; 2],
    /// Combined world-space side length in Quake units (mutually exclusive with `tile_size`).
    #[serde(default)]
    pub world_size: Option<f32>,
    /// Side length of each individual tile in Quake units (mutually exclusive with `world_size`).
    #[serde(default)]
    pub tile_size: Option<f32>,
    /// Number of tiles along each axis (`N` for an `N × N` grid; defaults to `1`).
    #[serde(default = "default_tiles_per_side", alias = "grid")]
    pub tiles_per_side: u32,
    /// Minimum Z elevation mapped to sample `0`.
    pub min_z: f32,
    /// Maximum Z elevation mapped to sample `u16::MAX` (must satisfy `min_z < max_z`).
    pub max_z: f32,
    /// Optional per-tile sample grid resolution (`2..=MAX_EGW_TILE_RESOLUTION`). When omitted,
    /// inferred from the source image dimensions.
    #[serde(default)]
    pub tile_resolution: Option<u32>,
    /// Optional RGBA splat mask image (`.png`, `.tga`, `.jpg`, `.jpeg`) relative to the pack root,
    /// auto-sliced per tile and packaged as `maps/<map>/splat_<idx>.tga`.
    #[serde(default)]
    pub splat_image: Option<PathBuf>,
    /// Combined id Tech 3 `SURF_*` flags reported on terrain hits.
    #[serde(default)]
    pub surface_flags: u32,
    /// Ordered material names referenced by the splat map channels.
    #[serde(default)]
    pub material_layers: Vec<String>,
}

impl WorldHeightmapSpec {
    /// Resolves `(tile_size, world_size)` for this heightmap grid.
    #[must_use]
    pub fn resolved_sizes(&self) -> (f32, f32) {
        let n = self.tiles_per_side.max(1) as f32;
        if let Some(world_size) = self.world_size {
            (world_size / n, world_size)
        } else {
            let tile_size = self.tile_size.unwrap_or(0.0);
            (tile_size, tile_size * n)
        }
    }
}

/// `[world.sun]` directional sunlight and ambient fill overrides (Z-up direction).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldSunSpec {
    /// Incoming sunlight direction vector in Z-up space.
    #[serde(default)]
    pub direction: Option<[f32; 3]>,
    /// Linear RGB sun light color.
    #[serde(default)]
    pub color: Option<[f32; 3]>,
    /// Non-negative sunlight intensity multiplier.
    #[serde(default)]
    pub intensity: Option<f32>,
    /// Linear RGB ambient fill color.
    #[serde(default)]
    pub ambient: Option<[f32; 3]>,
}

impl WorldSunSpec {
    /// Resolves lighting by overriding `base` with any fields explicitly specified in `pack.toml`.
    #[must_use]
    pub fn resolve(&self, base: &EgwSunLight) -> EgwSunLight {
        EgwSunLight {
            direction: self.direction.unwrap_or(base.direction),
            color: self.color.unwrap_or(base.color),
            intensity: self.intensity.unwrap_or(base.intensity),
            ambient: self.ambient.unwrap_or(base.ambient),
        }
    }

    /// Converts into [`EgwSunLight`], filling unspecified fields from [`EgwSunLight::default`].
    #[must_use]
    pub fn to_egw(&self) -> EgwSunLight {
        self.resolve(&EgwSunLight::default())
    }
}

/// `[[world.tiles]]` terrain heightfield tile definition.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldTileSpec {
    /// World-space XY minimum corner (`[x, y]`) in Quake units.
    pub origin_xy: [f32; 2],
    /// Side length of this square tile in Quake units.
    pub tile_size: f32,
    /// Existing `EHF1` binary `.ehf` heightfield file relative to the pack root.
    #[serde(default)]
    pub height_file: Option<PathBuf>,
    /// 16-bit grayscale PNG or raw little-endian `.r16` heightmap file relative to the pack root.
    #[serde(default)]
    pub heightmap: Option<PathBuf>,
    /// Constant Z elevation (in Quake units) for a flat terrain tile.
    #[serde(default)]
    pub flat_height: Option<f32>,
    /// Inline 16-bit row-major height samples (`resolution * resolution` entries).
    #[serde(default)]
    pub samples: Option<Vec<u16>>,
    /// Grid resolution (`2..=MAX_EGW_TILE_RESOLUTION`). Required for `samples`; defaults to `2`
    /// for `flat_height`; inferred from `heightmap` or the `EHF1` header when omitted.
    #[serde(default)]
    pub resolution: Option<u32>,
    /// Minimum Z elevation mapped to sample `0`. Required for `samples` and `heightmap`; defaults
    /// to `flat_height` for flat tiles; read from the `EHF1` header for `height_file`.
    #[serde(default)]
    pub min_z: Option<f32>,
    /// Maximum Z elevation mapped to sample `u16::MAX`. Required for `samples` and `heightmap`;
    /// defaults to `flat_height` for flat tiles; read from the `EHF1` header for `height_file`.
    #[serde(default)]
    pub max_z: Option<f32>,
    /// Combined id Tech 3 `SURF_*` flags reported on terrain hits.
    #[serde(default)]
    pub surface_flags: u32,
    /// Optional VFS path to a terrain material splat map.
    #[serde(default)]
    pub splat_path: Option<String>,
    /// Optional per-tile 1-bit/grayscale PNG or `ECM1` cutout mask path relative to the pack root
    /// (#154).
    #[serde(default)]
    pub cutout_mask: Option<PathBuf>,
    /// Ordered material names referenced by the splat map channels.
    #[serde(default)]
    pub material_layers: Vec<String>,
}

/// `[[world.materials]]` material reference matching [`etgold_bsp::EgwMaterialRef`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldMaterialSpec {
    /// Logical material name referenced by terrain layers.
    pub name: String,
    /// Optional VFS path to BC7/KTX2 albedo texture.
    #[serde(default)]
    pub ktx2_path: Option<String>,
    /// Required albedo texture VFS path, extension-less stock texture name, or Q3 shader name.
    pub fallback_path: String,
    /// Optional VFS path to BC5/KTX2 normal map texture.
    #[serde(default)]
    pub normal_ktx2_path: Option<String>,
    /// Optional VFS path to TGA/PNG/JPG fallback normal map texture.
    #[serde(default)]
    pub normal_fallback_path: Option<String>,
    /// Optional world size (Quake units) of one texture repeat on terrain
    /// ([`etgold_bsp::EgwMaterialRef::uv_world_size`]; renderer default about 384).
    #[serde(default)]
    pub uv_world_size: Option<f32>,
}

/// `[[world.instances]]` static prop placement in native Z-up Quake units.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldInstanceSpec {
    /// VFS path to the primary (LOD0) model asset.
    pub model: String,
    /// World-space Z-up position (`[x, y, z]`).
    pub origin: [f32; 3],
    /// Euler orientation `[pitch, yaw, roll]` in degrees.
    #[serde(default)]
    pub angles_deg: [f32; 3],
    /// Uniform positive scale factor.
    #[serde(default = "default_instance_scale")]
    pub scale: f32,
    /// Shorthand VFS path to a single LOD1 replacement model.
    #[serde(default)]
    pub lod1_model: Option<String>,
    /// Maximum view distance for `lod1_model` (defaults to [`DEFAULT_WORLD_LOD1_DISTANCE`]).
    #[serde(default)]
    pub lod1_distance: Option<f32>,
    /// Distance-ordered LOD replacement meshes (mutually exclusive with `lod1_model`).
    #[serde(default)]
    pub lod_models: Vec<WorldLodSpec>,
    /// Optional hierarchical LOD cluster identifier.
    #[serde(default)]
    pub hlod_cluster: Option<u32>,
    /// Whether this instance contributes to gameplay line-of-sight occlusion.
    #[serde(default)]
    pub gameplay_occluder: bool,
    /// Area-portal region ID (`-1` for outdoor / unassigned).
    #[serde(default = "default_portal_area")]
    pub portal_area: i32,
}

/// One distance-switched LOD mesh entry on a [`WorldInstanceSpec`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldLodSpec {
    /// Maximum view distance (in Quake units) at which this LOD is active.
    pub max_distance: f32,
    /// VFS path to the LOD model asset.
    pub model: String,
}

/// `[[world.territories]]` strategic territory / sector volume.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldTerritorySpec {
    /// Unique non-empty territory identifier.
    pub id: String,
    /// Display name for HUD and command map labels.
    pub name: String,
    /// World-space Z-up minimum bound (`[x, y, z]`).
    pub mins: [f32; 3],
    /// World-space Z-up maximum bound (`[x, y, z]`).
    pub maxs: [f32; 3],
    /// Optional permanent HQ team (`"axis"` or `"allies"`).
    #[serde(default)]
    pub is_hq_team: Option<String>,
}

/// `[[world.scatter]]` declarative foliage and prop scatter rule (#144).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldScatterSpec {
    /// Optional human-readable label for diagnostics.
    #[serde(default)]
    pub name: Option<String>,
    /// Deterministic PRNG seed for jitter, density acceptance, prop selection, yaw, and scale.
    #[serde(default)]
    pub seed: u64,
    /// Optional grayscale density mask image (`.png`, `.tga`, `.jpg`, `.jpeg`) relative to the
    /// pack root, aligned to `bounds_mins`/`bounds_maxs` or the combined terrain bounds.
    #[serde(default)]
    pub density_mask: Option<PathBuf>,
    /// Optional biome splat channel selector (`0` = R, `1` = G, `2` = B, `3` = A) sampled from
    /// per-tile terrain splat maps.
    #[serde(default)]
    pub splat_channel: Option<u8>,
    /// Optional grayscale exclusion mask image (`.png`, `.tga`, `.jpg`, `.jpeg`) relative to the
    /// pack root; pixels with brightness `>= 0.5` block placements.
    #[serde(default)]
    pub exclusion_mask: Option<PathBuf>,
    /// Optional world-space XY minimum corner (`[min_x, min_y]`) for this scatter rule and masks.
    #[serde(default)]
    pub bounds_mins: Option<[f32; 2]>,
    /// Optional world-space XY maximum corner (`[max_x, max_y]`) for this scatter rule and masks.
    #[serde(default)]
    pub bounds_maxs: Option<[f32; 2]>,
    /// Minimum horizontal spacing (Quake units) between scattered instances in this rule.
    #[serde(default = "default_scatter_spacing")]
    pub min_spacing: f32,
    /// Density multiplier in `(0.0, 1.0]` applied on top of mask/splat density.
    #[serde(default = "default_scatter_density")]
    pub density: f32,
    /// Optional maximum number of instances emitted by this scatter rule.
    #[serde(default)]
    pub max_count: Option<u32>,
    /// Minimum terrain slope angle in degrees (`0.0..=90.0`).
    #[serde(default)]
    pub min_slope_deg: f32,
    /// Maximum terrain slope angle in degrees (`0.0..=90.0`).
    #[serde(default = "default_scatter_max_slope_deg")]
    pub max_slope_deg: f32,
    /// Optional minimum terrain Z elevation in Quake units.
    #[serde(default)]
    pub min_z: Option<f32>,
    /// Optional maximum terrain Z elevation in Quake units.
    #[serde(default)]
    pub max_z: Option<f32>,
    /// Uniform `[min_scale, max_scale]` range (positive, `min <= max`).
    #[serde(default = "default_scatter_scale_range")]
    pub scale_range: [f32; 2],
    /// Randomize yaw over `0..360°` (defaults to `true`).
    #[serde(default = "default_scatter_random_yaw")]
    pub random_yaw: bool,
    /// Vertical offset in Quake units added to terrain Z (negative sinks trunks on slopes).
    #[serde(default)]
    pub z_offset: f32,
    /// Clearance margin in Quake units around worldspawn brushes, placed props, player spawns
    /// (`info_player_*`, `team_CTF_*`), and vehicle pads (`vehicle_spawn`).
    #[serde(default = "default_scatter_clearance")]
    pub clearance: f32,
    /// Weighted candidate prop models (`[[world.scatter.props]]`).
    pub props: Vec<WorldScatterPropSpec>,
}

/// One weighted prop entry in `[[world.scatter.props]]` (#144).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldScatterPropSpec {
    /// VFS path to the primary (LOD0) prop model asset.
    pub model: String,
    /// Positive relative selection weight (defaults to `1.0`).
    #[serde(default = "default_scatter_weight")]
    pub weight: f32,
    /// Optional VFS path to a LOD1 replacement model.
    #[serde(default)]
    pub lod1_model: Option<String>,
    /// Optional LOD1 switch distance in Quake units (defaults to [`DEFAULT_WORLD_LOD1_DISTANCE`]).
    #[serde(default, alias = "lod1_distance")]
    pub lod1_dist: Option<f32>,
    /// Whether instances of this prop contribute to gameplay line-of-sight occlusion.
    #[serde(default)]
    pub gameplay_occluder: bool,
}

fn default_world_grass_density() -> f32 {
    4.0
}
fn default_world_grass_min_z() -> f32 {
    -etgold_bsp::EGW_HARD_COORD_BOUND
}
fn default_world_grass_max_z() -> f32 {
    etgold_bsp::EGW_HARD_COORD_BOUND
}
fn default_world_grass_min_normal_z() -> f32 {
    0.75
}
fn default_world_grass_max_normal_z() -> f32 {
    1.0
}
fn default_world_grass_width_range() -> [f32; 2] {
    [24.0, 42.0]
}
fn default_world_grass_height_range() -> [f32; 2] {
    [16.0, 28.0]
}
fn default_world_grass_patch_scale() -> f32 {
    1200.0
}
fn default_world_grass_patch_threshold() -> f32 {
    -0.25
}
fn default_world_grass_max_distance() -> f32 {
    3600.0
}
fn default_world_grass_tint() -> [f32; 3] {
    [1.0, 1.0, 1.0]
}
fn default_world_grass_wind_strength() -> f32 {
    1.0
}
fn default_world_grass_cards() -> u32 {
    etgold_bsp::egw::DEFAULT_EGW_GRASS_CARDS
}
fn default_world_grass_alpha_cutoff() -> f32 {
    etgold_bsp::egw::DEFAULT_EGW_GRASS_ALPHA_CUTOFF
}
fn default_world_grass_roughness() -> f32 {
    etgold_bsp::egw::DEFAULT_EGW_GRASS_ROUGHNESS
}
fn default_world_grass_base_shade() -> f32 {
    etgold_bsp::egw::DEFAULT_EGW_GRASS_BASE_SHADE
}
fn default_world_grass_fade_start() -> f32 {
    etgold_bsp::egw::DEFAULT_EGW_GRASS_FADE_START
}

/// `[[world.grass]]` procedural GPU ground-grass / ground-plant layer specification.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldGrassSpec {
    /// Logical layer name (`"meadow_grass"`, `"river_reeds"`, ...).
    pub name: String,
    /// VFS texture or Q3 shader path (`"models/foliage/grassfoliage1"`, ...).
    pub texture: String,
    /// Affinity per terrain material name (`{ "terrain/grass" = 1.0, "terrain/dirt" = 0.2 }`),
    /// matched against tile `material_layers` so splat channel order never matters. Unlisted
    /// materials get `0`; empty = grow on every terrain material.
    #[serde(default)]
    pub material_weights: BTreeMap<String, f32>,
    /// Target clumps per `128 × 128` Quake-unit cell at full weight.
    #[serde(default = "default_world_grass_density")]
    pub density: f32,
    /// Minimum Z elevation in native id Tech 3 Z-up space.
    #[serde(default = "default_world_grass_min_z")]
    pub min_z: f32,
    /// Maximum Z elevation in native id Tech 3 Z-up space.
    #[serde(default = "default_world_grass_max_z")]
    pub max_z: f32,
    /// Minimum terrain normal `z` (`cos(max_slope)`).
    #[serde(default = "default_world_grass_min_normal_z")]
    pub min_normal_z: f32,
    /// Maximum terrain normal `z`.
    #[serde(default = "default_world_grass_max_normal_z")]
    pub max_normal_z: f32,
    /// Minimum/maximum clump width in Quake units.
    #[serde(default = "default_world_grass_width_range")]
    pub width_range: [f32; 2],
    /// Minimum/maximum clump height in Quake units.
    #[serde(default = "default_world_grass_height_range")]
    pub height_range: [f32; 2],
    /// World-space patch noise scale in Quake units.
    #[serde(default = "default_world_grass_patch_scale")]
    pub patch_scale: f32,
    /// Noise threshold in `[-1, 1]` above which patches form.
    #[serde(default = "default_world_grass_patch_threshold")]
    pub patch_threshold: f32,
    /// Edge/verge bias from `grass_mask` G channel or splat transitions.
    #[serde(default)]
    pub edge_bias: f32,
    /// Moisture/shelter bias from `grass_mask` B channel.
    #[serde(default)]
    pub moisture_bias: f32,
    /// Maximum draw distance in Quake units.
    #[serde(default = "default_world_grass_max_distance")]
    pub max_distance: f32,
    /// Base tint RGB (`[0..1+]`).
    #[serde(default = "default_world_grass_tint")]
    pub tint_base: [f32; 3],
    /// Tip tint RGB (`[0..1+]`).
    #[serde(default = "default_world_grass_tint")]
    pub tint_tip: [f32; 3],
    /// GPU wind sway strength multiplier.
    #[serde(default = "default_world_grass_wind_strength")]
    pub wind_strength: f32,
    /// Deterministic layer seed offset.
    #[serde(default)]
    pub seed: u64,
    /// Crossed alpha cards per clump (`1` = single card, `2` = X, `3` = star, `4` = dense).
    #[serde(default = "default_world_grass_cards")]
    pub cards: u32,
    /// Alpha-test cutoff for the card texture (`0.15..=0.95`).
    #[serde(default = "default_world_grass_alpha_cutoff")]
    pub alpha_cutoff: f32,
    /// PBR perceptual roughness (`0..=1`).
    #[serde(default = "default_world_grass_roughness")]
    pub roughness: f32,
    /// Brightness at the clump base, faking ground occlusion (`0..=1`, `1` = none).
    #[serde(default = "default_world_grass_base_shade")]
    pub base_shade: f32,
    /// Fraction of `max_distance` where clumps start sinking into the ground (`0..1`).
    #[serde(default = "default_world_grass_fade_start")]
    pub fade_start: f32,
}

impl WorldGrassSpec {
    /// The `.egw` manifest layer this `[[world.grass]]` entry compiles to.
    #[must_use]
    pub fn to_egw_layer(&self) -> etgold_bsp::EgwGrassLayer {
        etgold_bsp::EgwGrassLayer {
            name: self.name.clone(),
            texture_path: self.texture.clone(),
            density: self.density,
            min_z: self.min_z,
            max_z: self.max_z,
            min_normal_z: self.min_normal_z,
            max_normal_z: self.max_normal_z,
            width_range: self.width_range,
            height_range: self.height_range,
            patch_scale: self.patch_scale,
            patch_threshold: self.patch_threshold,
            edge_bias: self.edge_bias,
            moisture_bias: self.moisture_bias,
            max_distance: self.max_distance,
            tint_base: self.tint_base,
            tint_tip: self.tint_tip,
            wind_strength: self.wind_strength,
            seed: self.seed,
            cards: self.cards,
            alpha_cutoff: self.alpha_cutoff,
            roughness: self.roughness,
            base_shade: self.base_shade,
            fade_start: self.fade_start,
            material_weights: self.material_weights.clone(),
        }
    }
}

impl Manifest {
    /// Parses and validates a manifest.
    ///
    /// # Errors
    /// [`ModkitError::Manifest`] on syntax errors or invalid values.
    pub fn parse(text: &str, path: &Path) -> Result<Self, ModkitError> {
        let manifest: Self = toml::from_str(text).map_err(|e| ModkitError::Manifest {
            path: path.to_owned(),
            message: e.to_string(),
        })?;
        manifest
            .validate()
            .map_err(|message| ModkitError::Manifest {
                path: path.to_owned(),
                message,
            })?;
        Ok(manifest)
    }

    fn validate(&self) -> Result<(), String> {
        let name = &self.pack.name;
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(format!(
                "[pack] name '{name}' must be non-empty ASCII letters, digits, '_' or '-'"
            ));
        }
        for (i, model) in self.model.iter().enumerate() {
            let at = |msg: String| format!("[[model]] #{} ({}): {msg}", i + 1, model.src.display());
            if !is_relative_inside(&model.src) {
                return Err(at("src must be a relative path inside the pack".to_owned()));
            }
            check_pk3_path(&model.out).map_err(|m| at(format!("out: {m}")))?;
            if !model.out.to_ascii_lowercase().ends_with(".md3") {
                return Err(at("out must end in .md3".to_owned()));
            }
            check_pk3_path(&model.shader_prefix).map_err(|m| at(format!("shader_prefix: {m}")))?;
            if Path::new(&model.shader_prefix).extension().is_some() {
                return Err(at("shader_prefix must not have an extension".to_owned()));
            }
            for (field, value) in [
                ("fit_width", model.fit_width),
                ("fit_height", model.fit_height),
            ] {
                if let Some(v) = value
                    && !(v.is_finite() && v > 0.0)
                {
                    return Err(at(format!("{field} must be a positive number")));
                }
            }
            if !model.rotate_z_deg.is_finite() || model.offset.iter().any(|v| !v.is_finite()) {
                return Err(at("rotate_z_deg and offset must be finite".to_owned()));
            }
            if let Some(name) = &model.surface_name
                && (name.is_empty()
                    || name.len() > 40
                    || !name.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b)
                    }))
            {
                return Err(at(
                    "surface_name must be 1-40 characters of a-z, 0-9, '_' or '-'".to_owned(),
                ));
            }
            for shader in &model.skin_shaders {
                check_pk3_path(shader).map_err(|m| at(format!("skin_shaders: {m}")))?;
                if Path::new(shader).extension().is_some() {
                    return Err(at(
                        "skin_shaders entries must not have an extension".to_owned()
                    ));
                }
            }
        }
        if let Some(world) = &self.world {
            validate_world(world)?;
        }
        Ok(())
    }
}

fn is_valid_coord(v: f32) -> bool {
    v.is_finite() && (-EGW_HARD_COORD_BOUND..=EGW_HARD_COORD_BOUND).contains(&v)
}

fn check_vec3_bound(label: &str, v: [f32; 3]) -> Result<(), String> {
    if v.iter().all(|&c| is_valid_coord(c)) {
        Ok(())
    } else {
        Err(format!(
            "{label} {v:?} must be finite and within ±{EGW_HARD_COORD_BOUND}"
        ))
    }
}

fn check_bounds2(label: &str, mins: [f32; 2], maxs: [f32; 2]) -> Result<(), String> {
    for axis in 0..2 {
        if !is_valid_coord(mins[axis]) || !is_valid_coord(maxs[axis]) {
            return Err(format!(
                "{label} 2D bounds must be finite and within ±{EGW_HARD_COORD_BOUND}"
            ));
        }
        if mins[axis] > maxs[axis] {
            return Err(format!(
                "{label} has inverted 2D bounds on axis {axis}: {} > {}",
                mins[axis], maxs[axis]
            ));
        }
    }
    Ok(())
}

fn check_bounds3(label: &str, mins: [f32; 3], maxs: [f32; 3]) -> Result<(), String> {
    check_vec3_bound(&format!("{label}.mins"), mins)?;
    check_vec3_bound(&format!("{label}.maxs"), maxs)?;
    for axis in 0..3 {
        if mins[axis] > maxs[axis] {
            return Err(format!(
                "{label} has inverted bounds on axis {axis}: {} > {}",
                mins[axis], maxs[axis]
            ));
        }
    }
    Ok(())
}

fn has_extension_ci(path: &Path, expected: &str) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case(expected))
}

fn check_region_id<'a>(raw: &'a str, context: &str) -> Result<&'a str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{context}: id must not be empty"));
    }
    if trimmed
        .chars()
        .any(|c| matches!(c, ',' | '|' | ';' | '"' | '\\' | '\r' | '\n') || c.is_control())
    {
        return Err(format!(
            "{context}: id '{trimmed}' contains invalid delimiter or control characters"
        ));
    }
    Ok(trimmed)
}

fn check_stock_pattern(pattern: &str) -> Result<(), String> {
    let stripped = pattern.strip_suffix('/').unwrap_or(pattern);
    check_pk3_path(stripped)
}

fn validate_world(world: &WorldSpec) -> Result<(), String> {
    let map = &world.map;
    if map.is_empty()
        || map.len() > MAX_WORLD_MAP_STEM_LEN
        || !map
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(format!(
            "[world] map '{map}' must be 1-{MAX_WORLD_MAP_STEM_LEN} \
             ASCII letters, digits, '_' or '-'"
        ));
    }

    if let Some(map_path) = &world.trenchbroom_map {
        if !is_relative_inside(map_path) {
            return Err(format!(
                "[world] trenchbroom_map '{}' must be a relative path inside the pack",
                map_path.display()
            ));
        }
        if !has_extension_ci(map_path, "map") {
            return Err(format!(
                "[world] trenchbroom_map '{}' must end in .map",
                map_path.display()
            ));
        }
    }

    validate_world_metadata(world)?;
    validate_world_sun(&world.sun)?;
    validate_world_command_map(world)?;

    for (i, pattern) in world.allow_stock_paths.iter().enumerate() {
        check_stock_pattern(pattern)
            .map_err(|m| format!("[world] allow_stock_paths[{}]: {m}", i + 1))?;
    }

    let mut proxy_targets = BTreeMap::new();
    for (target, proxy_path) in &world.collision_proxies {
        check_pk3_path(target)
            .map_err(|m| format!("[world.collision_proxies] target '{target}': {m}"))?;
        if let Some(prev) = proxy_targets.insert(target.to_ascii_lowercase(), target.as_str()) {
            return Err(format!(
                "[world.collision_proxies] duplicate target '{target}' conflicts with '{prev}' \
                 (VFS paths are case-insensitive)"
            ));
        }
        if !is_relative_inside(proxy_path) {
            return Err(format!(
                "[world.collision_proxies] proxy '{}' for '{target}' must be a relative path \
                 inside the pack",
                proxy_path.display()
            ));
        }
        if !has_extension_ci(proxy_path, "glb") {
            return Err(format!(
                "[world.collision_proxies] proxy '{}' for '{target}' must end in .glb",
                proxy_path.display()
            ));
        }
    }

    if world.heightmap.is_some() && !world.tiles.is_empty() {
        return Err("[world] cannot specify both [world.heightmap] and [[world.tiles]]".to_owned());
    }
    if let Some(hm) = &world.heightmap {
        validate_world_heightmap(hm)?;
    }
    validate_world_tiles(&world.tiles)?;
    if let Some(bounds) = &world.bounds {
        validate_world_bounds(world, bounds)?;
    }
    if let Some(skybox) = &world.skybox_3d {
        crate::skybox_3d::validate_skybox_3d(skybox, Path::new("pack.toml")).map_err(|err| {
            match err {
                ModkitError::Manifest { message, .. } => message,
                other => other.to_string(),
            }
        })?;
    }
    if !world.water.is_empty() {
        validate_world_water(world)?;
    }
    if let Some(cutout_path) = &world.cutout_mask {
        if !is_relative_inside(cutout_path) {
            return Err(format!(
                "[world] cutout_mask '{}' must be a relative path inside the pack",
                cutout_path.display()
            ));
        }
        if !has_extension_ci(cutout_path, "png") {
            return Err(format!(
                "[world] cutout_mask '{}' must end in .png",
                cutout_path.display()
            ));
        }
    }
    validate_world_materials(&world.materials)?;
    validate_world_instances(&world.instances)?;
    validate_world_scatter(&world.scatter)?;
    validate_world_grass(world)?;
    validate_world_territories(world)?;
    validate_world_vehicles(&world.vehicles)?;
    Ok(())
}

/// `[[world.grass]]`: value ranges (shared with the `.egw` validator) and `material_weights`
/// names that must exist among the world's terrain materials (catches typos at build time).
fn validate_world_grass(world: &WorldSpec) -> Result<(), String> {
    if world.grass.len() > etgold_bsp::MAX_EGW_GRASS_LAYERS {
        return Err(format!(
            "[[world.grass]] count {} exceeds limit ({})",
            world.grass.len(),
            etgold_bsp::MAX_EGW_GRASS_LAYERS
        ));
    }
    let known: BTreeSet<&str> = world
        .materials
        .iter()
        .map(|m| m.name.as_str())
        .chain(
            world
                .heightmap
                .iter()
                .flat_map(|hm| hm.material_layers.iter().map(String::as_str)),
        )
        .chain(
            world
                .tiles
                .iter()
                .flat_map(|t| t.material_layers.iter().map(String::as_str)),
        )
        .collect();
    for (i, spec) in world.grass.iter().enumerate() {
        let at = |msg: String| format!("[[world.grass]] #{} ({}): {msg}", i + 1, spec.name);
        spec.to_egw_layer()
            .validate(i)
            .map_err(|e| at(e.to_string()))?;
        if known.is_empty() {
            continue;
        }
        for name in spec.material_weights.keys() {
            if !known.contains(name.as_str()) {
                let list = known.iter().copied().collect::<Vec<_>>().join(", ");
                return Err(at(format!(
                    "material_weights names unknown terrain material '{name}' (known: {list})"
                )));
            }
        }
    }
    Ok(())
}

fn validate_world_metadata(world: &WorldSpec) -> Result<(), String> {
    if let Some(title) = &world.title {
        let trimmed = title.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_WORLD_TITLE_LEN || trimmed.contains('\0') {
            return Err(format!(
                "[world] title must be 1-{MAX_WORLD_TITLE_LEN} non-NUL characters"
            ));
        }
    }
    if let Some(desc) = &world.description
        && (desc.len() > MAX_WORLD_DESCRIPTION_LEN || desc.contains('\0'))
    {
        return Err(format!(
            "[world] description must be at most {MAX_WORLD_DESCRIPTION_LEN} non-NUL characters"
        ));
    }
    for (i, gt) in world.gametypes.iter().enumerate() {
        if gt.is_empty()
            || !gt
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(format!(
                "[world] gametypes[{}] '{gt}' must be non-empty ASCII letters, digits, '_' or '-'",
                i + 1
            ));
        }
    }
    for (field, value) in [
        ("axis_respawntime", world.axis_respawntime),
        ("allied_respawntime", world.allied_respawntime),
        ("timelimit", world.timelimit),
    ] {
        if value == Some(0) {
            return Err(format!("[world] {field} must be greater than 0"));
        }
    }
    if let Some(path) = &world.levelshot {
        if !is_relative_inside(path) {
            return Err(format!(
                "[world] levelshot '{}' must be a relative path inside the pack",
                path.display()
            ));
        }
        let valid_ext = ["tga", "jpg", "jpeg", "png"]
            .iter()
            .any(|ext| has_extension_ci(path, ext));
        if !valid_ext {
            return Err(format!(
                "[world] levelshot '{}' must end in .tga, .jpg, .jpeg, or .png",
                path.display()
            ));
        }
    }
    Ok(())
}

fn validate_world_sun(sun: &WorldSunSpec) -> Result<(), String> {
    if let Some(direction) = sun.direction {
        if !direction.iter().all(|v| v.is_finite()) {
            return Err("[world.sun] direction must be finite".to_owned());
        }
        let len_sq =
            direction[0] * direction[0] + direction[1] * direction[1] + direction[2] * direction[2];
        if len_sq <= 1e-12 {
            return Err("[world.sun] direction must be non-zero".to_owned());
        }
    }
    if let Some(color) = sun.color
        && !color.iter().all(|v| v.is_finite())
    {
        return Err("[world.sun] color must be finite".to_owned());
    }
    if let Some(ambient) = sun.ambient
        && !ambient.iter().all(|v| v.is_finite())
    {
        return Err("[world.sun] ambient must be finite".to_owned());
    }
    if let Some(intensity) = sun.intensity
        && (!intensity.is_finite() || intensity < 0.0)
    {
        return Err(format!(
            "[world.sun] intensity must be finite and non-negative, got {intensity}"
        ));
    }
    Ok(())
}

fn validate_world_command_map(world: &WorldSpec) -> Result<(), String> {
    match (
        &world.command_map,
        world.command_map_mins,
        world.command_map_maxs,
    ) {
        (Some(path), mins, maxs) if path.eq_ignore_ascii_case("auto") => match (mins, maxs) {
            (Some(lo), Some(hi)) => check_bounds2("[world] command_map", lo, hi)?,
            (None, None) => {}
            _ => {
                return Err(
                    "[world] command_map_mins and command_map_maxs must both be set".to_owned(),
                );
            }
        },
        (Some(path), Some(mins), Some(maxs)) => {
            check_pk3_path(path).map_err(|m| format!("[world] command_map: {m}"))?;
            check_bounds2("[world] command_map", mins, maxs)?;
        }
        (Some(_), _, _) => {
            return Err(
                "[world] command_map requires command_map_mins and command_map_maxs".to_owned(),
            );
        }
        (None, None, None) => {}
        (None, _, _) => {
            return Err(
                "[world] command_map_mins/maxs cannot be set without command_map".to_owned(),
            );
        }
    }
    Ok(())
}

fn is_heightmap_ext(path: &Path) -> bool {
    has_extension_ci(path, "png") || has_extension_ci(path, "r16")
}

fn is_raster_image_ext(path: &Path) -> bool {
    ["png", "tga", "jpg", "jpeg"]
        .iter()
        .any(|ext| has_extension_ci(path, ext))
}

fn validate_world_heightmap(hm: &WorldHeightmapSpec) -> Result<(), String> {
    let at = |msg: String| format!("[world.heightmap] {msg}");
    if !is_relative_inside(&hm.image) {
        return Err(at(format!(
            "image '{}' must be a relative path inside the pack",
            hm.image.display()
        )));
    }
    if !is_heightmap_ext(&hm.image) {
        return Err(at(format!(
            "image '{}' must end in .png or .r16",
            hm.image.display()
        )));
    }
    if hm.tiles_per_side == 0 {
        return Err(at("tiles_per_side must be at least 1".to_owned()));
    }
    let total_tiles = (hm.tiles_per_side as usize)
        .checked_mul(hm.tiles_per_side as usize)
        .ok_or_else(|| at("tiles_per_side overflow".to_owned()))?;
    if total_tiles > MAX_EGW_TILES {
        return Err(at(format!(
            "tiles_per_side {} yields {total_tiles} tiles, exceeding MAX_EGW_TILES \
             ({MAX_EGW_TILES})",
            hm.tiles_per_side
        )));
    }
    match (hm.world_size, hm.tile_size) {
        (Some(ws), None) => {
            if !ws.is_finite() || ws <= 0.0 {
                return Err(at(format!(
                    "world_size must be finite and positive, got {ws}"
                )));
            }
        }
        (None, Some(ts)) => {
            if !ts.is_finite() || ts <= 0.0 {
                return Err(at(format!(
                    "tile_size must be finite and positive, got {ts}"
                )));
            }
        }
        (Some(_), Some(_)) => {
            return Err(at("cannot specify both world_size and tile_size".to_owned()));
        }
        (None, None) => {
            return Err(at("must specify either world_size or tile_size".to_owned()));
        }
    }
    let (_, world_size) = hm.resolved_sizes();
    let max_xy = [hm.origin_xy[0] + world_size, hm.origin_xy[1] + world_size];
    check_bounds2("bounds", hm.origin_xy, max_xy).map_err(&at)?;

    if !is_valid_coord(hm.min_z) || !is_valid_coord(hm.max_z) {
        return Err(at(format!(
            "elevation bounds [{}, {}] must be finite and within ±{EGW_HARD_COORD_BOUND}",
            hm.min_z, hm.max_z
        )));
    }
    if hm.min_z >= hm.max_z {
        return Err(at(format!(
            "min_z ({}) must be strictly less than max_z ({})",
            hm.min_z, hm.max_z
        )));
    }
    if let Some(res) = hm.tile_resolution {
        check_tile_resolution(res).map_err(&at)?;
    }
    if let Some(splat) = &hm.splat_image {
        if !is_relative_inside(splat) {
            return Err(at(format!(
                "splat_image '{}' must be a relative path inside the pack",
                splat.display()
            )));
        }
        if !is_raster_image_ext(splat) {
            return Err(at(format!(
                "splat_image '{}' must end in .png, .tga, .jpg, or .jpeg",
                splat.display()
            )));
        }
    }
    if hm.material_layers.len() > MAX_WORLD_MATERIAL_LAYERS_PER_TILE {
        return Err(at(format!(
            "material_layers count {} exceeds limit ({MAX_WORLD_MATERIAL_LAYERS_PER_TILE})",
            hm.material_layers.len()
        )));
    }
    for (layer_idx, layer) in hm.material_layers.iter().enumerate() {
        if layer.trim().is_empty() {
            return Err(at(format!(
                "material_layers[{}] must not be empty",
                layer_idx + 1
            )));
        }
    }
    Ok(())
}

fn validate_world_bounds(world: &WorldSpec, bounds: &WorldBoundsConfig) -> Result<(), String> {
    let at = |msg: String| format!("[world.bounds] {msg}");
    if !bounds.inset.is_finite() || bounds.inset < 0.0 || bounds.inset > EGW_HARD_COORD_BOUND {
        return Err(at(format!(
            "inset must be finite and in 0.0..={EGW_HARD_COORD_BOUND}, got {}",
            bounds.inset
        )));
    }
    if !bounds.return_timeout_secs.is_finite()
        || bounds.return_timeout_secs <= 0.0
        || bounds.return_timeout_secs > MAX_WORLD_BOUNDS_RETURN_TIMEOUT_SECS
    {
        return Err(at(format!(
            "return_timeout_secs must be finite and in (0.0, \
             {MAX_WORLD_BOUNDS_RETURN_TIMEOUT_SECS}], got {}",
            bounds.return_timeout_secs
        )));
    }

    let resolved_xy = match (bounds.mins_xy, bounds.maxs_xy) {
        (Some(mins), Some(maxs)) => {
            check_bounds2("[world.bounds]", mins, maxs)?;
            Some((mins, maxs))
        }
        (None, None) => {
            if let Some(hm) = &world.heightmap {
                let (_, world_size) = hm.resolved_sizes();
                Some((
                    hm.origin_xy,
                    [hm.origin_xy[0] + world_size, hm.origin_xy[1] + world_size],
                ))
            } else if !world.tiles.is_empty() {
                let mut mins = [f32::INFINITY; 2];
                let mut maxs = [f32::NEG_INFINITY; 2];
                for tile in &world.tiles {
                    mins[0] = mins[0].min(tile.origin_xy[0]);
                    mins[1] = mins[1].min(tile.origin_xy[1]);
                    maxs[0] = maxs[0].max(tile.origin_xy[0] + tile.tile_size);
                    maxs[1] = maxs[1].max(tile.origin_xy[1] + tile.tile_size);
                }
                Some((mins, maxs))
            } else {
                None
            }
        }
        _ => {
            return Err(at("mins_xy and maxs_xy must both be set".to_owned()));
        }
    };

    if let Some((mins, maxs)) = resolved_xy {
        for axis in 0..2 {
            let play_min = mins[axis] + bounds.inset;
            let play_max = maxs[axis] - bounds.inset;
            if play_min >= play_max {
                return Err(at(format!(
                    "inset ({}) collapses playable extent on axis {axis}: \
                     [{}, {}] -> [{play_min}, {play_max}]",
                    bounds.inset, mins[axis], maxs[axis]
                )));
            }
        }
    }

    if let Some(min_z) = bounds.wall_height_min
        && !is_valid_coord(min_z)
    {
        return Err(at(format!(
            "wall_height_min ({min_z}) must be finite and within ±{EGW_HARD_COORD_BOUND}"
        )));
    }
    if let Some(max_z) = bounds.wall_height_max
        && !is_valid_coord(max_z)
    {
        return Err(at(format!(
            "wall_height_max ({max_z}) must be finite and within ±{EGW_HARD_COORD_BOUND}"
        )));
    }
    if let (Some(min_z), Some(max_z)) = (bounds.wall_height_min, bounds.wall_height_max)
        && min_z >= max_z
    {
        return Err(at(format!(
            "wall_height_min ({min_z}) must be strictly less than wall_height_max ({max_z})"
        )));
    }

    Ok(())
}

fn validate_world_water(world: &WorldSpec) -> Result<(), String> {
    if world.water.len() > crate::water::MAX_WATER_VOLUMES {
        return Err(format!(
            "[[world.water]] count {} exceeds limit ({})",
            world.water.len(),
            crate::water::MAX_WATER_VOLUMES
        ));
    }
    let default_bounds_xy = if let Some(hm) = &world.heightmap {
        let (_, world_size) = hm.resolved_sizes();
        (
            hm.origin_xy,
            [hm.origin_xy[0] + world_size, hm.origin_xy[1] + world_size],
        )
    } else if !world.tiles.is_empty() {
        let mut mins = [f32::INFINITY; 2];
        let mut maxs = [f32::NEG_INFINITY; 2];
        for tile in &world.tiles {
            mins[0] = mins[0].min(tile.origin_xy[0]);
            mins[1] = mins[1].min(tile.origin_xy[1]);
            maxs[0] = maxs[0].max(tile.origin_xy[0] + tile.tile_size);
            maxs[1] = maxs[1].max(tile.origin_xy[1] + tile.tile_size);
        }
        (mins, maxs)
    } else {
        ([-1024.0, -1024.0], [1024.0, 1024.0])
    };
    for cfg in &world.water {
        cfg.validate(default_bounds_xy)?;
    }
    Ok(())
}

fn validate_world_tiles(tiles: &[WorldTileSpec]) -> Result<(), String> {
    if tiles.len() > MAX_EGW_TILES {
        return Err(format!(
            "[world.tiles] count {} exceeds MAX_EGW_TILES ({MAX_EGW_TILES})",
            tiles.len()
        ));
    }
    for (i, tile) in tiles.iter().enumerate() {
        let at = |msg: String| format!("[[world.tiles]] #{}: {msg}", i + 1);
        if !tile.tile_size.is_finite() || tile.tile_size <= 0.0 {
            return Err(at(format!(
                "tile_size must be finite and positive, got {}",
                tile.tile_size
            )));
        }
        let max_xy = [
            tile.origin_xy[0] + tile.tile_size,
            tile.origin_xy[1] + tile.tile_size,
        ];
        check_bounds2("bounds", tile.origin_xy, max_xy).map_err(&at)?;

        for (j, prev) in tiles[..i].iter().enumerate() {
            let b_min = prev.origin_xy;
            let b_max = [b_min[0] + prev.tile_size, b_min[1] + prev.tile_size];
            if tile.origin_xy[0] < b_max[0]
                && b_min[0] < max_xy[0]
                && tile.origin_xy[1] < b_max[1]
                && b_min[1] < max_xy[1]
            {
                return Err(at(format!("overlaps tile #{}", j + 1)));
            }
        }

        let source_count = usize::from(tile.height_file.is_some())
            + usize::from(tile.heightmap.is_some())
            + usize::from(tile.flat_height.is_some())
            + usize::from(tile.samples.is_some());
        if source_count != 1 {
            return Err(at(
                "must specify exactly one of height_file, heightmap, flat_height, or samples"
                    .to_owned(),
            ));
        }

        if let Some(path) = &tile.height_file {
            if !is_relative_inside(path) {
                return Err(at(format!(
                    "height_file '{}' must be a relative path inside the pack",
                    path.display()
                )));
            }
            if !has_extension_ci(path, "ehf") {
                return Err(at(format!(
                    "height_file '{}' must end in .ehf",
                    path.display()
                )));
            }
            if let Some(res) = tile.resolution {
                check_tile_resolution(res).map_err(&at)?;
            }
            if let Some(min_z) = tile.min_z
                && !is_valid_coord(min_z)
            {
                return Err(at(format!("min_z {min_z} exceeds ±{EGW_HARD_COORD_BOUND}")));
            }
            if let Some(max_z) = tile.max_z
                && !is_valid_coord(max_z)
            {
                return Err(at(format!("max_z {max_z} exceeds ±{EGW_HARD_COORD_BOUND}")));
            }
            if let (Some(min_z), Some(max_z)) = (tile.min_z, tile.max_z)
                && min_z > max_z
            {
                return Err(at(format!("inverted elevation bounds [{min_z}, {max_z}]")));
            }
        } else if let Some(path) = &tile.heightmap {
            if !is_relative_inside(path) {
                return Err(at(format!(
                    "heightmap '{}' must be a relative path inside the pack",
                    path.display()
                )));
            }
            if !is_heightmap_ext(path) {
                return Err(at(format!(
                    "heightmap '{}' must end in .png or .r16",
                    path.display()
                )));
            }
            if let Some(res) = tile.resolution {
                check_tile_resolution(res).map_err(&at)?;
            }
            let min_z = tile
                .min_z
                .ok_or_else(|| at("heightmap requires min_z".to_owned()))?;
            let max_z = tile
                .max_z
                .ok_or_else(|| at("heightmap requires max_z".to_owned()))?;
            if !is_valid_coord(min_z) || !is_valid_coord(max_z) {
                return Err(at(format!(
                    "elevation bounds [{min_z}, {max_z}] must be finite and within \
                     ±{EGW_HARD_COORD_BOUND}"
                )));
            }
            if min_z >= max_z {
                return Err(at(format!(
                    "heightmap min_z ({min_z}) must be strictly less than max_z ({max_z})"
                )));
            }
        } else if let Some(flat_z) = tile.flat_height {
            if !is_valid_coord(flat_z) {
                return Err(at(format!(
                    "flat_height {flat_z} must be finite and within ±{EGW_HARD_COORD_BOUND}"
                )));
            }
            let res = tile.resolution.unwrap_or(2);
            check_tile_resolution(res).map_err(&at)?;
            let min_z = tile.min_z.unwrap_or(flat_z);
            let max_z = tile.max_z.unwrap_or(flat_z);
            if !is_valid_coord(min_z) || !is_valid_coord(max_z) || min_z > flat_z || flat_z > max_z
            {
                return Err(at(format!(
                    "flat_height {flat_z} must lie within [{min_z}, {max_z}]"
                )));
            }
        } else if let Some(samples) = &tile.samples {
            let res = tile
                .resolution
                .ok_or_else(|| at("samples requires resolution".to_owned()))?;
            check_tile_resolution(res).map_err(&at)?;
            let min_z = tile
                .min_z
                .ok_or_else(|| at("samples requires min_z".to_owned()))?;
            let max_z = tile
                .max_z
                .ok_or_else(|| at("samples requires max_z".to_owned()))?;
            if !is_valid_coord(min_z) || !is_valid_coord(max_z) || min_z > max_z {
                return Err(at(format!(
                    "invalid elevation bounds [{min_z}, {max_z}] \
                     (must be within ±{EGW_HARD_COORD_BOUND})"
                )));
            }
            let expected = (res as usize)
                .checked_mul(res as usize)
                .ok_or_else(|| at("resolution sample count overflow".to_owned()))?;
            if samples.len() != expected {
                return Err(at(format!(
                    "expected {expected} samples for resolution {res}x{res}, got {}",
                    samples.len()
                )));
            }
        }

        if let Some(splat) = &tile.splat_path {
            check_pk3_path(splat).map_err(|m| at(format!("splat_path: {m}")))?;
        }
        if let Some(cutout_path) = &tile.cutout_mask {
            if !is_relative_inside(cutout_path) {
                return Err(at(format!(
                    "cutout_mask '{}' must be a relative path inside the pack",
                    cutout_path.display()
                )));
            }
            if !has_extension_ci(cutout_path, "png") && !has_extension_ci(cutout_path, "ecm1") {
                return Err(at(format!(
                    "cutout_mask '{}' must end in .png or .ecm1",
                    cutout_path.display()
                )));
            }
        }
        if tile.material_layers.len() > MAX_WORLD_MATERIAL_LAYERS_PER_TILE {
            return Err(at(format!(
                "material_layers count {} exceeds limit ({MAX_WORLD_MATERIAL_LAYERS_PER_TILE})",
                tile.material_layers.len()
            )));
        }
        for (layer_idx, layer) in tile.material_layers.iter().enumerate() {
            if layer.trim().is_empty() {
                return Err(at(format!(
                    "material_layers[{}] must not be empty",
                    layer_idx + 1
                )));
            }
        }
    }
    Ok(())
}

fn check_tile_resolution(res: u32) -> Result<(), String> {
    if res < 2 {
        return Err(format!("resolution {res} must be at least 2"));
    }
    if res > MAX_EGW_TILE_RESOLUTION {
        return Err(format!(
            "resolution {res} exceeds MAX_EGW_TILE_RESOLUTION ({MAX_EGW_TILE_RESOLUTION})"
        ));
    }
    Ok(())
}

fn validate_world_materials(materials: &[WorldMaterialSpec]) -> Result<(), String> {
    if materials.len() > MAX_WORLD_MATERIALS {
        return Err(format!(
            "[world.materials] count {} exceeds limit ({MAX_WORLD_MATERIALS})",
            materials.len()
        ));
    }
    let mut seen_names = BTreeSet::new();
    for (i, mat) in materials.iter().enumerate() {
        let at = |msg: String| format!("[[world.materials]] #{} ({}): {msg}", i + 1, mat.name);
        if mat.name.trim().is_empty() {
            return Err(at("name must not be empty".to_owned()));
        }
        if !seen_names.insert(mat.name.trim().to_ascii_lowercase()) {
            return Err(at("duplicate material name".to_owned()));
        }
        check_pk3_path(&mat.fallback_path).map_err(|m| at(format!("fallback_path: {m}")))?;
        for (field, opt) in [
            ("ktx2_path", &mat.ktx2_path),
            ("normal_ktx2_path", &mat.normal_ktx2_path),
            ("normal_fallback_path", &mat.normal_fallback_path),
        ] {
            if let Some(path) = opt {
                check_pk3_path(path).map_err(|m| at(format!("{field}: {m}")))?;
            }
        }
        if let Some(size) = mat.uv_world_size {
            let range = etgold_bsp::egw::MIN_EGW_MATERIAL_UV_WORLD_SIZE
                ..=etgold_bsp::egw::MAX_EGW_MATERIAL_UV_WORLD_SIZE;
            if !range.contains(&size) {
                return Err(at(format!(
                    "uv_world_size {size} must be in [{}, {}] units",
                    range.start(),
                    range.end()
                )));
            }
        }
    }
    Ok(())
}

fn validate_world_instances(instances: &[WorldInstanceSpec]) -> Result<(), String> {
    if instances.len() > MAX_EGW_INSTANCES {
        return Err(format!(
            "[world.instances] count {} exceeds MAX_EGW_INSTANCES ({MAX_EGW_INSTANCES})",
            instances.len()
        ));
    }
    for (i, inst) in instances.iter().enumerate() {
        let at = |msg: String| format!("[[world.instances]] #{} ({}): {msg}", i + 1, inst.model);
        check_pk3_path(&inst.model).map_err(|m| at(format!("model: {m}")))?;
        check_vec3_bound("origin", inst.origin).map_err(&at)?;
        if !inst.angles_deg.iter().all(|v| v.is_finite()) {
            return Err(at("angles_deg must be finite".to_owned()));
        }
        if !inst.scale.is_finite() || inst.scale <= 0.0 {
            return Err(at(format!(
                "scale must be finite and positive, got {}",
                inst.scale
            )));
        }
        if inst.lod1_model.is_some() && !inst.lod_models.is_empty() {
            return Err(at("cannot set both lod1_model and lod_models".to_owned()));
        }
        if inst.lod1_distance.is_some() && inst.lod1_model.is_none() {
            return Err(at("lod1_distance requires lod1_model".to_owned()));
        }
        if let Some(lod1) = &inst.lod1_model {
            check_pk3_path(lod1).map_err(|m| at(format!("lod1_model: {m}")))?;
            let dist = inst.lod1_distance.unwrap_or(DEFAULT_WORLD_LOD1_DISTANCE);
            if !dist.is_finite() || dist <= 0.0 {
                return Err(at(format!(
                    "lod1_distance must be finite and positive, got {dist}"
                )));
            }
        }
        if inst.lod_models.len() > MAX_EGW_LODS_PER_INSTANCE {
            return Err(at(format!(
                "lod_models count {} exceeds MAX_EGW_LODS_PER_INSTANCE \
                 ({MAX_EGW_LODS_PER_INSTANCE})",
                inst.lod_models.len()
            )));
        }
        for (lod_idx, lod) in inst.lod_models.iter().enumerate() {
            check_pk3_path(&lod.model)
                .map_err(|m| at(format!("lod_models[{}].model: {m}", lod_idx + 1)))?;
            if !lod.max_distance.is_finite() || lod.max_distance <= 0.0 {
                return Err(at(format!(
                    "lod_models[{}].max_distance must be finite and positive",
                    lod_idx + 1
                )));
            }
        }
    }
    Ok(())
}

fn validate_world_scatter(rules: &[WorldScatterSpec]) -> Result<(), String> {
    for (i, rule) in rules.iter().enumerate() {
        let tag = rule
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|n| format!(" ({n})"))
            .unwrap_or_default();
        let at = |msg: String| format!("[[world.scatter]] #{}{tag}: {msg}", i + 1);

        if rule.props.is_empty() {
            return Err(at("props must contain at least one entry".to_owned()));
        }
        if !rule.min_spacing.is_finite() || rule.min_spacing < 1.0 {
            return Err(at(format!(
                "min_spacing must be finite and at least 1.0, got {}",
                rule.min_spacing
            )));
        }
        if !rule.density.is_finite() || rule.density <= 0.0 || rule.density > 1.0 {
            return Err(at(format!(
                "density must be finite and in (0.0, 1.0], got {}",
                rule.density
            )));
        }
        if !rule.min_slope_deg.is_finite()
            || !rule.max_slope_deg.is_finite()
            || !(0.0..=90.0).contains(&rule.min_slope_deg)
            || !(0.0..=90.0).contains(&rule.max_slope_deg)
            || rule.min_slope_deg > rule.max_slope_deg
        {
            return Err(at(format!(
                "slope bounds [{}, {}] must be in 0..=90 degrees with \
                 min_slope_deg <= max_slope_deg",
                rule.min_slope_deg, rule.max_slope_deg
            )));
        }
        if let Some(min_z) = rule.min_z
            && !is_valid_coord(min_z)
        {
            return Err(at(format!("min_z {min_z} exceeds ±{EGW_HARD_COORD_BOUND}")));
        }
        if let Some(max_z) = rule.max_z
            && !is_valid_coord(max_z)
        {
            return Err(at(format!("max_z {max_z} exceeds ±{EGW_HARD_COORD_BOUND}")));
        }
        if let (Some(min_z), Some(max_z)) = (rule.min_z, rule.max_z)
            && min_z > max_z
        {
            return Err(at(format!("inverted elevation bounds [{min_z}, {max_z}]")));
        }
        let [s_min, s_max] = rule.scale_range;
        if !s_min.is_finite() || !s_max.is_finite() || s_min <= 0.0 || s_min > s_max {
            return Err(at(format!(
                "scale_range [{s_min}, {s_max}] must be finite, positive, and min <= max"
            )));
        }
        if !is_valid_coord(rule.z_offset) {
            return Err(at(format!(
                "z_offset {} must be finite and within ±{EGW_HARD_COORD_BOUND}",
                rule.z_offset
            )));
        }
        if !rule.clearance.is_finite()
            || rule.clearance < 0.0
            || rule.clearance > EGW_HARD_COORD_BOUND
        {
            return Err(at(format!(
                "clearance {} must be finite and in 0..={EGW_HARD_COORD_BOUND}",
                rule.clearance
            )));
        }
        if let Some(ch) = rule.splat_channel
            && ch > 3
        {
            return Err(at(format!("splat_channel {ch} must be in 0..=3")));
        }
        for (field, opt_path) in [
            ("density_mask", &rule.density_mask),
            ("exclusion_mask", &rule.exclusion_mask),
        ] {
            if let Some(path) = opt_path {
                if !is_relative_inside(path) {
                    return Err(at(format!(
                        "{field} '{}' must be a relative path inside the pack",
                        path.display()
                    )));
                }
                if !is_raster_image_ext(path) {
                    return Err(at(format!(
                        "{field} '{}' must end in .png, .tga, .jpg, or .jpeg",
                        path.display()
                    )));
                }
            }
        }
        match (rule.bounds_mins, rule.bounds_maxs) {
            (Some(lo), Some(hi)) => {
                check_bounds2("bounds", lo, hi).map_err(&at)?;
                if lo[0] >= hi[0] || lo[1] >= hi[1] {
                    return Err(at("bounds_mins must be < bounds_maxs".to_owned()));
                }
            }
            (None, None) => {}
            _ => {
                return Err(at("bounds_mins and bounds_maxs must both be set".to_owned()));
            }
        }
        for (prop_idx, prop) in rule.props.iter().enumerate() {
            let pat = |msg: String| at(format!("props[{}] ({}): {msg}", prop_idx + 1, prop.model));
            check_pk3_path(&prop.model).map_err(|m| pat(format!("model: {m}")))?;
            if !prop.weight.is_finite() || prop.weight <= 0.0 {
                return Err(pat(format!(
                    "weight must be finite and positive, got {}",
                    prop.weight
                )));
            }
            if prop.lod1_dist.is_some() && prop.lod1_model.is_none() {
                return Err(pat("lod1_dist requires lod1_model".to_owned()));
            }
            if let Some(lod1) = &prop.lod1_model {
                check_pk3_path(lod1).map_err(|m| pat(format!("lod1_model: {m}")))?;
                let dist = prop.lod1_dist.unwrap_or(DEFAULT_WORLD_LOD1_DISTANCE);
                if !dist.is_finite() || dist <= 0.0 {
                    return Err(pat(format!(
                        "lod1_dist must be finite and positive, got {dist}"
                    )));
                }
            }
        }
    }
    Ok(())
}

fn validate_world_territories(world: &WorldSpec) -> Result<(), String> {
    if world.territories.len() > MAX_EGW_TERRITORIES {
        return Err(format!(
            "[world.territories] count {} exceeds MAX_EGW_TERRITORIES ({MAX_EGW_TERRITORIES})",
            world.territories.len()
        ));
    }
    if world.territory_links.len() > MAX_WORLD_TERRITORY_LINKS {
        return Err(format!(
            "[world] territory_links count {} exceeds limit ({MAX_WORLD_TERRITORY_LINKS})",
            world.territory_links.len()
        ));
    }
    let mut seen_ids = BTreeSet::new();
    let mut has_axis_hq = false;
    let mut has_allies_hq = false;
    for (i, t) in world.territories.iter().enumerate() {
        let label = format!("[[world.territories]] #{}", i + 1);
        let id = check_region_id(&t.id, &label)?;
        if !seen_ids.insert(id) {
            return Err(format!("{label}: duplicate territory id '{id}'"));
        }
        if t.name.trim().is_empty() {
            return Err(format!("{label} ('{id}'): name must not be empty"));
        }
        check_bounds3(&format!("{label} ('{id}')"), t.mins, t.maxs)?;
        if let Some(team) = &t.is_hq_team {
            let trimmed = team.trim();
            if trimmed.eq_ignore_ascii_case("axis") {
                has_axis_hq = true;
            } else if trimmed.eq_ignore_ascii_case("allies") {
                has_allies_hq = true;
            } else {
                return Err(format!(
                    "{label} ('{id}'): invalid is_hq_team '{trimmed}' (expected 'axis' or 'allies')"
                ));
            }
        }
    }
    for (i, [from, to]) in world.territory_links.iter().enumerate() {
        let label = format!("[world] territory_links[{}]", i + 1);
        let a = check_region_id(from, &label)?;
        let b = check_region_id(to, &label)?;
        if a == b {
            return Err(format!("{label}: cannot link region '{a}' to itself"));
        }
        if world.trenchbroom_map.is_none() {
            if !seen_ids.contains(a) {
                return Err(format!("{label}: unknown territory '{a}'"));
            }
            if !seen_ids.contains(b) {
                return Err(format!("{label}: unknown territory '{b}'"));
            }
        }
    }
    if world.trenchbroom_map.is_none()
        && !world.territories.is_empty()
        && (!has_axis_hq || !has_allies_hq)
    {
        return Err(format!(
            "[world.territories] requires both an Axis HQ and an Allies HQ \
             (axis_hq={has_axis_hq}, allies_hq={has_allies_hq})"
        ));
    }
    Ok(())
}

fn validate_world_vehicles(vehicles: &[WorldVehicleSpec]) -> Result<(), String> {
    if vehicles.len() > MAX_WORLD_VEHICLES {
        return Err(format!(
            "[[world.vehicles]] count {} exceeds limit ({MAX_WORLD_VEHICLES})",
            vehicles.len()
        ));
    }
    let mut seen_paths = BTreeSet::new();
    for (i, entry) in vehicles.iter().enumerate() {
        let label = format!("[[world.vehicles]] #{}", i + 1);
        if !is_relative_inside(&entry.definition) {
            return Err(format!(
                "{label}: definition '{}' must be a relative path inside the pack",
                entry.definition.display()
            ));
        }
        let file_name = entry
            .definition
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if !file_name.to_ascii_lowercase().ends_with(".vehicle.toml")
            || file_name.len() <= ".vehicle.toml".len()
        {
            return Err(format!(
                "{label}: definition '{}' must end in <name>.vehicle.toml",
                entry.definition.display()
            ));
        }
        let norm = entry
            .definition
            .components()
            .filter_map(|c| match c {
                Component::Normal(p) => p.to_str(),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/")
            .to_ascii_lowercase();
        if !seen_paths.insert(norm) {
            return Err(format!(
                "{label}: duplicate vehicle definition '{}'",
                entry.definition.display()
            ));
        }
    }
    Ok(())
}

/// Whether `path` is relative and never leaves its base directory.
pub(crate) fn is_relative_inside(path: &Path) -> bool {
    path.components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
        && path.components().any(|c| matches!(c, Component::Normal(_)))
}

/// Checks a pk3-internal path: relative, `/`-separated, printable ASCII, no `..`.
pub(crate) fn check_pk3_path(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err("empty path".to_owned());
    }
    if !path.bytes().all(|b| b.is_ascii_graphic() || b == b' ') {
        return Err(format!("'{path}' must be printable ASCII"));
    }
    if path.contains('\\') || path.starts_with('/') || path.ends_with('/') {
        return Err(format!("'{path}' must be a relative path using '/'"));
    }
    if path
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(format!("'{path}' has an empty, '.' or '..' component"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_skin_override_fields() {
        let text = r#"
[pack]
name = "p"
version = 1

[[model]]
src = "hat.glb"
out = "models/players/temperate/axis/helmet.md3"
shader_prefix = "models/p/hat"
surface_name = "helmet"
skin_shaders = ["models/players/temperate/axis/medic/helmet"]
"#;
        let m = Manifest::parse(text, Path::new("pack.toml")).expect("parse");
        assert_eq!(m.model[0].surface_name.as_deref(), Some("helmet"));
        assert_eq!(m.model[0].skin_shaders.len(), 1);
        for bad in [
            "surface_name = \"Helmet\"",
            "surface_name = \"\"",
            "skin_shaders = [\"models/x.tga\"]",
            "skin_shaders = [\"../x\"]",
        ] {
            let text = format!(
                "[pack]\nname = \"p\"\nversion = 1\n[[model]]\nsrc = \"a.glb\"\n\
                 out = \"x.md3\"\nshader_prefix = \"s\"\n{bad}\n"
            );
            assert!(
                Manifest::parse(&text, Path::new("pack.toml")).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn parses_the_documented_example() {
        let text = r#"
[pack]
name = "zz_etgold_xmas"
version = 1

[[model]]
src = "src/models/present.glb"
out = "models/multiplayer/medpack/medpack.md3"
shader_prefix = "models/etgold_xmas/present"
fit_width = 26.0
face = "+Z"
offset = [0.0, 0.0, 1.5]
"#;
        let m = Manifest::parse(text, Path::new("pack.toml")).expect("parse");
        assert_eq!(m.pack.name, "zz_etgold_xmas");
        assert_eq!(m.model.len(), 1);
        assert_eq!(m.model[0].face, Face::PosZ);
        assert_eq!(m.model[0].fit_width, Some(26.0));
        assert_eq!(m.model[0].texture_format, TextureFormat::Tga);
    }

    #[test]
    fn rejects_bad_values() {
        let base = "[pack]\nname = \"p\"\nversion = 1\n[[model]]\nsrc = \"a.glb\"\n";
        for extra in [
            "out = \"../x.md3\"\nshader_prefix = \"s\"",
            "out = \"x.mdc\"\nshader_prefix = \"s\"",
            "out = \"x.md3\"\nshader_prefix = \"s.tga\"",
            "out = \"x.md3\"\nshader_prefix = \"s\"\nfit_width = -1.0",
            "out = \"x.md3\"\nshader_prefix = \"s\"\nface = \"+Y\"",
            "out = \"x.md3\"\nshader_prefix = \"s\"\nunknown = 1",
        ] {
            assert!(
                Manifest::parse(&format!("{base}{extra}\n"), Path::new("p")).is_err(),
                "{extra}"
            );
        }
        assert!(Manifest::parse("[pack]\nname = \"a b\"\nversion = 1\n", Path::new("p")).is_err());
    }

    #[test]
    fn parses_valid_world_manifest() {
        let text = r#"
[pack]
name = "custom_valley"
version = 2

[world]
map = "custom_valley"
trenchbroom_map = "maps/custom_valley.map"
command_map = "levelshots/custom_valley_cc.tga"
command_map_mins = [-4096.0, -4096.0]
command_map_maxs = [4096.0, 4096.0]
include_vehicles = true
allow_stock_models = true
allow_stock_paths = ["textures/temperate_sd/"]

[world.sun]
direction = [-0.4, -0.3, -0.86]
color = [1.0, 0.95, 0.88]
intensity = 3.0
ambient = [0.25, 0.28, 0.32]

[world.collision_proxies]
"models/mapobjects/sandbags/sandbags.md3" = "collision/sandbags_col.glb"

[[world.tiles]]
origin_xy = [-4096.0, -4096.0]
tile_size = 4096.0
flat_height = 0.0
resolution = 5
splat_path = "maps/custom_valley/splat_0.tga"
material_layers = ["terrain/dirt", "terrain/grass"]

[[world.tiles]]
origin_xy = [0.0, -4096.0]
tile_size = 4096.0
height_file = "terrain/tile_1.ehf"

[[world.materials]]
name = "terrain/dirt"
fallback_path = "textures/temperate_sd/dirt3"

[[world.instances]]
model = "models/custom_valley/barn.glb"
origin = [512.0, 256.0, 0.0]
angles_deg = [0.0, 90.0, 0.0]
scale = 1.25
lod1_model = "models/custom_valley/barn_lod1.glb"
lod1_distance = 6144.0

[[world.territories]]
id = "axis_hq"
name = "Axis HQ"
mins = [-4096.0, -1024.0, -64.0]
maxs = [-2048.0, 1024.0, 512.0]
is_hq_team = "axis"

[[world.territories]]
id = "allies_hq"
name = "Allies HQ"
mins = [2048.0, -1024.0, -64.0]
maxs = [4096.0, 1024.0, 512.0]
is_hq_team = "allies"
"#;
        let m = Manifest::parse(text, Path::new("pack.toml")).expect("valid world manifest");
        let w = m.world.as_ref().expect("world table");
        assert_eq!(w.map, "custom_valley");
        assert_eq!(w.tiles.len(), 2);
        assert_eq!(w.materials.len(), 1);
        assert_eq!(w.instances.len(), 1);
        assert_eq!(w.territories.len(), 2);
        assert!(w.include_vehicles);
        assert!(w.allow_stock_models);
        assert_eq!(w.collision_proxies.len(), 1);
    }

    #[test]
    fn rejects_invalid_world_manifest_paths_bounds_conflicts_and_limits() {
        let check_err = |body: &str, needle: &str| {
            let text = format!("[pack]\nname = \"w\"\nversion = 1\n{body}\n");
            let Err(err) = Manifest::parse(&text, Path::new("pack.toml")) else {
                panic!("expected error containing '{needle}' for:\n{body}");
            };
            assert!(
                err.to_string().contains(needle),
                "expected '{needle}' in '{err}'"
            );
        };

        // Bad map stem / traversal / extension
        check_err("[world]\nmap = \"../evil\"", "map");
        check_err("[world]\nmap = \"a/b\"", "map");
        check_err(
            "[world]\nmap = \"ok\"\ntrenchbroom_map = \"../outside.map\"",
            "relative path inside the pack",
        );
        check_err(
            "[world]\nmap = \"ok\"\ntrenchbroom_map = \"maps/ok.bsp\"",
            "must end in .map",
        );

        // Command map bounds & missing pairs
        check_err(
            "[world]\nmap = \"ok\"\ncommand_map = \"levelshots/ok.tga\"",
            "command_map_mins",
        );
        check_err(
            "[world]\nmap = \"ok\"\ncommand_map_mins = [-10.0, -10.0]\n\
             command_map_maxs = [10.0, 10.0]",
            "without command_map",
        );
        check_err(
            "[world]\nmap = \"ok\"\ncommand_map = \"levelshots/ok.tga\"\n\
             command_map_mins = [-70000.0, -10.0]\ncommand_map_maxs = [10.0, 10.0]",
            "65536",
        );

        // Tile conflicts, overlaps & resolution limits
        check_err(
            "[world]\nmap = \"ok\"\n[[world.tiles]]\norigin_xy = [0.0, 0.0]\ntile_size = 1024.0",
            "exactly one of height_file, heightmap, flat_height, or samples",
        );
        check_err(
            "[world]\nmap = \"ok\"\n[[world.tiles]]\norigin_xy = [0.0, 0.0]\ntile_size = 1024.0\n\
             flat_height = 0.0\nheight_file = \"t.ehf\"",
            "exactly one of height_file, heightmap, flat_height, or samples",
        );
        check_err(
            "[world]\nmap = \"ok\"\n[[world.tiles]]\norigin_xy = [0.0, 0.0]\ntile_size = 1024.0\n\
             flat_height = 0.0\nresolution = 2000",
            "MAX_EGW_TILE_RESOLUTION",
        );
        check_err(
            "[world]\nmap = \"ok\"\n[[world.tiles]]\norigin_xy = [0.0, 0.0]\ntile_size = 1024.0\n\
             flat_height = 0.0\n[[world.tiles]]\norigin_xy = [512.0, 512.0]\ntile_size = 1024.0\n\
             flat_height = 0.0",
            "overlaps",
        );

        // Instance out-of-bounds, bad path, conflicting LODs, too many LODs
        check_err(
            "[world]\nmap = \"ok\"\n[[world.instances]]\nmodel = \"/abs/prop.glb\"\n\
             origin = [0.0, 0.0, 0.0]",
            "relative path",
        );
        check_err(
            "[world]\nmap = \"ok\"\n[[world.instances]]\nmodel = \"models/p.glb\"\n\
             origin = [70000.0, 0.0, 0.0]",
            "65536",
        );
        check_err(
            "[world]\nmap = \"ok\"\n[[world.instances]]\nmodel = \"models/p.glb\"\n\
             origin = [0.0, 0.0, 0.0]\nlod1_model = \"models/p1.glb\"\n\
             [[world.instances.lod_models]]\nmax_distance = 1000.0\nmodel = \"models/p2.glb\"",
            "cannot set both lod1_model and lod_models",
        );
        let too_many_lods = (0..=MAX_EGW_LODS_PER_INSTANCE)
            .map(|i| {
                format!(
                    "[[world.instances.lod_models]]\nmax_distance = {}.0\nmodel = \"m{i}.glb\"\n",
                    (i + 1) * 500
                )
            })
            .collect::<String>();
        check_err(
            &format!(
                "[world]\nmap = \"ok\"\n[[world.instances]]\nmodel = \"m.glb\"\n\
                 origin = [0.0, 0.0, 0.0]\n{too_many_lods}"
            ),
            "MAX_EGW_LODS_PER_INSTANCE",
        );

        // Collision proxy conflict / bad extension
        check_err(
            "[world]\nmap = \"ok\"\n[world.collision_proxies]\n\
             \"models/a.md3\" = \"col/a.obj\"",
            "must end in .glb",
        );
        check_err(
            "[world]\nmap = \"ok\"\n[world.collision_proxies]\n\
             \"models/a.md3\" = \"col/a.glb\"\n\"Models/A.md3\" = \"col/b.glb\"",
            "case-insensitive",
        );

        // Arena metadata & levelshot validation (#148) and auto command map partial bounds (#145)
        check_err(
            "[world]\nmap = \"ok\"\ncommand_map = \"auto\"\ncommand_map_mins = [-10.0, -10.0]",
            "command_map_mins and command_map_maxs",
        );
        check_err("[world]\nmap = \"ok\"\ntitle = \"   \"", "title");
        check_err(
            "[world]\nmap = \"ok\"\ngametypes = [\"wolfmp bad\"]",
            "gametypes",
        );
        check_err("[world]\nmap = \"ok\"\ntimelimit = 0", "timelimit");
        check_err(
            "[world]\nmap = \"ok\"\nlevelshot = \"../bad.tga\"",
            "relative path inside the pack",
        );
        check_err(
            "[world]\nmap = \"ok\"\nlevelshot = \"levelshots/ok.bmp\"",
            ".tga, .jpg, .jpeg, or .png",
        );
    }

    #[test]
    fn parses_auto_command_map_and_arena_metadata_fields() {
        let text = r#"
[pack]
name = "alpine_pass"
version = 1

[world]
map = "alpine_pass"
title = "Alpine Pass"
description = "Fight across the ridge."
gametypes = ["wolfmp", "wolfsw"]
axis_respawntime = 20
allied_respawntime = 18
timelimit = 30
levelshot = "assets/alpine_pass.png"
command_map = "auto"

[world.sun]
intensity = 2.5
"#;
        let m = Manifest::parse(text, Path::new("pack.toml")).expect("parse");
        let w = m.world.as_ref().expect("world");
        assert_eq!(w.title.as_deref(), Some("Alpine Pass"));
        assert_eq!(w.gametypes, vec!["wolfmp", "wolfsw"]);
        assert_eq!(w.timelimit, Some(30));
        assert_eq!(w.command_map.as_deref(), Some("auto"));
        assert_eq!(w.sun.intensity, Some(2.5));
        assert_eq!(w.sun.direction, None);
    }

    #[test]
    fn parses_and_validates_heightmap_and_scatter_manifest_rules() {
        let text = r#"
[pack]
name = "forest_basin"
version = 1

[world]
map = "forest_basin"

[world.heightmap]
image = "terrain/height.png"
origin_xy = [-4096.0, -4096.0]
world_size = 8192.0
tiles_per_side = 2
min_z = -128.0
max_z = 512.0
tile_resolution = 65
splat_image = "terrain/splat.png"
material_layers = ["terrain/dirt", "terrain/grass"]

[[world.scatter]]
name = "pines"
seed = 42
density_mask = "terrain/forest_mask.png"
splat_channel = 1
exclusion_mask = "terrain/no_trees.png"
min_spacing = 160.0
density = 0.8
max_count = 500
min_slope_deg = 0.0
max_slope_deg = 28.0
min_z = 0.0
max_z = 400.0
scale_range = [0.8, 1.3]
z_offset = -8.0
clearance = 128.0

[[world.scatter.props]]
model = "models/foliage/pine_a.glb"
weight = 2.0
lod1_model = "models/foliage/pine_a_lod1.glb"
lod1_dist = 3072.0
gameplay_occluder = true

[[world.scatter.props]]
model = "models/foliage/pine_b.glb"
weight = 1.0
"#;
        let m = Manifest::parse(text, Path::new("pack.toml")).expect("parse");
        let w = m.world.as_ref().expect("world");
        let hm = w.heightmap.as_ref().expect("heightmap");
        assert_eq!(hm.tiles_per_side, 2);
        assert_eq!(hm.resolved_sizes(), (4096.0, 8192.0));
        assert_eq!(w.scatter.len(), 1);
        assert_eq!(w.scatter[0].props.len(), 2);
        assert_eq!(w.scatter[0].splat_channel, Some(1));
        assert_eq!(w.scatter[0].z_offset, -8.0);

        let check_err = |body: &str, needle: &str| {
            let full = format!("[pack]\nname = \"w\"\nversion = 1\n{body}\n");
            let Err(err) = Manifest::parse(&full, Path::new("pack.toml")) else {
                panic!("expected error containing '{needle}' for:\n{body}");
            };
            assert!(
                err.to_string().contains(needle),
                "expected '{needle}' in '{err}'"
            );
        };

        // Inverted min_z >= max_z on [world.heightmap]
        check_err(
            "[world]\nmap = \"ok\"\n[world.heightmap]\nimage = \"h.png\"\n\
             origin_xy = [0.0, 0.0]\nworld_size = 1024.0\nmin_z = 100.0\nmax_z = 100.0",
            "strictly less than max_z",
        );
        // Both [world.heightmap] and [[world.tiles]] rejected
        check_err(
            "[world]\nmap = \"ok\"\n[world.heightmap]\nimage = \"h.r16\"\n\
             origin_xy = [0.0, 0.0]\nworld_size = 1024.0\nmin_z = 0.0\nmax_z = 256.0\n\
             [[world.tiles]]\norigin_xy = [0.0, 0.0]\ntile_size = 1024.0\nflat_height = 0.0",
            "cannot specify both [world.heightmap] and [[world.tiles]]",
        );
        // Invalid splat_channel > 3 and empty props on [[world.scatter]]
        check_err(
            "[world]\nmap = \"ok\"\n[[world.scatter]]\nsplat_channel = 4\n\
             [[world.scatter.props]]\nmodel = \"models/t.glb\"",
            "splat_channel",
        );
        check_err(
            "[world]\nmap = \"ok\"\n[[world.scatter]]\nprops = []",
            "at least one entry",
        );
        check_err(
            "[world]\nmap = \"ok\"\n[[world.scatter]]\nmin_slope_deg = 40.0\n\
             max_slope_deg = 20.0\n[[world.scatter.props]]\nmodel = \"models/t.glb\"",
            "slope bounds",
        );
    }

    #[test]
    fn world_bounds_parsing_and_validation() {
        let clip_text = r#"
[pack]
name = "bounds_pack"
version = 1

[world]
map = "open_valley"

[world.heightmap]
image = "terrain/h.png"
origin_xy = [-4096.0, -4096.0]
world_size = 8192.0
min_z = -128.0
max_z = 1024.0

[world.bounds]
mode = "clip_wall"
inset = 256.0
wall_height_min = -512.0
wall_height_max = 4096.0
"#;
        let parsed = Manifest::parse(clip_text, Path::new("pack.toml")).expect("parse clip_wall");
        let bounds = parsed
            .world
            .as_ref()
            .and_then(|w| w.bounds.as_ref())
            .expect("bounds");
        assert_eq!(bounds.mode, WorldBoundsMode::ClipWall);
        assert_eq!(bounds.inset, 256.0);
        assert_eq!(
            bounds.return_timeout_secs,
            DEFAULT_WORLD_BOUNDS_RETURN_TIMEOUT_SECS
        );
        assert_eq!(bounds.wall_height_min, Some(-512.0));
        assert_eq!(bounds.wall_height_max, Some(4096.0));

        let oob_text = r#"
[pack]
name = "bounds_oob"
version = 1

[world]
map = "open_valley"

[world.bounds]
mode = "out_of_bounds"
inset = 512.0
return_timeout_secs = 8.0
mins_xy = [-8192.0, -8192.0]
maxs_xy = [8192.0, 8192.0]
"#;
        let oob = Manifest::parse(oob_text, Path::new("pack.toml")).expect("parse out_of_bounds");
        let oob_b = oob
            .world
            .as_ref()
            .and_then(|w| w.bounds.as_ref())
            .expect("bounds");
        assert_eq!(oob_b.mode, WorldBoundsMode::OutOfBounds);
        assert_eq!(oob_b.return_timeout_secs, 8.0);

        let check_err = |body: &str, needle: &str| {
            let full = format!("[pack]\nname = \"b\"\nversion = 1\n{body}\n");
            let Err(err) = Manifest::parse(&full, Path::new("pack.toml")) else {
                panic!("expected error containing '{needle}' for:\n{body}");
            };
            assert!(
                err.to_string().contains(needle),
                "expected '{needle}' in '{err}'"
            );
        };

        // Negative inset rejected.
        check_err(
            "[world]\nmap = \"ok\"\n[world.bounds]\nmode = \"clip_wall\"\ninset = -16.0",
            "inset must be finite",
        );
        // Inset collapsing playable interior rejected.
        check_err(
            "[world]\nmap = \"ok\"\n[world.bounds]\nmode = \"clip_wall\"\n\
             mins_xy = [-512.0, -512.0]\nmaxs_xy = [512.0, 512.0]\ninset = 512.0",
            "collapses playable extent",
        );
        // Inverted mins_xy / maxs_xy rejected.
        check_err(
            "[world]\nmap = \"ok\"\n[world.bounds]\nmode = \"both\"\n\
             mins_xy = [1024.0, -512.0]\nmaxs_xy = [-1024.0, 512.0]",
            "inverted 2D bounds",
        );
        // Unpaired mins_xy rejected.
        check_err(
            "[world]\nmap = \"ok\"\n[world.bounds]\nmins_xy = [-512.0, -512.0]",
            "must both be set",
        );
        // Non-positive return_timeout_secs rejected.
        check_err(
            "[world]\nmap = \"ok\"\n[world.bounds]\nmode = \"out_of_bounds\"\n\
             return_timeout_secs = 0.0",
            "return_timeout_secs",
        );
        // Inverted wall_height_min >= wall_height_max rejected.
        check_err(
            "[world]\nmap = \"ok\"\n[world.bounds]\nwall_height_min = 500.0\n\
             wall_height_max = 500.0",
            "strictly less than wall_height_max",
        );
    }

    #[test]
    fn parses_and_validates_world_vehicles() {
        let ok = r#"
[pack]
name = "jeep_valley"
version = 1

[world]
map = "jeep_valley"

[[world.vehicles]]
definition = "vehicles/willys_jeep.vehicle.toml"

[[world.vehicles]]
file = "src/vehicles/halftrack.vehicle.toml"
"#;
        let m = Manifest::parse(ok, Path::new("pack.toml")).expect("parse world vehicles");
        let vehicles = &m.world.as_ref().expect("world").vehicles;
        assert_eq!(vehicles.len(), 2);
        assert_eq!(
            vehicles[0].definition,
            PathBuf::from("vehicles/willys_jeep.vehicle.toml")
        );
        assert_eq!(
            vehicles[1].definition,
            PathBuf::from("src/vehicles/halftrack.vehicle.toml")
        );

        for bad in [
            "definition = \"../escape.vehicle.toml\"",
            "definition = \"vehicles/jeep.toml\"",
            "definition = \"vehicles/.vehicle.toml\"",
        ] {
            let text = format!(
                "[pack]\nname = \"p\"\nversion = 1\n[world]\nmap = \"m\"\n\
                 [[world.vehicles]]\n{bad}\n"
            );
            assert!(
                Manifest::parse(&text, Path::new("pack.toml")).is_err(),
                "should reject: {bad}"
            );
        }

        // Duplicate entries rejected.
        let dup = r#"
[pack]
name = "p"
version = 1
[world]
map = "m"
[[world.vehicles]]
definition = "vehicles/jeep.vehicle.toml"
[[world.vehicles]]
definition = "./vehicles/JEEP.vehicle.toml"
"#;
        assert!(Manifest::parse(dup, Path::new("pack.toml")).is_err());
    }
}
