use std::sync::Arc;
use std::sync::atomic::Ordering;

use bevy::light::EnvironmentMapLight;
use bevy::pbr::DistanceFog;
use bevy::render::render_resource::{TextureFormat, TextureViewDimension};

use super::*;
use crate::render::bsp_loader::{LoadedMapAssets, MapLoadState};
use crate::render::material::Q3EnhancedMaterial;
use crate::render::visual_lab::IBL_CUBEMAP_FACE_SIZE;

#[test]
fn headless_pipelines_ready_defaults_to_ready() {
    let ready = RenderPipelinesReady::default();
    assert!(ready.is_ready());
    assert_eq!(ready.frames_rendered(), 0);
}

#[test]
fn preallocated_ibl_targets_match_generator_cubemap_descriptors() {
    let mut images = Assets::<Image>::default();
    let mut state = PipelineWarmupState::default();
    let (diffuse_h, specular_h) = state.ensure_ibl_targets(&mut images);
    let diffuse = images.get(&diffuse_h).expect("diffuse cubemap");
    let specular = images.get(&specular_h).expect("specular cubemap");

    assert_eq!(diffuse.texture_descriptor.size.width, 32);
    assert_eq!(diffuse.texture_descriptor.size.height, 32);
    assert_eq!(diffuse.texture_descriptor.size.depth_or_array_layers, 6);
    assert_eq!(
        diffuse.texture_descriptor.format,
        TextureFormat::Rgba16Float
    );
    assert_eq!(
        diffuse
            .texture_view_descriptor
            .as_ref()
            .and_then(|v| v.dimension),
        Some(TextureViewDimension::Cube)
    );

    let expected_size = IBL_CUBEMAP_FACE_SIZE;
    assert_eq!(specular.texture_descriptor.size.width, expected_size);
    assert_eq!(specular.texture_descriptor.size.depth_or_array_layers, 6);
    let expected_mips = 32 - expected_size.leading_zeros();
    assert_eq!(specular.texture_descriptor.mip_level_count, expected_mips);
    assert!(specular.data.is_none());
    assert_eq!(
        specular
            .texture_view_descriptor
            .as_ref()
            .and_then(|v| v.mip_level_count),
        Some(expected_mips)
    );
}

#[test]
fn degenerate_meshes_are_cached_per_attribute_mask() {
    let mut meshes = Assets::<Mesh>::default();
    let mut state = PipelineWarmupState::default();
    let a = state.degenerate_mesh(&mut meshes, true, true, true, false);
    let b = state.degenerate_mesh(&mut meshes, true, true, true, false);
    let c = state.degenerate_mesh(&mut meshes, false, true, false, false);
    assert_eq!(a, b);
    assert_ne!(a, c);
    let mesh_a = meshes.get(&a).expect("mesh a");
    assert!(mesh_a.attribute(Mesh::ATTRIBUTE_UV_1).is_some());
    assert!(mesh_a.attribute(Mesh::ATTRIBUTE_COLOR).is_some());
    assert!(mesh_a.attribute(Mesh::ATTRIBUTE_TANGENT).is_some());
    let mesh_c = meshes.get(&c).expect("mesh c");
    assert!(mesh_c.attribute(Mesh::ATTRIBUTE_UV_1).is_none());
    assert!(mesh_c.attribute(Mesh::ATTRIBUTE_COLOR).is_some());
    assert!(mesh_c.attribute(Mesh::ATTRIBUTE_TANGENT).is_none());
}

#[test]
fn abort_cleans_up_placeholder_ibl_and_inactive_camera_does_not_finish_warmup() {
    let mut app = App::new();
    app.init_resource::<LoadedMapAssets>()
        .init_resource::<MapLoadState>()
        .init_resource::<RenderPipelinesReady>()
        .init_resource::<PipelineWarmupState>()
        .init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<Q3EnhancedMaterial>>()
        .add_systems(Update, spawn_map_pipeline_warmup_system);

    // Abort path removes placeholder markers and placeholder IBL while keeping invariant
    // `DistanceFog` so `MeshPipelineKey::DISTANCE_FOG` never flips.
    let cam = app
        .world_mut()
        .spawn((
            Camera3d::default(),
            Camera {
                is_active: false,
                ..default()
            },
            WarmupPlaceholderFog,
            DistanceFog::default(),
            WarmupPlaceholderIbl,
            EnvironmentMapLight::default(),
        ))
        .id();
    app.update();
    assert!(app.world().get::<WarmupPlaceholderFog>(cam).is_none());
    assert!(app.world().get::<DistanceFog>(cam).is_some());
    assert!(app.world().get::<WarmupPlaceholderIbl>(cam).is_none());
    assert!(app.world().get::<EnvironmentMapLight>(cam).is_none());

    // With an active Phase-2 proxy and an inactive Camera3d, render frames advancing must not
    // despawn warmup proxies until a primary Camera3d is actually active.
    let proxy = app.world_mut().spawn(PipelineWarmupProxy).id();
    let bsp = Arc::new(etgold_bsp::BspMap {
        header: etgold_bsp::BspHeader {
            magic: etgold_bsp::BSP_MAGIC,
            version: etgold_bsp::BSP_VERSION,
            lumps: [etgold_bsp::LumpDirEntry {
                offset: 0,
                length: 0,
            }; etgold_bsp::LUMP_COUNT],
        },
        entities: Vec::new(),
        shaders: Vec::new(),
        planes: Vec::new(),
        nodes: Vec::new(),
        leaves: Vec::new(),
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
        light_grid: etgold_bsp::LightGrid {
            origin: glam::Vec3::ZERO,
            cell_size: glam::Vec3::splat(64.0),
            bounds: [0, 0, 0],
            cells: Vec::new(),
        },
        vis_data: etgold_bsp::BspVisData::default(),
    });
    let ptr = Arc::as_ptr(&bsp) as usize;
    app.world_mut().resource_mut::<LoadedMapAssets>().bsp = Some(bsp);
    {
        let mut st = app.world_mut().resource_mut::<PipelineWarmupState>();
        st.last_bsp_ptr = Some(ptr);
        st.map_proxies_active = true;
        st.active_3d_frames = 0;
        st.last_counted_render_frame = 0;
    }
    let ready = app.world().resource::<RenderPipelinesReady>().clone();
    ready.frames_rendered.store(10, Ordering::Relaxed);
    app.update();
    assert!(app.world().get_entity(proxy).is_ok());
    assert!(
        app.world()
            .resource::<PipelineWarmupState>()
            .map_proxies_active
    );

    // Activating the primary Camera3d lets active_3d_frames count and finish warmup cleanly.
    app.world_mut().get_mut::<Camera>(cam).unwrap().is_active = true;
    ready.frames_rendered.store(12, Ordering::Relaxed);
    app.update();
    assert!(app.world().get_entity(proxy).is_err());
    assert!(
        !app.world()
            .resource::<PipelineWarmupState>()
            .map_proxies_active
    );
}
