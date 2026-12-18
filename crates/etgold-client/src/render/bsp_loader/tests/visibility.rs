use super::*;

#[test]
fn resolve_pvs_cluster_freezes_cluster_while_r_lockpvs_is_enabled() {
    use etgold_bsp::{BspHeader, BspLeaf, BspNode, BspPlane, BspVisData, LightGrid, LumpDirEntry};
    let bsp = BspMap {
        header: BspHeader {
            magic: BSP_MAGIC,
            version: BSP_VERSION,
            lumps: [LumpDirEntry {
                offset: 0,
                length: 0,
            }; LUMP_COUNT],
        },
        entities: Vec::new(),
        shaders: Vec::new(),
        planes: vec![BspPlane {
            normal: glam::Vec3::X,
            dist: 0.0,
        }],
        nodes: vec![BspNode {
            plane: 0,
            children: [-1, -2],
            mins: [-128, -128, -128],
            maxs: [128, 128, 128],
        }],
        leaves: vec![
            BspLeaf {
                cluster: 0,
                area: 0,
                mins: [0, -128, -128],
                maxs: [128, 128, 128],
                first_leaf_face: 0,
                num_leaf_faces: 0,
                first_leaf_brush: 0,
                num_leaf_brushes: 0,
            },
            BspLeaf {
                cluster: 1,
                area: 0,
                mins: [-128, -128, -128],
                maxs: [0, 128, 128],
                first_leaf_face: 0,
                num_leaf_faces: 0,
                first_leaf_brush: 0,
                num_leaf_brushes: 0,
            },
        ],
        leaf_faces: Vec::new(),
        leaf_brushes: Vec::new(),
        models: Vec::new(),
        brushes: Vec::new(),
        brush_sides: Vec::new(),
        draw_verts: Vec::new(),
        draw_indexes: Vec::new(),
        fogs: Vec::new(),
        faces: Vec::new(),
        lightmaps: Vec::new(),
        light_grid: LightGrid {
            origin: glam::Vec3::ZERO,
            cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
            bounds: [0, 0, 0],
            cells: Vec::new(),
        },
        vis_data: BspVisData::default(),
    };

    let mut locked = None;
    // Unlocked: +X is cluster 0, -X is cluster 1.
    assert_eq!(
        resolve_pvs_cluster(&bsp, glam::Vec3::new(32.0, 0.0, 0.0), false, &mut locked),
        0
    );
    assert_eq!(locked, None);
    // Lock at cluster 0, then move camera into cluster 1 -> stays frozen at cluster 0.
    assert_eq!(
        resolve_pvs_cluster(&bsp, glam::Vec3::new(32.0, 0.0, 0.0), true, &mut locked),
        0
    );
    assert_eq!(
        resolve_pvs_cluster(&bsp, glam::Vec3::new(-32.0, 0.0, 0.0), true, &mut locked),
        0
    );
    assert_eq!(locked, Some(0));
    // Unlock -> immediately resolves cluster 1 again.
    assert_eq!(
        resolve_pvs_cluster(&bsp, glam::Vec3::new(-32.0, 0.0, 0.0), false, &mut locked),
        1
    );
    assert_eq!(locked, None);
}

#[test]
fn ray_aabb_pre_reject_matches_slab_geometry() {
    let (lo, hi) = (glam::Vec3::splat(-1.0), glam::Vec3::splat(1.0));
    let o = glam::Vec3::new(-10.0, 0.0, 0.0);
    assert!(ray_hits_aabb(o, glam::Vec3::X, lo, hi, 100.0));
    // Too short, behind, or parallel outside the slab.
    assert!(!ray_hits_aabb(o, glam::Vec3::X, lo, hi, 5.0));
    assert!(!ray_hits_aabb(o, glam::Vec3::NEG_X, lo, hi, 100.0));
    assert!(!ray_hits_aabb(
        glam::Vec3::new(-10.0, 5.0, 0.0),
        glam::Vec3::X,
        lo,
        hi,
        100.0
    ));
    // Origin inside the box always passes.
    assert!(ray_hits_aabb(glam::Vec3::ZERO, glam::Vec3::Y, lo, hi, 0.5));
}

#[test]
fn raycast_bsp_shader_returns_hit_face_shader_name_and_distance() {
    use etgold_bsp::{
        BspDrawVert, BspHeader, BspModel, BspShader, BspVisData, LightGrid, LumpDirEntry,
    };
    let bsp = BspMap {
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
            name: "textures/oasis/sand_wall".to_owned(),
            surface_flags: 0,
            content_flags: 1,
        }],
        planes: Vec::new(),
        nodes: Vec::new(),
        leaves: Vec::new(),
        leaf_faces: Vec::new(),
        leaf_brushes: Vec::new(),
        models: vec![BspModel {
            mins: glam::Vec3::splat(-128.0),
            maxs: glam::Vec3::splat(128.0),
            first_face: 0,
            num_faces: 1,
            first_brush: 0,
            num_brushes: 0,
        }],
        brushes: Vec::new(),
        brush_sides: Vec::new(),
        draw_verts: vec![
            BspDrawVert {
                position: glam::Vec3::new(100.0, -32.0, -32.0),
                uv0: glam::Vec2::ZERO,
                uv1: glam::Vec2::ZERO,
                normal: glam::Vec3::NEG_X,
                color: [255; 4],
            },
            BspDrawVert {
                position: glam::Vec3::new(100.0, 32.0, -32.0),
                uv0: glam::Vec2::ZERO,
                uv1: glam::Vec2::ZERO,
                normal: glam::Vec3::NEG_X,
                color: [255; 4],
            },
            BspDrawVert {
                position: glam::Vec3::new(100.0, 0.0, 64.0),
                uv0: glam::Vec2::ZERO,
                uv1: glam::Vec2::ZERO,
                normal: glam::Vec3::NEG_X,
                color: [255; 4],
            },
        ],
        draw_indexes: vec![0, 1, 2],
        fogs: Vec::new(),
        faces: vec![BspFace {
            shader_num: 0,
            fog_num: -1,
            face_type: FaceType::Planar,
            first_vert: 0,
            num_verts: 3,
            first_index: 0,
            num_indexes: 3,
            lightmap_num: 2,
            lightmap_x: 0,
            lightmap_y: 0,
            lightmap_width: 128,
            lightmap_height: 128,
            lightmap_origin: glam::Vec3::ZERO,
            lightmap_vecs: [glam::Vec3::ZERO, glam::Vec3::ZERO, glam::Vec3::NEG_X],
            patch_width: 0,
            patch_height: 0,
        }],
        lightmaps: Vec::new(),
        light_grid: LightGrid {
            origin: glam::Vec3::ZERO,
            cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
            bounds: [0, 0, 0],
            cells: Vec::new(),
        },
        vis_data: BspVisData::default(),
    };

    let hit = raycast_bsp_shader(&bsp, None, glam::Vec3::ZERO, glam::Vec3::X, 1024.0);
    assert_eq!(hit.shader_name.as_deref(), Some("textures/oasis/sand_wall"));
    assert!((hit.distance - 100.0).abs() < 1e-3);
    assert_eq!(hit.face_type, Some("Planar"));
    assert_eq!(hit.lightmap_num, Some(2));

    let miss = raycast_bsp_shader(&bsp, None, glam::Vec3::ZERO, glam::Vec3::NEG_X, 1024.0);
    assert!(miss.shader_name.is_none());
}

#[test]
fn pvs_system_culls_per_view_without_minus_one_poisoning() {
    let mut app = App::new();
    app.init_resource::<LoadedMapAssets>()
        .init_resource::<RenderSettings>()
        .init_resource::<SkyRenderState>()
        .add_systems(Update, pvs_visibility_system);
    {
        let mut loaded = app.world_mut().resource_mut::<LoadedMapAssets>();
        loaded.bsp = Some(Arc::new(two_cluster_map()));
        // Sky only in cluster 1, which cluster 0 cannot see.
        loaded.sky_clusters = vec![1];
    }
    // Main camera inside cluster 0 (ET +X).
    app.world_mut().spawn((
        Camera3d::default(),
        GlobalTransform::from_translation(et_to_bevy_pos(glam::Vec3::new(32.0, 0.0, 0.0))),
    ));
    let spawn = |app: &mut App, clusters: Vec<i32>, layers_only: bool| -> Entity {
        let mut e = app.world_mut().spawn((
            PvsCluster::from_clusters(clusters),
            Visibility::Inherited,
            all_scene_layers(),
        ));
        if layers_only {
            e.insert(PvsCullByLayers);
        }
        e.id()
    };
    let far = spawn(&mut app, vec![1], false);
    let near = spawn(&mut app, vec![0], false);
    // Unclustered batch (kept apart from clustered ones): visible from everywhere.
    let unclustered = spawn(&mut app, Vec::new(), false);
    let far_light = spawn(&mut app, vec![1], true);
    // Merged sun shadow casters (#213) are never camera-PVS-culled so exterior bunker roofs
    // and walls outside the viewer's PVS still block directional sunlight.
    let sun_caster = |app: &mut App, clusters: Vec<i32>| -> Entity {
        app.world_mut()
            .spawn((
                PvsCluster::from_clusters(clusters),
                Visibility::Inherited,
                sun_shadow_caster_layers(true),
                SunShadowCasterBatch,
            ))
            .id()
    };
    let near_caster = sun_caster(&mut app, vec![0]);
    let far_caster = sun_caster(&mut app, vec![1]);
    app.update();

    let vis = |app: &App, e: Entity| *app.world().get::<Visibility>(e).expect("vis");
    let layers = |app: &App, e: Entity| app.world().get::<RenderLayers>(e).expect("l").clone();
    assert_eq!(vis(&app, far), Visibility::Hidden);
    assert_eq!(vis(&app, near), Visibility::Inherited);
    assert_eq!(vis(&app, unclustered), Visibility::Inherited);
    assert_eq!(layers(&app, near), RenderLayers::layer(0));
    // Layer-culled entities keep their externally owned `Visibility`.
    assert_eq!(vis(&app, far_light), Visibility::Inherited);
    assert_eq!(layers(&app, far_light), RenderLayers::none());
    assert!(app.world().resource::<SkyRenderState>().sky_pvs_culled);
    assert_eq!(
        layers(&app, near_caster),
        RenderLayers::layer(SUN_SHADOW_CASTER_LAYER)
    );
    assert_eq!(
        layers(&app, far_caster),
        RenderLayers::layer(SUN_SHADOW_CASTER_LAYER)
    );
    assert_eq!(vis(&app, far_caster), Visibility::Inherited);

    // A multiview PIP camera in cluster 1 sees `far` through its own layer only; the main
    // view keeps culling it.
    app.world_mut().spawn((
        crate::render::multiview::MultiviewCamera { pid: 3 },
        GlobalTransform::from_translation(et_to_bevy_pos(glam::Vec3::new(-32.0, 0.0, 0.0))),
    ));
    app.update();
    assert_eq!(vis(&app, far), Visibility::Inherited);
    assert_eq!(
        layers(&app, far),
        RenderLayers::layer(MULTIVIEW_SCENE_LAYER)
    );
    assert_eq!(
        layers(&app, near),
        RenderLayers::from_layers(&[0, MULTIVIEW_SCENE_LAYER])
    );
    assert_eq!(
        layers(&app, far_light),
        RenderLayers::layer(MULTIVIEW_SCENE_LAYER)
    );
    // Sun casters remain active on the caster layer regardless of camera PVS.
    assert_eq!(
        layers(&app, far_caster),
        RenderLayers::layer(SUN_SHADOW_CASTER_LAYER)
    );
    assert_eq!(vis(&app, far_caster), Visibility::Inherited);
    assert_eq!(
        layers(&app, near_caster),
        RenderLayers::layer(SUN_SHADOW_CASTER_LAYER)
    );

    // In-place cluster edits (pooled decals) are re-checked without a view change.
    app.world_mut()
        .get_mut::<PvsCluster>(near)
        .expect("pvs")
        .clusters = vec![1];
    app.update();
    assert_eq!(
        layers(&app, near),
        RenderLayers::layer(MULTIVIEW_SCENE_LAYER)
    );

    // Shadow-casting entities carrying `SUN_SHADOW_CASTER_LAYER` (e.g. budgeted map
    // PointLights) keep layer 27 while any scene view sees them (#369).
    let shadowed_light = app
        .world_mut()
        .spawn((
            PvsCluster::single(0),
            Visibility::Inherited,
            RenderLayers::from_layers(&[0, SUN_SHADOW_CASTER_LAYER]),
            PvsCullByLayers,
        ))
        .id();
    app.update();
    assert_eq!(
        layers(&app, shadowed_light),
        RenderLayers::from_layers(&[0, MULTIVIEW_SCENE_LAYER, SUN_SHADOW_CASTER_LAYER])
    );
}

#[test]
fn opaque_world_batches_cast_sun_shadows_through_merged_depth_only_casters() {
    use bevy::asset::AssetPlugin;
    let shader_script = b"textures/test/fence\n{\n\t{\n\t\tmap textures/test/fence.png\n\t\talphaFunc GE128\n\t\tdepthWrite\n\t}\n\t{\n\t\tmap $lightmap\n\t\tblendFunc filter\n\t\tdepthFunc equal\n\t}\n}\n"
        .to_vec();
    let vfs = temp_vfs(
        "sun_casters",
        &[
            (
                "maps/solid.bsp",
                synthetic_bsp_bytes("textures/test/solid", true),
            ),
            (
                "maps/fence.bsp",
                synthetic_bsp_bytes("textures/test/fence", true),
            ),
            ("scripts/test.shader", shader_script),
            ("textures/test/solid.png", png_bytes([200, 30, 30, 255])),
            ("textures/test/fence.png", png_bytes([30, 200, 30, 128])),
        ],
    );
    let shaders = Arc::new(ShaderLibrary::load_from_vfs(&vfs));
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default()))
        .init_asset::<Image>()
        .init_asset::<Mesh>()
        .init_asset::<Q3EnhancedMaterial>()
        .init_asset::<StandardMaterial>()
        .init_asset::<crate::render::light_beams::LightBeamMaterial>()
        .add_message::<LoadMapRequest>()
        .insert_resource(MapVfsResource {
            vfs: Arc::clone(&vfs),
            shaders,
        })
        .init_resource::<RenderSettings>()
        .init_resource::<RenderCvarState>()
        .init_resource::<Q3MaterialAnimations>()
        .init_resource::<TextureCache>()
        .init_resource::<LoadedMapAssets>()
        .init_resource::<GlobalAmbientLight>()
        .init_resource::<DirectionalLightShadowMap>()
        .init_resource::<ShaderRemapState>()
        .init_resource::<MapLoadState>()
        .add_systems(Update, handle_load_map_requests_system);
    app.update();
    let load = |app: &mut App, map: &str| {
        app.world_mut().write_message(LoadMapRequest::new(map));
        for _ in 0..1000 {
            app.update();
            if app
                .world()
                .resource::<LoadedMapAssets>()
                .map_name
                .as_deref()
                == Some(map)
            {
                // Spawn commands of the commit frame are applied by now.
                app.update();
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        panic!("background load of {map} never completed");
    };

    // Opaque: the per-material batches skip the CSM passes; one position-only caster per
    // cell, on the sun-only layer, with a plain (material-less depth) StandardMaterial.
    load(&mut app, "solid");
    let world = app.world_mut();
    let batches: Vec<bool> = world
        .query_filtered::<Has<NotShadowCaster>, With<MeshMaterial3d<Q3EnhancedMaterial>>>()
        .iter(world)
        .collect();
    assert!(!batches.is_empty());
    assert!(
        batches.iter().all(|&skip| skip),
        "world batches leave CSM to the caster"
    );
    let casters: Vec<(
        RenderLayers,
        Handle<Mesh>,
        Handle<StandardMaterial>,
        bool,
        bool,
    )> = world
        .query_filtered::<(
            &RenderLayers,
            &Mesh3d,
            &MeshMaterial3d<StandardMaterial>,
            Has<NotShadowCaster>,
            Has<PvsCluster>,
        ), With<SunShadowCasterBatch>>()
        .iter(world)
        .map(|(l, m, mat, n, pvs)| (l.clone(), m.0.clone(), mat.0.clone(), n, pvs))
        .collect();
    assert_eq!(casters.len(), 1, "the synthetic map is one spatial cell");
    let (layers, mesh, material, not_caster, has_pvs) = &casters[0];
    assert!(!not_caster);
    assert!(!has_pvs, "sun shadow casters must not be camera-PVS-culled");
    assert_eq!(*layers, RenderLayers::layer(SUN_SHADOW_CASTER_LAYER));
    assert!(
        !layers.intersects(&all_scene_layers()),
        "no camera draws the caster"
    );
    assert!(crate::render::lighting::sun_render_layers().intersects(layers));
    let mesh = world
        .resource::<Assets<Mesh>>()
        .get(mesh)
        .expect("caster mesh");
    assert!(mesh.attribute(Mesh::ATTRIBUTE_POSITION).is_some());
    assert!(mesh.attribute(Mesh::ATTRIBUTE_NORMAL).is_none());
    assert!(mesh.attribute(Mesh::ATTRIBUTE_UV_0).is_none());
    assert!(mesh.indices().is_some_and(|i| i.len() >= 3));
    let material = world
        .resource::<Assets<StandardMaterial>>()
        .get(material)
        .expect("caster material");
    assert_eq!(material.alpha_mode, AlphaMode::Opaque);
    assert!(
        material.cull_mode.is_none() && material.double_sided,
        "sun shadow casters render two-sided so interior ceilings block sunlight"
    );
    assert!(material.base_color_texture.is_none());

    // Alpha-tested: keeps casting cut-out shadows with its own material, no merged caster.
    load(&mut app, "fence");
    let world = app.world_mut();
    let batches: Vec<bool> = world
        .query_filtered::<Has<NotShadowCaster>, With<MeshMaterial3d<Q3EnhancedMaterial>>>()
        .iter(world)
        .collect();
    assert!(!batches.is_empty());
    assert!(
        batches.iter().all(|&skip| !skip),
        "alpha-tested batches cast themselves"
    );
    assert_eq!(
        world
            .query_filtered::<(), With<SunShadowCasterBatch>>()
            .iter(world)
            .count(),
        0
    );
}

#[test]
fn shadow_caster_shares_seam_vertices_without_changing_winding() {
    let mut caster = ShadowCasterBuilder::default();
    for (positions, indices) in [
        (
            vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            vec![0, 1, 2],
        ),
        (
            vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]],
            vec![2, 1, 0],
        ),
    ] {
        caster.append_batch(&MeshBatchBuilder {
            positions,
            indices,
            ..Default::default()
        });
    }
    let mesh = caster.build_mesh();
    assert_eq!(mesh.count_vertices(), 4);
    let indices: Vec<_> = mesh.indices().expect("indices").iter().collect();
    assert_eq!(indices, [0, 1, 2, 3, 1, 0]);
}

#[test]
fn shadow_caster_builder_rebases_indices() {
    let a = MeshBatchBuilder {
        positions: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        indices: vec![0, 1, 2],
        ..Default::default()
    };
    let b = MeshBatchBuilder {
        positions: vec![[0.0, 0.0, 5.0], [1.0, 0.0, 5.0], [0.0, 1.0, 5.0]],
        indices: vec![2, 1, 0],
        ..Default::default()
    };
    let mut caster = ShadowCasterBuilder::default();
    caster.append_batch(&a);
    caster.append_batch(&b);
    let mesh = caster.build_mesh();
    assert_eq!(mesh.count_vertices(), 6);
    let indices: Vec<usize> = mesh.indices().expect("indices").iter().collect();
    assert_eq!(indices, vec![0, 1, 2, 5, 4, 3]);
    assert!(matches!(mesh.indices(), Some(Indices::U16(_))));
    assert_eq!(mesh.asset_usage, RenderAssetUsages::RENDER_WORLD);
}
