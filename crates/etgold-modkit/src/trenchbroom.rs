//! TrenchBroom `.map` (Quake 3 / Valve 220) brush & entity parser and glTF 2.0 terrain preview
//! `.glb` writer for ETGold World (`.egw`) authoring (#52).
//!
//! All parsed `.map` geometry stays strictly in id Tech 3 `+Z`-up coordinates (`glam::Vec3`).
//! Terrain preview `.glb` output converts `(x, y, z) -> (x, z, -y)` to glTF `+Y`-up space so
//! TrenchBroom's model loader renders the heightfield aligned with the editor grid.

use std::collections::BTreeMap;

use glam::{DVec3, Vec3};

/// Maximum entities accepted from a single TrenchBroom `.map` file.
pub const MAX_MAP_ENTITIES: usize = 16_384;
/// Maximum total brushes accepted across all entities in a `.map` file.
pub const MAX_MAP_BRUSHES: usize = 65_536;
/// Maximum planes accepted on a single convex brush.
pub const MAX_PLANES_PER_BRUSH: usize = 64;

/// Maximum key/value properties accepted on a single entity.
const MAX_PROPERTIES_PER_ENTITY: usize = 4_096;
/// Maximum brace nesting depth while skipping unsupported blocks (`patchDef2`, etc.).
const MAX_SKIP_DEPTH: usize = 32;
/// Maximum tokens skipped inside a single unsupported block.
const MAX_SKIP_TOKENS: usize = 1_000_000;
/// Maximum trailing texture/flag tokens on a single brush face line.
const MAX_FACE_TRAILING_TOKENS: usize = 64;
/// Default maximum grid samples per tile axis emitted into a terrain preview `.glb`.
pub const DEFAULT_PREVIEW_RESOLUTION: u32 = 129;
/// Maximum allowed preview resolution per tile axis (`MAX_EGW_TILE_RESOLUTION`).
pub const MAX_PREVIEW_RESOLUTION: u32 = etgold_bsp::MAX_EGW_TILE_RESOLUTION;
/// Legacy alias for [`DEFAULT_PREVIEW_RESOLUTION`].
const MAX_PREVIEW_DIM: u32 = DEFAULT_PREVIEW_RESOLUTION;
/// Half-extent (id units) of the initial face polygon built by `base_winding_for_plane`.
const MAX_WINDING_COORD: f64 = 1.0e7;
/// On-plane tolerance (id units) used when clipping face windings against brush half-spaces.
const WINDING_CLIP_EPSILON: f64 = 1e-3;

/// A single brush face half-space plane (`normal.dot(p) <= dist`) in id Tech 3 `+Z`-up space.
#[derive(Debug, Clone, PartialEq)]
pub struct MapPlane {
    /// Outward unit normal in id Tech 3 `+Z`-up space.
    pub normal: Vec3,
    /// Signed distance along [`Self::normal`] (`normal.dot(point_on_plane)`).
    pub dist: f32,
    /// Material or shader path referenced by this face.
    pub shader: String,
    /// Texture projection of this face in texel units (`None` when the face line carries no
    /// usable Quake 3 / Valve 220 texture parameters).
    pub tex: Option<TexProjection>,
}

/// World-space texture projection of a brush face in **texel** units (#138): a point `p` maps to
/// `(dot(p, s.xyz) + s.w, dot(p, t.xyz) + t.w)`; divide by the texture size for UVs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TexProjection {
    /// S axis `[x, y, z, offset]`.
    pub s: [f32; 4],
    /// T axis `[x, y, z, offset]`.
    pub t: [f32; 4],
}

/// q3map2 `baseaxis` table: `(face normal, s axis, t axis)` for floor, ceiling, west, east,
/// south and north faces.
const BASE_AXES: [[[f64; 3]; 3]; 6] = [
    [[0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, -1.0, 0.0]],
    [[0.0, 0.0, -1.0], [1.0, 0.0, 0.0], [0.0, -1.0, 0.0]],
    [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0]],
    [[-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0]],
    [[0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, -1.0]],
    [[0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, -1.0]],
];

/// Quake 3 standard brush-face projection (q3map2 `QuakeTextureVecs`): the axial plane closest
/// to `normal`, rotated by `rotate` degrees, scaled by `1 / scale` and shifted by `shift` texels.
#[must_use]
pub fn quake_texture_projection(
    normal: DVec3,
    shift: [f64; 2],
    rotate: f64,
    scale: [f64; 2],
) -> Option<TexProjection> {
    let mut best = 0;
    let mut best_dot = 0.0;
    for (i, axes) in BASE_AXES.iter().enumerate() {
        let d = normal.dot(DVec3::from_array(axes[0]));
        if d > best_dot {
            best_dot = d;
            best = i;
        }
    }
    let mut vecs = [BASE_AXES[best][1], BASE_AXES[best][2]];
    let (sinv, cosv) = match rotate {
        0.0 => (0.0, 1.0),
        90.0 => (1.0, 0.0),
        180.0 => (0.0, -1.0),
        270.0 => (-1.0, 0.0),
        r => r.to_radians().sin_cos(),
    };
    let axis_of = |v: [f64; 3]| {
        if v[0] != 0.0 {
            0
        } else if v[1] != 0.0 {
            1
        } else {
            2
        }
    };
    let sv = axis_of(vecs[0]);
    let tv = axis_of(vecs[1]);
    for v in &mut vecs {
        let ns = cosv * v[sv] - sinv * v[tv];
        let nt = sinv * v[sv] + cosv * v[tv];
        v[sv] = ns;
        v[tv] = nt;
    }
    let scale = scale.map(|s| if s == 0.0 { 1.0 } else { s });
    let axis = |v: [f64; 3], sc: f64, off: f64| {
        [
            (v[0] / sc) as f32,
            (v[1] / sc) as f32,
            (v[2] / sc) as f32,
            off as f32,
        ]
    };
    let proj = TexProjection {
        s: axis(vecs[0], scale[0], shift[0]),
        t: axis(vecs[1], scale[1], shift[1]),
    };
    proj.s
        .iter()
        .chain(proj.t.iter())
        .all(|v| v.is_finite())
        .then_some(proj)
}

/// Texture projection from the numeric parameters after a face's shader name: Quake 3 standard
/// (`xoff yoff rot xscale yscale [flags...]`) or Valve 220 (`[ ux uy uz uoff ] [ vx vy vz voff ]
/// rot xscale yscale`).
fn face_projection(normal: DVec3, valve: &[f64], plain: &[f64]) -> Option<TexProjection> {
    if valve.len() >= 8 {
        let sx = plain.get(1).copied().filter(|v| *v != 0.0).unwrap_or(1.0);
        let sy = plain.get(2).copied().filter(|v| *v != 0.0).unwrap_or(1.0);
        let proj = TexProjection {
            s: [
                (valve[0] / sx) as f32,
                (valve[1] / sx) as f32,
                (valve[2] / sx) as f32,
                valve[3] as f32,
            ],
            t: [
                (valve[4] / sy) as f32,
                (valve[5] / sy) as f32,
                (valve[6] / sy) as f32,
                valve[7] as f32,
            ],
        };
        return proj
            .s
            .iter()
            .chain(proj.t.iter())
            .all(|v| v.is_finite())
            .then_some(proj);
    }
    if plain.len() >= 5 {
        return quake_texture_projection(
            normal,
            [plain[0], plain[1]],
            plain[2],
            [plain[3], plain[4]],
        );
    }
    None
}

/// A convex brush parsed from a TrenchBroom Quake 3 `.map` file.
#[derive(Debug, Clone, PartialEq)]
pub struct MapBrush {
    /// Outward half-space planes bounding the convex solid.
    pub planes: Vec<MapPlane>,
    /// `true` when any face shader starts with `col_` (or `common/col_` / `textures/common/col_`).
    pub is_collision_hull: bool,
    /// Minimum corner of the convex brush's axis-aligned bounding box (id Tech 3 `+Z`-up).
    pub mins: Vec3,
    /// Maximum corner of the convex brush's axis-aligned bounding box (id Tech 3 `+Z`-up).
    pub maxs: Vec3,
}

/// An entity block parsed from a TrenchBroom Quake 3 `.map` file.
#[derive(Debug, Clone, PartialEq)]
pub struct MapEntity {
    /// Entity key/value pairs sorted by key.
    pub properties: BTreeMap<String, String>,
    /// Convex brushes attached to this entity (`worldspawn` or inline `func_*` / `trigger_*`).
    pub brushes: Vec<MapBrush>,
}

/// Parses a TrenchBroom Quake 3 (standard or Valve 220) `.map` file into entities and convex
/// brushes with computed half-space planes and exact AABB bounds.
///
/// Comments (`// ...`) and patch blocks (`patchDef2`, `patchDef3`, `brushDef`, `brushDef3`) are
/// skipped gracefully. Enforces [`MAX_MAP_ENTITIES`], [`MAX_MAP_BRUSHES`], and
/// [`MAX_PLANES_PER_BRUSH`] so untrusted inputs never panic or OOM.
///
/// # Errors
/// Returns a human-readable diagnostic describing syntax errors, degenerate/unbounded brushes,
/// or exceeded bounds.
pub fn parse_trenchbroom_map(text: &str) -> Result<Vec<MapEntity>, String> {
    let mut lexer = MapLexer::new(text);
    let mut entities = Vec::new();
    let mut total_brushes = 0usize;

    while let Some(token) = lexer.next_token()? {
        match token {
            Token::LBrace => {
                if entities.len() >= MAX_MAP_ENTITIES {
                    return Err(format!(
                        "line {}: entity count exceeds limit of {MAX_MAP_ENTITIES}",
                        lexer.line
                    ));
                }
                let entity = parse_entity(&mut lexer, &mut total_brushes)?;
                entities.push(entity);
            }
            other => {
                return Err(format!(
                    "line {}: expected '{{' to start entity, found {other:?}",
                    lexer.line
                ));
            }
        }
    }

    Ok(entities)
}

/// Borrowed descriptor of one 16-bit heightfield tile for [`build_multi_tile_terrain_preview_glb`].
#[derive(Debug, Clone, Copy)]
pub struct TerrainPreviewTile<'a> {
    /// Sample grid width along X (`>= 2`).
    pub width: u32,
    /// Sample grid height along Y (`>= 2`).
    pub height: u32,
    /// Minimum Z elevation mapped to sample `0`.
    pub min_z: f32,
    /// Maximum Z elevation mapped to sample `u16::MAX`.
    pub max_z: f32,
    /// Row-major (`y * width + x`) 16-bit height samples.
    pub samples: &'a [u16],
    /// World-space XY minimum corner (`[x, y]`) in id Tech 3 `+Z`-up Quake units.
    pub origin_xy: [f32; 2],
    /// Side length of this square tile in Quake units.
    pub tile_size: f32,
}

/// Builds a self-contained binary glTF 2.0 (`.glb`) terrain preview mesh for TrenchBroom from a
/// single 16-bit heightfield tile.
///
/// Samples are laid out row-major (`y * width + x`) over `[origin_xy[0], origin_xy[0] + tile_size]`
/// × `[origin_xy[1], origin_xy[1] + tile_size]` in id Tech 3 `+Z`-up space, linearly mapping
/// `0..=65535` to `min_z..=max_z`. Large heightfields are decimated to at most 129×129 vertices
/// while preserving the exact tile boundary. Vertices are converted to glTF `+Y`-up coordinates
/// `(x, z, -y)` with counter-clockwise triangles, smooth normals, UVs, and required `min`/`max`
/// bounds on the `POSITION` accessor.
///
/// # Errors
/// Returns a diagnostic if dimensions, bounds, `tile_size`, or sample counts are invalid.
pub fn build_terrain_preview_glb(
    width: u32,
    height: u32,
    min_z: f32,
    max_z: f32,
    samples: &[u16],
    origin_xy: [f32; 2],
    tile_size: f32,
) -> Result<Vec<u8>, String> {
    let tile = TerrainPreviewTile {
        width,
        height,
        min_z,
        max_z,
        samples,
        origin_xy,
        tile_size,
    };
    build_multi_tile_terrain_preview_glb(std::slice::from_ref(&tile), MAX_PREVIEW_DIM)
}

/// Builds a combined binary glTF 2.0 (`.glb`) terrain preview mesh covering all heightfield tiles
/// in a world, aligned with id Tech 3 / TrenchBroom coordinates (`(x, y, z) -> (x, z, -y)`).
///
/// Each tile is decimated independently to at most `max_resolution × max_resolution` vertices
/// while preserving exact tile boundary coordinates so adjacent tiles meet seamlessly.
///
/// # Errors
/// Returns a diagnostic if `tiles` is empty, `max_resolution` is outside
/// `2..=MAX_PREVIEW_RESOLUTION`, or any tile has invalid dimensions, bounds, or sample counts.
pub fn build_multi_tile_terrain_preview_glb(
    tiles: &[TerrainPreviewTile<'_>],
    max_resolution: u32,
) -> Result<Vec<u8>, String> {
    if tiles.is_empty() {
        return Err("terrain preview requires at least one tile".to_owned());
    }
    if !(2..=MAX_PREVIEW_RESOLUTION).contains(&max_resolution) {
        return Err(format!(
            "preview resolution {max_resolution} must be in 2..={MAX_PREVIEW_RESOLUTION}"
        ));
    }

    let mut total_verts = 0usize;
    let mut total_indices = 0usize;
    for tile in tiles {
        validate_preview_tile(tile)?;
        let out_w = tile.width.min(max_resolution) as usize;
        let out_h = tile.height.min(max_resolution) as usize;
        let verts = out_w
            .checked_mul(out_h)
            .ok_or_else(|| "terrain preview vertex count overflow".to_owned())?;
        let idxs = (out_w - 1)
            .checked_mul(out_h - 1)
            .and_then(|q| q.checked_mul(6))
            .ok_or_else(|| "terrain preview index count overflow".to_owned())?;
        total_verts = total_verts
            .checked_add(verts)
            .ok_or_else(|| "terrain preview total vertex count overflow".to_owned())?;
        total_indices = total_indices
            .checked_add(idxs)
            .ok_or_else(|| "terrain preview total index count overflow".to_owned())?;
    }
    if u32::try_from(total_verts).is_err() {
        return Err("terrain preview exceeds u32 vertex index limit".to_owned());
    }

    let mut positions = Vec::with_capacity(total_verts);
    let mut uvs = Vec::with_capacity(total_verts);
    let mut normals = Vec::with_capacity(total_verts);
    let mut indices = Vec::with_capacity(total_indices);
    let mut pos_min = Vec3::splat(f32::INFINITY);
    let mut pos_max = Vec3::splat(f32::NEG_INFINITY);

    for tile in tiles {
        let out_w = tile.width.min(max_resolution);
        let out_h = tile.height.min(max_resolution);
        let base_vert = positions.len();
        let base_vert_u32 = base_vert as u32;
        let tile_verts = (out_w as usize) * (out_h as usize);

        let z_span = tile.max_z - tile.min_z;
        let w_max = u64::from(tile.width - 1);
        let h_max = u64::from(tile.height - 1);
        let out_w_max = u64::from(out_w - 1);
        let out_h_max = u64::from(out_h - 1);
        let width_usize = tile.width as usize;

        for gy in 0..out_h {
            let sy = ((u64::from(gy) * h_max + out_h_max / 2) / out_h_max) as usize;
            let v = sy as f32 / (tile.height - 1) as f32;
            let y_id = tile.origin_xy[1] + v * tile.tile_size;
            let row_offset = sy * width_usize;
            for gx in 0..out_w {
                let sx = ((u64::from(gx) * w_max + out_w_max / 2) / out_w_max) as usize;
                let u = sx as f32 / (tile.width - 1) as f32;
                let x_id = tile.origin_xy[0] + u * tile.tile_size;
                let z_id =
                    tile.min_z + (f32::from(tile.samples[row_offset + sx]) / 65535.0) * z_span;

                // id Tech 3 +Z-up (x, y, z) -> glTF +Y-up (x, z, -y).
                let p = [clean_zero(x_id), clean_zero(z_id), clean_zero(-y_id)];
                let p_vec = Vec3::from(p);
                if !p_vec.is_finite() {
                    return Err("heightfield vertex position overflowed f32".to_owned());
                }
                pos_min = pos_min.min(p_vec);
                pos_max = pos_max.max(p_vec);
                positions.push(p);
                uvs.push([u, v]);
            }
        }

        let idx_start = indices.len();
        for gy in 0..(out_h - 1) {
            let row0 = base_vert_u32 + gy * out_w;
            let row1 = base_vert_u32 + (gy + 1) * out_w;
            for gx in 0..(out_w - 1) {
                let i00 = row0 + gx;
                let i10 = row0 + gx + 1;
                let i01 = row1 + gx;
                let i11 = row1 + gx + 1;
                // Counter-clockwise winding in glTF +Y-up space (upward normals).
                indices.extend_from_slice(&[i00, i10, i11, i00, i11, i01]);
            }
        }

        let mut normal_acc = vec![Vec3::ZERO; tile_verts];
        for &[t0, t1, t2] in indices[idx_start..].as_chunks::<3>().0 {
            let i0 = t0 as usize - base_vert;
            let i1 = t1 as usize - base_vert;
            let i2 = t2 as usize - base_vert;
            let a = Vec3::from(positions[base_vert + i0]);
            let b = Vec3::from(positions[base_vert + i1]);
            let c = Vec3::from(positions[base_vert + i2]);
            let face = (b - a).cross(c - a);
            normal_acc[i0] += face;
            normal_acc[i1] += face;
            normal_acc[i2] += face;
        }
        normals.extend(
            normal_acc
                .into_iter()
                .map(|n| n.try_normalize().unwrap_or(Vec3::Y).to_array()),
        );
    }

    let vert_count = positions.len();
    let idx_count = indices.len();
    let pos_min = pos_min.to_array();
    let pos_max = pos_max.to_array();

    let mut bin: Vec<u8> = Vec::with_capacity(vert_count * 32 + idx_count * 4);
    let mut push_view = |bytes: &[u8]| -> (usize, usize) {
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let offset = bin.len();
        bin.extend_from_slice(bytes);
        (offset, bytes.len())
    };

    let pos_bytes: Vec<u8> = positions
        .iter()
        .flatten()
        .flat_map(|f| f.to_le_bytes())
        .collect();
    let nrm_bytes: Vec<u8> = normals
        .iter()
        .flatten()
        .flat_map(|f| f.to_le_bytes())
        .collect();
    let uv_bytes: Vec<u8> = uvs.iter().flatten().flat_map(|f| f.to_le_bytes()).collect();
    let idx_bytes: Vec<u8> = indices.iter().flat_map(|i| i.to_le_bytes()).collect();

    let (pos_off, pos_len) = push_view(&pos_bytes);
    let (nrm_off, nrm_len) = push_view(&nrm_bytes);
    let (uv_off, uv_len) = push_view(&uv_bytes);
    let (idx_off, idx_len) = push_view(&idx_bytes);
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }

    let json = format!(
        concat!(
            r#"{{"asset":{{"version":"2.0","generator":"etgold-modkit"}},"scene":0,"#,
            r#""scenes":[{{"name":"TerrainPreview","nodes":[0]}}],"#,
            r#""nodes":[{{"name":"terrain_preview","mesh":0}}],"#,
            r#""meshes":[{{"name":"terrain_preview","primitives":[{{"attributes":"#,
            r#"{{"POSITION":0,"NORMAL":1,"TEXCOORD_0":2}},"#,
            r#""indices":3,"material":0,"mode":4}}]}}],"#,
            r#""materials":[{{"name":"terrain_preview","pbrMetallicRoughness":"#,
            r#"{{"baseColorFactor":[0.55,0.58,0.48,1.0],"metallicFactor":0.0,"#,
            r#""roughnessFactor":0.95}}}}],"accessors":["#,
            r#"{{"bufferView":0,"componentType":5126,"count":{vert_count},"type":"VEC3","#,
            r#""min":{pos_min:?},"max":{pos_max:?}}},"#,
            r#"{{"bufferView":1,"componentType":5126,"count":{vert_count},"type":"VEC3"}},"#,
            r#"{{"bufferView":2,"componentType":5126,"count":{vert_count},"type":"VEC2"}},"#,
            r#"{{"bufferView":3,"componentType":5125,"count":{idx_count},"type":"SCALAR"}}"#,
            r#"],"bufferViews":["#,
            r#"{{"buffer":0,"byteOffset":{pos_off},"byteLength":{pos_len},"target":34962}},"#,
            r#"{{"buffer":0,"byteOffset":{nrm_off},"byteLength":{nrm_len},"target":34962}},"#,
            r#"{{"buffer":0,"byteOffset":{uv_off},"byteLength":{uv_len},"target":34962}},"#,
            r#"{{"buffer":0,"byteOffset":{idx_off},"byteLength":{idx_len},"target":34963}}"#,
            r#"],"buffers":[{{"byteLength":{bin_len}}}]}}"#
        ),
        vert_count = vert_count,
        pos_min = pos_min,
        pos_max = pos_max,
        idx_count = idx_count,
        pos_off = pos_off,
        pos_len = pos_len,
        nrm_off = nrm_off,
        nrm_len = nrm_len,
        uv_off = uv_off,
        uv_len = uv_len,
        idx_off = idx_off,
        idx_len = idx_len,
        bin_len = bin.len(),
    );

    let mut json_bytes = json.into_bytes();
    while !json_bytes.len().is_multiple_of(4) {
        json_bytes.push(b' ');
    }

    let total_len = 12usize
        .checked_add(8)
        .and_then(|n| n.checked_add(json_bytes.len()))
        .and_then(|n| n.checked_add(8))
        .and_then(|n| n.checked_add(bin.len()))
        .ok_or_else(|| "GLB byte length overflow".to_owned())?;
    let total_u32 = u32::try_from(total_len).map_err(|_| "GLB exceeds 4 GiB limit".to_owned())?;
    let json_u32 = u32::try_from(json_bytes.len())
        .map_err(|_| "GLB JSON chunk exceeds 4 GiB limit".to_owned())?;
    let bin_u32 =
        u32::try_from(bin.len()).map_err(|_| "GLB BIN chunk exceeds 4 GiB limit".to_owned())?;

    let mut glb = Vec::with_capacity(total_len);
    glb.extend_from_slice(b"glTF");
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&total_u32.to_le_bytes());
    glb.extend_from_slice(&json_u32.to_le_bytes());
    glb.extend_from_slice(b"JSON");
    glb.extend_from_slice(&json_bytes);
    glb.extend_from_slice(&bin_u32.to_le_bytes());
    glb.extend_from_slice(b"BIN\0");
    glb.extend_from_slice(&bin);
    Ok(glb)
}

#[inline]
fn clean_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

fn validate_preview_tile(tile: &TerrainPreviewTile<'_>) -> Result<(), String> {
    if tile.width < 2 || tile.height < 2 {
        return Err(format!(
            "heightfield dimensions must be at least 2x2 (got {}x{})",
            tile.width, tile.height
        ));
    }
    if !tile.tile_size.is_finite() || tile.tile_size <= 0.0 {
        return Err(format!(
            "tile_size must be finite and positive (got {})",
            tile.tile_size
        ));
    }
    if !tile.min_z.is_finite() || !tile.max_z.is_finite() || tile.max_z < tile.min_z {
        return Err(format!(
            "height bounds must be finite with max_z >= min_z (got {}..{})",
            tile.min_z, tile.max_z
        ));
    }
    if !tile.origin_xy[0].is_finite() || !tile.origin_xy[1].is_finite() {
        return Err("origin_xy must be finite".to_owned());
    }
    let expected_samples = usize::try_from(tile.width)
        .ok()
        .and_then(|w| {
            usize::try_from(tile.height)
                .ok()
                .and_then(|h| w.checked_mul(h))
        })
        .ok_or_else(|| "heightfield dimensions overflow".to_owned())?;
    if tile.samples.len() != expected_samples {
        return Err(format!(
            "sample count {} does not match {}x{} ({expected_samples})",
            tile.samples.len(),
            tile.width,
            tile.height
        ));
    }
    Ok(())
}

fn is_collision_shader(shader: &str) -> bool {
    let lower = shader.to_ascii_lowercase();
    lower.starts_with("col_")
        || lower.starts_with("common/col_")
        || lower.starts_with("textures/common/col_")
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token<'a> {
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Quoted(String),
    Word(&'a str),
}

#[derive(Clone, Copy)]
struct MapLexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
}

impl<'a> MapLexer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
        }
    }

    fn skip_ws_and_comments(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\r' => self.pos += 1,
                b'\n' => {
                    self.pos += 1;
                    self.line += 1;
                }
                b'/' if self.bytes.get(self.pos + 1) == Some(&b'/') => {
                    self.pos += 2;
                    while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\n' {
                        self.pos += 1;
                    }
                }
                _ => break,
            }
        }
    }

    fn peek_token(&self) -> Result<Option<Token<'a>>, String> {
        let mut copy = *self;
        copy.next_token()
    }

    fn next_token(&mut self) -> Result<Option<Token<'a>>, String> {
        self.skip_ws_and_comments();
        if self.pos >= self.bytes.len() {
            return Ok(None);
        }
        match self.bytes[self.pos] {
            b'{' => {
                self.pos += 1;
                Ok(Some(Token::LBrace))
            }
            b'}' => {
                self.pos += 1;
                Ok(Some(Token::RBrace))
            }
            b'(' => {
                self.pos += 1;
                Ok(Some(Token::LParen))
            }
            b')' => {
                self.pos += 1;
                Ok(Some(Token::RParen))
            }
            b'[' => {
                self.pos += 1;
                Ok(Some(Token::LBracket))
            }
            b']' => {
                self.pos += 1;
                Ok(Some(Token::RBracket))
            }
            b'"' => self.read_quoted(),
            _ => {
                let start = self.pos;
                while self.pos < self.bytes.len() {
                    let b = self.bytes[self.pos];
                    if b.is_ascii_whitespace()
                        || matches!(b, b'{' | b'}' | b'(' | b')' | b'[' | b']' | b'"')
                        || (b == b'/' && self.bytes.get(self.pos + 1) == Some(&b'/'))
                    {
                        break;
                    }
                    self.pos += 1;
                }
                Ok(Some(Token::Word(&self.src[start..self.pos])))
            }
        }
    }

    fn read_quoted(&mut self) -> Result<Option<Token<'a>>, String> {
        let start_line = self.line;
        self.pos += 1; // opening '"'
        let mut out = String::new();
        let mut closed = false;
        while self.pos < self.bytes.len() {
            let Some(ch) = self.src[self.pos..].chars().next() else {
                break;
            };
            self.pos += ch.len_utf8();
            match ch {
                '"' => {
                    closed = true;
                    break;
                }
                '\\' => {
                    let Some(esc) = self.src[self.pos..].chars().next() else {
                        return Err(format!("line {start_line}: unterminated quoted string"));
                    };
                    self.pos += esc.len_utf8();
                    match esc {
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        other => {
                            out.push('\\');
                            out.push(other);
                        }
                    }
                }
                '\n' => {
                    self.line += 1;
                    out.push('\n');
                }
                other => out.push(other),
            }
        }
        if !closed {
            return Err(format!("line {start_line}: unterminated quoted string"));
        }
        Ok(Some(Token::Quoted(out)))
    }
}

fn parse_entity(lexer: &mut MapLexer<'_>, total_brushes: &mut usize) -> Result<MapEntity, String> {
    let start_line = lexer.line;
    let mut properties = BTreeMap::new();
    let mut brushes = Vec::new();

    loop {
        match lexer.next_token()? {
            Some(Token::RBrace) => {
                return Ok(MapEntity {
                    properties,
                    brushes,
                });
            }
            Some(Token::Quoted(key)) => {
                if properties.len() >= MAX_PROPERTIES_PER_ENTITY && !properties.contains_key(&key) {
                    return Err(format!(
                        "line {}: entity exceeds {MAX_PROPERTIES_PER_ENTITY} properties",
                        lexer.line
                    ));
                }
                let value = match lexer.next_token()? {
                    Some(Token::Quoted(v)) => v,
                    other => {
                        return Err(format!(
                            "line {}: expected quoted value for key '{key}', found {other:?}",
                            lexer.line
                        ));
                    }
                };
                properties.insert(key, value);
            }
            Some(Token::LBrace) => {
                let block_line = lexer.line;
                match lexer.peek_token()? {
                    Some(Token::LParen) => {
                        if *total_brushes >= MAX_MAP_BRUSHES {
                            return Err(format!(
                                "line {block_line}: brush count exceeds limit of {MAX_MAP_BRUSHES}"
                            ));
                        }
                        let brush = parse_brush(lexer, block_line)?;
                        *total_brushes += 1;
                        brushes.push(brush);
                    }
                    Some(Token::Word("patchDef2" | "patchDef3" | "brushDef" | "brushDef3")) => {
                        skip_balanced_block(lexer, block_line)?;
                    }
                    other => {
                        return Err(format!(
                            "line {block_line}: unexpected token {other:?} \
                             inside entity brush block"
                        ));
                    }
                }
            }
            Some(other) => {
                return Err(format!(
                    "line {}: unexpected token {other:?} inside entity",
                    lexer.line
                ));
            }
            None => {
                return Err(format!("line {start_line}: unclosed entity block"));
            }
        }
    }
}

fn skip_balanced_block(lexer: &mut MapLexer<'_>, start_line: usize) -> Result<(), String> {
    let mut depth = 1usize;
    let mut skipped = 0usize;
    while depth > 0 {
        skipped += 1;
        if skipped > MAX_SKIP_TOKENS {
            return Err(format!(
                "line {start_line}: skipped block exceeds {MAX_SKIP_TOKENS} tokens"
            ));
        }
        match lexer.next_token()? {
            Some(Token::LBrace) => {
                depth += 1;
                if depth > MAX_SKIP_DEPTH {
                    return Err(format!(
                        "line {}: nested block depth exceeds {MAX_SKIP_DEPTH}",
                        lexer.line
                    ));
                }
            }
            Some(Token::RBrace) => depth -= 1,
            Some(_) => {}
            None => return Err(format!("line {start_line}: unclosed skipped block")),
        }
    }
    Ok(())
}

fn parse_brush(lexer: &mut MapLexer<'_>, start_line: usize) -> Result<MapBrush, String> {
    let mut planes = Vec::new();
    let mut exact_planes = Vec::new();

    loop {
        match lexer.peek_token()? {
            Some(Token::RBrace) => {
                let _ = lexer.next_token()?;
                break;
            }
            Some(Token::LParen) => {
                if planes.len() >= MAX_PLANES_PER_BRUSH {
                    return Err(format!(
                        "line {}: brush exceeds limit of {MAX_PLANES_PER_BRUSH} planes",
                        lexer.line
                    ));
                }
                let face_line = lexer.line;
                let p0 = parse_point(lexer)?;
                let p1 = parse_point(lexer)?;
                let p2 = parse_point(lexer)?;

                let shader = match lexer.next_token()? {
                    Some(Token::Word(s)) if !s.is_empty() => s.to_owned(),
                    Some(Token::Quoted(s)) if !s.is_empty() => s,
                    other => {
                        return Err(format!(
                            "line {face_line}: expected shader name on brush face, found {other:?}"
                        ));
                    }
                };

                // Texture projection / surface flag parameters (Quake 3 or Valve 220) up to the
                // next face '(' or closing '}': bracketed numbers are Valve 220 axes.
                let mut trailing = 0usize;
                let mut in_bracket = false;
                let mut valve: Vec<f64> = Vec::new();
                let mut plain: Vec<f64> = Vec::new();
                while let Some(peek) = lexer.peek_token()? {
                    if matches!(peek, Token::LParen | Token::RBrace) {
                        break;
                    }
                    trailing += 1;
                    if trailing > MAX_FACE_TRAILING_TOKENS {
                        return Err(format!(
                            "line {face_line}: too many trailing parameters on brush face"
                        ));
                    }
                    match lexer.next_token()? {
                        Some(Token::LBracket) => in_bracket = true,
                        Some(Token::RBracket) => in_bracket = false,
                        Some(Token::Word(w)) if w.parse::<f64>().is_ok() => {
                            let v = w.parse::<f64>().unwrap_or(0.0);
                            if in_bracket {
                                valve.push(v);
                            } else {
                                plain.push(v);
                            }
                        }
                        other => {
                            return Err(format!(
                                "line {}: unexpected brush face parameter {other:?}",
                                lexer.line
                            ));
                        }
                    }
                }

                // id Tech 3 / TrenchBroom .map plane points are clockwise when viewed from outside
                // the brush, so `(p2 - p0).cross(p1 - p0)` yields the outward face normal.
                let raw_normal = (p2 - p0).cross(p1 - p0);
                let len = raw_normal.length();
                if !len.is_finite() || len < 1e-6 {
                    return Err(format!(
                        "line {face_line}: degenerate brush plane (collinear points)"
                    ));
                }
                let normal_d = raw_normal / len;
                let dist_d = normal_d.dot(p0);
                let normal = Vec3::new(normal_d.x as f32, normal_d.y as f32, normal_d.z as f32);
                let dist = dist_d as f32;
                if !normal.is_finite() || !dist.is_finite() {
                    return Err(format!("line {face_line}: non-finite brush plane"));
                }

                planes.push(MapPlane {
                    normal,
                    dist,
                    shader,
                    tex: face_projection(normal_d, &valve, &plain),
                });
                exact_planes.push((normal_d, dist_d));
            }
            Some(other) => {
                return Err(format!(
                    "line {}: expected '(' or '}}' in brush, found {other:?}",
                    lexer.line
                ));
            }
            None => return Err(format!("line {start_line}: unclosed brush")),
        }
    }

    if planes.len() < 4 {
        return Err(format!(
            "line {start_line}: brush has {} plane(s), need at least 4",
            planes.len()
        ));
    }

    let (mins, maxs) =
        compute_brush_bounds(&exact_planes).map_err(|msg| format!("line {start_line}: {msg}"))?;
    let is_collision_hull = planes.iter().any(|p| is_collision_shader(&p.shader));

    Ok(MapBrush {
        planes,
        is_collision_hull,
        mins,
        maxs,
    })
}

fn parse_point(lexer: &mut MapLexer<'_>) -> Result<DVec3, String> {
    let line = lexer.line;
    match lexer.next_token()? {
        Some(Token::LParen) => {}
        other => {
            return Err(format!(
                "line {line}: expected '(' to start plane point, found {other:?}"
            ));
        }
    }
    let x = parse_finite_f64(lexer, line)?;
    let y = parse_finite_f64(lexer, line)?;
    let z = parse_finite_f64(lexer, line)?;
    match lexer.next_token()? {
        Some(Token::RParen) => Ok(DVec3::new(x, y, z)),
        other => Err(format!(
            "line {}: expected ')' to end plane point, found {other:?}",
            lexer.line
        )),
    }
}

fn parse_finite_f64(lexer: &mut MapLexer<'_>, line: usize) -> Result<f64, String> {
    match lexer.next_token()? {
        Some(Token::Word(w)) => {
            let v: f64 = w
                .parse()
                .map_err(|_| format!("line {line}: invalid coordinate '{w}'"))?;
            if !v.is_finite() {
                return Err(format!("line {line}: non-finite coordinate '{w}'"));
            }
            Ok(v)
        }
        other => Err(format!(
            "line {line}: expected numeric coordinate, found {other:?}"
        )),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlaneSide {
    Front,
    Back,
    On,
}

fn base_winding_for_plane(normal: DVec3, dist: f64, out: &mut Vec<DVec3>) {
    let ax = normal.x.abs();
    let ay = normal.y.abs();
    let az = normal.z.abs();
    let vup = if az >= ax && az >= ay {
        DVec3::X
    } else {
        DVec3::Z
    };
    let vup = (vup - normal * vup.dot(normal)).normalize() * MAX_WINDING_COORD;
    let vright = vup.cross(normal);
    let org = normal * dist;

    out.clear();
    out.push(org - vright + vup);
    out.push(org + vright + vup);
    out.push(org + vright - vup);
    out.push(org - vright - vup);
}

#[inline]
fn clip_axis(n_axis: f64, dist: f64, p1: f64, p2: f64, t: f64) -> f64 {
    if n_axis == 1.0 {
        dist
    } else if n_axis == -1.0 {
        -dist
    } else {
        p1 + t * (p2 - p1)
    }
}

fn chop_winding_in_place(
    winding: &mut Vec<DVec3>,
    normal: DVec3,
    dist: f64,
    scratch: &mut Vec<DVec3>,
    dists: &mut Vec<f64>,
    sides: &mut Vec<PlaneSide>,
) {
    let n = winding.len();
    if n < 3 {
        winding.clear();
        return;
    }

    dists.clear();
    sides.clear();
    let mut front_count = 0usize;
    let mut back_count = 0usize;
    for &p in winding.iter() {
        let dot = normal.dot(p) - dist;
        dists.push(dot);
        let side = if dot > WINDING_CLIP_EPSILON {
            front_count += 1;
            PlaneSide::Front
        } else if dot < -WINDING_CLIP_EPSILON {
            back_count += 1;
            PlaneSide::Back
        } else {
            PlaneSide::On
        };
        sides.push(side);
    }
    if front_count == 0 {
        return;
    }
    if back_count == 0 {
        winding.clear();
        return;
    }

    dists.push(dists[0]);
    sides.push(sides[0]);

    scratch.clear();
    for i in 0..n {
        let p1 = winding[i];
        let s1 = sides[i];
        if s1 == PlaneSide::On {
            scratch.push(p1);
            continue;
        }
        if s1 == PlaneSide::Back {
            scratch.push(p1);
        }
        let s2 = sides[i + 1];
        if s2 == PlaneSide::On || s2 == s1 {
            continue;
        }
        let p2 = winding[(i + 1) % n];
        let dot = dists[i] / (dists[i] - dists[i + 1]);
        let mid = DVec3::new(
            clip_axis(normal.x, dist, p1.x, p2.x, dot),
            clip_axis(normal.y, dist, p1.y, p2.y, dot),
            clip_axis(normal.z, dist, p1.z, p2.z, dot),
        );
        scratch.push(mid);
    }

    std::mem::swap(winding, scratch);
    if winding.len() < 3 {
        winding.clear();
    }
}

fn compute_brush_bounds(planes: &[(DVec3, f64)]) -> Result<(Vec3, Vec3), String> {
    let mut mins = DVec3::splat(f64::INFINITY);
    let mut maxs = DVec3::splat(f64::NEG_INFINITY);
    let mut found = false;

    let mut winding = Vec::with_capacity(16);
    let mut scratch = Vec::with_capacity(16);
    let mut dists = Vec::with_capacity(16);
    let mut sides = Vec::with_capacity(16);

    for (i, &(n_i, d_i)) in planes.iter().enumerate() {
        base_winding_for_plane(n_i, d_i, &mut winding);
        for (j, &(n_j, d_j)) in planes.iter().enumerate() {
            if i == j {
                continue;
            }
            chop_winding_in_place(&mut winding, n_j, d_j, &mut scratch, &mut dists, &mut sides);
            if winding.is_empty() {
                break;
            }
        }
        for &p in &winding {
            if !p.is_finite() {
                return Err("brush bounds overflow f64".to_owned());
            }
            mins = mins.min(p);
            maxs = maxs.max(p);
            found = true;
        }
    }

    if !found {
        return Err("brush has no bounded convex volume".to_owned());
    }
    let mins_f32 = Vec3::new(mins.x as f32, mins.y as f32, mins.z as f32);
    let maxs_f32 = Vec3::new(maxs.x as f32, maxs.y as f32, maxs.z as f32);
    if !mins_f32.is_finite() || !maxs_f32.is_finite() {
        return Err("brush bounds overflow f32".to_owned());
    }
    Ok((mins_f32, maxs_f32))
}

#[cfg(test)]
mod tests {
    use etgold_models::{GlbLimits, GlbScene};

    use super::*;

    const SYNTHETIC_MAP: &str = r#"
// Game: ETGold
// Format: Quake3
{
"classname" "worldspawn"
"message" "Tank Arena"
// brush 0: 64x64x64 convex collision hull at (0..64, 0..64, 0..64)
{
( 0 0 0 ) ( 0 64 0 ) ( 0 0 64 ) col_concrete 0 0 0 1 1 0 0 0
( 64 0 0 ) ( 64 0 64 ) ( 64 64 0 ) col_concrete 0 0 0 1 1 0 0 0
( 0 0 0 ) ( 0 0 64 ) ( 64 0 0 ) col_concrete 0 0 0 1 1 0 0 0
( 0 64 0 ) ( 64 64 0 ) ( 0 64 64 ) col_concrete 0 0 0 1 1 0 0 0
( 0 0 0 ) ( 64 0 0 ) ( 0 64 0 ) col_concrete 0 0 0 1 1 0 0 0
( 0 0 64 ) ( 0 64 64 ) ( 64 0 64 ) col_concrete 0 0 0 1 1 0 0 0
}
// patch 0: should be skipped gracefully
{
patchDef2
{
textures/common/caulk
( 3 3 0 0 0 )
(
( ( 0 0 0 0 0 ) ( 0 32 0 0 1 ) ( 0 64 0 0 2 ) )
( ( 32 0 0 1 0 ) ( 32 32 16 1 1 ) ( 32 64 0 1 2 ) )
( ( 64 0 0 2 0 ) ( 64 32 0 2 1 ) ( 64 64 0 2 2 ) )
)
}
}
}
// entity 1: inline brush func_door
{
"classname" "func_door"
"angle" "90"
{
( 100 200 0 ) ( 100 216 0 ) ( 100 200 96 ) stone/door 0 0 0 1 1
( 228 200 0 ) ( 228 200 96 ) ( 228 216 0 ) stone/door 0 0 0 1 1
( 100 200 0 ) ( 100 200 96 ) ( 228 200 0 ) stone/door 0 0 0 1 1
( 100 216 0 ) ( 228 216 0 ) ( 100 216 96 ) stone/door 0 0 0 1 1
( 100 200 0 ) ( 228 200 0 ) ( 100 216 0 ) stone/door 0 0 0 1 1
( 100 200 96 ) ( 100 216 96 ) ( 228 200 96 ) stone/door 0 0 0 1 1
}
}
// entity 2: point entity
{
"classname" "vehicle_spawn"
"vehicle_type" "tank"
"team" "axis"
"origin" "-4096 0 64"
}
"#;

    #[test]
    fn parses_synthetic_map_with_collision_hull_and_inline_door() {
        let entities = parse_trenchbroom_map(SYNTHETIC_MAP).expect("parse map");
        assert_eq!(entities.len(), 3);

        let world = &entities[0];
        assert_eq!(
            world.properties.get("classname").map(String::as_str),
            Some("worldspawn")
        );
        assert_eq!(
            world.properties.get("message").map(String::as_str),
            Some("Tank Arena")
        );
        assert_eq!(world.brushes.len(), 1);
        let hull = &world.brushes[0];
        assert!(hull.is_collision_hull);
        assert_eq!(hull.planes.len(), 6);
        assert!((hull.mins - Vec3::ZERO).length() < 1e-4, "{:?}", hull.mins);
        assert!(
            (hull.maxs - Vec3::splat(64.0)).length() < 1e-4,
            "{:?}",
            hull.maxs
        );

        let door = &entities[1];
        assert_eq!(
            door.properties.get("classname").map(String::as_str),
            Some("func_door")
        );
        assert_eq!(door.brushes.len(), 1);
        let door_brush = &door.brushes[0];
        assert!(!door_brush.is_collision_hull);
        assert!(
            (door_brush.mins - Vec3::new(100.0, 200.0, 0.0)).length() < 1e-4,
            "{:?}",
            door_brush.mins
        );
        assert!(
            (door_brush.maxs - Vec3::new(228.0, 216.0, 96.0)).length() < 1e-4,
            "{:?}",
            door_brush.maxs
        );

        let vehicle = &entities[2];
        assert_eq!(
            vehicle.properties.get("classname").map(String::as_str),
            Some("vehicle_spawn")
        );
        assert_eq!(
            vehicle.properties.get("vehicle_type").map(String::as_str),
            Some("tank")
        );
        assert!(vehicle.brushes.is_empty());
    }

    #[test]
    fn brush_faces_keep_quake3_and_valve220_texture_projections() {
        let map = r#"
{
"classname" "worldspawn"
{
( -32 -32 -16 ) ( -32 32 -16 ) ( -32 -32 16 ) textures/town_wall/town_c38a 16 8 0 0.5 0.5 0 0 0
( 32 -32 -16 ) ( 32 -32 16 ) ( 32 32 -16 ) textures/town_wall/town_c38a 0 0 90 0.5 0.5
( -32 -32 -16 ) ( -32 -32 16 ) ( 32 -32 -16 ) textures/town_wall/town_c38a [ 1 0 0 4 ] [ 0 0 -1 2 ] 0 0.5 0.5
( -32 32 -16 ) ( 32 32 -16 ) ( -32 32 16 ) common/caulk 0 0 0 1 1
( -32 -32 -16 ) ( 32 -32 -16 ) ( -32 32 -16 ) common/caulk 0 0 0 1 1
( -32 -32 16 ) ( -32 32 16 ) ( 32 -32 16 ) textures/town_floor/floor_d01 0 0 0 0.5 0.5
}
}
"#;
        let entities = parse_trenchbroom_map(map).expect("parse");
        let planes = &entities[0].brushes[0].planes;
        // -X wall: Q3 base axes (y, -z) at scale 0.5 with a (16, 8) texel shift.
        let west = planes[0].tex.expect("west projection");
        assert_eq!(west.s, [0.0, 2.0, 0.0, 16.0]);
        assert_eq!(west.t, [0.0, 0.0, -2.0, 8.0]);
        // +X wall rotated 90 degrees: s follows -z, t follows -y.
        let east = planes[1].tex.expect("east projection");
        assert!(
            (Vec3::new(east.s[0], east.s[1], east.s[2]) - Vec3::new(0.0, 0.0, 2.0)).length() < 1e-5
        );
        assert!(
            (Vec3::new(east.t[0], east.t[1], east.t[2]) - Vec3::new(0.0, 2.0, 0.0)).length() < 1e-5
        );
        // Valve 220 axes divided by their scale, offsets kept.
        let south = planes[2].tex.expect("valve projection");
        assert_eq!(south.s, [2.0, 0.0, 0.0, 4.0]);
        assert_eq!(south.t, [0.0, 0.0, -2.0, 2.0]);
        // Floor / ceiling faces project from above.
        let top = planes[5].tex.expect("top projection");
        assert_eq!(top.s, [2.0, 0.0, 0.0, 0.0]);
        assert_eq!(top.t, [0.0, -2.0, 0.0, 0.0]);
    }

    #[test]
    fn parses_valve220_format_and_textures_common_col_shader() {
        let map = r#"
{
"classname" "worldspawn"
{
( -32 -32 -16 ) ( -32 32 -16 ) ( -32 -32 16 ) textures/common/col_metal [ 0 1 0 0 ] [ 0 0 -1 0 ] 0 1 1
( 32 -32 -16 ) ( 32 -32 16 ) ( 32 32 -16 ) common/caulk [ 0 1 0 0 ] [ 0 0 -1 0 ] 0 1 1
( -32 -32 -16 ) ( -32 -32 16 ) ( 32 -32 -16 ) common/caulk [ 1 0 0 0 ] [ 0 0 -1 0 ] 0 1 1
( -32 32 -16 ) ( 32 32 -16 ) ( -32 32 16 ) common/caulk [ 1 0 0 0 ] [ 0 0 -1 0 ] 0 1 1
( -32 -32 -16 ) ( 32 -32 -16 ) ( -32 32 -16 ) common/caulk [ 1 0 0 0 ] [ 0 -1 0 0 ] 0 1 1
( -32 -32 16 ) ( -32 32 16 ) ( 32 -32 16 ) common/caulk [ 1 0 0 0 ] [ 0 -1 0 0 ] 0 1 1
}
}
"#;
        let entities = parse_trenchbroom_map(map).expect("valve220 parse");
        assert_eq!(entities.len(), 1);
        let brush = &entities[0].brushes[0];
        assert!(brush.is_collision_hull);
        assert!((brush.mins - Vec3::new(-32.0, -32.0, -16.0)).length() < 1e-4);
        assert!((brush.maxs - Vec3::new(32.0, 32.0, 16.0)).length() < 1e-4);
    }

    #[test]
    fn rejects_malformed_brushes_and_plane_limits() {
        let too_few =
            r#"{ "classname" "worldspawn" { ( 0 0 0 ) ( 0 64 0 ) ( 0 0 64 ) col_a 0 0 0 1 1 } }"#;
        assert!(parse_trenchbroom_map(too_few).is_err());

        let mut too_many = String::from("{ \"classname\" \"worldspawn\" {\n");
        for _ in 0..=MAX_PLANES_PER_BRUSH {
            too_many.push_str("( 0 0 0 ) ( 0 64 0 ) ( 0 0 64 ) col_a 0 0 0 1 1\n");
        }
        too_many.push_str("} }");
        assert!(parse_trenchbroom_map(&too_many).is_err());

        assert!(parse_trenchbroom_map("{ \"classname\" \"worldspawn\"").is_err());
    }

    #[test]
    fn compute_brush_bounds_handles_many_plane_prism_and_empty_volume() {
        // 32-sided regular prism of apothem 100 in XY, Z in [-32, 96].
        let sides = 32usize;
        let r = 100.0f64;
        let mut planes = Vec::with_capacity(sides + 2);
        planes.push((DVec3::NEG_Z, 32.0));
        planes.push((DVec3::Z, 96.0));
        for k in 0..sides {
            let angle = (k as f64) * std::f64::consts::TAU / (sides as f64);
            planes.push((DVec3::new(angle.cos(), angle.sin(), 0.0), r));
        }
        let (mins, maxs) = compute_brush_bounds(&planes).expect("32-sided prism bounds");
        let circum = (r / (std::f64::consts::PI / (sides as f64)).cos()) as f32;
        assert!((mins.x + r as f32).abs() < 1e-2, "{mins:?}");
        assert!((maxs.x - r as f32).abs() < 1e-2, "{maxs:?}");
        assert!((mins.y + r as f32).abs() < 1e-2, "{mins:?}");
        assert!((maxs.y - r as f32).abs() < 1e-2, "{maxs:?}");
        assert!((mins.z + 32.0).abs() < 1e-3, "{mins:?}");
        assert!((maxs.z - 96.0).abs() < 1e-3, "{maxs:?}");
        assert!(maxs.x <= circum + 1e-2);

        // Inverted planes (x <= 0 and x >= 10) yield no convex volume.
        let empty = [
            (DVec3::X, 0.0),
            (DVec3::NEG_X, -10.0),
            (DVec3::Y, 10.0),
            (DVec3::NEG_Y, 10.0),
            (DVec3::Z, 10.0),
            (DVec3::NEG_Z, 10.0),
        ];
        assert!(compute_brush_bounds(&empty).is_err());
    }

    #[test]
    fn terrain_preview_glb_roundtrips_through_glb_scene() {
        let width = 17u32;
        let height = 17u32;
        let mut samples = Vec::with_capacity((width * height) as usize);
        for y in 0..height {
            for x in 0..width {
                let nx = (x as f32 / (width - 1) as f32) * 2.0 - 1.0;
                let ny = (y as f32 / (height - 1) as f32) * 2.0 - 1.0;
                let bowl = ((nx * nx + ny * ny) * 0.5).clamp(0.0, 1.0);
                samples.push((bowl * 65535.0).round() as u16);
            }
        }
        samples[0] = 0;
        if let Some(last) = samples.last_mut() {
            *last = u16::MAX;
        }

        let glb = build_terrain_preview_glb(
            width,
            height,
            -128.0,
            384.0,
            &samples,
            [-16384.0, -16384.0],
            32768.0,
        )
        .expect("build glb");

        assert_eq!(&glb[0..4], b"glTF");
        assert_eq!(u32::from_le_bytes([glb[4], glb[5], glb[6], glb[7]]), 2);
        assert!(glb.len().is_multiple_of(4));

        let mut scene =
            GlbScene::from_bytes(&glb, &GlbLimits::default()).expect("roundtrip GlbScene");
        assert_eq!(scene.primitives.len(), 1);
        let prim = &scene.primitives[0];
        assert_eq!(prim.positions.len(), (width * height) as usize);
        assert_eq!(
            prim.indices.len(),
            ((width - 1) * (height - 1) * 6) as usize
        );

        let (lo, hi) = scene.bounds().expect("bounds");
        assert!((lo - Vec3::new(-16384.0, -128.0, -16384.0)).length() < 1e-2);
        assert!((hi - Vec3::new(16384.0, 384.0, 16384.0)).length() < 1e-2);

        scene.convert_to_id_tech_axes();
        let (id_lo, id_hi) = scene.bounds().expect("id bounds");
        assert!((id_lo - Vec3::new(-16384.0, -16384.0, -128.0)).length() < 1e-2);
        assert!((id_hi - Vec3::new(16384.0, 16384.0, 384.0)).length() < 1e-2);
    }

    #[test]
    fn terrain_preview_glb_decimates_large_grids_and_validates_inputs() {
        let large = vec![32768u16; 257 * 257];
        let glb =
            build_terrain_preview_glb(257, 257, 0.0, 512.0, &large, [-4096.0, -4096.0], 8192.0)
                .expect("decimated glb");
        let scene = GlbScene::from_bytes(&glb, &GlbLimits::default()).expect("decimated GlbScene");
        assert_eq!(
            scene.primitives[0].positions.len(),
            (MAX_PREVIEW_DIM * MAX_PREVIEW_DIM) as usize
        );

        assert!(build_terrain_preview_glb(1, 4, 0.0, 10.0, &[0; 4], [0.0, 0.0], 64.0).is_err());
        assert!(build_terrain_preview_glb(4, 4, 0.0, 10.0, &[0; 3], [0.0, 0.0], 64.0).is_err());
        assert!(build_terrain_preview_glb(4, 4, 10.0, 0.0, &[0; 16], [0.0, 0.0], 64.0).is_err());
        assert!(build_terrain_preview_glb(4, 4, 0.0, 10.0, &[0; 16], [0.0, 0.0], 0.0).is_err());
    }

    #[test]
    fn multi_tile_terrain_preview_glb_covers_full_2x2_world_footprint() {
        let low = vec![0u16; 17 * 17];
        let high = vec![u16::MAX; 17 * 17];
        let tiles = [
            TerrainPreviewTile {
                width: 17,
                height: 17,
                min_z: -64.0,
                max_z: 256.0,
                samples: &low,
                origin_xy: [-2048.0, -2048.0],
                tile_size: 2048.0,
            },
            TerrainPreviewTile {
                width: 17,
                height: 17,
                min_z: -64.0,
                max_z: 256.0,
                samples: &low,
                origin_xy: [0.0, -2048.0],
                tile_size: 2048.0,
            },
            TerrainPreviewTile {
                width: 17,
                height: 17,
                min_z: -64.0,
                max_z: 256.0,
                samples: &high,
                origin_xy: [-2048.0, 0.0],
                tile_size: 2048.0,
            },
            TerrainPreviewTile {
                width: 17,
                height: 17,
                min_z: -64.0,
                max_z: 256.0,
                samples: &high,
                origin_xy: [0.0, 0.0],
                tile_size: 2048.0,
            },
        ];

        let glb = build_multi_tile_terrain_preview_glb(&tiles, 9).expect("2x2 preview glb");
        let mut scene = GlbScene::from_bytes(&glb, &GlbLimits::default()).expect("parse preview");
        assert_eq!(scene.primitives.len(), 1);
        assert_eq!(scene.primitives[0].positions.len(), 4 * 9 * 9);
        assert_eq!(scene.primitives[0].indices.len(), 4 * 8 * 8 * 6);

        scene.convert_to_id_tech_axes();
        let (id_lo, id_hi) = scene.bounds().expect("id bounds");
        assert!((id_lo - Vec3::new(-2048.0, -2048.0, -64.0)).length() < 1e-2);
        assert!((id_hi - Vec3::new(2048.0, 2048.0, 256.0)).length() < 1e-2);

        assert!(build_multi_tile_terrain_preview_glb(&[], 9).is_err());
        assert!(build_multi_tile_terrain_preview_glb(&tiles, 1).is_err());
    }
}
