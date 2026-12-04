use glam::Vec3;

use crate::glb::clean_zero;

/// Default maximum grid samples per tile axis emitted into a terrain preview `.glb`.
pub const DEFAULT_PREVIEW_RESOLUTION: u32 = 129;
/// Maximum allowed preview resolution per tile axis (`MAX_EGW_TILE_RESOLUTION`).
pub const MAX_PREVIEW_RESOLUTION: u32 = etgold_bsp::MAX_EGW_TILE_RESOLUTION;
/// Default cap alias for [`DEFAULT_PREVIEW_RESOLUTION`].
pub(super) const MAX_PREVIEW_DIM: u32 = DEFAULT_PREVIEW_RESOLUTION;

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
