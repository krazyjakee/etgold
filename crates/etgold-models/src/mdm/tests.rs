use glam::Vec3;

use crate::error::ModelError;
use crate::types::{MAX_QPATH, SkeletonPose};

use super::parser::MDM_HEADER_SIZE;
use super::*;

fn forged_mdm_header(num_surfaces: i32, num_tags: i32) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(MDM_HEADER_SIZE);
    bytes.extend_from_slice(MDM_MAGIC);
    bytes.extend_from_slice(&MDM_VERSION.to_le_bytes());
    bytes.extend_from_slice(&[0u8; MAX_QPATH]);
    bytes.extend_from_slice(&1.0f32.to_le_bytes());
    bytes.extend_from_slice(&0.0f32.to_le_bytes());
    for field in [num_surfaces, 100, num_tags, 100, 100] {
        bytes.extend_from_slice(&field.to_le_bytes());
    }
    assert_eq!(bytes.len(), MDM_HEADER_SIZE);
    bytes
}

#[test]
fn rejects_forged_counts_without_allocating() {
    assert!(MdmModel::from_bytes(&forged_mdm_header(i32::MAX, 0)).is_err());
    assert!(MdmModel::from_bytes(&forged_mdm_header(0, i32::MAX)).is_err());
}

#[test]
fn skin_surface_into_validates_max_bone_and_handles_edge_normals() {
    use glam::Mat4;

    let surface = MdmSurface {
        name: "edge".to_owned(),
        shader: String::new(),
        shader_index: 0,
        min_lod: 0,
        vertices: vec![
            // Zero-weight vertex with unit normal.
            MdmVertex {
                normal: Vec3::Z,
                uv: [0.0, 0.0],
                first_weight: 0,
                num_weights: 0,
            },
            // Zero-weight vertex with zero normal.
            MdmVertex {
                normal: Vec3::ZERO,
                uv: [0.0, 0.0],
                first_weight: 0,
                num_weights: 0,
            },
            // Weighted vertex with zero normal.
            MdmVertex {
                normal: Vec3::ZERO,
                uv: [0.0, 0.0],
                first_weight: 0,
                num_weights: 1,
            },
            // Weighted vertex on a degenerate (zero) bone matrix falls back to vert.normal.
            MdmVertex {
                normal: Vec3::Y,
                uv: [0.0, 0.0],
                first_weight: 1,
                num_weights: 1,
            },
        ],
        weights: vec![
            MdmWeight {
                bone_index: 0,
                weight: 1.0,
                offset: Vec3::X,
            },
            MdmWeight {
                bone_index: 1,
                weight: 1.0,
                offset: Vec3::X,
            },
        ],
        triangles: Vec::new(),
        collapse_map: Vec::new(),
        bone_references: vec![0, 1],
        max_bone_index: Some(1),
    };

    // Too few bone matrices rejected before skinning.
    let short_pose = SkeletonPose {
        bone_matrices: vec![Mat4::IDENTITY],
    };
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    assert!(matches!(
        skin_surface_into(&surface, &short_pose, None, &mut positions, &mut normals),
        Err(ModelError::InvalidBoneIndex {
            context: "mdm.skin_surface.weight",
            index: 1,
            num_bones: 1,
        })
    ));

    let pose = SkeletonPose {
        bone_matrices: vec![Mat4::IDENTITY, Mat4::ZERO],
    };
    skin_surface_into(&surface, &pose, None, &mut positions, &mut normals).expect("valid skinning");
    assert_eq!(positions, vec![Vec3::ZERO, Vec3::ZERO, Vec3::X, Vec3::ZERO]);
    assert_eq!(normals, vec![Vec3::Z, Vec3::ZERO, Vec3::ZERO, Vec3::Y]);
}

#[test]
fn gpu_skin_pack_matches_cpu_skinning_including_out_of_order_primary_bone() {
    use glam::{Mat4, Quat};

    // Bone 0 is rotated + translated; Bone 1 is differently rotated + translated; Bone 2
    // carries a third influence. Vertex 0 has weights[0] smaller than weights[1] to verify
    // slot 0 preserves `weights[0]`'s bone frame for `vert.normal`!
    let m0 =
        Mat4::from_rotation_translation(Quat::from_rotation_z(0.75), Vec3::new(10.0, -4.0, 22.0));
    let m1 =
        Mat4::from_rotation_translation(Quat::from_rotation_x(-0.6), Vec3::new(-3.0, 12.0, 8.0));
    let m2 =
        Mat4::from_rotation_translation(Quat::from_rotation_y(0.45), Vec3::new(2.0, 5.0, -6.0));
    let pose = SkeletonPose {
        bone_matrices: vec![m0, m1, m2],
    };

    let surface = MdmSurface {
        name: "u_body".to_owned(),
        shader: String::new(),
        shader_index: 0,
        min_lod: 1,
        vertices: vec![
            MdmVertex {
                normal: Vec3::new(0.0, 1.0, 0.0),
                uv: [0.25, 0.5],
                first_weight: 0,
                num_weights: 3,
            },
            MdmVertex {
                normal: Vec3::new(1.0, 0.0, 0.0),
                uv: [0.75, 0.5],
                first_weight: 3,
                num_weights: 1,
            },
        ],
        weights: vec![
            // Vertex 0: primary weight is 0.25 (smaller than weight 1 = 0.55).
            MdmWeight {
                bone_index: 0,
                weight: 0.25,
                offset: Vec3::new(3.0, -2.0, 5.0),
            },
            MdmWeight {
                bone_index: 1,
                weight: 0.55,
                offset: Vec3::new(-4.0, 6.0, 1.5),
            },
            MdmWeight {
                bone_index: 2,
                weight: 0.20,
                offset: Vec3::new(1.0, 2.0, -3.0),
            },
            // Vertex 1: single-weight vertex on bone 2.
            MdmWeight {
                bone_index: 2,
                weight: 1.0,
                offset: Vec3::new(7.0, -1.0, 2.0),
            },
        ],
        triangles: vec![[0, 1, 0]],
        collapse_map: vec![0, 0],
        bone_references: vec![0, 1, 2],
        max_bone_index: Some(2),
    };

    let mut cpu_pos = Vec::new();
    let mut cpu_nrm = Vec::new();
    skin_surface_into(&surface, &pose, None, &mut cpu_pos, &mut cpu_nrm).expect("cpu skinning");

    assert!(surface_supports_gpu_skinning(&surface, MDM_MAX_GPU_BONES));
    assert!(!surface_supports_gpu_skinning(&surface, 2));

    for (i, vert) in surface.vertices.iter().enumerate() {
        let skin = pack_vertex_gpu_skin(surface.vertex_weights(vert));
        let (gpu_pos, gpu_nrm) = skin_gpu_vertex_cpu_ref(&skin, vert.normal, &pose);
        assert!(
            (gpu_pos - cpu_pos[i]).length() < 1e-4,
            "vertex {i} pos mismatch: gpu={gpu_pos:?} cpu={:?}",
            cpu_pos[i]
        );
        assert!(
            (gpu_nrm - cpu_nrm[i]).length() < 1e-4,
            "vertex {i} normal mismatch: gpu={gpu_nrm:?} cpu={:?}",
            cpu_nrm[i]
        );
    }

    // >4 weights keep weights[0] in slot 0 and top 3 of remaining weights renormalized to 1.0.
    let five_weights = [
        MdmWeight {
            bone_index: 5,
            weight: 0.10,
            offset: Vec3::X,
        },
        MdmWeight {
            bone_index: 1,
            weight: 0.05,
            offset: Vec3::Y,
        },
        MdmWeight {
            bone_index: 2,
            weight: 0.40,
            offset: Vec3::Z,
        },
        MdmWeight {
            bone_index: 3,
            weight: 0.25,
            offset: Vec3::NEG_X,
        },
        MdmWeight {
            bone_index: 4,
            weight: 0.20,
            offset: Vec3::NEG_Y,
        },
    ];
    let packed = pack_vertex_gpu_skin(&five_weights);
    assert_eq!(packed.bone_indices, [5, 2, 3, 4]);
    let sum: f32 = packed.weights.iter().sum();
    assert!((sum - 1.0).abs() < 1e-5, "sum={sum}");
}

#[test]
fn discrete_lod_tiers_deduplicate_and_select_coarsest_sufficient_tier() {
    let verts = vec![
        MdmVertex {
            normal: Vec3::Z,
            uv: [0.0, 0.0],
            first_weight: 0,
            num_weights: 0,
        };
        100
    ];
    let surface = MdmSurface {
        name: "lod".to_owned(),
        shader: String::new(),
        shader_index: 0,
        min_lod: 25,
        vertices: verts,
        weights: Vec::new(),
        triangles: Vec::new(),
        collapse_map: vec![0; 100],
        bone_references: Vec::new(),
        max_bone_index: None,
    };
    let tiers = discrete_lod_vertex_counts(&surface);
    assert_eq!(tiers, vec![100, 70, 45, 25]);
    assert_eq!(select_discrete_lod_tier(&tiers, 100), 0);
    assert_eq!(select_discrete_lod_tier(&tiers, 85), 0);
    assert_eq!(select_discrete_lod_tier(&tiers, 70), 1);
    assert_eq!(select_discrete_lod_tier(&tiers, 50), 1);
    assert_eq!(select_discrete_lod_tier(&tiers, 45), 2);
    assert_eq!(select_discrete_lod_tier(&tiers, 30), 2);
    assert_eq!(select_discrete_lod_tier(&tiers, 25), 3);
    assert_eq!(select_discrete_lod_tier(&tiers, 10), 3);
}
