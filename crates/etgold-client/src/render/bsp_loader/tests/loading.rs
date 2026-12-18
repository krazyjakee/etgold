use super::*;

#[test]
fn vid_restart_reloads_latched_cvars_and_requests_active_map_reload() {
    #[derive(Resource, Default)]
    struct CapturedLoads(Vec<String>);

    fn collect_loads(mut reader: MessageReader<LoadMapRequest>, mut out: ResMut<CapturedLoads>) {
        for req in reader.read() {
            out.0.push(req.map_name.clone());
        }
    }

    let mut app = App::new();
    let mut store = CvarStore::default();
    crate::render::image_quality::register_render_cvars(&mut store.0);
    crate::ui::video::register_video_cvars(&mut store.0);
    store.0.set("r_picmip", "2").unwrap();
    store.0.set("r_mapOverBrightBits", "3").unwrap();
    store.0.set("r_overBrightBits", "1").unwrap();
    store.0.set("r_textureAnisotropy", "16").unwrap();

    app.insert_resource(store)
        .init_resource::<RenderCvarState>()
        .init_resource::<RenderSettings>()
        .init_resource::<TextureCache>()
        .init_resource::<Assets<Image>>()
        .init_resource::<LoadedMapAssets>()
        .init_resource::<CapturedLoads>()
        .add_message::<VidRestartEvent>()
        .add_message::<LoadMapRequest>()
        .add_systems(Update, (handle_vid_restart_system, collect_loads).chain());

    // Without a loaded map, vid_restart still applies latched cvars and emits no map reload.
    // `vid_restart` applies the latched values before the renderer restarts.
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .apply_latched();
    app.world_mut().write_message(VidRestartEvent);
    app.update();

    assert_eq!(app.world().resource::<RenderCvarState>().texture.picmip, 2);
    assert_eq!(
        app.world().resource::<RenderCvarState>().texture.anisotropy,
        16
    );
    assert_eq!(app.world().resource::<TextureCache>().quality().picmip, 2);
    assert_eq!(
        app.world().resource::<TextureCache>().quality().anisotropy,
        16
    );
    // 3 - 1 = 2 bits -> DEFAULT_LIGHTMAP_OVERBRIGHT (4.0).
    assert!(
        (app.world().resource::<RenderSettings>().lightmap_overbright
            - crate::render::lighting::DEFAULT_LIGHTMAP_OVERBRIGHT)
            .abs()
            < 1e-4
    );
    assert!(app.world().resource::<CapturedLoads>().0.is_empty());

    // With an active map loaded, vid_restart updates overbright and triggers LoadMapRequest.
    app.world_mut().resource_mut::<LoadedMapAssets>().map_name = Some("goldrush".to_owned());
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set("r_overBrightBits", "0")
        .unwrap();
    // `vid_restart` applies the latched values before the renderer restarts.
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .apply_latched();
    app.world_mut().write_message(VidRestartEvent);
    app.update();

    // 3 - 0 = 3 bits -> 2 * DEFAULT_LIGHTMAP_OVERBRIGHT (8.0).
    assert!(
        (app.world().resource::<RenderSettings>().lightmap_overbright
            - 2.0 * crate::render::lighting::DEFAULT_LIGHTMAP_OVERBRIGHT)
            .abs()
            < 1e-4
    );
    assert_eq!(
        app.world().resource::<CapturedLoads>().0,
        vec!["goldrush".to_owned()]
    );
}

#[test]
fn staged_images_upload_under_their_reserved_handles() {
    let mut images = Assets::<Image>::default();
    let mut staged = StagedImages::new(&images);
    let handle = staged.add_image(create_missing_texture_image());
    assert_eq!(staged.len(), 1);
    assert!(images.get(&handle).is_none());
    staged.commit(&mut images);
    assert!(images.get(&handle).is_some());
}

#[test]
fn background_map_load_publishes_map_and_evicts_previous_map_textures() {
    use bevy::asset::AssetPlugin;
    let vfs = temp_vfs(
        "async",
        &[
            (
                "maps/one.bsp",
                synthetic_bsp_bytes("textures/test/one", true),
            ),
            (
                "maps/two.bsp",
                synthetic_bsp_bytes("textures/test/two", true),
            ),
            ("textures/test/one.png", png_bytes([200, 30, 30, 255])),
            ("textures/test/two.png", png_bytes([30, 200, 30, 255])),
        ],
    );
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
            shaders: Arc::new(ShaderLibrary::default()),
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
        .add_systems(
            Update,
            (
                handle_load_map_requests_system,
                evict_stale_map_textures_system,
            )
                .chain(),
        );
    app.update();

    let wait_for = |app: &mut App, map: &str| {
        for _ in 0..1000 {
            app.update();
            if app
                .world()
                .resource::<LoadedMapAssets>()
                .map_name
                .as_deref()
                == Some(map)
            {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        panic!("background load of {map} never completed");
    };
    let flags = TextureLoadFlags::default();
    let cached = |app: &App, path: &str| {
        app.world()
            .resource::<TextureCache>()
            .cached_diffuse_dims(path, false, flags)
            .is_some()
    };

    let requested = app.world().read_change_tick();
    app.world_mut().write_message(LoadMapRequest::new("one"));
    wait_for(&mut app, "one");
    {
        let world = app.world();
        let loaded = world.resource_ref::<LoadedMapAssets>();
        // `finish_loading_system`'s contract: changed after the request tick.
        assert!(
            loaded
                .last_changed()
                .is_newer_than(requested, world.read_change_tick())
        );
        assert!(loaded.bsp.is_some());
        assert!(loaded.clip.is_some(), "clip map built off the main thread");
        assert!(!loaded.lightmaps.is_empty());
        assert!(!world.resource::<MapLoadState>().is_loading());
    }
    assert!(cached(&app, "textures/test/one"));
    let batches = app
        .world_mut()
        .query_filtered::<&Mesh3d, With<MapEntity>>()
        .iter(app.world())
        .count();
    assert!(batches > 0, "world batches spawned");

    app.world_mut().write_message(LoadMapRequest::new("two"));
    wait_for(&mut app, "two");
    for _ in 0..12 {
        app.update();
    }
    assert!(cached(&app, "textures/test/two"));
    assert!(
        !cached(&app, "textures/test/one"),
        "the previous map's textures are evicted once its materials are dropped"
    );

    // A missing map never replaces the loaded one.
    app.world_mut().write_message(LoadMapRequest::new("absent"));
    for _ in 0..20 {
        app.update();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(
        app.world()
            .resource::<LoadedMapAssets>()
            .map_name
            .as_deref(),
        Some("two")
    );
}

#[test]
fn commit_staged_images_budget_spreads_uploads_across_frames() {
    use bevy::render::render_resource::{Extent3d, TextureDimension};

    let mut images = Assets::<Image>::default();
    let mut staged = StagedImages::new(&images);
    let make_4k_image = || {
        Image::new_fill(
            Extent3d {
                width: 32,
                height: 32,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            &[128, 64, 32, 255],
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::RENDER_WORLD,
        )
    };
    let handles: Vec<Handle<Image>> = (0..5).map(|_| staged.add_image(make_4k_image())).collect();
    assert_eq!(staged_images_total_bytes(&staged), 5 * 4096);

    // 7 KiB/frame budget commits 2 + 2 + 1 images across 3 frames instead of all 5 at once.
    let mut frames = 0usize;
    let mut per_frame_counts = Vec::new();
    while !staged.is_empty() {
        let (count, _) = commit_staged_images_budget(&mut staged, &mut images, 7 * 1024);
        per_frame_counts.push(count);
        frames += 1;
    }
    assert_eq!(frames, 3);
    assert_eq!(per_frame_counts, vec![2, 2, 1]);
    for handle in &handles {
        assert!(images.get(handle).is_some());
    }

    // Even when a single image exceeds the frame budget, at least one image commits per frame.
    let oversized = staged.add_image(make_4k_image());
    let (count, bytes) = commit_staged_images_budget(&mut staged, &mut images, 1024);
    assert_eq!(count, 1);
    assert_eq!(bytes, 4096);
    assert!(staged.is_empty());
    assert!(images.get(&oversized).is_some());
}

#[test]
fn shader_library_cache_reuses_arc_across_rescoped_vfs_and_misses_on_shader_pak_change() {
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    let pid = std::process::id();
    let root = std::env::temp_dir().join(format!("etgold-shader-cache-{pid}"));
    let _ = std::fs::remove_dir_all(&root);
    let etmain = root.join("etmain");
    std::fs::create_dir_all(&etmain).unwrap();

    let write_pk3 = |name: &str, entries: &[(&str, &[u8])]| {
        let file = std::fs::File::create(etmain.join(name)).unwrap();
        let mut writer = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for &(entry, bytes) in entries {
            writer.start_file(entry, opts).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    };

    write_pk3(
        "pak0.pk3",
        &[
            ("maps/oasis.bsp", b"oasis"),
            ("maps/goldrush.bsp", b"goldrush"),
            (
                "scripts/base.shader",
                b"textures/base/wall { { map textures/base/wall.tga } }\n",
            ),
        ],
    );
    write_pk3(
        "map_no_shaders.pk3",
        &[("maps/no_shaders.bsp", b"no_shaders")],
    );
    write_pk3(
        "map_with_shaders.pk3",
        &[
            ("maps/with_shaders.bsp", b"with_shaders"),
            (
                "scripts/custom.shader",
                b"textures/custom/trim { { map textures/custom/trim.tga } }\n",
            ),
        ],
    );

    let base_vfs = Vfs::mount(VfsConfig::new(&root, "", "etmain")).unwrap();

    let mut oasis = base_vfs.rescoped();
    oasis.set_local_map_scope(Some("oasis"));
    let res_oasis = MapVfsResource::new(oasis);

    let mut goldrush = base_vfs.rescoped();
    goldrush.set_local_map_scope(Some("goldrush"));
    let res_goldrush = MapVfsResource::new(goldrush);

    // Same shader-pak set across rescoped stock maps hits the cached Arc<ShaderLibrary>.
    assert!(Arc::ptr_eq(&res_oasis.shaders, &res_goldrush.shaders));
    assert!(res_oasis.shaders.get("textures/base/wall").is_some());
    assert!(res_oasis.shaders.get("textures/custom/trim").is_none());

    // Activating a custom map pak with NO scripts/*.shader still hits the ShaderLibrary cache.
    let mut no_shaders = base_vfs.rescoped();
    no_shaders.set_local_map_scope(Some("no_shaders"));
    let res_no_shaders = MapVfsResource::new(no_shaders);
    assert!(Arc::ptr_eq(&res_oasis.shaders, &res_no_shaders.shaders));

    // Activating a custom map pak WITH scripts/custom.shader misses and parses the new shader.
    let mut with_shaders = base_vfs.rescoped();
    with_shaders.set_local_map_scope(Some("with_shaders"));
    let res_with_shaders = MapVfsResource::new(with_shaders);
    assert!(!Arc::ptr_eq(&res_oasis.shaders, &res_with_shaders.shaders));
    assert!(
        res_with_shaders
            .shaders
            .get("textures/custom/trim")
            .is_some()
    );

    let _ = std::fs::remove_dir_all(&root);
}
