use etgold_bsp::EgwCollisionBrush;
use etgold_models::GlbMaterial;

use super::*;

fn prim(node: Option<&str>, mesh: Option<&str>, z0: f32, material: Option<usize>) -> GlbPrimitive {
    GlbPrimitive {
        node_name: node.map(str::to_owned),
        mesh_name: mesh.map(str::to_owned),
        material,
        positions: vec![
            Vec3::new(-10.0, -10.0, z0),
            Vec3::new(10.0, -10.0, z0),
            Vec3::new(0.0, 10.0, z0 + 40.0),
        ],
        normals: vec![Vec3::Z; 3],
        uvs: vec![Vec2::ZERO; 3],
        colors: None,
        indices: vec![0, 1, 2],
    }
}

fn scene() -> GlbScene {
    GlbScene {
        primitives: vec![
            prim(Some("trunk"), None, 0.0, Some(0)),
            prim(Some("COL_trunk"), None, -500.0, Some(1)),
            prim(Some("col_canopy"), Some("canopy_hull"), 900.0, None),
            // Only node names mark collision (as in `etgold-modkit`).
            prim(Some("canopy"), Some("col_mesh_name_ignored"), 40.0, Some(1)),
        ],
        materials: vec![
            GlbMaterial {
                base_color_factor: [0.4, 0.3, 0.2, 1.0],
                ..GlbMaterial::default()
            },
            GlbMaterial {
                base_color_factor: [0.1, 0.6, 0.1, 1.0],
                ..GlbMaterial::default()
            },
        ],
        ..GlbScene::default()
    }
}

#[test]
fn collision_only_nodes_are_stripped_before_bounds_and_drawing() {
    let mut s = scene();
    assert_eq!(strip_collision_only_primitives(&mut s), 2);
    let names: Vec<_> = s.primitives.iter().map(|p| p.node_name.clone()).collect();
    assert_eq!(
        names,
        vec![Some("trunk".to_owned()), Some("canopy".to_owned())]
    );
    let info = EgwPropModelInfo::from_scene(&s).expect("info");
    // Bounds come from the drawable trunk + canopy only (collision nodes at -500 / 900).
    assert_eq!(info.bounds_min.z, 0.0);
    assert_eq!(info.bounds_max.z, 80.0);
    // Equal-area trunk + canopy average their colours.
    assert!((info.average_srgb - Vec3::new(0.25, 0.45, 0.15)).length() < 1e-4);
    assert!((info.radius() - Vec3::new(10.0, 10.0, 80.0).length()).abs() < 1e-3);
}

#[test]
fn impostor_quad_is_sized_and_anchored_from_model_bounds() {
    let info = EgwPropModelInfo {
        bounds_min: Vec3::new(-150.0, -100.0, -8.0),
        bounds_max: Vec3::new(250.0, 100.0, 592.0),
        average_srgb: Vec3::new(0.2, 0.4, 0.1),
    };
    let (mesh, offset) = build_prop_impostor(Some(&info));
    let Some(bevy::mesh::VertexAttributeValues::Float32x3(pos)) =
        mesh.attribute(Mesh::ATTRIBUTE_POSITION)
    else {
        panic!("positions");
    };
    // 400 wide (widest horizontal extent), 600 tall, bottom at the model base.
    assert_eq!(pos[1][0] - pos[0][0], 400.0);
    assert_eq!(pos[2][1], 600.0);
    assert_eq!(offset, et_to_bevy_pos(Vec3::new(50.0, 0.0, -8.0)));
    let mat = prop_impostor_material(Some(&info));
    assert_eq!(mat.base_color, Color::srgb(0.2, 0.4, 0.1));
    // Unknown models still get a sane default quad.
    let (fallback, _) = build_prop_impostor(None);
    assert_eq!(fallback.count_vertices(), 4);
}

#[test]
fn hlod_proxy_merges_members_in_world_space_with_vertex_colours() {
    let mut s = scene();
    strip_collision_only_primitives(&mut s);
    let mut builder = HlodProxyBuilder::default();
    let far = Transform::from_translation(et_to_bevy_pos(Vec3::new(9000.0, -4000.0, 64.0)));
    assert!(builder.add_scene(&s, &far));
    builder.add_fallback_box(&Transform::from_translation(Vec3::new(100.0, 0.0, 0.0)));
    assert_eq!(builder.vertex_count(), 6 + 24);
    let mesh = builder.build().expect("proxy mesh");
    let Some(bevy::mesh::VertexAttributeValues::Float32x3(pos)) =
        mesh.attribute(Mesh::ATTRIBUTE_POSITION)
    else {
        panic!("positions");
    };
    assert!(
        (Vec3::from_array(pos[0]) - et_to_bevy_pos(Vec3::new(8990.0, -4010.0, 64.0))).length()
            < 1e-2
    );
    assert!(mesh.attribute(Mesh::ATTRIBUTE_COLOR).is_some());
    assert_eq!(mesh.asset_usage, RenderAssetUsages::RENDER_WORLD);
    // Box faces wind outward and use compact U16 indices when < 65_535 vertices.
    let Some(Indices::U16(idx)) = mesh.indices() else {
        panic!("compact U16 indices");
    };
    let box_center = Vec3::new(100.0, 0.0, 0.0);
    for tri in idx[6..].as_chunks::<3>().0 {
        let [a, b, c] = [tri[0], tri[1], tri[2]].map(|i| Vec3::from_array(pos[i as usize]));
        let normal = (b - a).cross(c - a);
        assert!(normal.dot((a + b + c) / 3.0 - box_center) > 0.0);
    }
    assert!(HlodProxyBuilder::default().build().is_none());
}

#[test]
fn chunked_cover_brush_batching_merges_tile_brushes_into_single_render_world_mesh() {
    let make_box = |x: f32, y: f32| EgwCollisionBrush {
        mins: [x, y, 0.0],
        maxs: [x + 64.0, y + 64.0, 64.0],
        contents: etgold_physics::CONTENTS_SOLID,
        planes: Vec::new(),
    };
    // 5 cover brushes inside chunk (0, 0) plus 1 brush in chunk (1, 0).
    let brushes = vec![
        make_box(64.0, 64.0),
        make_box(256.0, 128.0),
        make_box(512.0, 512.0),
        make_box(768.0, 256.0),
        make_box(1024.0, 1024.0),
        make_box(2400.0, 128.0),
    ];

    let chunks = build_chunked_cover_brush_meshes(&brushes, 2048.0);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].chunk, (0, 0));
    assert_eq!(chunks[0].brush_count, 5);
    assert_eq!(chunks[0].mesh.asset_usage, RenderAssetUsages::RENDER_WORLD);
    assert!(matches!(chunks[0].mesh.indices(), Some(Indices::U16(_))));
    assert_eq!(chunks[1].chunk, (1, 0));
    assert_eq!(chunks[1].brush_count, 1);
}

#[test]
fn shadow_caster_policy_disables_hlod_impostor_far_lods_and_small_props() {
    assert!(prop_should_cast_shadow(0, false, false, 128.0));
    assert!(prop_should_cast_shadow(1, false, false, 64.0));
    assert!(!prop_should_cast_shadow(2, false, false, 256.0));
    assert!(!prop_should_cast_shadow(0, true, false, 512.0));
    assert!(!prop_should_cast_shadow(0, false, true, 512.0));
    assert!(!prop_should_cast_shadow(0, false, false, 24.0));
}

#[test]
fn static_scatter_batch_builder_merges_instances_into_u16_render_world_chunk() {
    let mut src = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );
    src.insert_attribute(
        Mesh::ATTRIBUTE_POSITION,
        vec![[0.0, 0.0, 0.0], [32.0, 0.0, 0.0], [16.0, 64.0, 0.0]],
    );
    src.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0, 0.0, 1.0]; 3]);
    src.insert_attribute(
        Mesh::ATTRIBUTE_UV_0,
        vec![[0.0, 0.0], [1.0, 0.0], [0.5, 1.0]],
    );
    src.insert_indices(Indices::U16(vec![0, 1, 2]));

    let mut builder = StaticScatterBatchBuilder::default();
    for i in 0..6 {
        let tf = Transform::from_translation(Vec3::new((i as f32) * 128.0, 0.0, 0.0))
            .with_rotation(Quat::from_rotation_y((i as f32) * 0.5));
        assert!(builder.push_mesh(&src, &tf));
    }
    let chunks = builder.build();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].instance_count, 6);
    assert_eq!(chunks[0].mesh.count_vertices(), 18);
    assert_eq!(chunks[0].mesh.asset_usage, RenderAssetUsages::RENDER_WORLD);
    assert!(matches!(chunks[0].mesh.indices(), Some(Indices::U16(_))));
    assert!(chunks[0].aabb.max().x >= 600.0);
    assert!(chunks[0].aabb.max().y >= 63.0);
}
