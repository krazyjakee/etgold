//! Binary header and fixed-stride lump decoders for IBSP v47 maps.

use glam::{Vec2, Vec3};

use crate::error::BspError;
use crate::types::{
    BSP_HEADER_SIZE, BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspDrawVert, BspFace, BspFog,
    BspHeader, BspLeaf, BspLightmap, BspModel, BspNode, BspPlane, BspShader, BspVisData, FaceType,
    LUMP_COUNT, LightGridCell, LumpDirEntry, LumpKind, strides,
};

pub(super) fn parse_header(data: &[u8]) -> Result<BspHeader, BspError> {
    if data.len() < BSP_HEADER_SIZE {
        return Err(BspError::TruncatedHeader {
            expected: BSP_HEADER_SIZE,
            actual: data.len(),
        });
    }

    let magic = [data[0], data[1], data[2], data[3]];
    if magic != BSP_MAGIC {
        return Err(BspError::InvalidMagic { found: magic });
    }

    let version = read_i32_le(data, 4);
    if version != BSP_VERSION {
        return Err(BspError::UnsupportedVersion {
            found: version,
            expected: BSP_VERSION,
        });
    }

    let mut lumps = [LumpDirEntry {
        offset: 0,
        length: 0,
    }; LUMP_COUNT];

    for (i, entry) in lumps.iter_mut().enumerate() {
        let base = 8 + i * 8;
        entry.offset = read_i32_le(data, base);
        entry.length = read_i32_le(data, base + 4);
    }

    Ok(BspHeader {
        magic,
        version,
        lumps,
    })
}

pub(super) fn lump_slice<'a>(
    data: &'a [u8],
    header: &BspHeader,
    kind: LumpKind,
    stride: Option<usize>,
) -> Result<&'a [u8], BspError> {
    let entry = header.lumps[kind.index()];
    let (Ok(offset), Ok(length)) = (usize::try_from(entry.offset), usize::try_from(entry.length))
    else {
        return Err(BspError::InvalidLumpBounds {
            lump: kind,
            offset: entry.offset,
            length: entry.length,
            file_len: data.len(),
        });
    };

    let Some(end) = offset.checked_add(length) else {
        return Err(BspError::InvalidLumpBounds {
            lump: kind,
            offset: entry.offset,
            length: entry.length,
            file_len: data.len(),
        });
    };

    if end > data.len() {
        return Err(BspError::InvalidLumpBounds {
            lump: kind,
            offset: entry.offset,
            length: entry.length,
            file_len: data.len(),
        });
    }

    if let Some(elem_stride) = stride
        && !length.is_multiple_of(elem_stride)
    {
        return Err(BspError::InvalidLumpStride {
            lump: kind,
            length,
            stride: elem_stride,
        });
    }

    Ok(&data[offset..end])
}

#[inline]
fn read_i32_le(buf: &[u8], offset: usize) -> i32 {
    i32::from_le_bytes([
        buf[offset],
        buf[offset + 1],
        buf[offset + 2],
        buf[offset + 3],
    ])
}

#[inline]
fn read_f32_le(buf: &[u8], offset: usize) -> f32 {
    f32::from_le_bytes([
        buf[offset],
        buf[offset + 1],
        buf[offset + 2],
        buf[offset + 3],
    ])
}

#[inline]
fn read_vec2_le(buf: &[u8], offset: usize) -> Vec2 {
    Vec2::new(read_f32_le(buf, offset), read_f32_le(buf, offset + 4))
}

#[inline]
fn read_vec3_le(buf: &[u8], offset: usize) -> Vec3 {
    Vec3::new(
        read_f32_le(buf, offset),
        read_f32_le(buf, offset + 4),
        read_f32_le(buf, offset + 8),
    )
}

#[inline]
fn read_ivec3_le(buf: &[u8], offset: usize) -> [i32; 3] {
    [
        read_i32_le(buf, offset),
        read_i32_le(buf, offset + 4),
        read_i32_le(buf, offset + 8),
    ]
}

fn read_nul_string(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    etgold_vfs::decode_et_text(&buf[..end]).into_owned()
}

pub(super) fn parse_shaders(bytes: &[u8]) -> Vec<BspShader> {
    bytes
        .as_chunks::<{ strides::SHADER }>()
        .0
        .iter()
        .map(|chunk| BspShader {
            name: read_nul_string(&chunk[..64]),
            surface_flags: read_i32_le(chunk, 64),
            content_flags: read_i32_le(chunk, 68),
        })
        .collect()
}

pub(super) fn parse_planes(bytes: &[u8]) -> Vec<BspPlane> {
    bytes
        .as_chunks::<{ strides::PLANE }>()
        .0
        .iter()
        .map(|chunk| BspPlane {
            normal: read_vec3_le(chunk, 0),
            dist: read_f32_le(chunk, 12),
        })
        .collect()
}

pub(super) fn parse_nodes(bytes: &[u8]) -> Vec<BspNode> {
    bytes
        .as_chunks::<{ strides::NODE }>()
        .0
        .iter()
        .map(|chunk| BspNode {
            plane: read_i32_le(chunk, 0),
            children: [read_i32_le(chunk, 4), read_i32_le(chunk, 8)],
            mins: read_ivec3_le(chunk, 12),
            maxs: read_ivec3_le(chunk, 24),
        })
        .collect()
}

pub(super) fn parse_leaves(bytes: &[u8]) -> Vec<BspLeaf> {
    bytes
        .as_chunks::<{ strides::LEAF }>()
        .0
        .iter()
        .map(|chunk| BspLeaf {
            cluster: read_i32_le(chunk, 0),
            area: read_i32_le(chunk, 4),
            mins: read_ivec3_le(chunk, 8),
            maxs: read_ivec3_le(chunk, 20),
            first_leaf_face: read_i32_le(chunk, 32),
            num_leaf_faces: read_i32_le(chunk, 36),
            first_leaf_brush: read_i32_le(chunk, 40),
            num_leaf_brushes: read_i32_le(chunk, 44),
        })
        .collect()
}

pub(super) fn parse_i32_vec(bytes: &[u8]) -> Vec<i32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| read_i32_le(chunk, 0))
        .collect()
}

pub(super) fn parse_models(bytes: &[u8]) -> Vec<BspModel> {
    bytes
        .as_chunks::<{ strides::MODEL }>()
        .0
        .iter()
        .map(|chunk| BspModel {
            mins: read_vec3_le(chunk, 0),
            maxs: read_vec3_le(chunk, 12),
            first_face: read_i32_le(chunk, 24),
            num_faces: read_i32_le(chunk, 28),
            first_brush: read_i32_le(chunk, 32),
            num_brushes: read_i32_le(chunk, 36),
        })
        .collect()
}

pub(super) fn parse_brushes(bytes: &[u8]) -> Vec<BspBrush> {
    bytes
        .as_chunks::<{ strides::BRUSH }>()
        .0
        .iter()
        .map(|chunk| BspBrush {
            first_side: read_i32_le(chunk, 0),
            num_sides: read_i32_le(chunk, 4),
            shader_num: read_i32_le(chunk, 8),
        })
        .collect()
}

pub(super) fn parse_brush_sides(bytes: &[u8]) -> Vec<BspBrushSide> {
    bytes
        .as_chunks::<{ strides::BRUSH_SIDE }>()
        .0
        .iter()
        .map(|chunk| BspBrushSide {
            plane_num: read_i32_le(chunk, 0),
            shader_num: read_i32_le(chunk, 4),
        })
        .collect()
}

pub(super) fn parse_draw_verts(bytes: &[u8]) -> Vec<BspDrawVert> {
    bytes
        .as_chunks::<{ strides::DRAW_VERT }>()
        .0
        .iter()
        .map(|chunk| BspDrawVert {
            position: read_vec3_le(chunk, 0),
            uv0: read_vec2_le(chunk, 12),
            uv1: read_vec2_le(chunk, 20),
            normal: read_vec3_le(chunk, 28),
            color: [chunk[40], chunk[41], chunk[42], chunk[43]],
        })
        .collect()
}

pub(super) fn parse_fogs(bytes: &[u8]) -> Vec<BspFog> {
    bytes
        .as_chunks::<{ strides::FOG }>()
        .0
        .iter()
        .map(|chunk| BspFog {
            shader: read_nul_string(&chunk[..64]),
            brush_num: read_i32_le(chunk, 64),
            visible_side: read_i32_le(chunk, 68),
        })
        .collect()
}

pub(super) fn parse_faces(bytes: &[u8]) -> Result<Vec<BspFace>, BspError> {
    bytes
        .as_chunks::<{ strides::FACE }>()
        .0
        .iter()
        .enumerate()
        .map(|(idx, chunk)| {
            let face_type = FaceType::from_raw(read_i32_le(chunk, 8), idx)?;
            Ok(BspFace {
                shader_num: read_i32_le(chunk, 0),
                fog_num: read_i32_le(chunk, 4),
                face_type,
                first_vert: read_i32_le(chunk, 12),
                num_verts: read_i32_le(chunk, 16),
                first_index: read_i32_le(chunk, 20),
                num_indexes: read_i32_le(chunk, 24),
                lightmap_num: read_i32_le(chunk, 28),
                lightmap_x: read_i32_le(chunk, 32),
                lightmap_y: read_i32_le(chunk, 36),
                lightmap_width: read_i32_le(chunk, 40),
                lightmap_height: read_i32_le(chunk, 44),
                lightmap_origin: read_vec3_le(chunk, 48),
                lightmap_vecs: [
                    read_vec3_le(chunk, 60),
                    read_vec3_le(chunk, 72),
                    read_vec3_le(chunk, 84),
                ],
                patch_width: read_i32_le(chunk, 96),
                patch_height: read_i32_le(chunk, 100),
            })
        })
        .collect()
}

pub(super) fn parse_lightmaps(bytes: &[u8]) -> Vec<BspLightmap> {
    bytes
        .as_chunks::<{ strides::LIGHTMAP }>()
        .0
        .iter()
        .map(|chunk| BspLightmap {
            data: chunk.to_vec(),
        })
        .collect()
}

pub(super) fn parse_light_grid_cells(bytes: &[u8]) -> Vec<LightGridCell> {
    bytes
        .as_chunks::<{ strides::LIGHT_GRID }>()
        .0
        .iter()
        .map(|chunk| LightGridCell {
            ambient: [chunk[0], chunk[1], chunk[2]],
            directed: [chunk[3], chunk[4], chunk[5]],
            lat_long: [chunk[6], chunk[7]],
        })
        .collect()
}

pub(super) fn parse_vis_data(bytes: &[u8]) -> Result<BspVisData, BspError> {
    if bytes.is_empty() {
        return Ok(BspVisData::default());
    }
    if bytes.len() < 8 {
        return Err(BspError::InvalidVisData {
            reason: format!("expected at least 8 header bytes, got {}", bytes.len()),
        });
    }

    let num_vecs = read_i32_le(bytes, 0);
    let vec_size = read_i32_le(bytes, 4);

    let (Ok(nvecs), Ok(vsize)) = (usize::try_from(num_vecs), usize::try_from(vec_size)) else {
        return Err(BspError::InvalidVisData {
            reason: format!("negative dimensions: num_vecs={num_vecs}, vec_size={vec_size}"),
        });
    };

    let payload_len = nvecs
        .checked_mul(vsize)
        .ok_or_else(|| BspError::InvalidVisData {
            reason: format!("visdata size overflow: {nvecs} * {vsize}"),
        })?;

    let required_len = payload_len
        .checked_add(8)
        .ok_or_else(|| BspError::InvalidVisData {
            reason: "visdata total byte length overflow".to_owned(),
        })?;

    if required_len > bytes.len() {
        return Err(BspError::InvalidVisData {
            reason: format!(
                "truncated payload: need {required_len} bytes ({num_vecs} x {vec_size} + 8), got {}",
                bytes.len()
            ),
        });
    }

    Ok(BspVisData {
        num_vecs,
        vec_size,
        vecs: bytes[8..required_len].to_vec(),
    })
}
