use super::*;

#[test]
fn deformed_surface_autosprite_faces_camera_and_wave_moves_vertices() {
    let quad = [
        glam::Vec3::new(0.0, -16.0, 16.0),
        glam::Vec3::new(0.0, 16.0, 16.0),
        glam::Vec3::new(0.0, 16.0, -16.0),
        glam::Vec3::new(0.0, -16.0, -16.0),
    ];
    let surface = Q3DeformedSurface {
        deforms: vec![DeformVertexes::AutoSprite],
        et_positions: quad.to_vec(),
        et_normals: vec![glam::Vec3::X; 4],
        uvs: AUTOSPRITE_QUAD_UVS.to_vec(),
        quads: vec![0],
    };

    // Camera at the origin looking down ET +Y (Bevy -Z), so the sprite must turn to face it.
    let cam = GlobalTransform::from(Transform::IDENTITY);
    let view = EtViewAxes::from_bevy(&cam);
    assert!((view.forward - glam::Vec3::Y).length() < 1e-5);
    let (positions, normals) = surface.evaluate(0.0, Some(view));
    let p: Vec<Vec3> = positions.iter().map(|a| Vec3::from_array(*a)).collect();
    let n = (p[1] - p[0]).cross(p[3] - p[0]).normalize();
    // Bevy camera forward is -Z: the stamp must be perpendicular to it.
    assert!(n.cross(Vec3::NEG_Z).length() < 1e-4, "sprite normal {n:?}");
    let normals = normals.expect("autosprite rewrites normals");
    for normal in normals {
        assert!((Vec3::from_array(normal) - Vec3::Z).length() < 1e-5);
    }
    // Without a camera the geometry is left untouched.
    let (still, none) = surface.evaluate(0.0, None);
    assert!(none.is_none());
    assert_eq!(still[0], et_to_bevy_pos(quad[0]).to_array());

    let waving = Q3DeformedSurface {
        deforms: vec![DeformVertexes::Move {
            offset: glam::Vec3::new(0.0, 0.0, 8.0),
            wave: etgold_shader::WaveForm {
                func: etgold_shader::WaveFunc::Square,
                base: 0.0,
                amplitude: 1.0,
                phase: 0.0,
                freq: 1.0,
            },
        }],
        et_positions: vec![glam::Vec3::ZERO],
        et_normals: vec![glam::Vec3::Z],
        uvs: vec![glam::Vec2::ZERO],
        quads: Vec::new(),
    };
    let (moved, _) = waving.evaluate(0.25, None);
    assert_eq!(moved[0], [0.0, 8.0, 0.0]);
}

#[test]
fn deformed_batches_get_padded_bounds_instead_of_no_frustum_culling() {
    let wave = etgold_shader::WaveForm {
        func: etgold_shader::WaveFunc::Sin,
        base: 2.0,
        amplitude: 6.0,
        phase: 0.0,
        freq: 1.0,
    };
    let deforms = vec![DeformVertexes::Wave { div: 64.0, wave }];
    let mut builder = MeshBatchBuilder {
        deform: Some(DeformCapture::default()),
        ..MeshBatchBuilder::default()
    };
    for p in [[0.0, 0.0, 0.0], [32.0, 0.0, 0.0], [0.0, 0.0, 32.0]] {
        let et = glam::Vec3::from_array(p);
        builder.positions.push(et_to_bevy_pos(et).to_array());
        builder.capture_deform_vertex(et, glam::Vec3::Z, glam::Vec2::ZERO);
    }
    let aabb = builder
        .deform_aabb(&deforms)
        .expect("deformed batch has bounds");
    let surface =
        Q3DeformedSurface::from_capture(deforms.clone(), builder.deform.clone().expect("capture"));
    // Every evaluated position over a full period stays inside the padded bounds.
    for step in 0..64 {
        let (positions, _) = surface.evaluate(step as f32 / 64.0, None);
        let (min, max) = (Vec3::from(aabb.min()), Vec3::from(aabb.max()));
        for p in positions {
            let p = Vec3::from_array(p);
            assert!(
                p.cmpge(min).all() && p.cmple(max).all(),
                "{p:?} outside {aabb:?}"
            );
        }
    }
    // Static batches carry no deform bounds (Bevy computes their Aabb).
    assert!(MeshBatchBuilder::default().deform_aabb(&deforms).is_none());
}

fn quad_verts(origins: &[glam::Vec3]) -> Vec<etgold_bsp::BspDrawVert> {
    origins
        .iter()
        .flat_map(|o| {
            [
                [-8.0, 0.0, -8.0],
                [8.0, 0.0, -8.0],
                [8.0, 0.0, 8.0],
                [-8.0, 0.0, 8.0],
            ]
            .map(|c| etgold_bsp::BspDrawVert {
                position: *o + glam::Vec3::from_array(c),
                uv0: glam::Vec2::new(0.3, 0.7),
                uv1: glam::Vec2::ZERO,
                normal: glam::Vec3::NEG_Y,
                color: [255; 4],
            })
        })
        .collect()
}

#[test]
fn multi_quad_autosprite_mesh_faces_capture_every_quad() {
    let origins = [
        glam::Vec3::new(0.0, 0.0, 0.0),
        glam::Vec3::new(64.0, 0.0, 0.0),
        glam::Vec3::new(0.0, 64.0, 32.0),
    ];
    let indexes: Vec<i32> = (0..3)
        .flat_map(|q| [0, 1, 2, 0, 2, 3].map(|i| q * 4 + i))
        .collect();
    let (bsp, face) = mesh_face_map(quad_verts(&origins), indexes.clone());
    let mut sprite = MeshBatchBuilder::for_shader(
        &ShaderDef {
            deform_vertexes: vec![DeformVertexes::AutoSprite],
            ..ShaderLibrary::default_for_texture("textures/test/flare")
        },
        false,
        1.0,
    );
    sprite.append_face(&bsp, 0, &face);
    let capture = sprite.deform.clone().expect("autosprite capture");
    assert_eq!(capture.quads, vec![0, 4, 8]);
    // Every quad is rebuilt as an `RB_AddQuadStamp` stamp with square UVs.
    assert_eq!(sprite.indices.len(), 18);
    assert_eq!(sprite.uv0s[4], AUTOSPRITE_QUAD_UVS[0].to_array());
    assert_eq!(sprite.uv0s[11], AUTOSPRITE_QUAD_UVS[3].to_array());

    // Each quad faces the camera around its own centroid.
    let surface = Q3DeformedSurface::from_capture(vec![DeformVertexes::AutoSprite], capture);
    let view = EtViewAxes {
        forward: glam::Vec3::X,
        left: glam::Vec3::Y,
        up: glam::Vec3::Z,
    };
    let (positions, normals) = surface.evaluate(0.0, Some(view));
    for (q, origin) in origins.iter().enumerate() {
        let quad: Vec<glam::Vec3> = positions[q * 4..q * 4 + 4]
            .iter()
            .map(|p| bevy_to_et_pos(Vec3::from_array(*p)))
            .collect();
        let mid = quad.iter().copied().sum::<glam::Vec3>() * 0.25;
        assert!((mid - *origin).length() < 1e-3, "quad {q} centroid {mid}");
        for corner in &quad {
            assert!(
                (corner.x - origin.x).abs() < 1e-3,
                "quad {q} not camera facing"
            );
        }
    }
    assert_eq!(normals.expect("sprite normals").len(), 12);

    // autosprite2 keeps the face triangles but still captures all quads.
    let mut sprite2 = MeshBatchBuilder::for_shader(
        &ShaderDef {
            deform_vertexes: vec![DeformVertexes::AutoSprite2],
            ..ShaderLibrary::default_for_texture("textures/test/beam")
        },
        false,
        1.0,
    );
    sprite2.append_face(&bsp, 0, &face);
    assert_eq!(sprite2.deform.expect("capture").quads, vec![0, 4, 8]);
    assert_eq!(sprite2.indices.len(), indexes.len());
}

#[test]
fn deform_text_faces_are_not_drawn() {
    let (bsp, face) = mesh_face_map(quad_verts(&[glam::Vec3::ZERO]), vec![0, 1, 2, 0, 2, 3]);
    let mut builder = MeshBatchBuilder::for_shader(
        &ShaderDef {
            deform_vertexes: vec![DeformVertexes::Text(0)],
            ..ShaderLibrary::default_for_texture("textures/test/scoreboard")
        },
        false,
        1.0,
    );
    builder.append_face(&bsp, 0, &face);
    assert!(builder.is_empty());
}

#[test]
fn normal_deform_surfaces_rewrite_normals_every_frame() {
    let surface = Q3DeformedSurface {
        deforms: vec![DeformVertexes::Normal {
            amplitude: 0.4,
            frequency: 3.0,
        }],
        et_positions: vec![glam::Vec3::new(12.5, 3.25, 40.0); 2],
        et_normals: vec![glam::Vec3::Z; 2],
        uvs: vec![glam::Vec2::ZERO; 2],
        quads: Vec::new(),
    };
    let mut builder = MeshBatchBuilder::for_shader(
        &ShaderDef {
            deform_vertexes: surface.deforms.clone(),
            ..ShaderLibrary::default_for_texture("textures/test/rippled")
        },
        false,
        1.0,
    );
    assert!(builder.deform.is_some(), "normal deforms are captured");
    builder.positions.clear();
    let (positions, normals) = surface.evaluate(0.5, None);
    assert_eq!(
        positions[0],
        et_to_bevy_pos(surface.et_positions[0]).to_array()
    );
    let normals = normals.expect("normal deform writes normals");
    let n = Vec3::from_array(normals[0]);
    assert!((n.length() - 1.0).abs() < 1e-4);
    assert!(n.dot(Vec3::Y) < 0.9999, "normal perturbed: {n}");
}

#[test]
fn model_deforms_wave_shared_meshes_and_follow_external_reposing() {
    let wave = etgold_shader::WaveForm {
        func: etgold_shader::WaveFunc::Sin,
        base: 0.0,
        amplitude: 0.0,
        phase: 0.0,
        freq: 0.0,
    };
    // Static `wave` deforms do not animate the mesh: nothing to register.
    assert!(
        Q3DeformedSurface::for_model(&[DeformVertexes::AutoSprite], &[glam::Vec3::ZERO], &[], &[])
            .is_none()
    );
    let deforms = [DeformVertexes::Move {
        offset: glam::Vec3::new(0.0, 0.0, 4.0),
        wave: etgold_shader::WaveForm { base: 1.0, ..wave },
    }];
    let rest = [glam::Vec3::new(1.0, 2.0, 3.0)];
    let surface =
        Q3DeformedSurface::for_model(&deforms, &rest, &[glam::Vec3::Z], &[glam::Vec2::ZERO])
            .expect("move deform animates");

    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<Assets<Mesh>>()
        .init_resource::<crate::render::material::Q3MaterialAnimations>()
        .add_systems(Update, update_q3_deforms_system);
    let mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(
        Mesh::ATTRIBUTE_POSITION,
        vec![et_to_bevy_pos(rest[0]).to_array()],
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0_f32, 1.0, 0.0]]);
    let handle = app.world_mut().resource_mut::<Assets<Mesh>>().add(mesh);
    app.world_mut()
        .resource_mut::<crate::render::material::Q3MaterialAnimations>()
        .register_model_deform(&handle, surface);
    let mesh_entity = app.world_mut().spawn(Mesh3d(handle.clone())).id();
    let position = |app: &App| -> glam::Vec3 {
        match app
            .world()
            .resource::<Assets<Mesh>>()
            .get(&handle)
            .and_then(|m| m.attribute(Mesh::ATTRIBUTE_POSITION))
        {
            Some(VertexAttributeValues::Float32x3(p)) => bevy_to_et_pos(Vec3::from_array(p[0])),
            _ => panic!("positions"),
        }
    };
    // No entity carries `Q3DeformedSurface`: the registry drives the model mesh and tags
    // `HasModelDeform` on the spawned `Mesh3d` entity automatically.
    app.update();
    assert!(app.world().get::<HasModelDeform>(mesh_entity).is_some());
    assert!((position(&app) - glam::Vec3::new(1.0, 2.0, 7.0)).length() < 1e-4);
    app.update();
    assert!((position(&app) - glam::Vec3::new(1.0, 2.0, 7.0)).length() < 1e-4);

    // Another system re-poses the mesh (vertex animation): the deform composes with it.
    if let Some(mut mesh) = app
        .world_mut()
        .resource_mut::<Assets<Mesh>>()
        .get_mut(&handle)
    {
        mesh.insert_attribute(
            Mesh::ATTRIBUTE_POSITION,
            vec![et_to_bevy_pos(glam::Vec3::new(-5.0, 0.0, 0.0)).to_array()],
        );
    }
    app.update();
    assert!((position(&app) - glam::Vec3::new(-5.0, 0.0, 4.0)).length() < 1e-4);

    // Dropping the mesh prunes the registry entry.
    app.world_mut()
        .resource_mut::<Assets<Mesh>>()
        .remove(&handle);
    app.update();
    assert!(
        app.world()
            .resource::<crate::render::material::Q3MaterialAnimations>()
            .model_deforms
            .is_empty()
    );
}

#[test]
fn deform_system_skips_mesh_upload_for_culled_batches() {
    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<Assets<Mesh>>()
        .add_systems(Update, update_q3_deforms_system);
    let rest = [0.0_f32, 0.0, 0.0];
    let mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, vec![rest]);
    let handle = app.world_mut().resource_mut::<Assets<Mesh>>().add(mesh);
    let surface = Q3DeformedSurface {
        deforms: vec![DeformVertexes::Move {
            offset: glam::Vec3::new(0.0, 0.0, 8.0),
            wave: etgold_shader::WaveForm {
                func: etgold_shader::WaveFunc::Sin,
                base: 1.0,
                amplitude: 0.0,
                phase: 0.0,
                freq: 1.0,
            },
        }],
        et_positions: vec![glam::Vec3::ZERO],
        et_normals: vec![glam::Vec3::Z],
        uvs: vec![glam::Vec2::ZERO],
        quads: Vec::new(),
    };
    let entity = app
        .world_mut()
        .spawn((surface, Mesh3d(handle.clone()), ViewVisibility::HIDDEN))
        .id();
    let position = |app: &App| -> [f32; 3] {
        let meshes = app.world().resource::<Assets<Mesh>>();
        match meshes
            .get(&handle)
            .and_then(|m| m.attribute(Mesh::ATTRIBUTE_POSITION))
        {
            Some(VertexAttributeValues::Float32x3(p)) => p[0],
            _ => panic!("positions"),
        }
    };
    let ticks_before = app
        .world()
        .get_resource_change_ticks::<Assets<Mesh>>()
        .expect("ticks")
        .changed;
    app.update();
    // Off-screen (culled) deformed batch: no CPU deform and no `Assets<Mesh>` mutation.
    assert_eq!(position(&app), rest);
    let ticks_after = app
        .world()
        .get_resource_change_ticks::<Assets<Mesh>>()
        .expect("ticks")
        .changed;
    assert_eq!(ticks_before, ticks_after);

    app.world_mut()
        .entity_mut(entity)
        .insert(ViewVisibility::VISIBLE);
    app.update();
    assert_eq!(position(&app), [0.0, 8.0, 0.0]);
}

#[test]
fn static_bsp_and_inline_meshes_use_render_world_while_deforming_retain_main_world() {
    use std::borrow::Cow;
    use std::collections::BTreeSet;

    use etgold_bsp::{BspDrawVert, BspModel, BspShader};

    let mut bsp = two_cluster_map();
    bsp.shaders = vec![
        BspShader {
            name: "textures/test/static_wall".to_owned(),
            surface_flags: 0,
            content_flags: 0,
        },
        BspShader {
            name: "textures/test/wave_banner".to_owned(),
            surface_flags: 0,
            content_flags: 0,
        },
    ];
    let tri = |x_off: f32| {
        [
            glam::Vec3::new(x_off, 0.0, 0.0),
            glam::Vec3::new(x_off + 64.0, 0.0, 0.0),
            glam::Vec3::new(x_off + 64.0, 64.0, 0.0),
        ]
        .into_iter()
        .map(|position| BspDrawVert {
            position,
            uv0: glam::Vec2::ZERO,
            uv1: glam::Vec2::ZERO,
            normal: glam::Vec3::Z,
            color: [255; 4],
        })
    };
    for idx in 0..4 {
        bsp.draw_verts.extend(tri(idx as f32 * 100.0));
        bsp.draw_indexes.extend_from_slice(&[0, 1, 2]);
    }
    let make_face = |shader_num: i32, idx: i32| BspFace {
        shader_num,
        fog_num: -1,
        face_type: FaceType::Planar,
        first_vert: idx * 3,
        num_verts: 3,
        first_index: idx * 3,
        num_indexes: 3,
        lightmap_num: -1,
        lightmap_x: 0,
        lightmap_y: 0,
        lightmap_width: 0,
        lightmap_height: 0,
        lightmap_origin: glam::Vec3::ZERO,
        lightmap_vecs: [glam::Vec3::X, glam::Vec3::Y, glam::Vec3::Z],
        patch_width: 0,
        patch_height: 0,
    };
    bsp.faces = vec![
        make_face(0, 0),
        make_face(1, 1),
        make_face(0, 2),
        make_face(1, 3),
    ];
    bsp.models = vec![
        BspModel {
            mins: glam::Vec3::ZERO,
            maxs: glam::Vec3::splat(256.0),
            first_face: 0,
            num_faces: 2,
            first_brush: 0,
            num_brushes: 0,
        },
        BspModel {
            mins: glam::Vec3::ZERO,
            maxs: glam::Vec3::splat(64.0),
            first_face: 2,
            num_faces: 2,
            first_brush: 0,
            num_brushes: 0,
        },
    ];

    let mut shaders = ShaderLibrary::new();
    shaders.add_script(
        r#"
        textures/test/wave_banner
        {
            deformVertexes wave 64 sin 0 4 0 1
            {
                map textures/test/wave_banner.tga
            }
        }
        "#,
    );
    let shader_defs: Vec<Cow<'_, ShaderDef>> = bsp
        .shaders
        .iter()
        .map(|s| shaders.get_or_default_cow(&s.name))
        .collect();
    let lightmaps = crate::render::lighting::MapLightmaps::default();
    let ctx = BatchContext {
        bsp: &bsp,
        shader_defs: &shader_defs,
        lightmaps: &lightmaps,
        overbright: 1.0,
        patch_subdivisions: DEFAULT_PATCH_SUBDIVISIONS,
        want_tangents: false,
        parallel_workers: 1,
    };
    let face_clusters = vec![BTreeSet::from([0]); 4];

    let world = prepare_world(&ctx, &face_clusters, 1.0, 0);
    let static_world = world
        .batches
        .iter()
        .find(|b| b.shader_idx == 0)
        .expect("static world batch");
    let deform_world = world
        .batches
        .iter()
        .find(|b| b.shader_idx == 1)
        .expect("deforming world batch");
    assert!(static_world.deform.is_none());
    assert_eq!(
        static_world.mesh.asset_usage,
        RenderAssetUsages::RENDER_WORLD
    );
    assert!(deform_world.deform.is_some());
    assert_eq!(
        deform_world.mesh.asset_usage,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD
    );

    let mut material_keys = world.material_keys;
    let inline = prepare_inline_models(&ctx, &mut material_keys);
    let parts = inline
        .iter()
        .find(|(idx, _)| *idx == 1)
        .map(|(_, parts)| parts)
        .expect("inline model *1");
    let static_inline = parts
        .iter()
        .find(|p| !p.shadow_only && p.shader_idx == 0)
        .expect("static inline part");
    let deform_inline = parts
        .iter()
        .find(|p| !p.shadow_only && p.shader_idx == 1)
        .expect("deforming inline part");
    assert!(static_inline.deform.is_none());
    assert_eq!(
        static_inline.mesh.asset_usage,
        RenderAssetUsages::RENDER_WORLD
    );
    assert!(deform_inline.deform.is_some());
    assert_eq!(
        deform_inline.mesh.asset_usage,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD
    );
}
