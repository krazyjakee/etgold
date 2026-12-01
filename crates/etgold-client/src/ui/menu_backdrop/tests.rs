use super::*;
use crate::ui::vfs_assets::UiVfsImage;

#[test]
fn clouds_cover_widescreen_without_distortion() {
    let vs = VirtualScreen::new(2560.0, 1080.0, 1.0);
    let r = backdrop_layer_rect(BackdropLayer::Cover, &vs, 1.0);
    assert!((r.w - r.h).abs() < 1e-3);
    assert!(r.w >= 2560.0 && r.h >= 1080.0);
    assert!((r.x + r.w * 0.5 - 1280.0).abs() < 1e-3);
}

#[test]
fn mask_fills_entire_viewport() {
    let vs = VirtualScreen::new(1920.0, 1080.0, 1.0);
    let r = backdrop_layer_rect(BackdropLayer::FullViewportMask, &vs, 1.0);
    assert_eq!((r.x, r.y, r.w, r.h), (0.0, 0.0, 1920.0, 1080.0));
}

#[test]
fn logo_is_dead_centered_and_ignores_hud_scale() {
    let vs = VirtualScreen::new(1920.0, 1080.0, 0.5);
    let r = backdrop_layer_rect(BackdropLayer::Logo, &vs, 1.0);
    assert!((r.x + r.w * 0.5 - 960.0).abs() < 1e-3);
    assert!((r.y + r.h * 0.5 - 540.0).abs() < 1e-3);
    assert!((r.w - 200.0 * 2.25).abs() < 1e-3);
    let band = backdrop_layer_rect(BackdropLayer::BottomBand, &vs, 2.0);
    assert!((band.y + band.h - 1080.0).abs() < 1e-3);
}

#[test]
fn logo_respects_natural_aspect_ratio_across_4_3_16_9_and_21_9() {
    let viewports = [
        (1024.0, 768.0),  // 4:3
        (1280.0, 720.0),  // 16:9
        (1920.0, 1080.0), // 16:9
        (2560.0, 1080.0), // 21:9
    ];
    for (w, h) in viewports {
        let vs = VirtualScreen::new(w, h, 1.0);
        let scale = (w / 640.0).min(h / 480.0);

        // Stock 2:1 `et_logo_huge.tga` (1024x512) -> 400x200 virtual units, centered.
        let et = backdrop_layer_rect(BackdropLayer::Logo, &vs, 1024.0 / 512.0);
        assert!(
            (et.w / et.h - 2.0).abs() < 1e-3,
            "2:1 logo distorted at {w}x{h}"
        );
        assert!((et.w - 400.0 * scale).abs() < 1e-2);
        assert!((et.h - 200.0 * scale).abs() < 1e-2);
        assert!((et.x + et.w * 0.5 - w * 0.5).abs() < 1e-2);
        assert!((et.y + et.h * 0.5 - h * 0.5).abs() < 1e-2);

        // 1:1 square logo (512x512) -> 200x200 virtual units, centered.
        let sq = backdrop_layer_rect(BackdropLayer::Logo, &vs, 1.0);
        assert!(
            (sq.w / sq.h - 1.0).abs() < 1e-3,
            "1:1 logo distorted at {w}x{h}"
        );
        assert!((sq.w - 200.0 * scale).abs() < 1e-2);
        assert!((sq.h - 200.0 * scale).abs() < 1e-2);
        assert!((sq.x + sq.w * 0.5 - w * 0.5).abs() < 1e-2);
        assert!((sq.y + sq.h * 0.5 - h * 0.5).abs() < 1e-2);
    }
}

#[test]
fn corner_company_logos_anchor_to_bottom_edges() {
    let vs = VirtualScreen::new(1920.0, 1080.0, 1.0);
    let sd = backdrop_layer_rect(BackdropLayer::LogoSd, &vs, 1.0);
    let id = backdrop_layer_rect(BackdropLayer::LogoId, &vs, 1.0);
    let atvi = backdrop_layer_rect(BackdropLayer::LogoAtvi, &vs, 4.0);
    assert!(sd.x < 100.0 && sd.y + sd.h < 1080.0);
    assert!(id.x + id.w > 1820.0);
    assert!(atvi.x + atvi.w <= id.x + 1.0);

    // Non-default aspects on corner logos stay undistorted and within their bounds.
    let sd_wide = backdrop_layer_rect(BackdropLayer::LogoSd, &vs, 2.0);
    assert!((sd_wide.w / sd_wide.h - 2.0).abs() < 1e-3);
    let atvi_2_1 = backdrop_layer_rect(BackdropLayer::LogoAtvi, &vs, 2.0);
    assert!((atvi_2_1.w / atvi_2_1.h - 2.0).abs() < 1e-3);
    assert!(atvi_2_1.x + atvi_2_1.w <= id.x + 1.0);
    let id_wide = backdrop_layer_rect(BackdropLayer::LogoId, &vs, 2.0);
    assert!((id_wide.w / id_wide.h - 2.0).abs() < 1e-3);
}

#[test]
fn et_clouds_uniform_animates_and_wraps_scrolls() {
    let flags = ET_CLOUDS_FLAG_CLOUDS | ET_CLOUDS_FLAG_LIGHTNING | ET_CLOUDS_FLAG_MASK;
    let t0 = EtCloudsUniform::at(0.0, flags);
    let t2 = EtCloudsUniform::at(2.0, flags);
    assert_eq!(t0.flags.x, flags);
    assert_ne!(t0.clouds_scroll, t2.clouds_scroll);
    assert_ne!(t0.lightning_scroll, t2.lightning_scroll);
    // Stage 2 scrolls `0.055 -0.04` per second (wrapped to `[0, 1)`).
    assert!((t2.clouds_scroll.z - 0.11).abs() < 1e-5);
    assert!((t2.clouds_scroll.w - 0.92).abs() < 1e-5);

    // Scroll offsets stay wrapped even after hours on the menu.
    let late = EtCloudsUniform::at(36_000.5, flags);
    for v in late
        .clouds_scroll
        .to_array()
        .into_iter()
        .chain(late.lightning_scroll.to_array())
    {
        assert!((0.0..=1.0).contains(&v), "scroll {v} not wrapped");
    }

    // Mask stretch wave breathes over time.
    let (_, _, scale_0) = et_clouds_stage_waves(0.0);
    let (_, _, scale_20) = et_clouds_stage_waves(20.0);
    assert!(
        (scale_0 - scale_20).abs() > 0.05,
        "background_mask tcMod stretch sin must modulate over time: {scale_0} vs {scale_20}"
    );
    // Lightning weights stay within `[0, 1]`.
    for i in 0..200 {
        let (l1, l2, _) = et_clouds_stage_waves(i as f32 * 0.137);
        assert!((0.0..=1.0).contains(&l1) && (0.0..=1.0).contains(&l2));
    }
}

#[derive(Resource, Default)]
struct ImageMutations(u32);

fn count_image_mutations(images: Res<Assets<Image>>, mut hits: ResMut<ImageMutations>) {
    if images.is_changed() {
        hits.0 += 1;
    }
}

fn backdrop_app(with_material: bool) -> (App, Handle<Image>, Handle<Image>) {
    let mut app = App::new();
    app.add_plugins(bevy::state::app::StatesPlugin)
        .init_state::<UiScreen>()
        .init_resource::<Time>()
        .init_resource::<UiScale>()
        .init_resource::<UiVfsImages>()
        .init_resource::<Assets<Image>>()
        .init_resource::<ImageMutations>()
        .add_systems(Startup, spawn_menu_backdrop_system)
        .add_systems(
            Update,
            (update_menu_backdrop_system, count_image_mutations).chain(),
        );
    if with_material {
        app.init_resource::<Assets<EtCloudsMaterial>>();
    }
    let (clouds, mask) = {
        let mut images = app.world_mut().resource_mut::<Assets<Image>>();
        (images.add(Image::default()), images.add(Image::default()))
    };
    {
        let mut ui = app.world_mut().resource_mut::<UiVfsImages>();
        for (path, handle, size) in [
            (WURZBURG_CLOUDS, &clouds, UVec2::new(256, 256)),
            (BACKGROUND_MASK, &mask, UVec2::new(640, 480)),
        ] {
            ui.insert(
                path,
                UiVfsImage {
                    handle: handle.clone(),
                    egui_handle: handle.clone(),
                    size,
                },
            );
        }
    }
    (app, clouds, mask)
}

fn root_visibility(app: &mut App) -> Visibility {
    let world = app.world_mut();
    let mut q = world.query_filtered::<&Visibility, With<MenuBackdropRoot>>();
    *q.single(world).expect("one backdrop root")
}

fn root_background(app: &mut App) -> Color {
    let world = app.world_mut();
    let mut q = world.query_filtered::<&BackgroundColor, With<MenuBackdropRoot>>();
    q.single(world).expect("one backdrop root").0
}

fn clouds_node(app: &mut App) -> (Handle<EtCloudsMaterial>, Visibility) {
    let world = app.world_mut();
    // Only the `EtCloudsLayer` node carries an `EtCloudsMaterial`.
    let mut q = world.query::<(&MaterialNode<EtCloudsMaterial>, &Visibility)>();
    let (node, vis) = q.single(world).expect("one et_clouds node");
    (node.0.clone(), *vis)
}

fn material_params(app: &App, handle: &Handle<EtCloudsMaterial>) -> EtCloudsUniform {
    app.world()
        .resource::<Assets<EtCloudsMaterial>>()
        .get(handle)
        .expect("et_clouds material")
        .params
}

#[test]
fn et_clouds_runs_on_gpu_material_without_per_frame_image_uploads() {
    let (mut app, clouds, mask) = backdrop_app(true);
    app.update();

    // One material sampling the shared `UiVfsImages` textures (no CPU decode / composite).
    assert_eq!(app.world().resource::<Assets<EtCloudsMaterial>>().len(), 1);
    let (handle, vis) = clouds_node(&mut app);
    assert_eq!(vis, Visibility::Inherited);
    assert_eq!(root_visibility(&mut app), Visibility::Visible);
    assert_eq!(root_background(&mut app), Color::NONE);
    {
        let materials = app.world().resource::<Assets<EtCloudsMaterial>>();
        let material = materials.get(&handle).expect("material bound to node");
        assert_eq!(material.clouds.as_ref(), Some(&clouds));
        assert_eq!(material.mask.as_ref(), Some(&mask));
        assert!(material.lightning.is_none());
        assert_eq!(
            material.params.flags.x,
            ET_CLOUDS_FLAG_CLOUDS | ET_CLOUDS_FLAG_MASK
        );
    }
    let images_before = app.world().resource::<Assets<Image>>().len();
    let first = material_params(&app, &handle);

    // Animation advances every frame through the uniform only: `Assets<Image>` is untouched.
    app.world_mut().resource_mut::<ImageMutations>().0 = 0;
    for _ in 0..3 {
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_millis(500));
        app.update();
    }
    assert_eq!(app.world().resource::<ImageMutations>().0, 0);
    let images_after = app.world().resource::<Assets<Image>>().len();
    assert_eq!(images_after, images_before);
    assert_eq!(app.world().resource::<Assets<EtCloudsMaterial>>().len(), 1);
    let animated = material_params(&app, &handle);
    assert_ne!(first.clouds_scroll, animated.clouds_scroll);

    // An opaque RoQ cinematic pauses the backdrop and hides it from the GPU.
    app.insert_resource(ForceCinematicPlaying);
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(std::time::Duration::from_secs(1));
    app.update();
    assert_eq!(root_visibility(&mut app), Visibility::Hidden);
    assert_eq!(material_params(&app, &handle), animated);

    // Resumes once the cinematic ends.
    app.world_mut().remove_resource::<ForceCinematicPlaying>();
    app.update();
    assert_eq!(root_visibility(&mut app), Visibility::Visible);
    assert_ne!(material_params(&app, &handle), animated);
}

#[test]
fn backdrop_falls_back_to_static_cover_without_material_plugin() {
    let (mut app, _, _) = backdrop_app(false);
    app.update();
    app.update();
    let (_, vis) = clouds_node(&mut app);
    assert_eq!(vis, Visibility::Hidden);
    assert_eq!(root_visibility(&mut app), Visibility::Visible);
    assert_eq!(root_background(&mut app), BACKDROP_TAN);
}
