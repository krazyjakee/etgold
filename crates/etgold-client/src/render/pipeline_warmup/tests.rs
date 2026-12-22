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
    let proxy = app
        .world_mut()
        .spawn((PipelineWarmupProxy, Visibility::Hidden))
        .id();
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
        st.deferred_map_proxies.push(proxy);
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

    // The first active view queues visible materials before exposing deferred proxies.
    assert_eq!(
        app.world().get::<Visibility>(proxy),
        Some(&Visibility::Hidden)
    );
    app.world_mut().get_mut::<Camera>(cam).unwrap().is_active = true;
    ready.frames_rendered.store(12, Ordering::Relaxed);
    app.update();
    assert_eq!(
        app.world().get::<Visibility>(proxy),
        Some(&Visibility::Inherited)
    );

    // Wait for extraction of the deferred proxies before retiring them.
    ready.frames_rendered.store(14, Ordering::Relaxed);
    app.update();
    assert!(app.world().get_entity(proxy).is_err());
    assert!(
        !app.world()
            .resource::<PipelineWarmupState>()
            .map_proxies_active
    );
}

#[test]
fn first_launch_wizard_defers_startup_warmup_and_main_menu_staggers_batches() {
    use crate::render::presets::{RenderSettings, VisualPreset};
    use crate::render::sky::SkyMaterial;
    use crate::ui::state::UiScreen;

    let mut app = App::new();
    app.add_plugins(bevy::state::app::StatesPlugin)
        .init_state::<UiScreen>()
        .init_resource::<LoadedMapAssets>()
        .init_resource::<MapLoadState>()
        .init_resource::<RenderSettings>()
        .init_resource::<RenderPipelinesReady>()
        .init_resource::<PipelineWarmupState>()
        .init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<Image>>()
        .init_resource::<Assets<Q3EnhancedMaterial>>()
        .init_resource::<Assets<StandardMaterial>>()
        .init_resource::<Assets<SkyMaterial>>()
        .add_systems(Update, prepare_canonical_pipeline_warmup_system)
        .add_systems(PostUpdate, spawn_map_pipeline_warmup_system);

    app.world_mut().spawn((
        Camera3d::default(),
        Camera {
            is_active: true,
            ..default()
        },
    ));

    let ready = app.world().resource::<RenderPipelinesReady>().clone();
    let count_proxies = |app: &mut App| {
        app.world_mut()
            .query_filtered::<Entity, With<PipelineWarmupProxy>>()
            .iter(app.world())
            .count()
    };

    // Enter FirstLaunchWizard with rendered frames already advancing: startup warmup must stay
    // completely idle so cold shader compilation cannot freeze onboarding.
    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::FirstLaunchWizard);
    ready.frames_rendered.store(2, Ordering::Relaxed);
    app.update();
    ready.frames_rendered.store(5, Ordering::Relaxed);
    app.update();
    assert_eq!(count_proxies(&mut app), 0);
    assert!(
        !app.world()
            .resource::<PipelineWarmupState>()
            .is_startup_warming()
    );

    // Leave the wizard for MainMenu: first pass queues items and spawns only a single staggered
    // batch (never dumping the entire canonical set onto Metal in one frame).
    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::MainMenu);
    ready.frames_rendered.store(6, Ordering::Relaxed);
    app.update();
    // If IBL placeholder wait engaged, advance 1 render frame so the first staggered batch spawns.
    if app
        .world()
        .resource::<PipelineWarmupState>()
        .startup_waiting_ibl
    {
        ready.frames_rendered.store(7, Ordering::Relaxed);
        app.update();
    }
    let initial_remaining = app
        .world()
        .resource::<PipelineWarmupState>()
        .startup_queue
        .len();
    assert!(
        initial_remaining > 0,
        "staggered startup warmup must leave remaining items queued across frames"
    );
    assert!(app.world().resource::<PipelineWarmupState>().startup_active);
    assert_eq!(
        count_proxies(&mut app),
        state::STARTUP_WARMUP_ITEMS_PER_BATCH
    );

    // While pipelines are still compiling (`waiting > 0`), even after cooldown frames pass, the
    // queue must not advance.
    ready.waiting.store(1, Ordering::Relaxed);
    ready.frames_rendered.store(10, Ordering::Relaxed);
    app.update();
    assert_eq!(
        app.world()
            .resource::<PipelineWarmupState>()
            .startup_queue
            .len(),
        initial_remaining
    );

    // Once pipelines report idle and cooldown frames elapse, the next batch spawns and replaces
    // the previous batch's proxy cleanly.
    ready.waiting.store(0, Ordering::Relaxed);
    ready.frames_rendered.store(11, Ordering::Relaxed);
    app.update();
    assert_eq!(
        app.world()
            .resource::<PipelineWarmupState>()
            .startup_queue
            .len(),
        initial_remaining.saturating_sub(state::STARTUP_WARMUP_ITEMS_PER_BATCH)
    );
    assert_eq!(
        count_proxies(&mut app),
        state::STARTUP_WARMUP_ITEMS_PER_BATCH
    );

    // Drain the rest of the staggered queue and verify startup warmup retires cleanly.
    let mut frame = 11u64;
    for _ in 0..64 {
        frame += state::STARTUP_WARMUP_COOLDOWN_RENDER_FRAMES;
        ready.frames_rendered.store(frame, Ordering::Relaxed);
        app.update();
        if !app.world().resource::<PipelineWarmupState>().startup_active {
            break;
        }
    }
    let st = app.world().resource::<PipelineWarmupState>();
    assert!(!st.startup_active);
    assert!(st.startup_queue.is_empty());
    assert_eq!(st.startup_done_preset, Some(VisualPreset::EtGold));
    assert_eq!(count_proxies(&mut app), 0);
}

#[test]
fn deferred_map_proxies_release_curtain_after_visible_settle_and_trickle_one_by_one() {
    use crate::ui::connection::MapRevealCurtain;
    use crate::ui::state::UiScreen;

    let mut app = App::new();
    app.add_plugins(bevy::state::app::StatesPlugin)
        .init_state::<UiScreen>()
        .init_resource::<MapRevealCurtain>()
        .init_resource::<LoadedMapAssets>()
        .init_resource::<MapLoadState>()
        .init_resource::<RenderPipelinesReady>()
        .init_resource::<PipelineWarmupState>()
        .init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<Q3EnhancedMaterial>>()
        .add_systems(Update, spawn_map_pipeline_warmup_system);

    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::InGame);
    app.world_mut().spawn((
        Camera3d::default(),
        Camera {
            is_active: true,
            ..default()
        },
    ));
    let p1 = app
        .world_mut()
        .spawn((PipelineWarmupProxy, Visibility::Hidden))
        .id();
    let p2 = app
        .world_mut()
        .spawn((PipelineWarmupProxy, Visibility::Hidden))
        .id();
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
        st.deferred_map_proxies.extend([p1, p2]);
        st.map_proxies_active = true;
        st.last_counted_render_frame = 0;
    }
    app.world_mut()
        .resource_mut::<MapRevealCurtain>()
        .begin(1.0, 0);

    let ready = app.world().resource::<RenderPipelinesReady>().clone();
    // While visible scene pipelines are still compiling, warmup remains pending.
    ready.waiting.store(2, Ordering::Relaxed);
    ready.frames_rendered.store(2, Ordering::Relaxed);
    app.update();
    assert!(
        app.world()
            .resource::<PipelineWarmupState>()
            .is_map_warmup_pending(Some(ptr))
    );
    assert_eq!(app.world().get::<Visibility>(p1), Some(&Visibility::Hidden));
    assert_eq!(app.world().get::<Visibility>(p2), Some(&Visibility::Hidden));

    // Once visible scene pipelines settle, the curtain is released immediately while deferred
    // proxies stay hidden until the curtain actually lifts.
    ready.waiting.store(0, Ordering::Relaxed);
    ready.frames_rendered.store(4, Ordering::Relaxed);
    app.update();
    assert!(
        !app.world()
            .resource::<PipelineWarmupState>()
            .is_map_warmup_pending(Some(ptr))
    );
    assert_eq!(app.world().get::<Visibility>(p1), Some(&Visibility::Hidden));
    assert_eq!(app.world().get::<Visibility>(p2), Some(&Visibility::Hidden));

    // Once the curtain drops, deferred proxies trickle out one at a time and despawn cleanly.
    app.world_mut().resource_mut::<MapRevealCurtain>().cancel();
    ready.frames_rendered.store(6, Ordering::Relaxed);
    app.update();
    assert_eq!(app.world().get::<Visibility>(p1), Some(&Visibility::Hidden));
    assert_eq!(
        app.world().get::<Visibility>(p2),
        Some(&Visibility::Inherited)
    );

    ready.frames_rendered.store(8, Ordering::Relaxed);
    app.update();
    assert!(app.world().get_entity(p2).is_err());
    assert_eq!(
        app.world().get::<Visibility>(p1),
        Some(&Visibility::Inherited)
    );

    ready.frames_rendered.store(10, Ordering::Relaxed);
    app.update();
    assert!(app.world().get_entity(p1).is_err());
    assert!(
        !app.world()
            .resource::<PipelineWarmupState>()
            .map_proxies_active
    );
}
