// ETGold GPU `.mdm` character skinning shader (Bevy 0.20 WESL extension over StandardMaterial,
// #91, #121, `render/characters/gpu_skin.rs`).
//
// Each `(char_path, undressed, surface, lod_tier)` shares ONE immutable `RENDER_WORLD` static mesh
// with compact `Indices::U16` and exact `R_MDM` 4-bone vertex attributes at locations 8..=13:
// - `@location(8)  packed_bones: u32`       (`b0 | (b1 << 8) | (b2 << 16) | (b3 << 24)`)
// - `@location(9)  bone_weights: vec4<f32>` (renormalized weights; slot 0 is `weights[0]`)
// - `@location(10) offset_0: vec3<f32>`     (weight 0 bone-local offset in Bevy Y-up)
// - `@location(11) offset_1: vec3<f32>`     (weight 1 bone-local offset in Bevy Y-up)
// - `@location(12) offset_2: vec3<f32>`     (weight 2 bone-local offset in Bevy Y-up)
// - `@location(13) offset_3: vec3<f32>`     (weight 3 bone-local offset in Bevy Y-up)
// - `vertex.normal`:  `MdmVertex::normal` in slot-0 (`weights[0]`) bone-local Bevy Y-up space
// - `vertex.tangent`: optional MikkTSpace tangent rotated into slot-0 bone-local space
//
// Per-rig live bone matrices (`128 × 3×4` affine rows in Bevy Y-up) and per-rig BSP lightgrid
// irradiance live in the shared `400 × 256` `Rgba32Float` atlas texture at `@binding(100)`,
// indexed by the entity's `MeshTag` row (`mesh_functions::get_tag`). Both forward, deferred,
// depth/normal prepasses, and CSM shadow cascades skin on the GPU with zero CPU vertex writes.

import bevy_pbr::render::{
    mesh_functions,
    view_transformations::position_world_to_clip,
};

@if(!PREPASS_PIPELINE || DEFERRED_PREPASS)
import bevy_pbr::render::{
    mesh_view_bindings::view,
    pbr_fragment::pbr_input_from_standard_material,
    pbr_functions::alpha_discard,
};

@if(PREPASS_PIPELINE)
import bevy_pbr::prepass::io::{Vertex, VertexOutput, decompress_vertex};
@if(PREPASS_PIPELINE && DEFERRED_PREPASS)
import bevy_pbr::prepass::io::FragmentOutput;
@if(PREPASS_PIPELINE && DEFERRED_PREPASS)
import bevy_pbr::deferred::functions::deferred_output;

@if(!PREPASS_PIPELINE)
import bevy_pbr::render::{
    forward_io::{Vertex, VertexOutput, FragmentOutput, decompress_vertex},
    pbr_functions::{apply_pbr_lighting, main_pass_post_lighting_processing},
    pbr_types::{STANDARD_MATERIAL_FLAGS_FOG_ENABLED_BIT, STANDARD_MATERIAL_FLAGS_UNLIT_BIT},
};
@if(!PREPASS_PIPELINE && DISTANCE_FOG)
import bevy_pbr::render::mesh_view_bindings::fog;

@group(constants::MATERIAL_BIND_GROUP) @binding(100)
var mdm_bone_palette: texture_2d<f32>;

const MDM_MAX_BONES: u32 = 128u;
const MDM_LIGHT_TEXEL_BASE: i32 = 384;

fn mdm_rig_row(instance_index: u32) -> i32 {
    let dims = textureDimensions(mdm_bone_palette, 0);
    let max_row = max(i32(dims.y) - 1, 0);
    let tag = mesh_functions::get_tag(instance_index);
    return clamp(i32(tag), 0, max_row);
}

fn mdm_transform_point(row: i32, bone_idx: u32, local_offset: vec3<f32>) -> vec3<f32> {
    let b = min(bone_idx, MDM_MAX_BONES - 1u);
    let col = i32(b * 3u);
    let r0 = textureLoad(mdm_bone_palette, vec2<i32>(col, row), 0);
    let r1 = textureLoad(mdm_bone_palette, vec2<i32>(col + 1, row), 0);
    let r2 = textureLoad(mdm_bone_palette, vec2<i32>(col + 2, row), 0);
    return vec3<f32>(
        dot(r0.xyz, local_offset) + r0.w,
        dot(r1.xyz, local_offset) + r1.w,
        dot(r2.xyz, local_offset) + r2.w,
    );
}

fn mdm_transform_vector(row: i32, bone_idx: u32, local_vec: vec3<f32>) -> vec3<f32> {
    let b = min(bone_idx, MDM_MAX_BONES - 1u);
    let col = i32(b * 3u);
    let r0 = textureLoad(mdm_bone_palette, vec2<i32>(col, row), 0);
    let r1 = textureLoad(mdm_bone_palette, vec2<i32>(col + 1, row), 0);
    let r2 = textureLoad(mdm_bone_palette, vec2<i32>(col + 2, row), 0);
    return vec3<f32>(
        dot(r0.xyz, local_vec),
        dot(r1.xyz, local_vec),
        dot(r2.xyz, local_vec),
    );
}

fn mdm_skin_position(
    row: i32,
    packed_bones: u32,
    weights: vec4<f32>,
    offset_0: vec3<f32>,
    offset_1: vec3<f32>,
    offset_2: vec3<f32>,
    offset_3: vec3<f32>,
    fallback_pos: vec3<f32>,
) -> vec3<f32> {
    let w_sum = weights.x + weights.y + weights.z + weights.w;
    if w_sum <= 1e-6 {
        return fallback_pos;
    }
    var pos = vec3<f32>(0.0);
    if weights.x > 0.0 {
        let b0 = packed_bones & 0xffu;
        pos += mdm_transform_point(row, b0, offset_0) * weights.x;
    }
    if weights.y > 0.0 {
        let b1 = (packed_bones >> 8u) & 0xffu;
        pos += mdm_transform_point(row, b1, offset_1) * weights.y;
    }
    if weights.z > 0.0 {
        let b2 = (packed_bones >> 16u) & 0xffu;
        pos += mdm_transform_point(row, b2, offset_2) * weights.z;
    }
    if weights.w > 0.0 {
        let b3 = (packed_bones >> 24u) & 0xffu;
        pos += mdm_transform_point(row, b3, offset_3) * weights.w;
    }
    return pos;
}

fn mdm_skin_vector(row: i32, packed_bones: u32, local_vec: vec3<f32>) -> vec3<f32> {
    let b0 = packed_bones & 0xffu;
    let rotated = mdm_transform_vector(row, b0, local_vec);
    let len_sq = dot(rotated, rotated);
    if len_sq > 1e-8 {
        return rotated * inverseSqrt(len_sq);
    }
    return local_vec;
}

@if(!PREPASS_PIPELINE)
@vertex
fn vertex(
    vertex_in: Vertex,
    @location(8) packed_bones: u32,
    @location(9) bone_weights: vec4<f32>,
    @location(10) offset_0: vec3<f32>,
    @location(11) offset_1: vec3<f32>,
    @location(12) offset_2: vec3<f32>,
    @location(13) offset_3: vec3<f32>,
) -> VertexOutput {
    var out: VertexOutput;
    let vertex = decompress_vertex(vertex_in, vertex_in.instance_index);
    let world_from_local = mesh_functions::get_world_from_local(vertex_in.instance_index);
    let row = mdm_rig_row(vertex_in.instance_index);

@if(VERTEX_NORMALS) {
    let skinned_normal = mdm_skin_vector(row, packed_bones, vertex.normal);
    out.world_normal = mesh_functions::mesh_normal_local_to_world(
        skinned_normal,
        vertex_in.instance_index,
    );
}

@if(VERTEX_POSITIONS) {
    let skinned_pos = mdm_skin_position(
        row,
        packed_bones,
        bone_weights,
        offset_0,
        offset_1,
        offset_2,
        offset_3,
        vertex.position,
    );
    out.world_position = mesh_functions::mesh_position_local_to_world(
        world_from_local,
        vec4<f32>(skinned_pos, 1.0),
    );
    out.position = position_world_to_clip(out.world_position.xyz);
}

@if(VERTEX_UVS_A)
    out.uv = vertex.uv;
@if(VERTEX_UVS_B)
    out.uv_b = vertex.uv_b;

@if(VERTEX_TANGENTS) {
    let skinned_tangent_xyz = mdm_skin_vector(row, packed_bones, vertex.tangent.xyz);
    out.world_tangent = mesh_functions::mesh_tangent_local_to_world(
        world_from_local,
        vec4<f32>(skinned_tangent_xyz, vertex.tangent.w),
        vertex_in.instance_index,
    );
}

@if(VERTEX_COLORS)
    out.color = vertex.color;

@if(VERTEX_OUTPUT_INSTANCE_INDEX)
    out.instance_index = vertex_in.instance_index;

@if(VISIBILITY_RANGE_DITHER)
    out.visibility_range_dither = mesh_functions::get_visibility_range_dither_level(
        vertex_in.instance_index,
        world_from_local[3],
    );

    return out;
}

@if(PREPASS_PIPELINE)
@vertex
fn vertex(
    vertex_in: Vertex,
    @location(8) packed_bones: u32,
    @location(9) bone_weights: vec4<f32>,
    @location(10) offset_0: vec3<f32>,
    @location(11) offset_1: vec3<f32>,
    @location(12) offset_2: vec3<f32>,
    @location(13) offset_3: vec3<f32>,
) -> VertexOutput {
    var out: VertexOutput;
    let vertex = decompress_vertex(vertex_in, vertex_in.instance_index);
    let world_from_local = mesh_functions::get_world_from_local(vertex_in.instance_index);
    let row = mdm_rig_row(vertex_in.instance_index);

    let skinned_pos = mdm_skin_position(
        row,
        packed_bones,
        bone_weights,
        offset_0,
        offset_1,
        offset_2,
        offset_3,
        vertex.position,
    );
    out.world_position = mesh_functions::mesh_position_local_to_world(
        world_from_local,
        vec4<f32>(skinned_pos, 1.0),
    );
    out.position = position_world_to_clip(out.world_position.xyz);
@if(UNCLIPPED_DEPTH_ORTHO_EMULATION) {
    out.unclipped_depth = out.position.z;
    out.position.z = min(out.position.z, 1.0);
}

@if(VERTEX_UVS_A)
    out.uv = vertex.uv;
@if(VERTEX_UVS_B)
    out.uv_b = vertex.uv_b;

@if(NORMAL_PREPASS_OR_DEFERRED_PREPASS) {
@if(VERTEX_NORMALS) {
    let skinned_normal = mdm_skin_vector(row, packed_bones, vertex.normal);
    out.world_normal = mesh_functions::mesh_normal_local_to_world(
        skinned_normal,
        vertex_in.instance_index,
    );
}

@if(VERTEX_TANGENTS) {
    let skinned_tangent_xyz = mdm_skin_vector(row, packed_bones, vertex.tangent.xyz);
    out.world_tangent = mesh_functions::mesh_tangent_local_to_world(
        world_from_local,
        vec4<f32>(skinned_tangent_xyz, vertex.tangent.w),
        vertex_in.instance_index,
    );
}
}

@if(VERTEX_COLORS)
    out.color = vertex.color;

@if(MOTION_VECTOR_PREPASS) {
    let prev_model = mesh_functions::get_previous_world_from_local(vertex_in.instance_index);
    out.previous_world_position = mesh_functions::mesh_position_local_to_world(
        prev_model,
        vec4<f32>(skinned_pos, 1.0),
    );
}

@if(VERTEX_OUTPUT_INSTANCE_INDEX)
    out.instance_index = vertex_in.instance_index;

@if(VISIBILITY_RANGE_DITHER)
    out.visibility_range_dither = mesh_functions::get_visibility_range_dither_level(
        vertex_in.instance_index,
        world_from_local[3],
    );

    return out;
}

@if(!PREPASS_PIPELINE || DEFERRED_PREPASS)
@fragment
fn fragment(
    in: VertexOutput,
    @builtin(front_facing) is_front: bool,
) -> FragmentOutput {
    var pbr_input = pbr_input_from_standard_material(in, is_front);
    var use_lg_irradiance = false;
    var lg_irradiance = vec3<f32>(0.0);
    var et_unit_light = 1.0;

@if(VERTEX_OUTPUT_INSTANCE_INDEX) {
    let row = mdm_rig_row(in.instance_index);
    let lg_ambient = textureLoad(mdm_bone_palette, vec2<i32>(MDM_LIGHT_TEXEL_BASE, row), 0);
    let lg_shelter_raw = textureLoad(mdm_bone_palette, vec2<i32>(MDM_LIGHT_TEXEL_BASE + 3, row), 0);
    let has_shelter = lg_shelter_raw.a > 0.5;
    let shelter = select(1.0, clamp(lg_shelter_raw.x, 0.0, 1.0), has_shelter);
    if lg_ambient.a > 0.5 {
        let lg_directed =
            textureLoad(mdm_bone_palette, vec2<i32>(MDM_LIGHT_TEXEL_BASE + 1, row), 0);
        let lg_dir_raw =
            textureLoad(mdm_bone_palette, vec2<i32>(MDM_LIGHT_TEXEL_BASE + 2, row), 0);
        let dir_len_sq = dot(lg_dir_raw.xyz, lg_dir_raw.xyz);
        let lg_dir = select(
            vec3<f32>(0.0, 1.0, 0.0),
            lg_dir_raw.xyz * inverseSqrt(max(dir_len_sq, 1e-8)),
            dir_len_sq > 1e-8,
        );
        let lg_amb = max(lg_ambient.rgb, vec3<f32>(0.038));
        let ndl = clamp(dot(pbr_input.N, lg_dir), 0.0, 1.0);
        let hemi_bounce = mix(0.88, 1.08, clamp(pbr_input.N.y * 0.5 + 0.5, 0.0, 1.0));
        pbr_input.diffuse_occlusion = vec3<f32>(0.0);
        // Attenuate outdoor HDR Sky IBL specular in shadowed / indoor lightgrid cells (matching
        // `q3_enhanced.wgsl::q3_ibl_local_weight_with_shelter`) so dark uniforms never glow.
        let lg_local = lg_amb + lg_directed.rgb * 0.5;
        let lg_lum = dot(max(lg_local, vec3<f32>(0.0)), vec3<f32>(0.2126, 0.7152, 0.0722));
        let ibl_w = smoothstep(0.01, 0.35, lg_lum) * shelter;
        pbr_input.specular_occlusion *= ibl_w;
        lg_irradiance = lg_amb * hemi_bounce + lg_directed.rgb * (lg_dir_raw.w * ndl);
        // `lg_directed.w` stores `settings.lightmap_exposure()` (physical cd/m^2, matching
        // `q3.light_params.x`); multiply by `view.exposure` just like `q3_enhanced.wgsl` so
        // lightgrid irradiance stays in the same post-exposure unit space as `apply_pbr_lighting`.
        et_unit_light = max(lg_directed.w, 0.0) * view.exposure;
        use_lg_irradiance = true;
    } else if lg_ambient.a > 0.1 {
        let flat_lum = dot(max(lg_ambient.rgb, vec3<f32>(0.0)), vec3<f32>(0.2126, 0.7152, 0.0722));
        pbr_input.specular_occlusion *= smoothstep(0.01, 0.35, flat_lum) * shelter;
        pbr_input.material.base_color = vec4<f32>(
            pbr_input.material.base_color.rgb * lg_ambient.rgb,
            pbr_input.material.base_color.a,
        );
    } else if has_shelter {
        // Non-lightmapped worlds (`.egw`): mirror `q3_enhanced.wgsl`'s `SkyCeilingMap` indoor
        // shelter so characters beneath roofs suppress outdoor Sky IBL specular and match rooms.
        pbr_input.specular_occlusion *= shelter;
        pbr_input.diffuse_occlusion *= mix(0.62, 1.0, shelter);
    }
}

    pbr_input.material.base_color = alpha_discard(
        pbr_input.material.flags,
        pbr_input.material.alpha_cutoff,
        pbr_input.material.base_color,
    );

@if(PREPASS_PIPELINE) {
    if use_lg_irradiance {
        let lg_diffuse_color =
            pbr_input.material.base_color.rgb * (1.0 - pbr_input.material.metallic);
        let lg_extra = lg_diffuse_color * lg_irradiance * et_unit_light;
        pbr_input.material.emissive = vec4<f32>(
            pbr_input.material.emissive.rgb + lg_extra,
            pbr_input.material.emissive.a,
        );
    }
    return deferred_output(in, pbr_input);
} @else {
    var out: FragmentOutput;
    if (pbr_input.material.flags & STANDARD_MATERIAL_FLAGS_UNLIT_BIT) == 0u {
        out.color = apply_pbr_lighting(pbr_input);
        if use_lg_irradiance {
            let lg_diffuse_color =
                pbr_input.material.base_color.rgb * (1.0 - pbr_input.material.metallic);
            let lg_extra = lg_diffuse_color * lg_irradiance * et_unit_light;
            out.color = vec4<f32>(out.color.rgb + lg_extra, out.color.a);
        }
    } else {
        out.color = pbr_input.material.base_color;
    }
@if(DISTANCE_FOG) {
    let wants_fog = (pbr_input.material.flags & STANDARD_MATERIAL_FLAGS_FOG_ENABLED_BIT) != 0u;
    pbr_input.material.flags = pbr_input.material.flags & (~STANDARD_MATERIAL_FLAGS_FOG_ENABLED_BIT);
    out.color = mdm_apply_display_fog(in.world_position.xyz, out.color, wants_fog);
}
    out.color = main_pass_post_lighting_processing(pbr_input, out.color);
    return out;
}
}

@if(!PREPASS_PIPELINE && DISTANCE_FOG)
fn mdm_srgb_encode_fast(c: vec3<f32>) -> vec3<f32> {
    let x = max(c, vec3<f32>(0.0));
    let s1 = sqrt(x);
    let s2 = sqrt(s1);
    let s3 = sqrt(s2);
    let mid = 0.662002687 * s1 + 0.684122060 * s2 - 0.323583601 * s3 - 0.0225411470 * x;
    let hi = vec3<f32>(1.0) + (s1 - vec3<f32>(1.0)) * (1.055 / 1.2);
    let curve = select(mid, hi, x > vec3<f32>(1.0));
    return select(curve, x * 12.92, x <= vec3<f32>(0.0031308));
}

@if(!PREPASS_PIPELINE && DISTANCE_FOG)
fn mdm_srgb_decode_fast(c: vec3<f32>) -> vec3<f32> {
    let y = max(c, vec3<f32>(0.0));
    let mid = y * (y * (y * 0.305306011 + vec3<f32>(0.682171111)) + vec3<f32>(0.012522878));
    let u = vec3<f32>(1.0) + (y - vec3<f32>(1.0)) * (1.2 / 1.055);
    let hi = u * u;
    let curve = select(mid, hi, y > vec3<f32>(1.0));
    return select(curve, y / 12.92, y <= vec3<f32>(0.04045));
}

// Display-space view-forward-Z distance fog matching `q3_enhanced.wgsl` and `egw_terrain.wgsl`.
// Blending fog in sRGB display space prevents sky haze from washing out dark shadowed character
// uniforms into pale milky silhouettes at medium range.
@if(!PREPASS_PIPELINE && DISTANCE_FOG)
fn mdm_apply_display_fog(
    world_pos: vec3<f32>,
    color: vec4<f32>,
    fog_enabled: bool,
) -> vec4<f32> {
    if !fog_enabled || fog.mode == 0u || fog.base_color.a <= 0.0 {
        return color;
    }
    let fwd_raw = view.world_from_view[2].xyz;
    let fwd_len_sq = dot(fwd_raw, fwd_raw);
    let view_forward = select(
        vec3<f32>(0.0, 0.0, -1.0),
        -fwd_raw * inverseSqrt(max(fwd_len_sq, 1e-12)),
        fwd_len_sq > 1e-12,
    );
    let forward_z = max(dot(world_pos - view.world_position, view_forward), 0.0);
    var fog_alpha = vec3<f32>(0.0);
    if fog.mode == 1u {
        let span = max(fog.be.y - fog.be.x, 1e-4);
        let raw = clamp((forward_z - fog.be.x) / span, 0.0, 1.0);
        fog_alpha = vec3<f32>(clamp(fog.base_color.a * raw, 0.0, 1.0));
    } else if fog.mode == 2u {
        let raw = 1.0 - exp(-forward_z * max(fog.be.x, 0.0));
        fog_alpha = vec3<f32>(clamp(fog.base_color.a * raw, 0.0, 1.0));
    } else if fog.mode == 3u {
        let d = forward_z * max(fog.be.x, 0.0);
        let raw = 1.0 - exp(-(d * d));
        fog_alpha = vec3<f32>(clamp(fog.base_color.a * raw, 0.0, 1.0));
    } else if fog.mode == 4u {
        let ext = vec3<f32>(1.0) - exp(-forward_z * max(fog.be, vec3<f32>(0.0)));
        fog_alpha = clamp(ext * fog.base_color.a, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if any(fog_alpha > vec3<f32>(0.0)) {
        let lit_g = mdm_srgb_encode_fast(color.rgb);
        let fog_g = mdm_srgb_encode_fast(fog.base_color.rgb);
        return vec4<f32>(mdm_srgb_decode_fast(mix(lit_g, fog_g, fog_alpha)), color.a);
    }
    return color;
}
