//! Turnkey `[[world.water]]` water plane / volume authoring and compilation for ETGold World
//! (`.egw`) maps (#152).
//!
//! This module is 100% pure Rust (Bevy-free) and operates strictly in native id Tech 3
//! **right-handed Z-up `f32`** Quake units.
//!
//! Each `[[world.water]]` entry compiles into:
//! - an exact axis-aligned `CONTENTS_WATER` [`EgwCollisionBrush`] (six outward planes, matching
//!   `etgold-physics::EgwCollisionWorld` swimming / wading queries with zero manual brush
//!   alignment),
//! - a matching top-surface [`EgwBrushFace`] entry for the `.egwsurf` companion table,
//! - subdivided top-surface Z-up visual quads ([`WaterSurfaceQuad`]) with upward `+Z` normals and
//!   world-scaled UVs, and
//! - underwater fog tint / density metadata ([`CompiledWaterVolume`]).

use etgold_bsp::{
    EGW_HARD_COORD_BOUND, EgwBrushFace, EgwBrushPlane, EgwCollisionBrush, MAX_EGW_BRUSHES,
};
use etgold_physics::CONTENTS_WATER;
use serde::{Deserialize, Serialize};

/// Default water shader used when a `[[world.water]]` entry omits `shader`.
pub const DEFAULT_WATER_SHADER: &str = "textures/liquids_sd/siwa_water";

/// Default visual subdivision quad size (in Quake units) along X and Y.
pub const DEFAULT_WATER_TILE_SIZE: f32 = 512.0;

/// Default world-space UV scale factor (`1.0` = standard 1:1 id Tech 3 texel projection).
pub const DEFAULT_WATER_UV_SCALE: f32 = 1.0;

/// Default underwater fog RGB tint (deep river/lake teal, `0..=1` sRGB).
pub const DEFAULT_WATER_FOG_COLOR: [f32; 3] = [0.06, 0.22, 0.28];

/// Default underwater exponential fog density (`GL_EXP`, per Quake unit).
pub const DEFAULT_WATER_FOG_DENSITY: f32 = 0.0022;

/// Hard upper bound on `[[world.water]]` entries per `.egw` world.
pub const MAX_WATER_VOLUMES: usize = 64;

/// Maximum visual subdivision quads emitted per water volume (coarsens step automatically on
/// giant worlds so untrusted manifests cannot OOM).
pub const MAX_WATER_QUADS_PER_VOLUME: usize = 4096;

/// Index of the upward `+Z` top water surface plane inside each compiled [`EgwCollisionBrush`].
///
/// Plane order: `0: +X`, `1: -X`, `2: +Y`, `3: -Y`, `4: +Z (water_z)`, `5: -Z (bottom_z)`.
pub const TOP_WATER_PLANE_INDEX: u32 = 4;

/// Reference texture tile span (Quake units) used for normalized [`WaterSurfaceQuad`] UVs.
const REFERENCE_TEX_SPAN: f32 = 128.0;

fn default_water_shader() -> String {
    DEFAULT_WATER_SHADER.to_owned()
}

const fn default_water_tile_size() -> f32 {
    DEFAULT_WATER_TILE_SIZE
}

const fn default_water_uv_scale() -> f32 {
    DEFAULT_WATER_UV_SCALE
}

/// Authoring configuration for a single `[[world.water]]` lake, river, or coastal water plane /
/// volume in `pack.toml` (#152).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldWaterConfig {
    /// Optional human-readable label (e.g. `"river_main"`, `"valley_lake"`).
    #[serde(default)]
    pub name: Option<String>,
    /// Optional XY minimum corner (`[x, y]` in Z-up Quake units). Defaults to the full world
    /// terrain XY minimum bound when omitted.
    #[serde(default)]
    pub mins_xy: Option<[f32; 2]>,
    /// Optional XY maximum corner (`[x, y]` in Z-up Quake units). Defaults to the full world
    /// terrain XY maximum bound when omitted.
    #[serde(default)]
    pub maxs_xy: Option<[f32; 2]>,
    /// Z elevation of the water surface plane (Quake units).
    pub water_z: f32,
    /// Z elevation of the bottom of the `CONTENTS_WATER` collision volume (`bottom_z < water_z`).
    pub bottom_z: f32,
    /// Q3 water shader path (defaults to [`DEFAULT_WATER_SHADER`]).
    #[serde(default = "default_water_shader")]
    pub shader: String,
    /// Optional underwater fog sRGB tint `[r, g, b]` in `0.0..=1.0`.
    #[serde(default)]
    pub fog_color: Option<[f32; 3]>,
    /// Optional underwater exponential fog density (`>= 0.0`).
    #[serde(default)]
    pub fog_density: Option<f32>,
    /// Subdivision quad spacing along X and Y in Quake units (defaults to `512.0`).
    #[serde(default = "default_water_tile_size")]
    pub tile_size: f32,
    /// World-space UV tiling multiplier (defaults to `1.0`).
    #[serde(default = "default_water_uv_scale")]
    pub uv_scale: f32,
}

impl WorldWaterConfig {
    /// Validates this water config against `world_bounds_xy` and returns the resolved
    /// `(mins_xy, maxs_xy)` footprint in Z-up Quake units.
    pub fn validate(
        &self,
        world_bounds_xy: ([f32; 2], [f32; 2]),
    ) -> Result<([f32; 2], [f32; 2]), String> {
        let label = self.name.as_deref().unwrap_or("<unnamed>");
        if !self.water_z.is_finite() || !self.bottom_z.is_finite() {
            return Err(format!(
                "world.water '{label}': water_z and bottom_z must be finite"
            ));
        }
        if self.water_z.abs() > EGW_HARD_COORD_BOUND || self.bottom_z.abs() > EGW_HARD_COORD_BOUND {
            return Err(format!(
                "world.water '{label}': Z bounds exceed ±{EGW_HARD_COORD_BOUND}"
            ));
        }
        if self.bottom_z >= self.water_z {
            return Err(format!(
                "world.water '{label}': bottom_z ({}) must be strictly less than water_z ({})",
                self.bottom_z, self.water_z
            ));
        }

        let mins_xy = self.mins_xy.unwrap_or(world_bounds_xy.0);
        let maxs_xy = self.maxs_xy.unwrap_or(world_bounds_xy.1);
        for (axis, idx) in [('x', 0), ('y', 1)] {
            let (lo, hi) = (mins_xy[idx], maxs_xy[idx]);
            if !lo.is_finite() || !hi.is_finite() {
                return Err(format!(
                    "world.water '{label}': {axis} bounds must be finite"
                ));
            }
            if lo.abs() > EGW_HARD_COORD_BOUND || hi.abs() > EGW_HARD_COORD_BOUND {
                return Err(format!(
                    "world.water '{label}': {axis} bounds exceed ±{EGW_HARD_COORD_BOUND}"
                ));
            }
            if lo >= hi {
                return Err(format!(
                    "world.water '{label}': mins_xy.{axis} ({lo}) must be < maxs_xy.{axis} ({hi})"
                ));
            }
        }

        let shader = self.shader.trim();
        if shader.is_empty()
            || shader.contains("..")
            || shader.chars().any(char::is_whitespace)
            || shader.contains('\0')
        {
            return Err(format!(
                "world.water '{label}': invalid water shader '{shader}'"
            ));
        }

        if !self.tile_size.is_finite() || self.tile_size <= 0.0 {
            return Err(format!(
                "world.water '{label}': tile_size must be finite and > 0"
            ));
        }
        if !self.uv_scale.is_finite() || self.uv_scale <= 0.0 {
            return Err(format!(
                "world.water '{label}': uv_scale must be finite and > 0"
            ));
        }
        if let Some(rgb) = self.fog_color
            && rgb
                .iter()
                .any(|&c| !c.is_finite() || !(0.0..=1.0).contains(&c))
        {
            return Err(format!(
                "world.water '{label}': fog_color channels must be finite and in 0.0..=1.0"
            ));
        }
        if let Some(density) = self.fog_density
            && (!density.is_finite() || density < 0.0)
        {
            return Err(format!(
                "world.water '{label}': fog_density must be finite and >= 0.0"
            ));
        }
        Ok((mins_xy, maxs_xy))
    }
}

/// A single subdivided top-surface visual water quad in native id Tech 3 Z-up space.
#[derive(Debug, Clone, PartialEq)]
pub struct WaterSurfaceQuad {
    /// Index into [`CompiledWaterOutput::volumes`].
    pub volume_index: usize,
    /// Normalized water shader name.
    pub shader: String,
    /// Counter-clockwise Z-up quad vertices (viewed from `+Z`): `[SW, SE, NE, NW]`.
    pub vertices: [[f32; 3]; 4],
    /// Upward Z-up normal (`[0.0, 0.0, 1.0]`).
    pub normal: [f32; 3],
    /// World-scaled texture coordinates corresponding to [`Self::vertices`].
    pub uvs: [[f32; 2]; 4],
}

/// Resolved water volume metadata emitted alongside collision brushes and surface geometry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompiledWaterVolume {
    /// Human-readable volume identifier.
    pub name: String,
    /// Index into [`CompiledWaterOutput::collision_brushes`].
    pub brush_index: u32,
    /// Z-up axial minimum bound `[min_x, min_y, bottom_z]`.
    pub mins: [f32; 3],
    /// Z-up axial maximum bound `[max_x, max_y, water_z]`.
    pub maxs: [f32; 3],
    /// Surface Z elevation.
    pub water_z: f32,
    /// Bottom Z elevation.
    pub bottom_z: f32,
    /// Normalized Q3 shader path.
    pub shader: String,
    /// Underwater fog sRGB tint `[r, g, b]`.
    pub fog_color: [f32; 3],
    /// Underwater exponential fog density.
    pub fog_density: f32,
}

/// Compiled output of [`compile_water_volumes`] ready to merge into an `.egw` manifest and
/// `.egwsurf` companion table.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CompiledWaterOutput {
    /// Exact axis-aligned `CONTENTS_WATER` collision brushes (one per volume).
    pub collision_brushes: Vec<EgwCollisionBrush>,
    /// Top-surface `+Z` [`EgwBrushFace`] entries for `.egwsurf` (indices relative to
    /// [`Self::collision_brushes`]; remapped by [`Self::append_to_manifest_and_surfaces`]).
    pub surface_faces: Vec<EgwBrushFace>,
    /// Subdivided Z-up top-surface visual quads across all volumes.
    pub surface_quads: Vec<WaterSurfaceQuad>,
    /// Per-volume underwater fog tint / density and bounds summary.
    pub volumes: Vec<CompiledWaterVolume>,
}

impl CompiledWaterOutput {
    /// Appends the compiled water collision brushes and `.egwsurf` faces onto existing world
    /// vectors, remapping each [`EgwBrushFace::brush`] index by the pre-existing brush count.
    pub fn append_to_manifest_and_surfaces(
        &self,
        collision_brushes: &mut Vec<EgwCollisionBrush>,
        surface_faces: &mut Vec<EgwBrushFace>,
    ) -> Result<(), String> {
        let total = collision_brushes
            .len()
            .saturating_add(self.collision_brushes.len());
        if total > MAX_EGW_BRUSHES {
            return Err(format!(
                "water collision brushes exceed MAX_EGW_BRUSHES ({total} > {MAX_EGW_BRUSHES})"
            ));
        }
        let base_index = u32::try_from(collision_brushes.len())
            .map_err(|_| "collision brush index overflow".to_owned())?;
        collision_brushes.extend_from_slice(&self.collision_brushes);
        for face in &self.surface_faces {
            let mut remapped = face.clone();
            remapped.brush = base_index
                .checked_add(face.brush)
                .ok_or_else(|| "water surface face brush index overflow".to_owned())?;
            surface_faces.push(remapped);
        }
        Ok(())
    }

    /// Formats a W:ET worldspawn `waterfogvars` value (`"<density> <r> <g> <b>"`) from the first
    /// compiled water volume, or `None` when no volumes were compiled.
    #[must_use]
    pub fn worldspawn_waterfogvars(&self) -> Option<String> {
        let vol = self.volumes.first()?;
        let [r, g, b] = vol.fog_color;
        let density = vol.fog_density;
        Some(format!("{density:.6} {r:.4} {g:.4} {b:.4}"))
    }
}

/// Insert a `"waterfogvars"` key into the `worldspawn` block of `entity_string` when not already
/// authored, preserving all existing entity definitions (#152).
#[must_use]
pub fn inject_worldspawn_waterfogvars(entity_string: &str, waterfogvars: &str) -> String {
    let bytes = entity_string.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i] != b'{' {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let open = i;
        i += 1;
        let mut in_quotes = false;
        while i < bytes.len() {
            match bytes[i] {
                b'"' => in_quotes = !in_quotes,
                b'}' if !in_quotes => {
                    let close = i;
                    let body = &entity_string[open + 1..close];
                    let is_worldspawn = body.lines().any(|line| {
                        let t = line.trim();
                        t.starts_with("\"classname\"")
                            && t.to_ascii_lowercase().contains("\"worldspawn\"")
                    });
                    if is_worldspawn {
                        let already_present = body.lines().any(|line| {
                            let t = line.trim();
                            t.strip_prefix('"')
                                .and_then(|rest| rest.find('"').map(|end| &rest[..end]))
                                .is_some_and(|key| key.eq_ignore_ascii_case("waterfogvars"))
                        });
                        if already_present {
                            return entity_string.to_owned();
                        }
                        let injected = format!("\"waterfogvars\" \"{waterfogvars}\"\n");
                        let mut out =
                            String::with_capacity(entity_string.len() + injected.len() + 2);
                        out.push_str(&entity_string[..close]);
                        if !body.ends_with('\n') {
                            out.push('\n');
                        }
                        out.push_str(&injected);
                        out.push_str(&entity_string[close..]);
                        return out;
                    }
                    break;
                }
                _ => {}
            }
            i += 1;
        }
        i += 1;
    }

    let mut out =
        format!("{{\n\"classname\" \"worldspawn\"\n\"waterfogvars\" \"{waterfogvars}\"\n}}\n");
    if !entity_string.trim().is_empty() {
        out.push_str(entity_string);
    }
    out
}

/// Compiles `[[world.water]]` entries into exact `CONTENTS_WATER` [`EgwCollisionBrush`] volumes,
/// `.egwsurf` [`EgwBrushFace`] records, subdivided Z-up [`WaterSurfaceQuad`]s, and underwater fog
/// metadata (#152).
pub fn compile_water_volumes(
    configs: &[WorldWaterConfig],
    world_bounds_xy: ([f32; 2], [f32; 2]),
) -> Result<CompiledWaterOutput, String> {
    if configs.len() > MAX_WATER_VOLUMES {
        return Err(format!(
            "world.water count ({}) exceeds maximum of {MAX_WATER_VOLUMES}",
            configs.len()
        ));
    }

    let mut out = CompiledWaterOutput::default();
    for (idx, cfg) in configs.iter().enumerate() {
        let (mins_xy, maxs_xy) = cfg.validate(world_bounds_xy)?;
        let shader = cfg.shader.trim().replace('\\', "/");
        let name = cfg
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| format!("water_{idx}"), str::to_owned);
        let mins = [mins_xy[0], mins_xy[1], cfg.bottom_z];
        let maxs = [maxs_xy[0], maxs_xy[1], cfg.water_z];
        let brush_index = u32::try_from(out.collision_brushes.len())
            .map_err(|_| "water brush index overflow".to_owned())?;

        out.collision_brushes
            .push(build_water_collision_brush(mins, maxs));
        out.surface_faces.push(EgwBrushFace {
            brush: brush_index,
            plane: TOP_WATER_PLANE_INDEX,
            shader: shader.clone(),
            s: [cfg.uv_scale, 0.0, 0.0, 0.0],
            t: [0.0, -cfg.uv_scale, 0.0, 0.0],
        });

        let quads = subdivide_water_surface(
            idx,
            &shader,
            mins_xy,
            maxs_xy,
            cfg.water_z,
            cfg.tile_size,
            cfg.uv_scale,
        );
        out.surface_quads.extend(quads);

        out.volumes.push(CompiledWaterVolume {
            name,
            brush_index,
            mins,
            maxs,
            water_z: cfg.water_z,
            bottom_z: cfg.bottom_z,
            shader,
            fog_color: cfg.fog_color.unwrap_or(DEFAULT_WATER_FOG_COLOR),
            fog_density: cfg.fog_density.unwrap_or(DEFAULT_WATER_FOG_DENSITY),
        });
    }
    Ok(out)
}

/// Builds an axis-aligned six-plane `CONTENTS_WATER` [`EgwCollisionBrush`] for `[mins, maxs]`.
///
/// Outward plane order matches [`TOP_WATER_PLANE_INDEX`] (`+X, -X, +Y, -Y, +Z, -Z`).
#[must_use]
pub fn build_water_collision_brush(mins: [f32; 3], maxs: [f32; 3]) -> EgwCollisionBrush {
    let planes = vec![
        EgwBrushPlane {
            normal: [1.0, 0.0, 0.0],
            dist: maxs[0],
            surface_flags: 0,
        },
        EgwBrushPlane {
            normal: [-1.0, 0.0, 0.0],
            dist: -mins[0],
            surface_flags: 0,
        },
        EgwBrushPlane {
            normal: [0.0, 1.0, 0.0],
            dist: maxs[1],
            surface_flags: 0,
        },
        EgwBrushPlane {
            normal: [0.0, -1.0, 0.0],
            dist: -mins[1],
            surface_flags: 0,
        },
        EgwBrushPlane {
            normal: [0.0, 0.0, 1.0],
            dist: maxs[2],
            surface_flags: 0,
        },
        EgwBrushPlane {
            normal: [0.0, 0.0, -1.0],
            dist: -mins[2],
            surface_flags: 0,
        },
    ];
    EgwCollisionBrush {
        mins,
        maxs,
        contents: CONTENTS_WATER,
        planes,
    }
}

fn subdivide_water_surface(
    volume_index: usize,
    shader: &str,
    mins_xy: [f32; 2],
    maxs_xy: [f32; 2],
    water_z: f32,
    tile_size: f32,
    uv_scale: f32,
) -> Vec<WaterSurfaceQuad> {
    let span_x = (maxs_xy[0] - mins_xy[0]).max(1e-3);
    let span_y = (maxs_xy[1] - mins_xy[1]).max(1e-3);
    let mut nx = (span_x / tile_size).ceil().max(1.0) as usize;
    let mut ny = (span_y / tile_size).ceil().max(1.0) as usize;

    // Bound total quad count cleanly on giant worlds without failing compilation.
    while nx.saturating_mul(ny) > MAX_WATER_QUADS_PER_VOLUME {
        if nx >= ny && nx > 1 {
            nx = nx.div_ceil(2);
        } else if ny > 1 {
            ny = ny.div_ceil(2);
        } else {
            break;
        }
    }

    let step_x = span_x / (nx as f32);
    let step_y = span_y / (ny as f32);
    let uv_unit = uv_scale / REFERENCE_TEX_SPAN;
    let mut quads = Vec::with_capacity(nx * ny);

    for iy in 0..ny {
        let y0 = mins_xy[1] + (iy as f32) * step_y;
        let y1 = if iy + 1 == ny {
            maxs_xy[1]
        } else {
            mins_xy[1] + ((iy + 1) as f32) * step_y
        };
        for ix in 0..nx {
            let x0 = mins_xy[0] + (ix as f32) * step_x;
            let x1 = if ix + 1 == nx {
                maxs_xy[0]
            } else {
                mins_xy[0] + ((ix + 1) as f32) * step_x
            };
            quads.push(WaterSurfaceQuad {
                volume_index,
                shader: shader.to_owned(),
                vertices: [
                    [x0, y0, water_z],
                    [x1, y0, water_z],
                    [x1, y1, water_z],
                    [x0, y1, water_z],
                ],
                normal: [0.0, 0.0, 1.0],
                uvs: [
                    [x0 * uv_unit, -y0 * uv_unit],
                    [x1 * uv_unit, -y0 * uv_unit],
                    [x1 * uv_unit, -y1 * uv_unit],
                    [x0 * uv_unit, -y1 * uv_unit],
                ],
            });
        }
    }
    quads
}

#[cfg(test)]
mod tests {
    use etgold_bsp::{EGW_FORMAT_VERSION, EgwManifest};
    use etgold_physics::{CollisionWorld, EgwCollisionWorld};
    use glam::Vec3;

    use super::*;

    fn test_manifest(brushes: Vec<EgwCollisionBrush>) -> EgwManifest {
        EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "water_test".to_owned(),
            world_mins: [-4096.0, -4096.0, -1024.0],
            world_maxs: [4096.0, 4096.0, 2048.0],
            navmesh_path: None,
            grass_mask_path: None,
            entity_string: String::new(),
            territory_links: Vec::new(),
            interior_lightmaps: Vec::new(),
            sun: Default::default(),
            probe_volume: None,
            command_map: None,
            tiles: Vec::new(),
            instances: Vec::new(),
            collision_brushes: brushes,
            inline_models: Vec::new(),
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: Vec::new(),
            materials: Vec::new(),
            grass_layers: Vec::new(),
        }
    }

    #[test]
    fn full_world_lake_inherits_terrain_bounds_and_passes_physics_water_containment() {
        let cfg: WorldWaterConfig = toml::from_str(
            r#"
            name = "valley_lake"
            water_z = 128.0
            bottom_z = -256.0
            tile_size = 1024.0
            fog_color = [0.05, 0.25, 0.30]
            fog_density = 0.003
            "#,
        )
        .expect("parse WorldWaterConfig");

        let bounds = ([-2048.0, -2048.0], [2048.0, 2048.0]);
        let compiled = compile_water_volumes(&[cfg], bounds).expect("compile lake");

        assert_eq!(compiled.collision_brushes.len(), 1);
        assert_eq!(compiled.surface_faces.len(), 1);
        assert_eq!(compiled.volumes.len(), 1);
        // 4096 / 1024 = 4x4 = 16 quads.
        assert_eq!(compiled.surface_quads.len(), 16);

        let brush = &compiled.collision_brushes[0];
        assert_eq!(brush.contents, CONTENTS_WATER);
        assert_eq!(brush.mins, [-2048.0, -2048.0, -256.0]);
        assert_eq!(brush.maxs, [2048.0, 2048.0, 128.0]);
        assert_eq!(brush.planes.len(), 6);
        let top_plane = &brush.planes[TOP_WATER_PLANE_INDEX as usize];
        assert_eq!(top_plane.normal, [0.0, 0.0, 1.0]);
        assert_eq!(top_plane.dist, 128.0);

        // Verify exact `CONTENTS_WATER` queries in `EgwCollisionWorld`.
        let manifest = test_manifest(compiled.collision_brushes.clone());
        let world = EgwCollisionWorld::from_manifest(&manifest, Vec::new());
        assert_ne!(
            world.point_contents(Vec3::new(0.0, 0.0, 64.0), 0) & CONTENTS_WATER,
            0
        );
        assert_eq!(
            world.point_contents(Vec3::new(0.0, 0.0, 160.0), 0) & CONTENTS_WATER,
            0
        );
        assert_eq!(
            world.point_contents(Vec3::new(0.0, 0.0, -300.0), 0) & CONTENTS_WATER,
            0
        );
        assert_eq!(
            world.point_contents(Vec3::new(2500.0, 0.0, 0.0), 0) & CONTENTS_WATER,
            0
        );

        let fog_str = compiled
            .worldspawn_waterfogvars()
            .expect("waterfogvars generated");
        assert!(fog_str.starts_with("0.003000 0.0500 0.2500 0.3000"));
    }

    #[test]
    fn bounded_river_tessellates_quads_uvs_and_remaps_face_indices_on_append() {
        let river = WorldWaterConfig {
            name: Some("river_bend".to_owned()),
            mins_xy: Some([-512.0, -1024.0]),
            maxs_xy: Some([512.0, 1024.0]),
            water_z: 32.0,
            bottom_z: -96.0,
            shader: "textures/liquids_sd/oasis_water".to_owned(),
            fog_color: None,
            fog_density: None,
            tile_size: 512.0,
            uv_scale: 2.0,
        };
        let bounds = ([-4096.0, -4096.0], [4096.0, 4096.0]);
        let compiled = compile_water_volumes(&[river], bounds).expect("compile river");

        // 1024 x 2048 at 512 tile_size -> 2 x 4 = 8 quads.
        assert_eq!(compiled.surface_quads.len(), 8);
        let first = &compiled.surface_quads[0];
        assert_eq!(first.normal, [0.0, 0.0, 1.0]);
        assert_eq!(first.vertices[0], [-512.0, -1024.0, 32.0]);
        assert_eq!(first.vertices[2], [0.0, -512.0, 32.0]);
        // World-scaled UVs at uv_scale=2.0 -> 2.0 / 128.0 = 1/64 per unit.
        assert!((first.uvs[0][0] - (-8.0)).abs() < 1e-5);
        assert!((first.uvs[0][1] - 16.0).abs() < 1e-5);

        // Appending after 3 existing brushes remaps `face.brush` to `3`.
        let dummy = build_water_collision_brush([0.0, 0.0, 0.0], [64.0, 64.0, 64.0]);
        let mut brushes = vec![dummy; 3];
        let mut faces = Vec::new();
        compiled
            .append_to_manifest_and_surfaces(&mut brushes, &mut faces)
            .expect("append");
        assert_eq!(brushes.len(), 4);
        assert_eq!(faces.len(), 1);
        assert_eq!(faces[0].brush, 3);
        assert_eq!(faces[0].plane, TOP_WATER_PLANE_INDEX);
        assert_eq!(faces[0].shader, "textures/liquids_sd/oasis_water");
        assert_eq!(faces[0].s, [2.0, 0.0, 0.0, 0.0]);
        assert_eq!(faces[0].t, [0.0, -2.0, 0.0, 0.0]);
    }

    #[test]
    fn invalid_water_configs_are_rejected() {
        let bounds = ([-1024.0, -1024.0], [1024.0, 1024.0]);

        let inverted_z = WorldWaterConfig {
            name: Some("bad_z".to_owned()),
            mins_xy: None,
            maxs_xy: None,
            water_z: 10.0,
            bottom_z: 10.0,
            shader: DEFAULT_WATER_SHADER.to_owned(),
            fog_color: None,
            fog_density: None,
            tile_size: 256.0,
            uv_scale: 1.0,
        };
        assert!(compile_water_volumes(&[inverted_z], bounds).is_err());

        let empty_shader = WorldWaterConfig {
            name: Some("bad_shader".to_owned()),
            mins_xy: None,
            maxs_xy: None,
            water_z: 10.0,
            bottom_z: -50.0,
            shader: "   ".to_owned(),
            fog_color: None,
            fog_density: None,
            tile_size: 256.0,
            uv_scale: 1.0,
        };
        assert!(compile_water_volumes(&[empty_shader], bounds).is_err());

        let bad_fog = WorldWaterConfig {
            name: Some("bad_fog".to_owned()),
            mins_xy: None,
            maxs_xy: None,
            water_z: 10.0,
            bottom_z: -50.0,
            shader: DEFAULT_WATER_SHADER.to_owned(),
            fog_color: Some([1.5, 0.2, 0.2]),
            fog_density: None,
            tile_size: 256.0,
            uv_scale: 1.0,
        };
        assert!(compile_water_volumes(&[bad_fog], bounds).is_err());

        let nan_bounds = WorldWaterConfig {
            name: Some("nan_xy".to_owned()),
            mins_xy: Some([f32::NAN, 0.0]),
            maxs_xy: Some([100.0, 100.0]),
            water_z: 10.0,
            bottom_z: -50.0,
            shader: DEFAULT_WATER_SHADER.to_owned(),
            fog_color: None,
            fog_density: None,
            tile_size: 256.0,
            uv_scale: 1.0,
        };
        assert!(compile_water_volumes(&[nan_bounds], bounds).is_err());
    }
}
