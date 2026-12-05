use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use etgold_bsp::{EGW_HARD_COORD_BOUND, EgwSunLight, MAX_EGW_MATERIAL_LAYERS_PER_TILE};
use etgold_physics::{
    SURF_CARPET, SURF_GLASS, SURF_GRASS, SURF_GRAVEL, SURF_LADDER, SURF_LANDMINE, SURF_METAL,
    SURF_NODAMAGE, SURF_NODRAW, SURF_NOIMPACT, SURF_NOMARKS, SURF_NONSOLID, SURF_NOSTEPS,
    SURF_ROOF, SURF_RUBBLE, SURF_SLICK, SURF_SNOW, SURF_SPLASH, SURF_WOOD,
};
use serde::{Deserialize, Deserializer, de};

/// Default LOD1 view distance (in Quake units) when `lod1_model` omits `lod1_distance`.
pub const DEFAULT_WORLD_LOD1_DISTANCE: f32 = 4096.0;
/// Default return-to-battlefield grace period (seconds) for `[world.bounds]` out-of-bounds mode.
pub const DEFAULT_WORLD_BOUNDS_RETURN_TIMEOUT_SECS: f32 = 10.0;
/// Upper bound on `[world.bounds]` `return_timeout_secs` (seconds).
pub const MAX_WORLD_BOUNDS_RETURN_TIMEOUT_SECS: f32 = 120.0;
/// Maximum custom data-driven vehicle definitions per `[world]` pack (`[[world.vehicles]]`).
pub const MAX_WORLD_VEHICLES: usize = 64;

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
            Self::PosX => 0.0,
            Self::NegX => PI,
            Self::PosZ => FRAC_PI_2,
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
    /// Shader/texture name for the generated surfaces (no extension).
    pub shader_prefix: String,
    /// Scale so the widest horizontal (X/Y) extent equals this, in game units.
    pub fit_width: Option<f32>,
    /// Scale so the vertical (Z) extent equals this, in game units.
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
    /// MD3 surface name for a single-surface model, instead of the glTF material name.
    #[serde(default)]
    pub surface_name: Option<String>,
    /// Extra shader names defined with this model's texture for stock `.skin` overrides.
    #[serde(default)]
    pub skin_shaders: Vec<String>,
}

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

fn parse_surface_flag_name(token: &str) -> Option<u32> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        return u32::from_str_radix(hex, 16).ok();
    }
    if let Ok(bits) = trimmed.parse::<u32>() {
        return Some(bits);
    }
    let lower = trimmed.to_ascii_lowercase();
    let key = lower.strip_prefix("surf_").unwrap_or(&lower);
    match key {
        "none" | "default" | "normal" | "concrete" => Some(0),
        "rock" | "stone" | "rubble" => Some(SURF_RUBBLE),
        "dirt" | "gravel" | "sand" | "mud" => Some(SURF_GRAVEL),
        "grass" => Some(SURF_GRASS),
        "snow" => Some(SURF_SNOW),
        "wood" => Some(SURF_WOOD),
        "metal" => Some(SURF_METAL),
        "glass" => Some(SURF_GLASS),
        "roof" => Some(SURF_ROOF),
        "carpet" => Some(SURF_CARPET),
        "splash" | "water" => Some(SURF_SPLASH),
        "slick" | "ice" => Some(SURF_SLICK),
        "ladder" => Some(SURF_LADDER),
        "landmine" => Some(SURF_LANDMINE),
        "nodamage" => Some(SURF_NODAMAGE),
        "noimpact" => Some(SURF_NOIMPACT),
        "nomarks" => Some(SURF_NOMARKS),
        "nodraw" => Some(SURF_NODRAW),
        "nosteps" => Some(SURF_NOSTEPS),
        "nonsolid" => Some(SURF_NONSOLID),
        _ => None,
    }
}

fn parse_surface_flags_str(raw: &str) -> Result<u32, String> {
    let mut bits = 0u32;
    for tok in raw
        .split(|c: char| matches!(c, '|' | ',' | '+') || c.is_whitespace())
        .filter(|s| !s.is_empty())
    {
        let flag = parse_surface_flag_name(tok).ok_or_else(|| {
            format!(
                "unknown surface_flags token '{tok}' (expected u32 bitmask or flag name such as \
                 grass, gravel, dirt, rock, stone, snow, wood, metal, glass, roof, rubble, \
                 carpet, splash, slick, ladder, landmine, nosteps, none)"
            )
        })?;
        bits |= flag;
    }
    Ok(bits)
}

struct SurfaceFlagAtom(u32);

impl<'de> Deserialize<'de> for SurfaceFlagAtom {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl de::Visitor<'_> for Visitor {
            type Value = SurfaceFlagAtom;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a u32 surface flag bitmask or surface flag name")
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                u32::try_from(v)
                    .map(SurfaceFlagAtom)
                    .map_err(|_| E::custom(format!("surface_flags {v} exceeds u32::MAX")))
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                let max = u32::MAX;
                u32::try_from(v)
                    .map(SurfaceFlagAtom)
                    .map_err(|_| E::custom(format!("surface_flags {v} must be in 0..={max}")))
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                parse_surface_flags_str(v)
                    .map(SurfaceFlagAtom)
                    .map_err(E::custom)
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

struct SurfaceFlagsValue(u32);

impl<'de> Deserialize<'de> for SurfaceFlagsValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'v> de::Visitor<'v> for Visitor {
            type Value = SurfaceFlagsValue;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a u32 bitmask, surface flag name string, or array of flag names")
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                u32::try_from(v)
                    .map(SurfaceFlagsValue)
                    .map_err(|_| E::custom(format!("surface_flags {v} exceeds u32::MAX")))
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                let max = u32::MAX;
                u32::try_from(v)
                    .map(SurfaceFlagsValue)
                    .map_err(|_| E::custom(format!("surface_flags {v} must be in 0..={max}")))
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                parse_surface_flags_str(v)
                    .map(SurfaceFlagsValue)
                    .map_err(E::custom)
            }

            fn visit_seq<A: de::SeqAccess<'v>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut bits = 0u32;
                while let Some(atom) = seq.next_element::<SurfaceFlagAtom>()? {
                    bits |= atom.0;
                }
                Ok(SurfaceFlagsValue(bits))
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

fn deserialize_surface_flags<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
    SurfaceFlagsValue::deserialize(deserializer).map(|v| v.0)
}

fn deserialize_layer_surface_flags<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<u32>, D::Error> {
    let raw = Vec::<SurfaceFlagsValue>::deserialize(deserializer)?;
    if raw.len() > MAX_EGW_MATERIAL_LAYERS_PER_TILE {
        return Err(de::Error::custom(format!(
            "layer_surface_flags count {} exceeds limit ({MAX_EGW_MATERIAL_LAYERS_PER_TILE})",
            raw.len()
        )));
    }
    Ok(raw.into_iter().map(|v| v.0).collect())
}

fn deserialize_opt_pk3_path<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    let opt = Option::<String>::deserialize(deserializer)?;
    if let Some(ref path) = opt {
        super::check_pk3_path(path).map_err(de::Error::custom)?;
    }
    Ok(opt)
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
    /// Optional loading screen image path relative to the pack root; packaged as `levelshots/<map>.tga`.
    #[serde(default)]
    pub levelshot: Option<PathBuf>,
    /// Directional sun and ambient lighting overrides.
    #[serde(default)]
    pub sun: WorldSunSpec,
    /// Optional VFS path to the command map texture or `"auto"` for hill-shaded synthesis.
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
    /// Custom data-driven vehicle definitions (`[[world.vehicles]]`).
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
    #[serde(default)]
    pub collision_proxies: BTreeMap<String, PathBuf>,
    /// Single large heightmap & optional splat mask auto-sliced into an `N × N` tile grid.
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
    /// Optional world-aligned grayscale PNG terrain cutout mask relative to the pack root.
    #[serde(default)]
    pub cutout_mask: Option<PathBuf>,
    /// Procedural GPU grass / ground-cover layers (`[[world.grass]]`).
    #[serde(default)]
    pub grass: Vec<WorldGrassSpec>,
    /// Optional playable-area boundary enforcement (`[world.bounds]`).
    #[serde(default)]
    pub bounds: Option<WorldBoundsConfig>,
    /// Optional scaled 3D skybox vista (`[world.skybox_3d]`).
    #[serde(default)]
    pub skybox_3d: Option<crate::skybox_3d::WorldSkybox3dConfig>,
    /// Optional turnkey water planes/volumes (`[[world.water]]`).
    #[serde(default)]
    pub water: Vec<crate::water::WorldWaterConfig>,
    /// Optional strategic territory regions (`[[world.territories]]`).
    #[serde(default)]
    pub territories: Vec<WorldTerritorySpec>,
    /// Optional undirected strategic territory links (`[["axis_hq", "bridge"], ...]`).
    #[serde(default)]
    pub territory_links: Vec<[String; 2]>,
}

/// `[[world.vehicles]]` custom data-driven vehicle definition reference.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldVehicleSpec {
    /// Relative path inside the pack to a `.vehicle.toml` definition file
    /// (e.g. `vehicles/willys_jeep.vehicle.toml`).
    #[serde(alias = "file", alias = "path", alias = "src")]
    pub definition: PathBuf,
}

/// Enforcement strategy for `[world.bounds]` playable-area boundaries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorldBoundsMode {
    /// Emit 4 invisible perimeter `CONTENTS_SOLID | CONTENTS_PLAYERCLIP` clip walls enclosing the
    /// inset playable XY rectangle.
    #[default]
    ClipWall,
    /// Enforce a soft return-to-battlefield countdown on `etgold-server` when crossing the inset
    /// playable XY rectangle (plus outer safety clip walls when `inset > 0`).
    OutOfBounds,
    /// Combine soft out-of-bounds countdown at the inset boundary and hard outer clip walls.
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

/// `[world.bounds]` playable-area boundary configuration for open `.egw` worlds.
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
/// grid of `EHF1` tiles.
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
    /// Optional per-tile sample grid resolution (`2..=MAX_EGW_TILE_RESOLUTION`).
    #[serde(default)]
    pub tile_resolution: Option<u32>,
    /// Optional RGBA splat mask image relative to the pack root.
    #[serde(default)]
    pub splat_image: Option<PathBuf>,
    /// Combined id Tech 3 `SURF_*` flags (bitmask or flag names) reported on terrain hits.
    #[serde(default, deserialize_with = "deserialize_surface_flags")]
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
    /// Grid resolution (`2..=MAX_EGW_TILE_RESOLUTION`).
    #[serde(default)]
    pub resolution: Option<u32>,
    /// Minimum Z elevation mapped to sample `0`.
    #[serde(default)]
    pub min_z: Option<f32>,
    /// Maximum Z elevation mapped to sample `u16::MAX`.
    #[serde(default)]
    pub max_z: Option<f32>,
    /// Combined id Tech 3 `SURF_*` flags (bitmask or flag names) reported on terrain hits.
    #[serde(default, deserialize_with = "deserialize_surface_flags")]
    pub surface_flags: u32,
    /// Optional VFS path to a terrain material splat map.
    #[serde(default)]
    pub splat_path: Option<String>,
    /// Optional per-tile grayscale PNG or `ECM1` cutout mask path relative to the pack root.
    #[serde(default)]
    pub cutout_mask: Option<PathBuf>,
    /// Ordered material names referenced by the splat map channels.
    #[serde(default)]
    pub material_layers: Vec<String>,
    /// Optional per-splat-layer `SURF_*` flags (`0..material_layers.len()`), overriding
    /// [`WorldMaterialSpec::surface_flags`] for matching channels.
    #[serde(default, deserialize_with = "deserialize_layer_surface_flags")]
    pub layer_surface_flags: Vec<u32>,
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
    /// Optional VFS path to BC7/KTX2 packed ORM (`R = AO`, `G = roughness`, `B = metallic`) map.
    #[serde(default, deserialize_with = "deserialize_opt_pk3_path")]
    pub orm_ktx2_path: Option<String>,
    /// Optional VFS path to TGA/PNG/JPG fallback packed ORM or grayscale roughness (`_r`) map.
    #[serde(default, deserialize_with = "deserialize_opt_pk3_path")]
    pub orm_fallback_path: Option<String>,
    /// Optional id Tech 3 `SURF_*` flags (bitmask or flag names) applied when this material is
    /// sampled as a terrain layer.
    #[serde(default, deserialize_with = "deserialize_surface_flags")]
    pub surface_flags: u32,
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

/// `[[world.scatter]]` declarative foliage and prop scatter rule.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldScatterSpec {
    /// Optional human-readable label for diagnostics.
    #[serde(default)]
    pub name: Option<String>,
    /// Deterministic PRNG seed for jitter, density acceptance, prop selection, yaw, and scale.
    #[serde(default)]
    pub seed: u64,
    /// Optional grayscale density mask image relative to the pack root.
    #[serde(default)]
    pub density_mask: Option<PathBuf>,
    /// Optional biome splat channel selector (`0..=3`) sampled from per-tile splat maps.
    #[serde(default)]
    pub splat_channel: Option<u8>,
    /// Optional grayscale exclusion mask image (`>= 0.5` blocks placements).
    #[serde(default)]
    pub exclusion_mask: Option<PathBuf>,
    /// Optional world-space XY minimum corner (`[min_x, min_y]`) for this rule and masks.
    #[serde(default)]
    pub bounds_mins: Option<[f32; 2]>,
    /// Optional world-space XY maximum corner (`[max_x, max_y]`) for this rule and masks.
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
    /// Vertical offset in Quake units added to terrain Z.
    #[serde(default)]
    pub z_offset: f32,
    /// Clearance margin in Quake units around brushwork, props, spawns, and vehicle pads.
    #[serde(default = "default_scatter_clearance")]
    pub clearance: f32,
    /// Weighted candidate prop models (`[[world.scatter.props]]`).
    pub props: Vec<WorldScatterPropSpec>,
}

/// One weighted prop entry in `[[world.scatter.props]]`.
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
    -EGW_HARD_COORD_BOUND
}
fn default_world_grass_max_z() -> f32 {
    EGW_HARD_COORD_BOUND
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
    /// Affinity per terrain material name; empty grows on every terrain material.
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
    /// Crossed alpha cards per clump (`1..=4`).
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
