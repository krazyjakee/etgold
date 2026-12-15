use super::*;

#[test]
fn batch_builder_converts_planar_and_patch_faces_with_all_attributes() {
    // Construct minimal valid IBSP v47 with 1 planar face, 1 3x3 patch face, and 2 PVS clusters.
    let raw = synthetic_bsp_bytes("textures/test/brick", false);
    let bsp = BspMap::parse(&raw).expect("synthetic BSP parses");

    let mut builder = MeshBatchBuilder {
        keep_uv1: true,
        want_tangents: true,
        ..MeshBatchBuilder::default()
    };
    builder.append_face(&bsp, 0, &bsp.faces[0]);
    builder.append_face(&bsp, 1, &bsp.faces[1]);
    assert_eq!(builder.solid_faces, 2);
    let patch_tangents: Vec<[f32; 4]> = builder.tangents[3..].to_vec();

    let mesh = builder.build_mesh();
    assert!(mesh.attribute(Mesh::ATTRIBUTE_POSITION).is_some());
    assert!(mesh.attribute(Mesh::ATTRIBUTE_NORMAL).is_some());
    assert!(mesh.attribute(Mesh::ATTRIBUTE_UV_0).is_some());
    assert!(mesh.attribute(Mesh::ATTRIBUTE_UV_1).is_some());
    // Unified `VERTEX_COLORS` layout avoids compiling duplicate shader permutations.
    assert!(mesh.attribute(Mesh::ATTRIBUTE_COLOR).is_some());
    // 3 planar verts + adaptive patch: curved along U (7 columns), extruded along V
    // (2 rows) = 14 verts (instead of the fixed 7*7 = 49).
    assert_eq!(mesh.count_vertices(), 17);
    assert!(matches!(mesh.indices(), Some(Indices::U16(_))));
    // Mixed planar + patch batch: patch vertices keep their analytic tangents (#213).
    let Some(VertexAttributeValues::Float32x4(tangents)) = mesh.attribute(Mesh::ATTRIBUTE_TANGENT)
    else {
        panic!("tangents");
    };
    assert_eq!(&tangents[3..], patch_tangents.as_slice());
    assert!(tangents[..3].iter().all(|t| t[3] != 0.0));

    // Classic (no normal maps) batches skip TANGENT / MikkTSpace; unlit batches drop UV_1.
    let mut lean = MeshBatchBuilder::default();
    lean.append_face(&bsp, 0, &bsp.faces[0]);
    let lean = lean.build_mesh();
    assert!(lean.attribute(Mesh::ATTRIBUTE_TANGENT).is_none());
    assert!(lean.attribute(Mesh::ATTRIBUTE_UV_1).is_none());
    assert!(lean.attribute(Mesh::ATTRIBUTE_COLOR).is_some());

    // Verify PvsCluster visibility queries.
    let c0 = PvsCluster::single(0);
    let c1 = PvsCluster::single(1);
    assert!(c0.is_visible_from(&bsp, 0));
    assert!(!c1.is_visible_from(&bsp, 0));
    assert!(c0.is_visible_from(&bsp, 1));
    assert!(c1.is_visible_from(&bsp, 1));
}

#[test]
fn foliage_expands_one_model_copy_per_patch_width_instance() {
    use etgold_bsp::BspDrawVert;
    let vert = |p: [f32; 3], color: [u8; 4]| BspDrawVert {
        position: glam::Vec3::from_array(p),
        uv0: glam::Vec2::ZERO,
        uv1: glam::Vec2::ZERO,
        normal: glam::Vec3::Z,
        color,
    };
    // Model: one triangle (3 verts, patchHeight = 3); instances follow (patchWidth).
    let model = [
        vert([0.0, 0.0, 0.0], [255; 4]),
        vert([8.0, 0.0, 0.0], [255; 4]),
        vert([0.0, 0.0, 16.0], [255; 4]),
    ];
    let make_face = |instances: usize| {
        let mut verts = model.to_vec();
        for i in 0..instances {
            verts.push(vert(
                [100.0 * i as f32, 50.0, 10.0],
                [10 * i as u8, 0, 0, 255],
            ));
        }
        verts
    };

    let mut builder = MeshBatchBuilder {
        foliage_height_scale: Some(2.0),
        ..MeshBatchBuilder::default()
    };
    let widths = [4_usize, 7, 1];
    for &w in &widths {
        builder.append_foliage(&make_face(w), &[0, 1, 2], 3, w);
    }
    // Acceptance (#66): rendered instances == sum of the BSP patchWidth values.
    let expected: usize = widths.iter().sum();
    assert_eq!(builder.foliage_instances, expected);
    assert_eq!(builder.positions.len(), expected * 3);
    assert_eq!(builder.indices.len(), expected * 3);

    // Instance 1 of the first face: translated by its origin, height scaled by r_drawfoliage.
    let top = Vec3::from_array(builder.positions[3 + 2]);
    let expected_top = et_to_bevy_pos(glam::Vec3::new(100.0, 50.0, 10.0 + 32.0));
    assert!((top - expected_top).length() < 1e-4, "{top:?}");
    // Radix thinning factor rides in UV_1.x.
    assert_eq!(builder.uv1s[3][0], foliage_radix(1));
    assert_eq!(foliage_radix(0), 1.0);
    assert_eq!(foliage_radix(3), 1.5625);

    // Malformed surfaces (too few verts) are ignored without panicking.
    builder.append_foliage(&model[..2], &[0, 1, 2], 3, 5);
    assert_eq!(builder.foliage_instances, expected);
}

#[test]
fn compact_indices_switches_to_u32_only_past_u16_range() {
    use crate::render::models::build_compact_indices;

    assert!(matches!(
        build_compact_indices(vec![0, 1, 65_535], 65_536),
        Indices::U16(v) if v == vec![0, 1, 65_535]
    ));
    assert!(matches!(
        build_compact_indices(vec![0, 1, 65_536], 65_537),
        Indices::U32(_)
    ));
}

#[test]
fn atlas_tile_remaps_lightmap_uvs_and_tcgen_lightmap_shaders_opt_out() {
    let tile = LightmapTile {
        page: 0,
        uv_rect: Rect::new(0.5, 0.25, 0.625, 0.5),
        inset: Vec2::ZERO,
    };
    let builder = MeshBatchBuilder {
        uv1_tile: Some(tile),
        ..MeshBatchBuilder::default()
    };
    assert_eq!(
        builder.lightmap_uv(glam::Vec2::new(0.5, 1.0)),
        [0.5625, 0.5]
    );
    let lib = ShaderLibrary::default();
    let plain = lib.get_or_default("textures/test/brick");
    assert!(!shader_has_lightmap_tcgen_texture(&plain));
    let mut detail = plain.clone();
    detail.stages.push(ShaderStage {
        map: Some(MapSource::Map("textures/test/detail".to_owned())),
        tc_gen: TcGen::Lightmap,
        ..ShaderStage::default()
    });
    assert!(shader_has_lightmap_tcgen_texture(&detail));
    assert!(shader_reads_lightmap_uv(&detail));
}

#[test]
fn static_brush_classes_and_placed_bounds() {
    assert!(is_static_brush_class("func_explosive"));
    assert!(is_static_brush_class("FUNC_STATIC"));
    assert!(!is_static_brush_class("script_mover"));
    assert!(!is_static_brush_class("func_door"));
    let origin = et_to_bevy_pos(glam::Vec3::new(100.0, 0.0, 0.0));
    let transform = Transform::from_translation(origin);
    let half = glam::Vec3::splat(8.0);
    let (lo, hi) = placed_bounds_et(-half, half, &transform);
    assert!(
        (lo - glam::Vec3::new(91.0, -9.0, -9.0)).length() < 1e-3,
        "{lo:?}"
    );
    assert!(
        (hi - glam::Vec3::new(109.0, 9.0, 9.0)).length() < 1e-3,
        "{hi:?}"
    );
}

#[test]
fn inline_submodel_local_view_axes_unrotate_camera_by_entity_rotation() {
    let cam = GlobalTransform::from(Transform::IDENTITY);
    let entity = GlobalTransform::from(Transform::from_rotation(Quat::from_rotation_y(
        std::f32::consts::FRAC_PI_2,
    )));
    let local = EtViewAxes::from_bevy_local(&cam, &entity);
    // Camera looks Bevy -Z; entity is rotated +90 deg around Y, so inv(-90 deg) maps -Z -> +X (ET +X).
    assert!((local.forward - glam::Vec3::X).length() < 1e-4);
}

/// One-node / two-leaf collision BSP holding `patches` (`(control points, width, height)`)
/// in worldspawn, like the physics crate's test builder.
fn patch_bsp(patches: &[(Vec<glam::Vec3>, i32, i32)]) -> BspMap {
    use etgold_bsp::{
        BspDrawVert, BspHeader, BspLeaf, BspModel, BspNode, BspPlane, BspShader, BspVisData,
        LightGrid, LumpDirEntry,
    };
    let mut draw_verts = Vec::new();
    let mut faces = Vec::new();
    for (ctrl, w, h) in patches {
        let first_vert = draw_verts.len() as i32;
        for (i, &p) in ctrl.iter().enumerate() {
            draw_verts.push(BspDrawVert {
                position: p,
                uv0: glam::Vec2::new((i as i32 % w) as f32, (i as i32 / w) as f32),
                uv1: glam::Vec2::ZERO,
                normal: glam::Vec3::Z,
                color: [255; 4],
            });
        }
        faces.push(BspFace {
            shader_num: 0,
            fog_num: -1,
            face_type: FaceType::Patch,
            first_vert,
            num_verts: ctrl.len() as i32,
            first_index: 0,
            num_indexes: 0,
            lightmap_num: -1,
            lightmap_x: 0,
            lightmap_y: 0,
            lightmap_width: 0,
            lightmap_height: 0,
            lightmap_origin: glam::Vec3::ZERO,
            lightmap_vecs: [glam::Vec3::X, glam::Vec3::Y, glam::Vec3::Z],
            patch_width: *w,
            patch_height: *h,
        });
    }
    let n = faces.len() as i32;
    let leaf = |mins: [i32; 3], maxs: [i32; 3], cluster| BspLeaf {
        cluster,
        area: 0,
        mins,
        maxs,
        first_leaf_face: 0,
        num_leaf_faces: n,
        first_leaf_brush: 0,
        num_leaf_brushes: 0,
    };
    BspMap {
        header: BspHeader {
            magic: BSP_MAGIC,
            version: BSP_VERSION,
            lumps: [LumpDirEntry {
                offset: 0,
                length: 0,
            }; LUMP_COUNT],
        },
        entities: Vec::new(),
        shaders: vec![BspShader {
            name: "textures/test/arch".to_owned(),
            surface_flags: 0,
            content_flags: 1,
        }],
        planes: vec![BspPlane {
            normal: glam::Vec3::X,
            dist: 0.0,
        }],
        nodes: vec![BspNode {
            plane: 0,
            children: [-1, -2],
            mins: [-4096; 3],
            maxs: [4096; 3],
        }],
        leaves: vec![
            leaf([0, -4096, -4096], [4096; 3], 0),
            leaf([-4096; 3], [0, 4096, 4096], 1),
        ],
        leaf_faces: (0..n).collect(),
        leaf_brushes: Vec::new(),
        models: vec![BspModel {
            mins: glam::Vec3::splat(-4096.0),
            maxs: glam::Vec3::splat(4096.0),
            first_face: 0,
            num_faces: n,
            first_brush: 0,
            num_brushes: 0,
        }],
        brushes: Vec::new(),
        brush_sides: Vec::new(),
        draw_verts,
        draw_indexes: Vec::new(),
        fogs: Vec::new(),
        faces,
        lightmaps: Vec::new(),
        light_grid: LightGrid::empty(),
        vis_data: BspVisData::default(),
    }
}

/// 5x5 control grid over `[x0, x0 + 128] x [0, 128]` with heights `zc[col] + zr[row]`.
fn dome_ctrl(x0: f32, zc: [f32; 5], zr: [f32; 5]) -> Vec<glam::Vec3> {
    let mut ctrl = Vec::with_capacity(25);
    for (r, &dz) in zr.iter().enumerate() {
        for (c, &cz) in zc.iter().enumerate() {
            ctrl.push(glam::Vec3::new(
                x0 + c as f32 * 32.0,
                r as f32 * 32.0,
                cz + dz,
            ));
        }
    }
    ctrl
}

#[test]
fn patch_render_tessellation_tracks_unchanged_clipmap_collision_at_every_tier() {
    use etgold_physics::MASK_SOLID;
    let bsp = patch_bsp(&[(
        dome_ctrl(
            8.0,
            [0.0, 40.0, 48.0, 40.0, 0.0],
            [0.0, 16.0, 24.0, 16.0, 0.0],
        ),
        5,
        5,
    )]);
    // Collision is built from the BSP alone: identical whatever r_expPatchSubdivisions is.
    let clip = ClipMap::from_bsp(&bsp);
    assert_eq!(clip.patch_count(), 1);
    // Point probes nudged off the exact facet vertices / edges a render vertex can share
    // (an infinitely thin ray along a shared facet edge may slip between the facets).
    let collide_z = |x: f32, y: f32| {
        let (x, y) = (x + 0.07, y + 0.05);
        let tr = clip.box_trace(
            glam::Vec3::new(x, y, 256.0),
            glam::Vec3::new(x, y, -64.0),
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            0,
            MASK_SOLID,
        );
        (tr.fraction < 1.0).then_some(tr.end_pos.z)
    };

    let mut tiers_seen = Vec::new();
    let mut errors = Vec::new();
    for tier in 0..=2u8 {
        let level = adaptive_patch_subdivisions(&bsp, tier);
        tiers_seen.push(level);
        let patch = bsp.tessellate_face_adaptive(0, level).expect("tessellate");
        let mut max_err = 0.0_f32;
        let mut probed = 0;
        for v in &patch.vertices {
            // Skip the outer rim, where a vertical probe grazes the patch boundary.
            let p = v.position;
            if p.x < 10.0 || p.x > 134.0 || p.y < 2.0 || p.y > 126.0 {
                continue;
            }
            let Some(z) = collide_z(p.x, p.y) else {
                panic!("tier {tier}: no collision hit under render vertex {p:?}");
            };
            max_err = max_err.max((z - p.z).abs());
            probed += 1;
        }
        assert!(probed > 10, "tier {tier}: probed {probed}");
        errors.push(max_err);
    }
    // Render vertices lie on the exact Bezier surface; stock collision facets approximate it
    // (`CM_GeneratePatchCollide` only subdivides while a curve bulges >= 16 units from its
    // chord). Higher render tiers stay within that stock tolerance and never diverge from
    // collision more than the stock render tessellation already does.
    for (tier, &err) in errors.iter().enumerate() {
        assert!(err < 16.0, "tier {tier}: render vs clip {err}");
        assert!(
            err <= errors[0] + 1.0,
            "tier {tier} diverges further than stock: {err} vs {}",
            errors[0]
        );
    }
    // Tiers actually change render density (1.5x / 2x of the stock level).
    assert_eq!(tiers_seen[0], DEFAULT_PATCH_SUBDIVISIONS);
    assert!(tiers_seen[1] > tiers_seen[0] && tiers_seen[2] > tiers_seen[1]);

    // And the collision answer is bit-identical after building every render tier.
    let again = ClipMap::from_bsp(&bsp);
    for (x, y) in [(40.0, 40.0), (72.0, 64.0), (100.0, 90.0)] {
        let a = clip.box_trace(
            glam::Vec3::new(x, y, 256.0),
            glam::Vec3::new(x, y, -64.0),
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            0,
            MASK_SOLID,
        );
        let b = again.box_trace(
            glam::Vec3::new(x, y, 256.0),
            glam::Vec3::new(x, y, -64.0),
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            0,
            MASK_SOLID,
        );
        assert_eq!(a.end_pos, b.end_pos);
        assert_eq!(a.plane_normal, b.plane_normal);
    }
}

/// Distance from `p` to the polyline through `pts` (sorted along Y).
fn polyline_distance(p: glam::Vec3, pts: &[glam::Vec3]) -> f32 {
    pts.windows(2)
        .map(|s| {
            let (a, b) = (s[0], s[1]);
            let ab = b - a;
            let t = ((p - a).dot(ab) / ab.length_squared().max(1e-12)).clamp(0.0, 1.0);
            (a + ab * t - p).length()
        })
        .fold(f32::INFINITY, f32::min)
}

#[test]
fn adjacent_patches_stay_crack_free_on_shared_edges_at_every_tier() {
    // Shared edge at x = 136 (column 4 of A = column 0 of B).
    // (1) Curved shared edge: both patches curve along Y, A also along X, B is flat in X.
    let zr_curved = [0.0, 24.0, 32.0, 24.0, 0.0];
    let a = dome_ctrl(8.0, [0.0, 30.0, 36.0, 30.0, 10.0], zr_curved);
    let b = dome_ctrl(136.0, [10.0, 10.0, 10.0, 10.0, 10.0], zr_curved);
    // (2) Straight shared edge with mismatched per-row levels: A is curved along Y in its
    // interior (full V level) while B is a pure Y extrusion (V collapses to 1 segment).
    let a2 = {
        let mut c = dome_ctrl(8.0, [0.0, 30.0, 36.0, 30.0, 10.0], [0.0; 5]);
        for r in 0..5 {
            for col in 1..4 {
                c[r * 5 + col].z += [0.0, 20.0, 28.0, 20.0, 0.0][r];
            }
        }
        c
    };
    let b2 = dome_ctrl(136.0, [10.0, 20.0, 30.0, 40.0, 50.0], [0.0; 5]);

    for (label, pa, pb) in [("curved edge", a, b), ("straight edge", a2, b2)] {
        let bsp = patch_bsp(&[(pa, 5, 5), (pb, 5, 5)]);
        for tier in 0..=2u8 {
            let level = adaptive_patch_subdivisions(&bsp, tier);
            let ta = bsp.tessellate_face_adaptive(0, level).expect("A");
            let tb = bsp.tessellate_face_adaptive(1, level).expect("B");
            let edge = |t: &etgold_bsp::TessellatedPatch| {
                let mut e: Vec<glam::Vec3> = t
                    .vertices
                    .iter()
                    .map(|v| v.position)
                    .filter(|p| (p.x - 136.0).abs() < 1e-3)
                    .collect();
                e.sort_by(|p, q| p.y.total_cmp(&q.y));
                e
            };
            let (ea, eb) = (edge(&ta), edge(&tb));
            assert!(ea.len() >= 2 && eb.len() >= 2, "{label} tier {tier}");
            // Both ends coincide exactly, and every edge vertex of either patch lies on the
            // other's edge polyline: no T-junction gaps / cracks.
            assert!((ea[0] - eb[0]).length() < 1e-3);
            assert!((ea[ea.len() - 1] - eb[eb.len() - 1]).length() < 1e-3);
            for &p in &ea {
                let d = polyline_distance(p, &eb);
                assert!(
                    d < 1e-2,
                    "{label} tier {tier}: A vertex {p:?} off B edge by {d}"
                );
            }
            for &p in &eb {
                let d = polyline_distance(p, &ea);
                assert!(
                    d < 1e-2,
                    "{label} tier {tier}: B vertex {p:?} off A edge by {d}"
                );
            }
        }
    }
}

#[test]
fn bsp_planar_mesh_and_patch_faces_share_consistent_bevy_tangent_handedness() {
    use etgold_bsp::BspDrawVert;
    let v = |p: [f32; 3], uv: [f32; 2]| BspDrawVert {
        position: glam::Vec3::from_array(p),
        uv0: glam::Vec2::from_array(uv),
        uv1: glam::Vec2::ZERO,
        normal: glam::Vec3::Z,
        color: [255; 4],
    };

    // Planar / Mesh face facing +Z (Bevy +Y): +U = +X, +V = -Y (Bevy +Z), `-dP/dv = -Z`.
    let tri_verts = vec![
        v([0.0, 0.0, 0.0], [0.0, 1.0]),
        v([64.0, 0.0, 0.0], [1.0, 1.0]),
        v([64.0, 64.0, 0.0], [1.0, 0.0]),
    ];
    let (mut planar_bsp, mut planar_face) = mesh_face_map(tri_verts.clone(), vec![0, 1, 2]);
    planar_face.face_type = FaceType::Planar;
    planar_bsp.faces[0] = planar_face;

    let (mesh_bsp, mesh_face) = mesh_face_map(tri_verts, vec![0, 1, 2]);

    // 3x3 Bezier patch with the exact same spatial & UV orientation.
    let mut patch_verts = Vec::with_capacity(9);
    for r in 0..3 {
        for c in 0..3 {
            patch_verts.push(v(
                [c as f32 * 32.0, r as f32 * 32.0, 0.0],
                [c as f32 * 0.5, 1.0 - r as f32 * 0.5],
            ));
        }
    }
    let mut patch_bsp = two_cluster_map();
    let patch_face = BspFace {
        shader_num: 0,
        fog_num: -1,
        face_type: FaceType::Patch,
        first_vert: 0,
        num_verts: 9,
        first_index: 0,
        num_indexes: 0,
        lightmap_num: -1,
        lightmap_x: 0,
        lightmap_y: 0,
        lightmap_width: 0,
        lightmap_height: 0,
        lightmap_origin: glam::Vec3::ZERO,
        lightmap_vecs: [glam::Vec3::ZERO; 3],
        patch_width: 3,
        patch_height: 3,
    };
    patch_bsp.draw_verts = patch_verts;
    patch_bsp.faces = vec![patch_face];

    for (label, bsp, face) in [
        ("planar", &planar_bsp, &planar_face),
        ("mesh", &mesh_bsp, &mesh_face),
        ("patch", &patch_bsp, &patch_face),
    ] {
        let mut builder = MeshBatchBuilder {
            want_tangents: true,
            ..MeshBatchBuilder::default()
        };
        builder.append_face(bsp, 0, face);
        let built = builder.build_mesh();
        let Some(VertexAttributeValues::Float32x4(tangents)) =
            built.attribute(Mesh::ATTRIBUTE_TANGENT)
        else {
            panic!("{label}: expected ATTRIBUTE_TANGENT");
        };
        assert!(!tangents.is_empty());
        for &t in tangents {
            let dir = Vec3::new(t[0], t[1], t[2]);
            assert!((dir.length() - 1.0).abs() < 1e-4, "{label}: {t:?}");
            assert!(dir.dot(Vec3::Y).abs() < 1e-4, "{label}: {t:?}");
            assert!(dir.dot(Vec3::X) > 0.99, "{label}: T should align +X: {t:?}");
            let bitangent = Vec3::Y.cross(dir) * t[3];
            assert!(
                bitangent.dot(Vec3::NEG_Z) > 0.99,
                "{label}: B = w*(N×T) must align with -dP/dv (-Z), got {bitangent:?} (w={})",
                t[3]
            );
        }
    }

    // Degenerate zero-UV planar face still produces valid finite orthogonal fallback tangents.
    let degen_verts = vec![
        v([0.0, 0.0, 0.0], [0.0, 0.0]),
        v([64.0, 0.0, 0.0], [0.0, 0.0]),
        v([64.0, 64.0, 0.0], [0.0, 0.0]),
    ];
    let (degen_bsp, degen_face) = mesh_face_map(degen_verts, vec![0, 1, 2]);
    let mut degen_builder = MeshBatchBuilder {
        want_tangents: true,
        ..MeshBatchBuilder::default()
    };
    degen_builder.append_face(&degen_bsp, 0, &degen_face);
    let degen_mesh = degen_builder.build_mesh();
    let Some(VertexAttributeValues::Float32x4(d_tangents)) =
        degen_mesh.attribute(Mesh::ATTRIBUTE_TANGENT)
    else {
        panic!("degenerate planar face must still emit fallback tangents");
    };
    for &t in d_tangents {
        let dir = Vec3::new(t[0], t[1], t[2]);
        assert!(dir.is_finite() && t[3].is_finite());
        assert!((dir.length() - 1.0).abs() < 1e-4);
        assert!(dir.dot(Vec3::Y).abs() < 1e-4);
        assert!((t[3].abs() - 1.0).abs() < 1e-4);
    }
}
