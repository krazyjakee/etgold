//! Unit tests with synthetic binary builders for `.md3`, `.tag`, `.mdx`, `.mdm`, `.mds`,
//! `.skin`, and animation configs, plus optional stock `pak0.pk3` integration tests.

use std::path::PathBuf;
use std::sync::Arc;

use etgold_vfs::{Vfs, VfsConfig};
use glam::{Mat3, Vec2, Vec3};

use crate::anim::{AnimGroup, AnimationTable, CharacterDef};
use crate::character::{LoadedCharacter, SkeletonCache};
use crate::error::ModelError;
use crate::md3::{MD3_MAGIC, MD3_VERSION, Md3Model};
use crate::mdm::{
    MDM_MAGIC, MDM_VERSION, MdmModel, MdmWeight, evaluate_tag, evaluate_tag_pose, lod_indices_into,
    skin_surface, skin_surface_into, skin_surface_lod, top_four_weights,
};
use crate::mds::{MDS_MAGIC, MDS_VERSION, MdsModel};
use crate::mdx::{MDX_MAGIC, MDX_VERSION, MdxSkeleton};
use crate::skin::SkinMapping;
use crate::tag::{TAG_MAGIC, TAG_MAGIC_WET, TAG_VERSION, TagFile};
use crate::types::{
    SHORT_TO_ANGLE_DEG, TagPose, TagTransform, angles_to_axis, decode_md3_normal, encode_md3_normal,
};

fn push_fixed_str(buf: &mut Vec<u8>, s: &str, len: usize) {
    let mut raw = vec![0u8; len];
    let bytes = s.as_bytes();
    let copy_len = bytes.len().min(len.saturating_sub(1));
    raw[..copy_len].copy_from_slice(&bytes[..copy_len]);
    buf.extend_from_slice(&raw);
}

fn push_i16(buf: &mut Vec<u8>, v: i16) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn push_u16(buf: &mut Vec<u8>, v: u16) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn push_i32(buf: &mut Vec<u8>, v: i32) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn push_f32(buf: &mut Vec<u8>, v: f32) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn push_vec3(buf: &mut Vec<u8>, v: Vec3) {
    push_f32(buf, v.x);
    push_f32(buf, v.y);
    push_f32(buf, v.z);
}

fn push_mat3(buf: &mut Vec<u8>, m: Mat3) {
    push_vec3(buf, m.x_axis);
    push_vec3(buf, m.y_axis);
    push_vec3(buf, m.z_axis);
}

fn deg_to_short(deg: f32) -> i16 {
    (deg / SHORT_TO_ANGLE_DEG).round() as i16
}

fn build_synthetic_md3() -> Vec<u8> {
    let num_frames = 2i32;
    let num_tags = 1i32;
    let num_surfaces = 1i32;

    let ofs_frames = 108i32;
    let ofs_tags = ofs_frames + num_frames * 56;
    let ofs_surfaces = ofs_tags + num_frames * num_tags * 112;

    // Build 1 surface with 3 vertices, 1 triangle, 1 shader, 2 frames
    let mut surf = Vec::new();
    let surf_ofs_shaders = 108i32;
    let surf_ofs_tris = surf_ofs_shaders + 68;
    let surf_ofs_st = surf_ofs_tris + 12;
    let surf_ofs_xyz = surf_ofs_st + 3 * 8;
    let surf_ofs_end = surf_ofs_xyz + num_frames * 3 * 8;

    surf.extend_from_slice(MD3_MAGIC);
    push_fixed_str(&mut surf, "u_body", 64);
    push_i32(&mut surf, 0); // flags
    push_i32(&mut surf, num_frames);
    push_i32(&mut surf, 1); // num_shaders
    push_i32(&mut surf, 3); // num_verts
    push_i32(&mut surf, 1); // num_tris
    push_i32(&mut surf, surf_ofs_tris);
    push_i32(&mut surf, surf_ofs_shaders);
    push_i32(&mut surf, surf_ofs_st);
    push_i32(&mut surf, surf_ofs_xyz);
    push_i32(&mut surf, surf_ofs_end);

    // Shader
    push_fixed_str(&mut surf, "models/test/default.tga", 64);
    push_i32(&mut surf, 0);

    // Triangle [0, 1, 2]
    push_i32(&mut surf, 0);
    push_i32(&mut surf, 1);
    push_i32(&mut surf, 2);

    // UVs
    for &(u, v) in &[(0.0f32, 0.0f32), (1.0, 0.0), (0.5, 1.0)] {
        push_f32(&mut surf, u);
        push_f32(&mut surf, v);
    }

    // Frame 0 vertices (positions at z = 0, normals = +Z)
    let n_up = encode_md3_normal(Vec3::Z);
    let n_x = encode_md3_normal(Vec3::X);
    for &(x, y, z) in &[(0i16, 0i16, 0i16), (64, 0, 0), (0, 64, 0)] {
        push_i16(&mut surf, x);
        push_i16(&mut surf, y);
        push_i16(&mut surf, z);
        push_u16(&mut surf, n_up);
    }
    // Frame 1 vertices (shifted +2.0 on Z => +128 in fixed point, normals = +X)
    for &(x, y, z) in &[(0i16, 0i16, 128i16), (64, 0, 128), (0, 64, 128)] {
        push_i16(&mut surf, x);
        push_i16(&mut surf, y);
        push_i16(&mut surf, z);
        push_u16(&mut surf, n_x);
    }
    assert_eq!(surf.len(), surf_ofs_end as usize);

    let ofs_end = ofs_surfaces + surf.len() as i32;

    let mut buf = Vec::with_capacity(ofs_end as usize);
    buf.extend_from_slice(MD3_MAGIC);
    push_i32(&mut buf, MD3_VERSION);
    push_fixed_str(&mut buf, "models/test/tri.md3", 64);
    push_i32(&mut buf, 0); // flags
    push_i32(&mut buf, num_frames);
    push_i32(&mut buf, num_tags);
    push_i32(&mut buf, num_surfaces);
    push_i32(&mut buf, 0); // num_skins
    push_i32(&mut buf, ofs_frames);
    push_i32(&mut buf, ofs_tags);
    push_i32(&mut buf, ofs_surfaces);
    push_i32(&mut buf, ofs_end);

    // 2 frames
    for f in 0..2 {
        push_vec3(&mut buf, Vec3::ZERO);
        push_vec3(&mut buf, Vec3::new(1.0, 1.0, f as f32 * 2.0));
        push_vec3(&mut buf, Vec3::ZERO);
        push_f32(&mut buf, 4.0);
        push_fixed_str(&mut buf, &format!("frame_{f}"), 16);
    }

    // 2 frames * 1 tag: frame 0 at origin (0,0,0) identity, frame 1 at (10,0,0) yaw 90 deg
    push_fixed_str(&mut buf, "tag_weapon", 64);
    push_vec3(&mut buf, Vec3::ZERO);
    push_mat3(&mut buf, Mat3::IDENTITY);

    push_fixed_str(&mut buf, "tag_weapon", 64);
    push_vec3(&mut buf, Vec3::new(10.0, 0.0, 0.0));
    push_mat3(&mut buf, angles_to_axis(Vec3::new(0.0, 90.0, 0.0)));

    buf.extend_from_slice(&surf);
    assert_eq!(buf.len(), ofs_end as usize);
    buf
}

fn build_synthetic_tag(magic: &[u8; 4]) -> Vec<u8> {
    let num_tags = 2i32;
    let ofs_end = 16 + num_tags * 112;
    let mut buf = Vec::with_capacity(ofs_end as usize);
    buf.extend_from_slice(magic);
    push_i32(&mut buf, TAG_VERSION);
    push_i32(&mut buf, num_tags);
    push_i32(&mut buf, ofs_end);

    push_fixed_str(&mut buf, "tag_turret", 64);
    push_vec3(&mut buf, Vec3::new(1.0, 2.0, 3.0));
    push_mat3(&mut buf, Mat3::IDENTITY);

    push_fixed_str(&mut buf, "tag_barrel", 64);
    push_vec3(&mut buf, Vec3::new(4.0, 5.0, 6.0));
    push_mat3(&mut buf, angles_to_axis(Vec3::new(0.0, 90.0, 0.0)));

    assert_eq!(buf.len(), ofs_end as usize);
    buf
}

fn build_synthetic_mdx() -> Vec<u8> {
    // 2 bones:
    // bone 0: pelvis (parent = -1, torso_weight = 0.0, parent_dist = 0.0)
    // bone 1: torso  (parent = 0,  torso_weight = 1.0, parent_dist = 10.0)
    // 2 frames:
    // frame 0: parent_offset = (0,0,0), bone0 angles=(0,0,0), bone1 angles=(0,0,0), ofs_angles=(pitch=-90 => +Z)
    // frame 1: parent_offset = (0,0,4), bone0 angles=(0,90,0), bone1 angles=(0,90,0), ofs_angles=(pitch=0,yaw=0 => +X)
    let num_frames = 2i32;
    let num_bones = 2i32;
    let ofs_frames = 96i32;
    let frame_stride = 52 + num_bones * 12;
    let ofs_bones = ofs_frames + num_frames * frame_stride;
    let ofs_end = ofs_bones + num_bones * 80;

    let mut buf = Vec::with_capacity(ofs_end as usize);
    buf.extend_from_slice(MDX_MAGIC);
    push_i32(&mut buf, MDX_VERSION);
    push_fixed_str(&mut buf, "animations/test/body.mdx", 64);
    push_i32(&mut buf, num_frames);
    push_i32(&mut buf, num_bones);
    push_i32(&mut buf, ofs_frames);
    push_i32(&mut buf, ofs_bones);
    push_i32(&mut buf, 0); // torso_parent
    push_i32(&mut buf, ofs_end);

    // Frame 0
    push_vec3(&mut buf, Vec3::splat(-10.0));
    push_vec3(&mut buf, Vec3::splat(10.0));
    push_vec3(&mut buf, Vec3::ZERO);
    push_f32(&mut buf, 16.0);
    push_vec3(&mut buf, Vec3::ZERO); // parent_offset
    // bone 0
    for s in [0i16, 0, 0, 0, 0, 0] {
        push_i16(&mut buf, s);
    }
    // bone 1: pitch = -90 deg points straight +Z (since -sin(-90) = +1)
    for s in [0i16, 0, 0, 0, deg_to_short(-90.0), 0] {
        push_i16(&mut buf, s);
    }

    // Frame 1
    push_vec3(&mut buf, Vec3::splat(-10.0));
    push_vec3(&mut buf, Vec3::splat(10.0));
    push_vec3(&mut buf, Vec3::ZERO);
    push_f32(&mut buf, 16.0);
    push_vec3(&mut buf, Vec3::new(0.0, 0.0, 4.0)); // parent_offset
    // bone 0: yaw 90 deg
    for s in [0i16, deg_to_short(90.0), 0, 0, 0, 0] {
        push_i16(&mut buf, s);
    }
    // bone 1: yaw 90 deg, ofs_angles=(0, 0) => +X
    for s in [0i16, deg_to_short(90.0), 0, 0, 0, 0] {
        push_i16(&mut buf, s);
    }

    // Bone 0 info
    push_fixed_str(&mut buf, "Bip01 Pelvis", 64);
    push_i32(&mut buf, -1);
    push_f32(&mut buf, 0.0);
    push_f32(&mut buf, 0.0);
    push_i32(&mut buf, 0);

    // Bone 1 info
    push_fixed_str(&mut buf, "Bip01 Spine1", 64);
    push_i32(&mut buf, 0);
    push_f32(&mut buf, 1.0);
    push_f32(&mut buf, 10.0);
    push_i32(&mut buf, 0);

    assert_eq!(buf.len(), ofs_end as usize);
    buf
}

fn build_synthetic_mdm() -> Vec<u8> {
    // 1 surface with 4 verts (min_lod = 3), 2 triangles, 1 tag attached to bone 1
    let mut surf = Vec::new();
    let num_verts = 4i32;
    let num_tris = 2i32;
    let num_bone_refs = 2i32;

    // 4 verts * (24 + 1*20 = 44 bytes) = 176 bytes
    let ofs_verts = 176i32;
    let ofs_tris = ofs_verts + num_verts * 44;
    let ofs_collapse = ofs_tris + num_tris * 12;
    let ofs_bone_refs = ofs_collapse + num_verts * 4;
    let surf_ofs_end = ofs_bone_refs + num_bone_refs * 4;

    push_i32(&mut surf, 9); // SF_MDM
    push_fixed_str(&mut surf, "u_torso", 64);
    push_fixed_str(&mut surf, "models/players/test/torso", 64);
    push_i32(&mut surf, 0); // shader_index
    push_i32(&mut surf, 3); // min_lod
    push_i32(&mut surf, -100); // ofs_header
    push_i32(&mut surf, num_verts);
    push_i32(&mut surf, ofs_verts);
    push_i32(&mut surf, num_tris);
    push_i32(&mut surf, ofs_tris);
    push_i32(&mut surf, ofs_collapse);
    push_i32(&mut surf, num_bone_refs);
    push_i32(&mut surf, ofs_bone_refs);
    push_i32(&mut surf, surf_ofs_end);

    // Verts 0..2 bound to bone 0, vert 3 bound to bone 1
    let vert_specs = [
        (Vec3::Z, [0.0f32, 0.0], 0i32, Vec3::new(1.0, 0.0, 0.0)),
        (Vec3::Z, [1.0, 0.0], 0i32, Vec3::new(0.0, 1.0, 0.0)),
        (Vec3::Z, [0.0, 1.0], 0i32, Vec3::new(0.0, 0.0, 1.0)),
        (Vec3::X, [1.0, 1.0], 1i32, Vec3::new(2.0, 0.0, 0.0)),
    ];
    for &(normal, uv, bone_idx, offset) in &vert_specs {
        push_vec3(&mut surf, normal);
        push_f32(&mut surf, uv[0]);
        push_f32(&mut surf, uv[1]);
        push_i32(&mut surf, 1); // num_weights
        push_i32(&mut surf, bone_idx);
        push_f32(&mut surf, 1.0);
        push_vec3(&mut surf, offset);
    }

    // Triangles: [0, 1, 2] and [1, 2, 3]
    for &[i0, i1, i2] in &[[0i32, 1, 2], [1, 2, 3]] {
        push_i32(&mut surf, i0);
        push_i32(&mut surf, i1);
        push_i32(&mut surf, i2);
    }

    // Collapse map: vert 3 collapses to vert 2
    for c in [0i32, 1, 2, 2] {
        push_i32(&mut surf, c);
    }

    // Bone references
    push_i32(&mut surf, 0);
    push_i32(&mut surf, 1);
    assert_eq!(surf.len(), surf_ofs_end as usize);

    // 1 tag attached to bone 1 with bone_list = [0, 1]
    let mut tag = Vec::new();
    let tag_ofs_end = 128 + 2 * 4;
    push_fixed_str(&mut tag, "tag_weapon", 64);
    push_mat3(&mut tag, Mat3::IDENTITY);
    push_i32(&mut tag, 1); // bone_index
    push_vec3(&mut tag, Vec3::new(5.0, 0.0, 0.0));
    push_i32(&mut tag, 2); // num_bone_list
    push_i32(&mut tag, 128); // ofs_bone_list
    push_i32(&mut tag, tag_ofs_end);
    push_i32(&mut tag, 0);
    push_i32(&mut tag, 1);
    assert_eq!(tag.len(), tag_ofs_end as usize);

    let ofs_surfaces = 100i32;
    let ofs_tags = ofs_surfaces + surf.len() as i32;
    let ofs_end = ofs_tags + tag.len() as i32;

    let mut buf = Vec::with_capacity(ofs_end as usize);
    buf.extend_from_slice(MDM_MAGIC);
    push_i32(&mut buf, MDM_VERSION);
    push_fixed_str(&mut buf, "models/players/test/body.mdm", 64);
    push_f32(&mut buf, 1.0);
    push_f32(&mut buf, 0.0);
    push_i32(&mut buf, 1); // num_surfaces
    push_i32(&mut buf, ofs_surfaces);
    push_i32(&mut buf, 1); // num_tags
    push_i32(&mut buf, ofs_tags);
    push_i32(&mut buf, ofs_end);
    buf.extend_from_slice(&surf);
    buf.extend_from_slice(&tag);
    assert_eq!(buf.len(), ofs_end as usize);
    buf
}

fn build_synthetic_mds() -> Vec<u8> {
    let num_frames = 1i32;
    let num_bones = 2i32;
    let ofs_frames = 120i32;
    let frame_stride = 52 + num_bones * 12;
    let ofs_bones = ofs_frames + num_frames * frame_stride;
    let ofs_surfaces = ofs_bones + num_bones * 80;

    // 1 surface with 3 verts (each 32 + 20 = 52 bytes), 1 tri
    let mut surf = Vec::new();
    let num_verts = 3i32;
    let ofs_verts = 176i32;
    let ofs_tris = ofs_verts + num_verts * 52;
    let ofs_collapse = ofs_tris + 12;
    let ofs_bone_refs = ofs_collapse + num_verts * 4;
    let surf_ofs_end = ofs_bone_refs + 8;

    push_i32(&mut surf, 7); // SF_MDS
    push_fixed_str(&mut surf, "u_legacy", 64);
    push_fixed_str(&mut surf, "models/legacy/skin", 64);
    push_i32(&mut surf, 0);
    push_i32(&mut surf, 3);
    push_i32(&mut surf, -ofs_surfaces);
    push_i32(&mut surf, num_verts);
    push_i32(&mut surf, ofs_verts);
    push_i32(&mut surf, 1); // num_tris
    push_i32(&mut surf, ofs_tris);
    push_i32(&mut surf, ofs_collapse);
    push_i32(&mut surf, 2); // num_bone_refs
    push_i32(&mut surf, ofs_bone_refs);
    push_i32(&mut surf, surf_ofs_end);

    for (i, &ofs) in [
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(0.0, 0.0, 1.0),
    ]
    .iter()
    .enumerate()
    {
        push_vec3(&mut surf, Vec3::Z);
        push_f32(&mut surf, i as f32 * 0.5);
        push_f32(&mut surf, 0.0);
        push_i32(&mut surf, 1); // num_weights
        push_i32(&mut surf, -1); // fixed_parent
        push_f32(&mut surf, 0.0); // fixed_dist
        push_i32(&mut surf, 1); // bone 1
        push_f32(&mut surf, 1.0);
        push_vec3(&mut surf, ofs);
    }

    for i in [0i32, 1, 2] {
        push_i32(&mut surf, i);
    }
    for c in [0i32, 1, 2] {
        push_i32(&mut surf, c);
    }
    push_i32(&mut surf, 0);
    push_i32(&mut surf, 1);
    assert_eq!(surf.len(), surf_ofs_end as usize);

    let ofs_tags = ofs_surfaces + surf.len() as i32;
    let num_tags = 1i32;
    let ofs_end = ofs_tags + num_tags * 72;

    let mut buf = Vec::with_capacity(ofs_end as usize);
    buf.extend_from_slice(MDS_MAGIC);
    push_i32(&mut buf, MDS_VERSION);
    push_fixed_str(&mut buf, "models/legacy/soldier.mds", 64);
    push_f32(&mut buf, 1.0);
    push_f32(&mut buf, 0.0);
    push_i32(&mut buf, num_frames);
    push_i32(&mut buf, num_bones);
    push_i32(&mut buf, ofs_frames);
    push_i32(&mut buf, ofs_bones);
    push_i32(&mut buf, 0); // torso_parent
    push_i32(&mut buf, 1); // num_surfaces
    push_i32(&mut buf, ofs_surfaces);
    push_i32(&mut buf, num_tags);
    push_i32(&mut buf, ofs_tags);
    push_i32(&mut buf, ofs_end);

    // Frame 0
    push_vec3(&mut buf, Vec3::splat(-8.0));
    push_vec3(&mut buf, Vec3::splat(8.0));
    push_vec3(&mut buf, Vec3::ZERO);
    push_f32(&mut buf, 12.0);
    push_vec3(&mut buf, Vec3::new(0.0, 0.0, 2.0));
    for s in [0i16, 0, 0, 0, 0, 0] {
        push_i16(&mut buf, s);
    }
    for s in [0i16, 0, 0, 0, deg_to_short(-90.0), 0] {
        push_i16(&mut buf, s);
    }

    // Bones
    push_fixed_str(&mut buf, "root", 64);
    push_i32(&mut buf, -1);
    push_f32(&mut buf, 0.0);
    push_f32(&mut buf, 0.0);
    push_i32(&mut buf, 0);

    push_fixed_str(&mut buf, "head", 64);
    push_i32(&mut buf, 0);
    push_f32(&mut buf, 1.0);
    push_f32(&mut buf, 8.0);
    push_i32(&mut buf, 0);

    buf.extend_from_slice(&surf);

    // Tag
    push_fixed_str(&mut buf, "tag_head", 64);
    push_f32(&mut buf, 1.0);
    push_i32(&mut buf, 1);

    assert_eq!(buf.len(), ofs_end as usize);
    buf
}

#[test]
fn md3_spherical_normal_roundtrip() {
    for expected in [Vec3::X, -Vec3::X, Vec3::Y, -Vec3::Y, Vec3::Z, -Vec3::Z] {
        let encoded = encode_md3_normal(expected);
        let decoded = decode_md3_normal(encoded);
        assert!(
            (decoded - expected).length() < 1e-4,
            "expected {expected}, got {decoded} (encoded=0x{encoded:04x})"
        );
    }
}

#[test]
fn md3_parse_evaluate_and_interpolate_tag() {
    let bytes = build_synthetic_md3();
    let model = Md3Model::from_bytes(&bytes).expect("synthetic md3 should parse");
    assert_eq!(model.frames.len(), 2);
    assert_eq!(model.surfaces.len(), 1);
    assert_eq!(model.num_tags, 1);

    // Midpoint interpolation between frame 0 (z=0) and frame 1 (z=2)
    let mesh = model
        .evaluate_surface(0, 0, 1, 0.5)
        .expect("evaluate_surface should succeed");
    assert_eq!(mesh.vertex_count(), 3);
    assert_eq!(mesh.triangle_count(), 1);
    assert!((mesh.positions[0] - Vec3::new(0.0, 0.0, 1.0)).length() < 1e-4);
    assert!((mesh.positions[1] - Vec3::new(1.0, 0.0, 1.0)).length() < 1e-4);
    assert_eq!(mesh.uvs[2], Vec2::new(0.5, 1.0));
    assert_eq!(mesh.indices, vec![0, 1, 2]);
    // Normal midpoint between +Z and +X is (1, 0, 1).normalize()
    let expected_n = Vec3::new(1.0, 0.0, 1.0).normalize();
    assert!((mesh.normals[0] - expected_n).length() < 1e-3);

    // Interpolate tag_weapon halfway: origin (5, 0, 0), yaw 45 deg
    let tag = model
        .interpolate_tag("TAG_WEAPON", 0, 1, 0.5)
        .expect("tag_weapon should exist");
    assert!((tag.origin - Vec3::new(5.0, 0.0, 0.0)).length() < 1e-4);
    let expected_forward = Vec3::new(
        std::f32::consts::FRAC_1_SQRT_2,
        std::f32::consts::FRAC_1_SQRT_2,
        0.0,
    );
    assert!((tag.axis.x_axis - expected_forward).length() < 1e-3);

    // Skin override resolution
    let skin = SkinMapping::parse("u_body, \"models/test/override.tga\"\n").expect("skin parse");
    assert_eq!(
        model.resolve_shader(0, Some(&skin)),
        Some("models/test/override.tga")
    );
    assert_eq!(
        model.resolve_shader(0, None),
        Some("models/test/default.tga")
    );
}

#[test]
fn md3_truncation_and_corrupt_bounds_never_panic() {
    let valid = build_synthetic_md3();
    for cut in [0, 3, 8, 64, 107, 108, 150, valid.len() - 1] {
        let res = Md3Model::from_bytes(&valid[..cut]);
        assert!(
            res.is_err(),
            "truncated md3 at {cut} bytes should fail cleanly"
        );
    }

    let mut bad_magic = valid.clone();
    bad_magic[0..4].copy_from_slice(b"NOPE");
    assert!(matches!(
        Md3Model::from_bytes(&bad_magic),
        Err(ModelError::InvalidMagic { .. })
    ));

    let mut bad_ver = valid;
    bad_ver[4..8].copy_from_slice(&14i32.to_le_bytes());
    assert!(matches!(
        Md3Model::from_bytes(&bad_ver),
        Err(ModelError::UnsupportedVersion { .. })
    ));
}

#[test]
fn skin_mapping_parses_comments_quotes_and_ignores_tags() {
    let text = "\
// Player skin file\r\n\
\r\n\
tag_head,\r\n\
TAG_WEAPON, ignored/weapon.tga\r\n\
u_body, models/players/allied/body.tga // trailing comment\r\n\
head, \"models/players/hud/allied_soldier\"\r\n\
empty_shader,\r\n";

    let skin = SkinMapping::parse(text).expect("valid skin");
    assert_eq!(skin.len(), 2);
    assert_eq!(skin.get("U_BODY"), Some("models/players/allied/body.tga"));
    assert_eq!(skin.get("head"), Some("models/players/hud/allied_soldier"));
    assert_eq!(skin.get("tag_head"), None);
    assert_eq!(skin.get("tag_weapon"), None);
}

#[test]
fn tag_file_supports_tag1_and_tag3_and_rejects_truncation() {
    for magic in [TAG_MAGIC, TAG_MAGIC_WET] {
        let bytes = build_synthetic_tag(magic);
        let tf = TagFile::from_bytes(&bytes).expect("valid tag file");
        assert_eq!(tf.len(), 2);
        let turret = tf.get("TAG_TURRET").expect("tag_turret present");
        assert_eq!(turret.origin, Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(turret.axis, Mat3::IDENTITY);

        let barrel = tf.get("tag_barrel").expect("tag_barrel present");
        let expected_axis = angles_to_axis(Vec3::new(0.0, 90.0, 0.0));
        assert!((barrel.axis.x_axis - expected_axis.x_axis).length() < 1e-5);

        assert!(TagFile::from_bytes(&bytes[..bytes.len() - 1]).is_err());
        assert!(TagFile::from_bytes(&bytes[..8]).is_err());
    }
}

#[test]
fn mdx_and_mdm_independent_legs_torso_blending_skinning_and_lod() {
    let mdx_bytes = build_synthetic_mdx();
    let skel = MdxSkeleton::from_bytes(&mdx_bytes).expect("synthetic mdx");
    assert_eq!(skel.bones.len(), 2);
    assert_eq!(skel.frames.len(), 2);

    // Legs at frame 0 (pelvis at (0,0,0)), torso at frame 1 (spine1 offset along +X, rotated yaw 90)
    let pose = skel
        .evaluate_pose(0, 0, 0.0, 1, 1, 0.0, Vec3::ZERO)
        .expect("pose eval");
    let pelvis_pos = pose.bone_matrices[0].w_axis.truncate();
    let spine_pos = pose.bone_matrices[1].w_axis.truncate();
    assert!((pelvis_pos - Vec3::ZERO).length() < 1e-4);
    assert!((spine_pos - Vec3::new(10.0, 0.0, 0.0)).length() < 1e-3);

    // Legs at frame 0, torso at frame 0 (spine1 at (0,0,10)), with 90-deg yaw torso_angles_offset:
    // Spine1 offset is along +Z so position stays (0,0,10), while orientation rotates +X -> +Y!
    let aim_pose = skel
        .evaluate_pose(0, 0, 0.0, 0, 0, 0.0, Vec3::new(0.0, 90.0, 0.0))
        .expect("aim pose");
    let aim_spine_pos = aim_pose.bone_matrices[1].w_axis.truncate();
    assert!((aim_spine_pos - Vec3::new(0.0, 0.0, 10.0)).length() < 1e-3);
    let spine_forward = Mat3::from_mat4(aim_pose.bone_matrices[1]).x_axis;
    assert!((spine_forward - Vec3::Y).length() < 1e-3);

    // Skin synthetic MDM against aim_pose
    let mdm_bytes = build_synthetic_mdm();
    let mdm = MdmModel::from_bytes(&mdm_bytes).expect("synthetic mdm");
    let full = skin_surface(&mdm.surfaces[0], &aim_pose).expect("full skin");
    assert_eq!(full.vertex_count(), 4);
    assert_eq!(full.triangle_count(), 2);
    // Vert 3 has offset (2,0,0) on bone 1 -> rotated 90 deg yaw to (0,2,0) + spine_pos (0,0,10)
    assert!((full.positions[3] - Vec3::new(0.0, 2.0, 10.0)).length() < 1e-3);

    // LOD collapse down to 3 verts collapses vert 3 -> vert 2, dropping degenerate tri [1, 2, 2]
    let lod = skin_surface_lod(&mdm.surfaces[0], &aim_pose, 3).expect("lod skin");
    assert_eq!(lod.vertex_count(), 3);
    assert_eq!(lod.triangle_count(), 1);
    assert_eq!(lod.indices, vec![0, 1, 2]);

    // Tag evaluation on bone 1: offset (5,0,0) rotated 90 deg yaw -> (0,5,10)
    let weapon_tag = evaluate_tag(&mdm.tags[0], &aim_pose).expect("tag eval");
    assert!((weapon_tag.origin - Vec3::new(0.0, 5.0, 10.0)).length() < 1e-3);
    assert!((weapon_tag.axis.x_axis - Vec3::Y).length() < 1e-3);

    // Truncation safety
    assert!(MdxSkeleton::from_bytes(&mdx_bytes[..mdx_bytes.len() - 1]).is_err());
    assert!(MdmModel::from_bytes(&mdm_bytes[..mdm_bytes.len() - 1]).is_err());
}

#[test]
fn mdx_bone_rotation_matches_row_major_r_calc_bone_and_primary_normal() {
    // Build a 2-bone MDX with non-trivial 3ds Max Biped angles (like Bip01 Pelvis in body.mdx),
    // fractional torso_weight = 0.5 on bone 1, and an adjacent-frame Euler gimbal flip.
    let num_frames = 2i32;
    let num_bones = 2i32;
    let ofs_frames = 96i32;
    let frame_stride = 52 + num_bones * 12;
    let ofs_bones = ofs_frames + num_frames * frame_stride;
    let ofs_end = ofs_bones + num_bones * 80;

    let pelvis_ang_deg = Vec3::new(-16.8, 105.1, 86.3);
    let f0_spine_deg = Vec3::new(72.5, -37.7, 140.8);
    let f1_spine_deg = Vec3::new(85.6, -152.3, 30.1);

    let mut buf = Vec::with_capacity(ofs_end as usize);
    buf.extend_from_slice(MDX_MAGIC);
    push_i32(&mut buf, MDX_VERSION);
    push_fixed_str(&mut buf, "animations/test/biped.mdx", 64);
    push_i32(&mut buf, num_frames);
    push_i32(&mut buf, num_bones);
    push_i32(&mut buf, ofs_frames);
    push_i32(&mut buf, ofs_bones);
    push_i32(&mut buf, 0);
    push_i32(&mut buf, ofs_end);

    for (po, b0_deg, b1_deg) in [
        (Vec3::new(0.0, 0.0, 10.0), pelvis_ang_deg, f0_spine_deg),
        (Vec3::new(0.0, 0.0, 10.0), pelvis_ang_deg, f1_spine_deg),
    ] {
        push_vec3(&mut buf, Vec3::splat(-10.0));
        push_vec3(&mut buf, Vec3::splat(10.0));
        push_vec3(&mut buf, Vec3::ZERO);
        push_f32(&mut buf, 16.0);
        push_vec3(&mut buf, po);
        for s in [
            deg_to_short(b0_deg.x),
            deg_to_short(b0_deg.y),
            deg_to_short(b0_deg.z),
            0,
            0,
            0,
        ] {
            push_i16(&mut buf, s);
        }
        for s in [
            deg_to_short(b1_deg.x),
            deg_to_short(b1_deg.y),
            deg_to_short(b1_deg.z),
            0,
            deg_to_short(-90.0),
            0,
        ] {
            push_i16(&mut buf, s);
        }
    }

    // Bone 0: pelvis (root, torso_weight = 0.0)
    push_fixed_str(&mut buf, "Bip01 Pelvis", 64);
    push_i32(&mut buf, -1);
    push_f32(&mut buf, 0.0);
    push_f32(&mut buf, 0.0);
    push_i32(&mut buf, 0);

    // Bone 1: spine (parent = 0, torso_weight = 0.5, parent_dist = 8.0)
    push_fixed_str(&mut buf, "Bip01 Spine1", 64);
    push_i32(&mut buf, 0);
    push_f32(&mut buf, 0.5);
    push_f32(&mut buf, 8.0);
    push_i32(&mut buf, 0);
    assert_eq!(buf.len(), ofs_end as usize);

    let skel = MdxSkeleton::from_bytes(&buf).expect("biped mdx");
    let pose0 = skel
        .evaluate_pose(0, 0, 0.0, 0, 0, 0.0, Vec3::ZERO)
        .expect("pose0");

    // Wolf:ET `R_CalcBone` writes `AnglesToAxis(angles)` into the rows of `bone->matrix[3][4]`,
    // and `RB_MDM_SurfaceAnim` dots each row with the bone-local offset (`+ origin`).
    let decoded0 = Vec3::new(
        f32::from(deg_to_short(pelvis_ang_deg.x)) * SHORT_TO_ANGLE_DEG,
        f32::from(deg_to_short(pelvis_ang_deg.y)) * SHORT_TO_ANGLE_DEG,
        f32::from(deg_to_short(pelvis_ang_deg.z)) * SHORT_TO_ANGLE_DEG,
    );
    let axis0 = angles_to_axis(decoded0);
    let local_offset = Vec3::new(3.0, -4.0, 5.0);
    let expected_world = Vec3::new(
        axis0.x_axis.dot(local_offset),
        axis0.y_axis.dot(local_offset),
        axis0.z_axis.dot(local_offset),
    ) + Vec3::new(0.0, 0.0, 10.0);
    let actual_world = pose0.bone_matrices[0].transform_point3(local_offset);
    assert!(
        (actual_world - expected_world).length() < 1e-4,
        "expected {expected_world}, got {actual_world}"
    );

    // `evaluate_bone_subset_into` must agree identically with `evaluate_pose`.
    let mut sub_mats = Vec::new();
    skel.evaluate_bone_subset_into(0, &[0, 1], &mut sub_mats)
        .expect("subset");
    for (a, b) in sub_mats.iter().zip(&pose0.bone_matrices) {
        assert!(a.abs_diff_eq(*b, 1e-5));
    }

    // Applying a 90-deg yaw `torso_angles_offset` with `torso_weight = 0.5` rotates bone 1 by
    // 45 deg around +Z in model space (left-multiplying the transposed bone rotation).
    let aim_pose = skel
        .evaluate_pose(0, 0, 0.0, 0, 0, 0.0, Vec3::new(0.0, 90.0, 0.0))
        .expect("aim");
    let expected_rot1 =
        angles_to_axis(Vec3::new(0.0, 45.0, 0.0)) * Mat3::from_mat4(pose0.bone_matrices[1]);
    let actual_rot1 = Mat3::from_mat4(aim_pose.bone_matrices[1]);
    assert!(
        (actual_rot1.x_axis - expected_rot1.x_axis).length() < 1e-3
            && (actual_rot1.y_axis - expected_rot1.y_axis).length() < 1e-3
            && (actual_rot1.z_axis - expected_rot1.z_axis).length() < 1e-3
    );

    // Midpoint interpolation across an Euler gimbal flip stays close to both endpoint matrices
    // instead of swinging 180 degrees.
    let pose1 = skel
        .evaluate_pose(1, 1, 0.0, 1, 1, 0.0, Vec3::ZERO)
        .expect("pose1");
    let mid = skel
        .evaluate_pose(0, 1, 0.5, 0, 1, 0.5, Vec3::ZERO)
        .expect("mid");
    let r0 = Mat3::from_mat4(pose0.bone_matrices[1]);
    let r1 = Mat3::from_mat4(pose1.bone_matrices[1]);
    let rm = Mat3::from_mat4(mid.bone_matrices[1]);
    let end_dist = (r0.x_axis - r1.x_axis).length();
    assert!((rm.x_axis - r0.x_axis).length() <= end_dist + 1e-3);
    assert!((rm.determinant() - 1.0).abs() < 1e-4);

    // Multi-weight MDM vertex: positions blend all weights, while `vert.normal` is transformed
    // strictly by `weights[0]`'s bone matrix (`RB_MDM_SurfaceAnim`).
    let surface = crate::mdm::MdmSurface {
        name: "u_body".to_owned(),
        shader: String::new(),
        shader_index: 0,
        min_lod: 1,
        vertices: vec![crate::mdm::MdmVertex {
            normal: Vec3::X,
            uv: [0.0, 0.0],
            first_weight: 0,
            num_weights: 2,
        }],
        weights: vec![
            MdmWeight {
                bone_index: 0,
                weight: 0.6,
                offset: Vec3::new(1.0, 0.0, 0.0),
            },
            MdmWeight {
                bone_index: 1,
                weight: 0.4,
                offset: Vec3::new(0.0, 2.0, 0.0),
            },
        ],
        triangles: Vec::new(),
        collapse_map: vec![0],
        bone_references: vec![0, 1],
        max_bone_index: Some(1),
    };
    let skinned = skin_surface(&surface, &pose0).expect("multi-weight skin");
    let expected_pos = pose0.bone_matrices[0].transform_point3(Vec3::new(1.0, 0.0, 0.0)) * 0.6
        + pose0.bone_matrices[1].transform_point3(Vec3::new(0.0, 2.0, 0.0)) * 0.4;
    let expected_norm = pose0.bone_matrices[0]
        .transform_vector3(Vec3::X)
        .normalize();
    assert!((skinned.positions[0] - expected_pos).length() < 1e-5);
    assert!((skinned.normals[0] - expected_norm).length() < 1e-5);
}

#[test]
fn mdm_continuous_lod_matches_rb_calc_mdm_lod_and_collapse_pass() {
    let mut mdm = MdmModel::from_bytes(&build_synthetic_mdm()).expect("synthetic mdm");
    // Header lod_scale = 1, lod_bias = 0; r_lodscale 5, r_lodbias 0.
    assert!((mdm.lod_fraction(0.1, 5.0, 0.0) - 0.5).abs() < 1e-6);
    // Projected radius 0 (near plane / behind the view) is full detail.
    assert_eq!(mdm.lod_fraction(0.0, 5.0, 0.0), 1.0);
    assert_eq!(mdm.lod_fraction(1.0, 5.0, 0.0), 1.0);
    // `flod -= 0.25 * r_lodbias + modelBias`, clamped to [0, 1].
    assert!((mdm.lod_fraction(0.1, 5.0, 1.0) - 0.25).abs() < 1e-6);
    assert_eq!(mdm.lod_fraction(0.01, 5.0, 4.0), 0.0);
    assert_eq!(mdm.lod_fraction(f32::NAN, 5.0, 0.0), 1.0);
    mdm.lod_scale = 0.5;
    mdm.lod_bias = 0.1;
    assert!((mdm.lod_fraction(0.2, 5.0, 0.0) - 0.4).abs() < 1e-6);

    // `render_count = round(numVerts * lod)` clamped to [minLod (3), numVerts (4)].
    let surface = &mdm.surfaces[0];
    assert_eq!(surface.lod_vertex_count(1.0), 4);
    assert_eq!(surface.lod_vertex_count(0.9), 4);
    assert_eq!(surface.lod_vertex_count(0.75), 3);
    assert_eq!(surface.lod_vertex_count(0.0), 3);
    assert_eq!(surface.lod_vertex_count(f32::NAN), 4);
    assert_eq!(mdm.lod_vertex_count(surface, 0.0), 3);

    // The in-place collapse pass reuses the caller's buffer and matches `skin_surface_lod`.
    let pose = MdxSkeleton::from_bytes(&build_synthetic_mdx())
        .expect("synthetic mdx")
        .evaluate_pose(0, 0, 0.0, 0, 0, 0.0, Vec3::ZERO)
        .expect("pose");
    let mut indices = Vec::with_capacity(16);
    let ptr = indices.as_ptr();
    lod_indices_into(surface, 3, &mut indices);
    assert_eq!(
        indices,
        skin_surface_lod(surface, &pose, 3).unwrap().indices
    );
    assert_eq!(indices, vec![0, 1, 2]);
    assert_eq!(indices.as_ptr(), ptr);
    lod_indices_into(surface, 4, &mut indices);
    assert_eq!(indices, vec![0, 1, 2, 1, 2, 3]);
    lod_indices_into(surface, 0, &mut indices);
    assert!(indices.is_empty());
}

#[test]
fn shared_skeleton_cache_reuses_one_mdx_arc_across_characters() {
    let root = std::env::temp_dir().join(format!("etgold_mdx_cache_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let etmain = root.join("etmain");
    let write = |rel: &str, bytes: &[u8]| {
        let path = etmain.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, bytes).expect("write");
    };
    write("animations/test/body.mdx", &build_synthetic_mdx());
    write("models/players/test/body.mdm", &build_synthetic_mdm());
    write(
        "animations/test.anim",
        concat!(
            "animgroup\n{\n",
            "animfile \"animations/test/body.mdx\"\n{\nidle 0 2 2 20 0 0 0\n}\n",
            "animfile \"animations/test/missing.mdx\"\n{\ngone 0 1 1 20 0 0 0\n}\n",
            "}\n",
        )
        .as_bytes(),
    );
    const CLASSES: usize = 10;
    for class in 0..CLASSES {
        write(
            &format!("characters/test/class{class}.char"),
            concat!(
                "characterDef\n{\n",
                "mesh \"models/players/test/body.mdm\"\n",
                "animationgroup \"animations/test.anim\"\n",
                "}\n",
            )
            .as_bytes(),
        );
    }
    let vfs = Vfs::mount(VfsConfig::new(&root, "", "etmain")).expect("mount temp VFS");

    let mut cache = SkeletonCache::default();
    let characters: Vec<LoadedCharacter> = (0..CLASSES)
        .map(|class| {
            LoadedCharacter::load_from_vfs_with_skeletons(
                &vfs,
                &format!("characters/test/class{class}.char"),
                &mut cache,
            )
            .expect("load character")
        })
        .collect();
    // One entry per distinct `.mdx` path (the missing one is cached as a failure).
    assert_eq!(cache.len(), 2);
    let shared = Arc::clone(characters[0].skeletons[0].as_ref().expect("skeleton"));
    for ch in &characters {
        assert_eq!(ch.skeletons.len(), 2);
        assert!(Arc::ptr_eq(
            &shared,
            ch.skeletons[0].as_ref().expect("skeleton")
        ));
        assert!(ch.skeletons[1].is_none());
        assert!(ch.reference_skeleton().is_some());
    }
    // Only the first character reports the failed `.mdx` load; later ones hit the cache.
    let missing_warnings = |ch: &LoadedCharacter| {
        ch.warnings
            .iter()
            .filter(|w| w.contains("missing.mdx"))
            .count()
    };
    assert_eq!(missing_warnings(&characters[0]), 1);
    assert_eq!(missing_warnings(&characters[1]), 0);
    // Cache + one handle per character + `shared`: a single parsed copy in RAM.
    assert_eq!(Arc::strong_count(&shared), CLASSES + 2);

    // Standalone loads keep parsing a private copy.
    let solo = LoadedCharacter::load_from_vfs(&vfs, "characters/test/class0.char").expect("solo");
    assert!(!Arc::ptr_eq(
        &shared,
        solo.skeletons[0].as_ref().expect("skeleton")
    ));
    assert_eq!(solo.skeletons[0].as_deref(), Some(&*shared));

    // `frame_bounds` reads the legs frame's bounding sphere from the shared skeleton.
    let mut legs = crate::character::LerpFrame::default();
    assert_eq!(characters[0].frame_bounds(&legs), Some((Vec3::ZERO, 16.0)));
    legs.frame = 7;
    assert_eq!(characters[0].frame_bounds(&legs), None);

    cache.clear();
    assert!(cache.is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn mds_parse_pose_skin_and_tag() {
    let bytes = build_synthetic_mds();
    let mds = MdsModel::from_bytes(&bytes).expect("synthetic mds");
    assert_eq!(mds.bones.len(), 2);
    assert_eq!(mds.frames.len(), 1);
    assert_eq!(mds.surfaces.len(), 1);
    assert_eq!(mds.tags.len(), 1);

    let pose = mds
        .evaluate_pose(0, 0, 0.0, 0, 0, 0.0, Vec3::ZERO)
        .expect("mds pose");
    // Root at (0,0,2), head at (0,0,10)
    let head_tag = mds.evaluate_tag("tag_head", &pose).expect("mds tag");
    assert!((head_tag.origin - Vec3::new(0.0, 0.0, 10.0)).length() < 1e-3);

    let mesh = mds.skin_surface(0, &pose).expect("mds skin");
    assert_eq!(mesh.vertex_count(), 3);
    assert!((mesh.positions[0] - Vec3::new(1.0, 0.0, 10.0)).length() < 1e-3);

    assert!(MdsModel::from_bytes(&bytes[..bytes.len() - 1]).is_err());
}

#[test]
fn animation_includes_reject_cycles_and_exponential_fan_out() {
    let root = std::env::temp_dir().join(format!("etgold_anim_incl_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let etmain = root.join("etmain");
    let write = |rel: &str, text: &str| {
        let path = etmain.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    };
    write("anim/leaf.aninc", "idle 0 10 0 20\n");
    write(
        "anim/ok.cfg",
        "#include \"anim/leaf.aninc\"\nrun 10 5 5 15\n",
    );
    write("anim/self.aninc", "#include \"anim/self.aninc\"\n");
    // 8 includes of `mid`, each including `leaf` 8 times: 72 expansions > budget.
    write(
        "anim/mid.aninc",
        &"#include \"anim/leaf.aninc\"\n".repeat(8),
    );
    write("anim/fan.cfg", &"#include \"anim/mid.aninc\"\n".repeat(8));
    let vfs = Vfs::mount(VfsConfig::new(&root, "", "etmain")).expect("mount temp VFS");

    let ok = AnimationTable::load_from_vfs(&vfs, "anim/ok.cfg").expect("normal include");
    assert_eq!(ok.animations.len(), 2);
    assert!(AnimationTable::load_from_vfs(&vfs, "anim/self.aninc").is_err());
    assert!(AnimationTable::load_from_vfs(&vfs, "anim/fan.cfg").is_err());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn animation_config_parses_wet_named_and_q3_numeric_tables() {
    let cfg = "\
// Mixed test config\n\
sex m\n\
footsteps normal\n\
headoffset 0 0 2\n\
fixedtorso\n\
death_machinegun_1   0   32   0   20   0   0   0\n\
alert_run_2h      1880   13  13   22  -1   0   0\n\
100  20  10  15 // LEGS_WALK\n";

    let table = AnimationTable::parse(cfg).expect("parse anim table");
    assert_eq!(table.sex.as_deref(), Some("m"));
    assert_eq!(table.footsteps.as_deref(), Some("normal"));
    assert_eq!(table.head_offset, Some(Vec3::new(0.0, 0.0, 2.0)));
    assert!(table.fixed_torso);
    assert_eq!(table.len(), 3);

    let run = table.get("ALERT_RUN_2H").expect("alert_run_2h");
    assert_eq!(run.first_frame, 1880);
    assert_eq!(run.num_frames, 13);
    assert_eq!(run.looping_frames, 13);
    assert!((run.fps - 22.0).abs() < 1e-6);
    assert!((run.move_speed - (-1.0)).abs() < 1e-6);

    let walk = table.get("LEGS_WALK").expect("LEGS_WALK");
    assert_eq!(walk.first_frame, 100);
    assert_eq!(walk.num_frames, 20);
    assert_eq!(walk.looping_frames, 10);

    let tag_a = TagTransform {
        name: "a".to_owned(),
        origin: Vec3::new(1.0, 0.0, 0.0),
        axis: Mat3::IDENTITY,
    };
    let tag_b = TagTransform {
        name: "b".to_owned(),
        origin: Vec3::new(0.0, 2.0, 0.0),
        axis: Mat3::IDENTITY,
    };
    assert_eq!(tag_a.compose(&tag_b).origin, Vec3::new(1.0, 2.0, 0.0));
}

#[test]
fn zero_alloc_apis_and_luts_match_reference_paths() {
    // TagPose compose/lerp parity with TagTransform
    let p0 = TagPose {
        origin: Vec3::new(1.0, 2.0, 3.0),
        axis: Mat3::IDENTITY,
    };
    let p1 = TagPose {
        origin: Vec3::new(5.0, 6.0, 7.0),
        axis: angles_to_axis(Vec3::new(0.0, 90.0, 0.0)),
    };
    let t0 = p0.with_name("a");
    let t1 = p1.with_name("b");
    assert_eq!(p0.compose(&p1), t0.compose(&t1).pose());
    assert_eq!(p0.lerp(&p1, 0.0), p0);
    assert_eq!(p0.lerp(&p1, 1.0), p1);
    assert_eq!(p0.lerp(&p1, 0.5), t0.lerp(&t1, 0.5).pose());

    // Stack-allocated top_four_weights selection and renormalization
    let weights = [
        MdmWeight {
            bone_index: 0,
            weight: 0.05,
            offset: Vec3::ZERO,
        },
        MdmWeight {
            bone_index: 1,
            weight: 0.40,
            offset: Vec3::X,
        },
        MdmWeight {
            bone_index: 2,
            weight: 0.25,
            offset: Vec3::Y,
        },
        MdmWeight {
            bone_index: 3,
            weight: 0.15,
            offset: Vec3::Z,
        },
        MdmWeight {
            bone_index: 4,
            weight: 0.20,
            offset: Vec3::ONE,
        },
    ];
    let top = top_four_weights(&weights);
    assert_eq!(
        [
            top[0].bone_index,
            top[1].bone_index,
            top[2].bone_index,
            top[3].bone_index
        ],
        [1, 2, 4, 3]
    );
    let sum: f32 = top.iter().map(|w| w.weight).sum();
    assert!((sum - 1.0).abs() < 1e-6);

    // MD3 evaluate_surface_into + deduplicated tag_names/tag_poses
    let md3 = Md3Model::from_bytes(&build_synthetic_md3()).unwrap();
    assert_eq!(md3.tag_names, vec!["tag_weapon"]);
    assert_eq!(md3.tag_poses.len(), 2);
    assert_eq!(md3.find_tag_index("TAG_WEAPON"), Some(0));
    let mut pos = Vec::new();
    let mut norm = Vec::new();
    for (old_f, new_f, backlerp) in [(0, 0, 0.0), (0, 1, 0.0), (0, 1, 1.0), (0, 1, 0.5)] {
        let expected = md3.evaluate_surface(0, old_f, new_f, backlerp).unwrap();
        md3.evaluate_surface_into(0, old_f, new_f, backlerp, &mut pos, &mut norm)
            .unwrap();
        assert_eq!(pos, expected.positions);
        assert_eq!(norm, expected.normals);
        let tag_t = md3
            .interpolate_tag("tag_weapon", old_f, new_f, backlerp)
            .unwrap();
        let tag_p = md3
            .interpolate_tag_pose_by_index(0, old_f, new_f, backlerp)
            .unwrap();
        assert_eq!(tag_p, tag_t.pose());
    }
    assert_eq!(
        md3.tag("tag_weapon", 1).unwrap().origin,
        Vec3::new(10.0, 0.0, 0.0)
    );

    // MDX evaluate_pose_into + ancestor_bone_order + evaluate_bone_subset_into
    let skel = MdxSkeleton::from_bytes(&build_synthetic_mdx()).unwrap();
    let pose = skel
        .evaluate_pose(0, 1, 0.25, 1, 0, 0.5, Vec3::new(0.0, 45.0, 0.0))
        .unwrap();
    let mut mats = Vec::new();
    skel.evaluate_pose_into(0, 1, 0.25, 1, 0, 0.5, Vec3::new(0.0, 45.0, 0.0), &mut mats)
        .unwrap();
    assert_eq!(mats, pose.bone_matrices);

    let full_f1 = skel
        .evaluate_pose(1, 1, 0.0, 1, 1, 0.0, Vec3::ZERO)
        .unwrap();
    let subset = skel.ancestor_bone_order(&[1]);
    assert_eq!(subset, vec![0, 1]);
    let mut sub_mats = Vec::new();
    skel.evaluate_bone_subset_into(1, &subset, &mut sub_mats)
        .unwrap();
    assert_eq!(sub_mats, full_f1.bone_matrices);

    // MDM skin_surface_into + evaluate_tag_pose_by_index
    let mdm = MdmModel::from_bytes(&build_synthetic_mdm()).unwrap();
    let expected_mesh = mdm.skin_surface(0, &pose).unwrap();
    skin_surface_into(&mdm.surfaces[0], &pose, None, &mut pos, &mut norm).unwrap();
    assert_eq!(pos, expected_mesh.positions);
    assert_eq!(norm, expected_mesh.normals);
    assert_eq!(mdm.find_tag_index("TAG_WEAPON"), Some(0));
    assert_eq!(
        mdm.evaluate_tag_pose_by_index(0, &pose).unwrap(),
        evaluate_tag(&mdm.tags[0], &pose).unwrap().pose()
    );
    assert_eq!(
        evaluate_tag_pose(&mdm.tags[0], &pose).unwrap(),
        mdm.evaluate_tag_pose("tag_weapon", &pose).unwrap()
    );

    // MDS evaluate_pose_into + skin_surface_into + evaluate_tag_pose
    let mds = MdsModel::from_bytes(&build_synthetic_mds()).unwrap();
    let mds_pose = mds.evaluate_pose(0, 0, 0.0, 0, 0, 0.0, Vec3::ZERO).unwrap();
    mds.evaluate_pose_into(0, 0, 0.0, 0, 0, 0.0, Vec3::ZERO, &mut mats)
        .unwrap();
    assert_eq!(mats, mds_pose.bone_matrices);
    let mds_mesh = mds.skin_surface(0, &mds_pose).unwrap();
    mds.skin_surface_into(0, &mds_pose, &mut pos, &mut norm)
        .unwrap();
    assert_eq!(pos, mds_mesh.positions);
    assert_eq!(norm, mds_mesh.normals);
    assert_eq!(mds.find_tag_index("TAG_HEAD"), Some(0));
    assert_eq!(
        mds.evaluate_tag_pose_by_index(0, &mds_pose).unwrap(),
        mds.evaluate_tag("tag_head", &mds_pose).unwrap().pose()
    );

    // SkinMapping duplicate override (last entry wins, zero-alloc scan)
    let dup_skin = SkinMapping::parse("u_body, first.tga\nU_BODY, second.tga\n").unwrap();
    assert_eq!(dup_skin.get("u_body"), Some("second.tga"));
}

fn local_et_dir() -> Option<PathBuf> {
    std::env::var_os("ETGOLD_ET_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("etlegacy")))
}

#[test]
fn stock_pak0_models_load_and_evaluate_when_present() {
    let Some(et_dir) = local_et_dir() else {
        return;
    };
    let pak0 = et_dir.join("etmain/pak0.pk3");
    if !pak0.is_file() {
        return;
    }

    let vfs = Vfs::mount(VfsConfig::new(et_dir, "", "etmain")).expect("mount etlegacy VFS");

    // 1. Stock MD3 + .tag
    let md3 = Md3Model::load_from_vfs(&vfs, "models/mapobjects/blitz_sd/blitzbody.md3")
        .expect("load blitzbody.md3");
    assert!(!md3.surfaces.is_empty());
    let mesh = md3.evaluate_surface(0, 0, 0, 0.0).expect("eval md3");
    assert!(mesh.vertex_count() > 0 && mesh.triangle_count() > 0);

    let tag_file = TagFile::load_from_vfs(&vfs, "models/mapobjects/blitz_sd/blitzbody.tag")
        .expect("load blitzbody.tag");
    assert!(tag_file.get("tag_wback").is_some());

    // 2. Stock .skin
    let skin = SkinMapping::load_from_vfs(&vfs, "models/players/hud/allied_cvops.skin")
        .expect("load allied_cvops.skin");
    assert_eq!(skin.get("head"), Some("models/players/hud/allied_cvops"));

    // 3. Stock .mdx + .mdm + CPU skinning + tag evaluation
    let skel =
        MdxSkeleton::load_from_vfs(&vfs, "animations/human/base/body.mdx").expect("load body.mdx");
    assert_eq!(skel.bones.len(), 53);
    let pose = skel
        .evaluate_pose(0, 1, 0.5, 10, 11, 0.25, Vec3::new(5.0, 10.0, 0.0))
        .expect("evaluate body.mdx pose");
    assert_eq!(pose.len(), 53);

    let mdm = MdmModel::load_from_vfs(&vfs, "models/players/temperate/allied/soldier/body.mdm")
        .expect("load soldier body.mdm");
    assert!(!mdm.surfaces.is_empty());
    let skinned = mdm.skin_surface(0, &pose).expect("skin soldier body");
    assert!(skinned.vertex_count() > 0 && skinned.triangle_count() > 0);
    let foot_tag = mdm
        .evaluate_tag("tag_footleft", &pose)
        .expect("eval tag_footleft");
    assert!(foot_tag.origin.is_finite());

    // 4. Stock .char + .anim + .aninc
    let ch = CharacterDef::load_from_vfs(&vfs, "characters/temperate/allied/soldier.char")
        .expect("load soldier.char");
    assert_eq!(
        ch.mesh.as_deref(),
        Some("models/players/temperate/allied/soldier/body.mdm")
    );
    let group =
        AnimGroup::load_from_vfs(&vfs, "animations/human_base.anim").expect("load human_base.anim");
    assert!(!group.files.is_empty());
    assert!(group.find_animation("alert_run_2h").is_some());
}
