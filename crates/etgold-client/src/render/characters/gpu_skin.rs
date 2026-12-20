//! GPU `.mdm` character skinning (`MdmSkinnedMaterial`, shared `Rgba32Float` bone-palette atlas,
//! and immutable `RENDER_WORLD` discrete-LOD mesh builders).
//!
//! Each `(char_path, undressed, surface, lod_tier)` builds **one** immutable `RENDER_WORLD` static
//! [`Mesh`] with compact `Indices::U16` (no constant-white `ATTRIBUTE_COLOR`, exact `R_MDM`
//! 4-bone vertex attributes at locations `8..=13`, bone-local normals, and optional bone-local
//! tangents). Per-rig live bone matrices (`128 × 3×4` Bevy Y-up rows) and per-rig BSP lightgrid
//! samples live in one shared `400 × 256` `Rgba32Float` atlas texture
//! ([`MDM_BONE_PALETTE_TEXTURE_HANDLE`]) indexed by each mesh entity's [`MeshTag`], eliminating
//! per-frame CPU vertex skinning and `Assets<Mesh>::get_mut` buffer reallocations.

use std::collections::HashMap;

use bevy::asset::{AssetId, RenderAssetUsages, uuid_handle};
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::mesh::{
    MeshVertexAttribute, MeshVertexBufferLayoutRef, PrimitiveTopology, VertexAttributeValues,
    VertexFormat,
};
use bevy::pbr::{
    ExtendedMaterial, MaterialExtension, MaterialExtensionKey, MaterialExtensionPipeline,
};
use bevy::prelude::*;
use bevy::render::render_asset::{RenderAssets, prepare_assets};
use bevy::render::render_resource::{
    AsBindGroup, Extent3d, Origin3d, RenderPipelineDescriptor, SpecializedMeshPipelineError,
    TexelCopyBufferLayout, TexelCopyTextureInfo, TextureAspect, TextureDimension, TextureFormat,
    TextureUsages, VertexAttribute,
};
use bevy::render::renderer::RenderQueue;
use bevy::render::texture::GpuImage;
use bevy::render::{Extract, ExtractSchedule, Render, RenderApp, RenderSystems};
use bevy::shader::ShaderRef;
use etgold_models::mdm::{
    MDM_MAX_GPU_BONES, MdmGpuVertexSkin, discrete_lod_vertex_counts, pack_vertex_gpu_skin,
    surface_supports_gpu_skinning,
};
use etgold_models::{MdmModel, MdmSurface, SkeletonPose, TagPose, lod_indices_into, skin_surface};

use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};
use crate::render::lighting::{LightgridLit, update_dynamic_lightgrid_system};
use crate::render::material::{LightgridVariantKey, Q3_ENHANCED_SHADER_SOURCE};
use crate::render::models::{
    build_compact_indices, ensure_valid_mesh_tangents, flip_q3_triangle_winding,
};
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::shader_reload::{ComposedShaderSpec, ShaderKind, register_composed_shader};
use crate::render::visual_lab::sync_visual_lab_materials_system;

use super::{CharacterCache, CharacterRig, GIB_TAG_NAMES, rig_mesh};

/// Environment kill switch: `ETGOLD_MDM_GPU_SKIN=0` forces the optimized CPU fallback path.
pub const MDM_GPU_SKIN_ENV: &str = "ETGOLD_MDM_GPU_SKIN";

/// Stable UUID handle for the embedded `mdm_skinned.wgsl` WESL shader.
pub const MDM_SKINNED_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-00000000c000");

/// Embedded GPU `.mdm` skinning shader body, composed with the world shader at registration.
pub const MDM_SKINNED_SHADER_SOURCE: &str =
    include_str!("../../../assets/shaders/mdm_skinned.wgsl");

/// Stable UUID handle for the shared `400 × 256` `Rgba32Float` bone-palette & lightgrid atlas.
pub const MDM_BONE_PALETTE_TEXTURE_HANDLE: Handle<Image> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-00000000c001");

/// Number of `vec4<f32>` texels per bone (`3×4` affine matrix in Bevy Y-up).
pub const MDM_TEXELS_PER_BONE: usize = 3;
/// Starting texel column of per-rig BSP lightgrid irradiance (`128 * 3 = 384`).
pub const MDM_LIGHT_TEXEL_BASE: usize = MDM_MAX_GPU_BONES * MDM_TEXELS_PER_BONE;
/// Atlas texture width in `Rgba32Float` texels (`400 × 16 B = 6400 B = 25 × 256 B` row-aligned).
pub const MDM_PALETTE_TEX_WIDTH: u32 = 400;
/// Atlas texture height in rows (`slot 0` = identity fallback, `slots 1..=255` = active rigs).
pub const MDM_PALETTE_TEX_HEIGHT: u32 = 256;
/// Maximum number of concurrent GPU-skinned rigs (`slots 1..=255`).
pub const MDM_MAX_GPU_RIG_SLOTS: usize = (MDM_PALETTE_TEX_HEIGHT as usize) - 1;
/// Byte size of one `Rgba32Float` texel (`4 × f32`).
const RGBA32F_BYTES: usize = 16;
/// Byte size of one row in [`MDM_BONE_PALETTE_TEXTURE_HANDLE`] (`400 × 16 B = 6400 B`).
const MDM_PALETTE_ROW_BYTES: usize = (MDM_PALETTE_TEX_WIDTH as usize) * RGBA32F_BYTES;
/// Total byte length of [`MDM_BONE_PALETTE_TEXTURE_HANDLE`].
pub const MDM_PALETTE_BYTES_LEN: usize =
    MDM_PALETTE_ROW_BYTES * (MDM_PALETTE_TEX_HEIGHT as usize);

/// Packed 4-bone indices (`b0 | (b1 << 8) | (b2 << 16) | (b3 << 24)`) at `@location(8)`.
pub const ATTRIBUTE_MDM_BONE_INDICES: MeshVertexAttribute = MeshVertexAttribute::new(
    "Vertex_MdmBoneIndices",
    0x4554_476f_6c64_4d30,
    VertexFormat::Uint32,
);
/// Renormalized 4-bone weights (`weights[0]` in `.x`) at `@location(9)`.
pub const ATTRIBUTE_MDM_BONE_WEIGHTS: MeshVertexAttribute = MeshVertexAttribute::new(
    "Vertex_MdmBoneWeights",
    0x4554_476f_6c64_4d31,
    VertexFormat::Float32x4,
);
/// Weight-0 bone-local offset in Bevy Y-up at `@location(10)`.
pub const ATTRIBUTE_MDM_OFFSET_0: MeshVertexAttribute = MeshVertexAttribute::new(
    "Vertex_MdmOffset0",
    0x4554_476f_6c64_4d32,
    VertexFormat::Float32x3,
);
/// Weight-1 bone-local offset in Bevy Y-up at `@location(11)`.
pub const ATTRIBUTE_MDM_OFFSET_1: MeshVertexAttribute = MeshVertexAttribute::new(
    "Vertex_MdmOffset1",
    0x4554_476f_6c64_4d33,
    VertexFormat::Float32x3,
);
/// Weight-2 bone-local offset in Bevy Y-up at `@location(12)`.
pub const ATTRIBUTE_MDM_OFFSET_2: MeshVertexAttribute = MeshVertexAttribute::new(
    "Vertex_MdmOffset2",
    0x4554_476f_6c64_4d34,
    VertexFormat::Float32x3,
);
/// Weight-3 bone-local offset in Bevy Y-up at `@location(13)`.
pub const ATTRIBUTE_MDM_OFFSET_3: MeshVertexAttribute = MeshVertexAttribute::new(
    "Vertex_MdmOffset3",
    0x4554_476f_6c64_4d35,
    VertexFormat::Float32x3,
);

const MDM_SKIN_VERTEX_ATTRIBUTES: [(MeshVertexAttribute, u32); 6] = [
    (ATTRIBUTE_MDM_BONE_INDICES, 8),
    (ATTRIBUTE_MDM_BONE_WEIGHTS, 9),
    (ATTRIBUTE_MDM_OFFSET_0, 10),
    (ATTRIBUTE_MDM_OFFSET_1, 11),
    (ATTRIBUTE_MDM_OFFSET_2, 12),
    (ATTRIBUTE_MDM_OFFSET_3, 13),
];

/// Pack 4 bone indices (`< 256`) into one little-endian `u32` matching `mdm_skinned.wgsl`.
#[inline]
#[must_use]
pub const fn pack_mdm_bone_indices(bones: [u16; 4]) -> u32 {
    (bones[0] as u32 & 0xff)
        | ((bones[1] as u32 & 0xff) << 8)
        | ((bones[2] as u32 & 0xff) << 16)
        | ((bones[3] as u32 & 0xff) << 24)
}

/// Whether GPU `.mdm` skinning is enabled for the optional `ETGOLD_MDM_GPU_SKIN` env value.
#[must_use]
pub fn mdm_gpu_skinning_enabled(env_value: Option<&str>) -> bool {
    !env_value.is_some_and(|v| {
        let trimmed = v.trim();
        trimmed == "0"
            || trimmed.eq_ignore_ascii_case("false")
            || trimmed.eq_ignore_ascii_case("off")
    })
}

/// Convert an ET Z-up skeletal bone transform (`glam::Mat4`) into a Bevy Y-up `3×4` affine matrix
/// stored as 3 row `Vec4`s: `p_bevy = (dot(r0.xyz, o) + r0.w, dot(r1.xyz, o) + r1.w, ...)`.
///
/// Exact conjugate `C * M_et * C^T` for `et_to_bevy_pos(x, y, z) = (x, z, -y)`.
#[inline]
#[must_use]
pub fn et_bone_mat4_to_bevy_3x4(m: glam::Mat4) -> [Vec4; 3] {
    let r0 = m.row(0);
    let r1 = m.row(1);
    let r2 = m.row(2);
    [
        Vec4::new(r0.x, r0.z, -r0.y, r0.w),
        Vec4::new(r2.x, r2.z, -r2.y, r2.w),
        Vec4::new(-r1.x, -r1.z, r1.y, -r1.w),
    ]
}

const IDENTITY_BONE_3X4: [Vec4; 3] = [
    Vec4::new(1.0, 0.0, 0.0, 0.0),
    Vec4::new(0.0, 1.0, 0.0, 0.0),
    Vec4::new(0.0, 0.0, 1.0, 0.0),
];

/// Pure-CPU mirror of `mdm_skinned.wgsl`'s vertex skinning math in Bevy Y-up space, used by
/// unit tests to verify exact numerical equivalence with CPU `R_MDM` skinning.
#[cfg(test)]
#[must_use]
pub(super) fn skin_gpu_vertex_bevy_cpu_ref(
    skin: &MdmGpuVertexSkin,
    normal_et: glam::Vec3,
    tangent_local_bevy: Option<Vec4>,
    bones_bevy: &[[Vec4; 3]],
) -> (Vec3, Vec3, Option<Vec4>) {
    let xform_pt = |m: &[Vec4; 3], p: Vec3| -> Vec3 {
        Vec3::new(
            m[0].truncate().dot(p) + m[0].w,
            m[1].truncate().dot(p) + m[1].w,
            m[2].truncate().dot(p) + m[2].w,
        )
    };
    let xform_vec = |m: &[Vec4; 3], v: Vec3| -> Vec3 {
        Vec3::new(
            m[0].truncate().dot(v),
            m[1].truncate().dot(v),
            m[2].truncate().dot(v),
        )
    };
    let last = bones_bevy.len().saturating_sub(1);
    let mut pos = Vec3::ZERO;
    for i in 0..4 {
        let w = skin.weights[i];
        if w > 0.0 {
            let b = usize::from(skin.bone_indices[i]).min(last);
            pos += xform_pt(&bones_bevy[b], et_to_bevy_pos(skin.offsets[i])) * w;
        }
    }
    let b0 = usize::from(skin.bone_indices[0]).min(last);
    let local_n = et_to_bevy_normal(normal_et);
    let raw_n = xform_vec(&bones_bevy[b0], local_n);
    let skinned_n = if raw_n.length_squared() > 1e-8 {
        raw_n.normalize()
    } else {
        local_n
    };
    let skinned_t = tangent_local_bevy.map(|t| {
        let rot = xform_vec(&bones_bevy[b0], t.truncate());
        let unit = if rot.length_squared() > 1e-8 {
            rot.normalize()
        } else {
            t.truncate()
        };
        unit.extend(t.w)
    });
    (pos, skinned_n, skinned_t)
}

fn lookup_vertex_attribute(
    layout: &MeshVertexBufferLayoutRef,
    attr: MeshVertexAttribute,
    shader_location: u32,
) -> Option<VertexAttribute> {
    let index = layout
        .0
        .attribute_ids()
        .iter()
        .position(|id| *id == attr.id)?;
    let attribute = layout.0.layout().attributes.get(index)?;
    Some(VertexAttribute {
        format: attribute.format,
        offset: attribute.offset,
        shader_location,
    })
}

/// GPU-skinned character material: Bevy [`StandardMaterial`] PBR extended with exact `R_MDM`
/// 4-bone vertex skinning and per-rig BSP lightgrid lookup from
/// [`MDM_BONE_PALETTE_TEXTURE_HANDLE`].
pub type MdmSkinnedMaterial = ExtendedMaterial<StandardMaterial, MdmSkinningExtension>;

/// Material extension binding the shared `400 × 256` `Rgba32Float` bone-palette & lightgrid atlas
/// at `@group(MATERIAL_BIND_GROUP) @binding(100)`.
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone)]
pub struct MdmSkinningExtension {
    /// Shared `400 × 256` `Rgba32Float` bone palette + per-rig lightgrid texture (`textureLoad`
    /// only, unfilterable).
    #[texture(100, filterable = false)]
    pub bone_palette: Option<Handle<Image>>,
}

impl Default for MdmSkinningExtension {
    fn default() -> Self {
        Self {
            bone_palette: Some(MDM_BONE_PALETTE_TEXTURE_HANDLE),
        }
    }
}

impl MaterialExtension for MdmSkinningExtension {
    fn vertex_shader() -> ShaderRef {
        MDM_SKINNED_SHADER_HANDLE.into()
    }

    fn fragment_shader() -> ShaderRef {
        MDM_SKINNED_SHADER_HANDLE.into()
    }

    fn prepass_vertex_shader() -> ShaderRef {
        MDM_SKINNED_SHADER_HANDLE.into()
    }

    fn deferred_vertex_shader() -> ShaderRef {
        MDM_SKINNED_SHADER_HANDLE.into()
    }

    fn deferred_fragment_shader() -> ShaderRef {
        MDM_SKINNED_SHADER_HANDLE.into()
    }

    fn specialize(
        _pipeline: &MaterialExtensionPipeline,
        descriptor: &mut RenderPipelineDescriptor,
        layout: &MeshVertexBufferLayoutRef,
        _key: MaterialExtensionKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        if let Some(buffer) = descriptor.vertex.buffers.first_mut() {
            for (attr, loc) in MDM_SKIN_VERTEX_ATTRIBUTES {
                if let Some(va) = lookup_vertex_attribute(layout, attr, loc) {
                    buffer.attributes.push(va);
                }
            }
        }
        Ok(())
    }
}

/// Prebuilt immutable `RENDER_WORLD` discrete-LOD meshes for one GPU-skinned `.mdm` surface,
/// shared by every player rig wearing that character model.
#[derive(Debug, Clone)]
pub(super) struct GpuBodySurface {
    pub(super) index: usize,
    /// Descending vertex counts per discrete LOD tier (same length as `lod_meshes`).
    pub(super) lod_vert_counts: Vec<usize>,
    /// Shared immutable `RENDER_WORLD` mesh handle for each discrete LOD tier.
    pub(super) lod_meshes: Vec<Handle<Mesh>>,
}

/// Cached GPU-skinned body surfaces and pre-evaluated frame-0 tag metadata for one
/// `(char_path, undressed, needs_tangents)` key.
#[derive(Debug, Clone)]
pub(in crate::render) struct GpuBodySurfaceSet {
    pub(super) surfaces: Vec<GpuBodySurface>,
    pub(super) head_tag_idx: Option<usize>,
    pub(super) weapon_tag_idx: Option<usize>,
    pub(super) weapon_tag2_idx: Option<usize>,
    pub(super) gib_tag_indices: [Option<usize>; 9],
    pub(super) head_tag_base: Option<TagPose>,
    pub(super) gib_tags: [Option<TagPose>; 9],
}

/// Deferred material spec attached to a newly spawned GPU-skinned surface until
/// `animate_characters_system` resolves the shared [`MdmSkinnedMaterial`] handle and `MeshTag`.
#[derive(Debug, Clone)]
pub(in crate::render) struct PendingGpuSurfaceMaterial {
    pub(super) shader_key: String,
    pub(super) base_material: StandardMaterial,
    pub(super) classic: bool,
    pub(super) texture_epoch: u64,
}

/// Compute frame-0 MikkTSpace tangents and rotate each vertex's tangent back into its primary
/// bone (`weights[0]`) local Bevy Y-up space via `R_0^T`, so `mdm_skinned.wgsl` produces exact
/// animated tangents under live bone rotation.
fn compute_bone_local_tangents(
    surface: &MdmSurface,
    pose0: &SkeletonPose,
    pose0_bevy: &[[Vec4; 3]],
    packed_skins: &[MdmGpuVertexSkin],
) -> Option<Vec<[f32; 4]>> {
    let eval0 = skin_surface(surface, pose0).ok()?;
    let mut temp = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::MAIN_WORLD,
    );
    let positions: Vec<[f32; 3]> = eval0
        .positions
        .iter()
        .map(|&p| et_to_bevy_pos(p).to_array())
        .collect();
    let normals: Vec<[f32; 3]> = eval0
        .normals
        .iter()
        .map(|&n| et_to_bevy_normal(n).to_array())
        .collect();
    let uvs: Vec<[f32; 2]> = eval0.uvs.iter().map(|&uv| [uv.x, uv.y]).collect();
    let mut indices = eval0.indices;
    flip_q3_triangle_winding(&mut indices);
    temp.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    temp.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    temp.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    let compact = build_compact_indices(indices, surface.vertices.len());
    temp.insert_indices(compact);
    ensure_valid_mesh_tangents(&mut temp);

    let VertexAttributeValues::Float32x4(frame0_tangents) =
        temp.attribute(Mesh::ATTRIBUTE_TANGENT)?
    else {
        return None;
    };
    if frame0_tangents.len() != surface.vertices.len() || pose0_bevy.is_empty() {
        return None;
    }
    let last_bone = pose0_bevy.len() - 1;
    let mut local_tangents = Vec::with_capacity(frame0_tangents.len());
    for (t0, skin) in frame0_tangents.iter().zip(packed_skins) {
        let b0 = usize::from(skin.bone_indices[0]).min(last_bone);
        let rows = &pose0_bevy[b0];
        // Orthogonal inverse `R^T * t0 = t0.x * r0 + t0.y * r1 + t0.z * r2`.
        let t_local =
            rows[0].truncate() * t0[0] + rows[1].truncate() * t0[1] + rows[2].truncate() * t0[2];
        let unit = t_local.normalize_or(Vec3::X);
        local_tangents.push([unit.x, unit.y, unit.z, t0[3]]);
    }
    Some(local_tangents)
}

/// Build immutable `RENDER_WORLD` GPU-skinned discrete-LOD meshes for one [`MdmSurface`].
///
/// Returns `None` if the surface exceeds [`MDM_MAX_GPU_BONES`] or fails frame-0 evaluation.
pub(super) fn build_mdm_gpu_skinned_surface_lods(
    surface_index: usize,
    surface: &MdmSurface,
    pose0: &SkeletonPose,
    needs_tangents: bool,
    meshes: &mut Assets<Mesh>,
) -> Option<GpuBodySurface> {
    if !surface_supports_gpu_skinning(surface, MDM_MAX_GPU_BONES) {
        return None;
    }
    let eval0 = skin_surface(surface, pose0).ok()?;
    let total_verts = surface.vertices.len();
    if eval0.positions.len() != total_verts {
        return None;
    }
    let lod_vert_counts = discrete_lod_vertex_counts(surface);
    if lod_vert_counts.is_empty() {
        return None;
    }

    let mut packed_skins = Vec::with_capacity(total_verts);
    let mut positions = Vec::with_capacity(total_verts);
    let mut bone_local_normals = Vec::with_capacity(total_verts);
    let mut uvs = Vec::with_capacity(total_verts);
    let mut packed_bones = Vec::with_capacity(total_verts);
    let mut bone_weights = Vec::with_capacity(total_verts);
    let mut offsets_0 = Vec::with_capacity(total_verts);
    let mut offsets_1 = Vec::with_capacity(total_verts);
    let mut offsets_2 = Vec::with_capacity(total_verts);
    let mut offsets_3 = Vec::with_capacity(total_verts);

    for (vert, &p0) in surface.vertices.iter().zip(&eval0.positions) {
        let skin = pack_vertex_gpu_skin(surface.vertex_weights(vert));
        positions.push(et_to_bevy_pos(p0).to_array());
        bone_local_normals.push(et_to_bevy_normal(vert.normal).to_array());
        uvs.push(vert.uv);
        packed_bones.push(pack_mdm_bone_indices(skin.bone_indices));
        bone_weights.push(skin.weights);
        offsets_0.push(et_to_bevy_pos(skin.offsets[0]).to_array());
        offsets_1.push(et_to_bevy_pos(skin.offsets[1]).to_array());
        offsets_2.push(et_to_bevy_pos(skin.offsets[2]).to_array());
        offsets_3.push(et_to_bevy_pos(skin.offsets[3]).to_array());
        packed_skins.push(skin);
    }

    let bone_local_tangents = if needs_tangents {
        let pose0_bevy: Vec<[Vec4; 3]> = pose0
            .bone_matrices
            .iter()
            .map(|&m| et_bone_mat4_to_bevy_3x4(m))
            .collect();
        compute_bone_local_tangents(surface, pose0, &pose0_bevy, &packed_skins)
    } else {
        None
    };

    let mut lod_meshes = Vec::with_capacity(lod_vert_counts.len());
    let mut idx_scratch = Vec::new();
    for &lod_verts in &lod_vert_counts {
        lod_indices_into(surface, lod_verts, &mut idx_scratch);
        flip_q3_triangle_winding(&mut idx_scratch);

        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::RENDER_WORLD,
        );
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions[..lod_verts].to_vec());
        mesh.insert_attribute(
            Mesh::ATTRIBUTE_NORMAL,
            bone_local_normals[..lod_verts].to_vec(),
        );
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs[..lod_verts].to_vec());
        if let Some(ref tangents) = bone_local_tangents {
            mesh.insert_attribute(Mesh::ATTRIBUTE_TANGENT, tangents[..lod_verts].to_vec());
        }
        mesh.insert_attribute(
            ATTRIBUTE_MDM_BONE_INDICES,
            VertexAttributeValues::Uint32(packed_bones[..lod_verts].to_vec()),
        );
        mesh.insert_attribute(
            ATTRIBUTE_MDM_BONE_WEIGHTS,
            bone_weights[..lod_verts].to_vec(),
        );
        mesh.insert_attribute(ATTRIBUTE_MDM_OFFSET_0, offsets_0[..lod_verts].to_vec());
        mesh.insert_attribute(ATTRIBUTE_MDM_OFFSET_1, offsets_1[..lod_verts].to_vec());
        mesh.insert_attribute(ATTRIBUTE_MDM_OFFSET_2, offsets_2[..lod_verts].to_vec());
        mesh.insert_attribute(ATTRIBUTE_MDM_OFFSET_3, offsets_3[..lod_verts].to_vec());
        let compact = build_compact_indices(idx_scratch.clone(), lod_verts);
        mesh.insert_indices(compact);
        lod_meshes.push(meshes.add(mesh));
    }

    Some(GpuBodySurface {
        index: surface_index,
        lod_vert_counts,
        lod_meshes,
    })
}

/// Build the full [`GpuBodySurfaceSet`] for a character's `.mdm` body (`dressed` or `undressed`).
pub(super) fn build_gpu_body_surface_set(
    character: &etgold_models::LoadedCharacter,
    undressed: bool,
    needs_tangents: bool,
    meshes: &mut Assets<Mesh>,
) -> Option<GpuBodySurfaceSet> {
    let skeleton = character.reference_skeleton()?;
    let pose0 = skeleton
        .evaluate_pose(0, 0, 0.0, 0, 0, 0.0, glam::Vec3::ZERO)
        .ok()?;
    let body_mesh: &MdmModel = rig_mesh(character, undressed);
    let mut surfaces = Vec::with_capacity(body_mesh.surfaces.len());
    for (idx, surface) in body_mesh.surfaces.iter().enumerate() {
        let gpu_surface =
            build_mdm_gpu_skinned_surface_lods(idx, surface, &pose0, needs_tangents, meshes)?;
        surfaces.push(gpu_surface);
    }
    if surfaces.is_empty() {
        return None;
    }
    let head_tag_idx = body_mesh.find_tag_index("tag_head");
    let weapon_tag_idx = body_mesh.find_tag_index("tag_weapon");
    let weapon_tag2_idx = body_mesh.find_tag_index("tag_weapon2");
    let gib_tag_indices = GIB_TAG_NAMES.map(|name| body_mesh.find_tag_index(name));
    let gib_tags = gib_tag_indices
        .map(|idx| idx.and_then(|i| body_mesh.evaluate_tag_pose_by_index(i, &pose0)));
    let head_tag_base =
        head_tag_idx.and_then(|idx| body_mesh.evaluate_tag_pose_by_index(idx, &pose0));
    Some(GpuBodySurfaceSet {
        surfaces,
        head_tag_idx,
        weapon_tag_idx,
        weapon_tag2_idx,
        gib_tag_indices,
        head_tag_base,
        gib_tags,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct MdmMaterialCacheKey {
    shader_key: String,
    base_color_tex: Option<AssetId<Image>>,
    normal_tex: Option<AssetId<Image>>,
    orm_tex: Option<AssetId<Image>>,
    classic: bool,
}

#[inline]
fn write_rgba32f_texel(bytes: &mut [u8], row: usize, col: usize, v: Vec4) {
    let texel_idx = row * (MDM_PALETTE_TEX_WIDTH as usize) + col;
    let off = texel_idx * RGBA32F_BYTES;
    if off + RGBA32F_BYTES > bytes.len() {
        return;
    }
    for (i, f) in v.to_array().into_iter().enumerate() {
        let safe = if f.is_finite() { f } else { 0.0 };
        bytes[off + i * 4..off + i * 4 + 4].copy_from_slice(&safe.to_le_bytes());
    }
}

fn init_identity_row(bytes: &mut [u8], row: usize) {
    for bone in 0..MDM_MAX_GPU_BONES {
        let col = bone * MDM_TEXELS_PER_BONE;
        write_rgba32f_texel(bytes, row, col, IDENTITY_BONE_3X4[0]);
        write_rgba32f_texel(bytes, row, col + 1, IDENTITY_BONE_3X4[1]);
        write_rgba32f_texel(bytes, row, col + 2, IDENTITY_BONE_3X4[2]);
    }
    let default_dir = Vec4::new(0.0, 1.0, 0.0, 0.0);
    write_rgba32f_texel(bytes, row, MDM_LIGHT_TEXEL_BASE, Vec4::ZERO);
    write_rgba32f_texel(bytes, row, MDM_LIGHT_TEXEL_BASE + 1, Vec4::ZERO);
    write_rgba32f_texel(bytes, row, MDM_LIGHT_TEXEL_BASE + 2, default_dir);
    write_rgba32f_texel(
        bytes,
        row,
        MDM_LIGHT_TEXEL_BASE + 3,
        Vec4::new(1.0, 0.0, 0.0, 0.0),
    );
}

/// Builds the `400 × 256` `Rgba32Float` [`Image`] backing [`MDM_BONE_PALETTE_TEXTURE_HANDLE`].
#[must_use]
pub fn build_mdm_bone_palette_image(bytes: Vec<u8>) -> Image {
    let mut image = Image::new(
        Extent3d {
            width: MDM_PALETTE_TEX_WIDTH,
            height: MDM_PALETTE_TEX_HEIGHT,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        bytes,
        TextureFormat::Rgba32Float,
        RenderAssetUsages::all(),
    );
    image.texture_descriptor.usage = TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST;
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Nearest,
        min_filter: ImageFilterMode::Nearest,
        mipmap_filter: ImageFilterMode::Nearest,
        ..default()
    });
    image
}

/// Shared GPU bone-palette + per-rig lightgrid atlas and shared [`MdmSkinnedMaterial`] cache.
///
/// Each live GPU-skinned character rig claims one row (`1..=255`) stored in [`MeshTag`]. Pose
/// updates write only ~2.4–6 KB of `3×4` bone matrices into `cpu_bytes` and flush the single
/// shared [`MDM_BONE_PALETTE_TEXTURE_HANDLE`] image at most once per frame for all rigs combined.
#[derive(Resource, Debug, Default)]
pub struct MdmBonePaletteAtlas {
    entity_slots: HashMap<Entity, u32>,
    slot_owners: Vec<Option<Entity>>,
    free_slots: Vec<u32>,
    next_slot: u32,
    cpu_bytes: Vec<u8>,
    scene_lighting: [Vec4; 2],
    dirty: bool,
    /// Per-row dirty bitset (`4 × 64 = 256` rows) so only modified rig rows are uploaded via
    /// `render_queue.write_texture`.
    dirty_rows: [u64; 4],
    /// When `RenderApp` is active, flush dirty rows via `render_queue.write_texture` instead of
    /// mutating `Assets<Image>` (eliminates full-atlas clones and bind-group churn).
    use_gpu_queue: bool,
    staged_generation: u64,
    /// `(start_row, row_count, byte_offset_into_staged_bytes)` for the latest frame's dirty spans.
    staged_runs: Vec<(u32, u32, usize)>,
    staged_bytes: Vec<u8>,
    material_epoch: u64,
    materials: HashMap<MdmMaterialCacheKey, Handle<MdmSkinnedMaterial>>,
}

impl MdmBonePaletteAtlas {
    #[inline]
    fn mark_row_dirty(&mut self, row: usize) {
        if row < MDM_PALETTE_TEX_HEIGHT as usize {
            self.dirty_rows[row >> 6] |= 1u64 << (row & 63);
            self.dirty = true;
        }
    }

    fn ensure_cpu_bytes(&mut self) {
        if self.cpu_bytes.len() == MDM_PALETTE_BYTES_LEN {
            return;
        }
        self.cpu_bytes = vec![0u8; MDM_PALETTE_BYTES_LEN];
        init_identity_row(&mut self.cpu_bytes, 0);
        self.mark_row_dirty(0);
    }

    /// Number of currently allocated rig slots (`1..=255`).
    #[must_use]
    pub fn active_slot_count(&self) -> usize {
        self.entity_slots.len()
    }

    /// Existing slot assigned to `root`, if any.
    #[must_use]
    pub fn slot_for(&self, root: Entity) -> Option<u32> {
        self.entity_slots.get(&root).copied()
    }

    /// Allocate (or return the existing) 1-based row slot (`1..=255`) for rig root `root`.
    pub fn alloc_slot(&mut self, root: Entity) -> Option<u32> {
        if let Some(&slot) = self.entity_slots.get(&root) {
            return Some(slot);
        }
        self.ensure_cpu_bytes();
        let slot = if let Some(reused) = self.free_slots.pop() {
            reused
        } else {
            let next = self.next_slot.saturating_add(1);
            if (next as usize) > MDM_MAX_GPU_RIG_SLOTS {
                return None;
            }
            self.next_slot = next;
            next
        };
        let idx = slot as usize;
        if self.slot_owners.len() <= idx {
            self.slot_owners.resize(idx + 1, None);
        }
        self.slot_owners[idx] = Some(root);
        self.entity_slots.insert(root, slot);
        init_identity_row(&mut self.cpu_bytes, idx);
        self.mark_row_dirty(idx);
        Some(slot)
    }

    /// Write `bone_matrices_et` (id Tech 3 Z-up) as Bevy Y-up `3×4` rows into `slot`.
    pub fn write_rig_pose(&mut self, slot: u32, bone_matrices_et: &[glam::Mat4]) {
        let row = slot as usize;
        if row == 0 || row >= MDM_PALETTE_TEX_HEIGHT as usize {
            return;
        }
        self.ensure_cpu_bytes();
        let count = bone_matrices_et.len().min(MDM_MAX_GPU_BONES);
        for (bone_idx, &m_et) in bone_matrices_et[..count].iter().enumerate() {
            let rows = et_bone_mat4_to_bevy_3x4(m_et);
            let col = bone_idx * MDM_TEXELS_PER_BONE;
            write_rgba32f_texel(&mut self.cpu_bytes, row, col, rows[0]);
            write_rgba32f_texel(&mut self.cpu_bytes, row, col + 1, rows[1]);
            write_rgba32f_texel(&mut self.cpu_bytes, row, col + 2, rows[2]);
        }
        self.mark_row_dirty(row);
    }

    /// Scene-wide lighting in the unused tail of the identity row. Sky RGB + haze strength,
    /// then sun direction + whether to filter the directional lightgrid on small characters.
    pub(crate) fn set_scene_lighting(&mut self, sky: Vec4, sun_dir: Vec3, filter: bool) {
        let sun = sun_dir.extend(f32::from(filter));
        if self.scene_lighting == [sky, sun] {
            return;
        }
        self.ensure_cpu_bytes();
        self.scene_lighting = [sky, sun];
        write_rgba32f_texel(&mut self.cpu_bytes, 0, MDM_LIGHT_TEXEL_BASE + 4, sky);
        write_rgba32f_texel(&mut self.cpu_bytes, 0, MDM_LIGHT_TEXEL_BASE + 5, sun);
        self.mark_row_dirty(0);
    }

    /// Write per-rig BSP lightgrid irradiance into texels `384..387` of `slot`.
    pub fn write_rig_lightgrid(
        &mut self,
        slot: u32,
        keys: Option<(LightgridVariantKey, LightgridVariantKey)>,
        et_unit_light: f32,
        classic: bool,
    ) {
        let row = slot as usize;
        if row == 0 || row >= MDM_PALETTE_TEX_HEIGHT as usize {
            return;
        }
        self.ensure_cpu_bytes();
        let (t0, t1, t2) = match keys {
            Some((_, q3_key)) => {
                if let Some((amb, dir_col, dir_bevy)) = q3_key.directional_sample() {
                    let dir_weight = if classic { 0.82 } else { 0.52 };
                    (
                        Vec4::new(amb.x, amb.y, amb.z, 1.0),
                        Vec4::new(dir_col.x, dir_col.y, dir_col.z, et_unit_light),
                        Vec4::new(dir_bevy.x, dir_bevy.y, dir_bevy.z, dir_weight),
                    )
                } else if let Some(tint) = q3_key.flat_tint() {
                    let lin = tint.to_linear();
                    (
                        Vec4::new(lin.red, lin.green, lin.blue, 0.25),
                        Vec4::ZERO,
                        Vec4::new(0.0, 1.0, 0.0, 0.0),
                    )
                } else {
                    (Vec4::ZERO, Vec4::ZERO, Vec4::new(0.0, 1.0, 0.0, 0.0))
                }
            }
            None => (Vec4::ZERO, Vec4::ZERO, Vec4::new(0.0, 1.0, 0.0, 0.0)),
        };
        write_rgba32f_texel(&mut self.cpu_bytes, row, MDM_LIGHT_TEXEL_BASE, t0);
        write_rgba32f_texel(&mut self.cpu_bytes, row, MDM_LIGHT_TEXEL_BASE + 1, t1);
        write_rgba32f_texel(&mut self.cpu_bytes, row, MDM_LIGHT_TEXEL_BASE + 2, t2);
        self.mark_row_dirty(row);
    }

    /// Write per-rig `SkyCeilingMap` shelter factor (`0.0` = under roof, `1.0` = open sky) into
    /// texel `387` (`MDM_LIGHT_TEXEL_BASE + 3`) of `slot`. Passing `None` clears the validity flag.
    pub fn write_rig_shelter(&mut self, slot: u32, shelter: Option<f32>) {
        let row = slot as usize;
        if row == 0 || row >= MDM_PALETTE_TEX_HEIGHT as usize {
            return;
        }
        self.ensure_cpu_bytes();
        let texel = match shelter {
            Some(s) if s.is_finite() => Vec4::new(s.clamp(0.0, 1.0), 0.0, 0.0, 1.0),
            _ => Vec4::new(1.0, 0.0, 0.0, 0.0),
        };
        write_rgba32f_texel(&mut self.cpu_bytes, row, MDM_LIGHT_TEXEL_BASE + 3, texel);
        self.mark_row_dirty(row);
    }

    /// Reclaim slots whose owning character root entity was despawned.
    pub fn reclaim_dead_slots(&mut self, is_alive: impl Fn(Entity) -> bool) {
        let mut dead = Vec::new();
        for (&entity, &slot) in &self.entity_slots {
            if !is_alive(entity) {
                dead.push((entity, slot));
            }
        }
        for (entity, slot) in dead {
            self.entity_slots.remove(&entity);
            if let Some(owner) = self.slot_owners.get_mut(slot as usize) {
                *owner = None;
            }
            self.free_slots.push(slot);
        }
    }

    /// Return (creating once) a shared [`MdmSkinnedMaterial`] handle for a character surface so
    /// all players wearing the same uniform share one material handle and batch cleanly.
    pub fn get_or_insert_material(
        &mut self,
        shader_key: &str,
        base_material: &StandardMaterial,
        classic: bool,
        texture_epoch: u64,
        mdm_materials: &mut Assets<MdmSkinnedMaterial>,
    ) -> Handle<MdmSkinnedMaterial> {
        if self.material_epoch != texture_epoch {
            self.material_epoch = texture_epoch;
            self.materials.clear();
        }
        let key = MdmMaterialCacheKey {
            shader_key: shader_key.to_ascii_lowercase(),
            base_color_tex: base_material.base_color_texture.as_ref().map(Handle::id),
            normal_tex: base_material.normal_map_texture.as_ref().map(Handle::id),
            orm_tex: base_material
                .metallic_roughness_texture
                .as_ref()
                .map(Handle::id),
            classic,
        };
        if let Some(handle) = self.materials.get(&key) {
            return handle.clone();
        }
        let mut base = base_material.clone();
        base.fog_enabled = true;
        let handle = mdm_materials.add(MdmSkinnedMaterial {
            base,
            extension: MdmSkinningExtension::default(),
        });
        self.materials.insert(key, handle.clone());
        handle
    }

    /// Returns `true` when CPU staging bytes have unuploaded edits for `Assets<Image>`.
    #[must_use]
    pub const fn is_dirty(&self) -> bool {
        self.dirty
    }

    fn stage_dirty_rows(&mut self) {
        self.staged_runs.clear();
        self.staged_bytes.clear();
        let mut run_start: Option<u32> = None;
        for row in 0..MDM_PALETTE_TEX_HEIGHT {
            let r = row as usize;
            let is_dirty = (self.dirty_rows[r >> 6] & (1u64 << (r & 63))) != 0;
            match (run_start, is_dirty) {
                (None, true) => run_start = Some(row),
                (Some(start), false) => {
                    let count = row - start;
                    let byte_off = self.staged_bytes.len();
                    let src_start = (start as usize) * MDM_PALETTE_ROW_BYTES;
                    let src_end = (row as usize) * MDM_PALETTE_ROW_BYTES;
                    self.staged_bytes
                        .extend_from_slice(&self.cpu_bytes[src_start..src_end]);
                    self.staged_runs.push((start, count, byte_off));
                    run_start = None;
                }
                _ => {}
            }
        }
        if let Some(start) = run_start {
            let count = MDM_PALETTE_TEX_HEIGHT - start;
            let byte_off = self.staged_bytes.len();
            let src_start = (start as usize) * MDM_PALETTE_ROW_BYTES;
            let src_end = (MDM_PALETTE_TEX_HEIGHT as usize) * MDM_PALETTE_ROW_BYTES;
            self.staged_bytes
                .extend_from_slice(&self.cpu_bytes[src_start..src_end]);
            self.staged_runs.push((start, count, byte_off));
        }
        self.dirty_rows = [0; 4];
        self.dirty = false;
        if !self.staged_runs.is_empty() {
            self.staged_generation = self.staged_generation.wrapping_add(1);
        }
    }

    /// Flush dirty bone-palette / lightgrid edits into [`MDM_BONE_PALETTE_TEXTURE_HANDLE`] once
    /// per frame (staging only dirty rows for `render_queue.write_texture` once the GPU image is
    /// registered, or copying into `Assets<Image>` in headless tests).
    pub fn flush_to_image(&mut self, images: &mut Assets<Image>) {
        if !self.dirty || self.cpu_bytes.len() != MDM_PALETTE_BYTES_LEN {
            return;
        }
        if !images.contains(&MDM_BONE_PALETTE_TEXTURE_HANDLE) {
            self.dirty = false;
            self.dirty_rows = [0; 4];
            let image = build_mdm_bone_palette_image(self.cpu_bytes.clone());
            let _ = images.insert(&MDM_BONE_PALETTE_TEXTURE_HANDLE, image);
            return;
        }
        if self.use_gpu_queue {
            self.stage_dirty_rows();
            return;
        }
        self.dirty = false;
        self.dirty_rows = [0; 4];
        if let Some(mut image) = images.get_mut(&MDM_BONE_PALETTE_TEXTURE_HANDLE)
            && let Some(data) = image.data.as_mut()
            && data.len() == MDM_PALETTE_BYTES_LEN
        {
            data.copy_from_slice(&self.cpu_bytes);
        } else {
            let image = build_mdm_bone_palette_image(self.cpu_bytes.clone());
            let _ = images.insert(&MDM_BONE_PALETTE_TEXTURE_HANDLE, image);
        }
    }

    /// Read back a `Vec4` texel from the CPU staging buffer (for unit tests).
    #[cfg(test)]
    #[must_use]
    pub(crate) fn read_texel(&self, row: usize, col: usize) -> Vec4 {
        let texel_idx = row * (MDM_PALETTE_TEX_WIDTH as usize) + col;
        let off = texel_idx * RGBA32F_BYTES;
        let ch = |i: usize| {
            let b = &self.cpu_bytes[off + i * 4..off + i * 4 + 4];
            f32::from_le_bytes([b[0], b[1], b[2], b[3]])
        };
        Vec4::new(ch(0), ch(1), ch(2), ch(3))
    }
}

/// Evaluates `SkyCeilingMap` roof shelter in `[0.0, 1.0]` (`1.0` = open sky, `0.0` = deep
/// beneath a solid roof) at a character's chest height (`bevy_pos.y + 32.0`), matching
/// `q3_enhanced.wgsl::q3_ibl_shelter_factor` (`12..48` Quake units below the roof).
fn compute_rig_sky_shelter(ceiling: &crate::vfx::SkyCeilingMap, bevy_pos: Vec3) -> f32 {
    if !bevy_pos.is_finite() {
        return 1.0;
    }
    let Some(ceiling_y) = ceiling.ceiling_height_at(bevy_pos.x, bevy_pos.z) else {
        return 1.0;
    };
    let depth_below = ceiling_y - (bevy_pos.y + 32.0);
    let t = ((depth_below - 12.0) / (48.0 - 12.0)).clamp(0.0, 1.0);
    1.0 - t * t * (3.0 - 2.0 * t)
}

/// `PostUpdate` (after [`update_dynamic_lightgrid_system`]): mirrors each GPU-skinned character
/// root's [`LightgridLit::keys`] and [`crate::vfx::SkyCeilingMap`] shelter into texels `384..388`
/// of [`MdmBonePaletteAtlas`] without duplicating any BSP lightgrid lookups or mutating per-rig
/// materials.
pub fn sync_mdm_skinned_lightgrid_system(
    settings: Option<Res<RenderSettings>>,
    ceiling: Option<Res<crate::vfx::SkyCeilingMap>>,
    mut bone_atlas: Option<ResMut<MdmBonePaletteAtlas>>,
    mut images: Option<ResMut<Assets<Image>>>,
    mut rigs: Query<(&mut CharacterRig, &GlobalTransform, Option<&LightgridLit>)>,
) {
    let Some(atlas_ref) = bone_atlas.as_deref() else {
        return;
    };
    if rigs.is_empty() && !atlas_ref.is_dirty() {
        return;
    }
    let Some(atlas) = bone_atlas.as_deref_mut() else {
        return;
    };
    let (et_unit_light, classic) = settings.as_deref().map_or((1.1, false), |s| {
        (s.lightmap_exposure(), s.preset == VisualPreset::Classic)
    });
    let settings_changed = settings.as_ref().is_some_and(|s| s.is_changed());
    let ceiling_valid = ceiling
        .as_deref()
        .filter(|c| c.dimensions().0 > 0 && c.dimensions().1 > 0);
    for (mut rig, global_tf, lit) in &mut rigs {
        let Some(slot) = rig.gpu_slot else {
            continue;
        };
        let keys = lit.and_then(LightgridLit::keys);
        if rig.last_lightgrid_keys != keys || settings_changed {
            atlas.write_rig_lightgrid(slot, keys, et_unit_light, classic);
            rig.last_lightgrid_keys = keys;
        }
        // Only world characters (carrying `LightgridLit`) sample the map's `SkyCeilingMap`;
        // limbo `CharacterPreview` rigs are lit by their own isolated preview lights.
        let shelter = if lit.is_some()
            && let Some(c) = ceiling_valid
        {
            Some(compute_rig_sky_shelter(c, global_tf.translation()))
        } else {
            None
        };
        let shelter_q = shelter.map(|s| (s.clamp(0.0, 1.0) * 255.0).round() as u8);
        if rig.last_sky_shelter_q != shelter_q {
            atlas.write_rig_shelter(slot, shelter);
            rig.last_sky_shelter_q = shelter_q;
        }
    }
    if atlas.is_dirty()
        && let Some(images) = images.as_deref_mut()
    {
        atlas.flush_to_image(images);
    }
}

fn compose_mdm_shader(body: &str, world: &str) -> Option<String> {
    let (_, shared) = world.split_once("//#BEGIN_CHARACTER_SHADING")?;
    let (shared, _) = shared.split_once("//#END_CHARACTER_SHADING")?;
    let (before, after) = body.split_once("//#CHARACTER_SHADING")?;
    Some(format!("{before}{shared}{after}"))
}

/// Registers the embedded `mdm_skinned.wgsl` WESL shader in `Assets<Shader>` (and in
/// `ShaderReloadRegistry` when `--features dev-hot-reload` is enabled).
pub fn register_mdm_skinned_shader(app: &mut App) {
    register_composed_shader(
        app,
        &MDM_SKINNED_SHADER_HANDLE,
        ComposedShaderSpec {
            primary_file_name: "mdm_skinned.wgsl",
            dependency_file_name: "q3_enhanced.wgsl",
            embedded_path: "embedded://etgold_client/mdm_skinned.wesl",
            kind: ShaderKind::Wesl,
            embedded_primary: MDM_SKINNED_SHADER_SOURCE,
            embedded_dependency: Q3_ENHANCED_SHADER_SOURCE,
            compose: compose_mdm_shader,
        },
    );
}

/// Render-world staging buffer for in-place `render_queue.write_texture` row uploads into
/// [`MDM_BONE_PALETTE_TEXTURE_HANDLE`].
#[derive(Resource, Default)]
struct PendingMdmBonePaletteUpload {
    last_extracted_generation: u64,
    runs: Vec<(u32, u32, usize)>,
    bytes: Vec<u8>,
}

fn extract_mdm_bone_palette_uploads(
    atlas: Extract<Option<Res<MdmBonePaletteAtlas>>>,
    mut pending: ResMut<PendingMdmBonePaletteUpload>,
) {
    let Some(atlas) = atlas.as_deref() else {
        return;
    };
    if atlas.staged_generation == pending.last_extracted_generation {
        return;
    }
    pending.last_extracted_generation = atlas.staged_generation;
    if pending.runs.is_empty() {
        pending.bytes.clear();
        pending.bytes.extend_from_slice(&atlas.staged_bytes);
        pending.runs.extend_from_slice(&atlas.staged_runs);
    } else if pending.bytes.len() + atlas.staged_bytes.len() >= MDM_PALETTE_BYTES_LEN
        && atlas.cpu_bytes.len() == MDM_PALETTE_BYTES_LEN
    {
        // If `GpuImage` was not ready for several frames, coalesce into one full upload.
        pending.runs.clear();
        pending.bytes.clear();
        pending.bytes.extend_from_slice(&atlas.cpu_bytes);
        pending.runs.push((0, MDM_PALETTE_TEX_HEIGHT, 0));
    } else {
        let base = pending.bytes.len();
        pending.bytes.extend_from_slice(&atlas.staged_bytes);
        for &(start_row, row_count, off) in &atlas.staged_runs {
            pending.runs.push((start_row, row_count, base + off));
        }
    }
}

fn upload_mdm_bone_palette_texture(
    mut pending: ResMut<PendingMdmBonePaletteUpload>,
    gpu_images: Res<RenderAssets<GpuImage>>,
    render_queue: Res<RenderQueue>,
) {
    if pending.runs.is_empty() {
        return;
    }
    let Some(gpu_image) = gpu_images.get(MDM_BONE_PALETTE_TEXTURE_HANDLE.id()) else {
        return;
    };
    if gpu_image.texture_descriptor.size.width == MDM_PALETTE_TEX_WIDTH
        && gpu_image
            .texture_descriptor
            .usage
            .contains(TextureUsages::COPY_DST)
    {
        let tex_h = gpu_image.texture_descriptor.size.height;
        for &(start_row, row_count, byte_off) in &pending.runs {
            if row_count == 0 || start_row.saturating_add(row_count) > tex_h {
                continue;
            }
            let byte_len = (row_count as usize) * MDM_PALETTE_ROW_BYTES;
            let Some(slice) = pending.bytes.get(byte_off..byte_off + byte_len) else {
                continue;
            };
            render_queue.write_texture(
                TexelCopyTextureInfo {
                    texture: &gpu_image.texture,
                    mip_level: 0,
                    origin: Origin3d {
                        x: 0,
                        y: start_row,
                        z: 0,
                    },
                    aspect: TextureAspect::All,
                },
                slice,
                TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(MDM_PALETTE_ROW_BYTES as u32),
                    rows_per_image: Some(row_count),
                },
                Extent3d {
                    width: MDM_PALETTE_TEX_WIDTH,
                    height: row_count,
                    depth_or_array_layers: 1,
                },
            );
        }
    }
    pending.runs.clear();
    pending.bytes.clear();
}

/// Registers the embedded `mdm_skinned.wgsl` shader, [`MdmSkinnedMaterial`] render pipeline,
/// shared [`MdmBonePaletteAtlas`] texture, and per-rig lightgrid sync system.
#[derive(Debug, Default)]
pub struct MdmGpuSkinningPlugin;

impl Plugin for MdmGpuSkinningPlugin {
    fn build(&self, app: &mut App) {
        register_mdm_skinned_shader(app);
        let mut initial_atlas = MdmBonePaletteAtlas::default();
        initial_atlas.ensure_cpu_bytes();
        if let Some(mut images) = app.world_mut().get_resource_mut::<Assets<Image>>() {
            initial_atlas.flush_to_image(&mut images);
        }
        let enabled = mdm_gpu_skinning_enabled(std::env::var(MDM_GPU_SKIN_ENV).ok().as_deref());
        app.add_plugins(MaterialPlugin::<MdmSkinnedMaterial>::default())
            .insert_resource(initial_atlas)
            .init_resource::<CharacterCache>();
        if let Some(mut cache) = app.world_mut().get_resource_mut::<CharacterCache>() {
            cache.set_gpu_skinning_enabled(enabled);
        }
        app.add_systems(
            PostUpdate,
            sync_mdm_skinned_lightgrid_system
                .after(update_dynamic_lightgrid_system)
                .after(sync_visual_lab_materials_system),
        );
        if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
            render_app
                .init_resource::<PendingMdmBonePaletteUpload>()
                .add_systems(ExtractSchedule, extract_mdm_bone_palette_uploads)
                .add_systems(
                    Render,
                    upload_mdm_bone_palette_texture
                        .in_set(RenderSystems::PrepareAssets)
                        .after(prepare_assets::<GpuImage>),
                );
            if let Some(mut atlas) = app.world_mut().get_resource_mut::<MdmBonePaletteAtlas>() {
                atlas.use_gpu_queue = true;
            }
        }
    }
}
