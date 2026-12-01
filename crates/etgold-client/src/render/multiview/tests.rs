use etgold_cgame::PlayerClass;

use super::commands::*;
use super::layers::*;
use super::overlay::*;
use super::*;
use crate::render::flares::FlareBillboard;
use crate::render::gamemodels::MiscGameModel;
use crate::render::lighting::MapSunLight;
use crate::render::sky::SKY_PORTAL_SCENE_LAYER;

#[test]
fn pip_size_follows_the_virtual_scale() {
    // 1280x960 logical at scale 1 -> 2x virtual -> 256x192.
    assert_eq!(pip_pixel_size(1280.0, 960.0, 1.0), UVec2::new(256, 192));
    // Widescreen height-bound: 1920x1080 -> 2.25x.
    assert_eq!(pip_pixel_size(1920.0, 1080.0, 1.0), UVec2::new(288, 216));
    // HiDPI doubles the physical pixels.
    assert_eq!(pip_pixel_size(640.0, 480.0, 2.0), UVec2::new(256, 192));
}

#[test]
fn pip_size_is_capped_and_round_robin_spreads_renders() {
    // A 4K HiDPI window would ask for 1152x864; PIPs stay within 512x384.
    assert_eq!(pip_pixel_size(1920.0, 1080.0, 2.0), PIP_MAX_SIZE);
    // 4 PIPs, 2 per frame: every PIP renders every other frame, two at a time.
    for frame in 0..8_u64 {
        let active: Vec<usize> = (0..4)
            .filter(|&i| pip_round_robin_active(frame, 4, PIP_RENDERS_PER_FRAME, i))
            .collect();
        assert_eq!(active.len(), 2, "frame {frame}");
    }
    let renders: usize = (0..4_u64)
        .map(|frame| usize::from(pip_round_robin_active(frame, 4, 2, 3)))
        .sum();
    assert_eq!(renders, 2);
    // Fewer PIPs than the budget all render; nothing renders without PIPs.
    assert!((0..1).all(|i| pip_round_robin_active(7, 1, 2, i)));
    assert!(!pip_round_robin_active(0, 0, 2, 0));
}

#[test]
fn secondary_cameras_get_no_shadowed_sun_and_untonemapped_pips() {
    let mut app = App::new();
    app.add_systems(
        Update,
        (
            tag_secondary_view_layers_system,
            sync_secondary_view_sun_system,
        )
            .chain(),
    );
    let sun = app
        .world_mut()
        .spawn((
            MapSunLight {
                base_illuminance: 1000.0,
            },
            DirectionalLight {
                illuminance: 1000.0,
                shadow_maps_enabled: true,
                ..default()
            },
            Transform::from_xyz(0.0, 100.0, 0.0),
        ))
        .id();
    let mesh = app.world_mut().spawn(Mesh3d::default()).id();
    let main_only = app
        .world_mut()
        .spawn((Mesh3d::default(), RenderLayers::layer(0)))
        .id();
    // No secondary camera: nothing is tagged or mirrored.
    app.update();
    assert!(app.world().get::<RenderLayers>(mesh).is_none());

    let pip = app
        .world_mut()
        .spawn(pip_camera_bundle(
            1,
            2,
            Handle::default(),
            Transform::default(),
            perspective(90.0, 4.0 / 3.0),
            true,
        ))
        .id();
    app.update();
    app.update();
    assert_eq!(
        app.world().get::<Tonemapping>(pip),
        Some(&Tonemapping::None)
    );
    assert_eq!(
        app.world().get::<DebandDither>(pip),
        Some(&DebandDither::Disabled)
    );
    let pip_layers = app.world().get::<RenderLayers>(pip).expect("pip layers");
    assert!(!pip_layers.intersects(&RenderLayers::layer(0)));
    // Each PIP has a private slot layer (for hiding its own player's body).
    assert!(pip_layers.intersects(&RenderLayers::layer(pip_slot_layer(2))));
    assert!(!pip_layers.intersects(&RenderLayers::layer(pip_slot_layer(1))));
    // PIPs draw their own view-centred sky, never the main view's (portal) sky.
    assert!(pip_layers.intersects(&RenderLayers::layer(SKY_MULTIVIEW_LAYER)));
    assert!(!pip_layers.intersects(&RenderLayers::layer(crate::render::sky::SKY_MAIN_LAYER)));
    assert_eq!(
        app.world().get::<RenderLayers>(mesh),
        Some(&dynamic_scene_layers())
    );
    // Main-view-only meshes (viewmodels, flares, overhead sprites) keep layer 0 only.
    assert_eq!(
        app.world().get::<RenderLayers>(main_only),
        Some(&RenderLayers::layer(0))
    );
    // The shadow-casting sun stays on layer 0 (main view only).
    assert!(app.world().get::<RenderLayers>(sun).is_none());
    let mut mirrors = app
        .world_mut()
        .query_filtered::<(&DirectionalLight, &RenderLayers), With<SecondaryViewSunLight>>();
    let mirrors: Vec<_> = mirrors.iter(app.world()).collect();
    assert_eq!(mirrors.len(), 1);
    let (light, layers) = mirrors[0];
    assert!(!light.shadow_maps_enabled);
    assert_eq!(light.illuminance, 1000.0);
    assert!(!layers.intersects(&RenderLayers::layer(0)));
    assert!(layers.intersects(&RenderLayers::layer(MULTIVIEW_SCENE_LAYER)));
    assert!(layers.intersects(&RenderLayers::layer(SKY_PORTAL_SCENE_LAYER)));
}

#[test]
fn pip_rects_stick_to_the_bottom_left() {
    let vs = VirtualScreen::new(1280.0, 960.0, 1.0);
    let r = window_screen_rect(&vs, etgold_cgame::multiview::pip_rect(0), false);
    assert_eq!(
        r,
        egui::Rect::from_min_size(egui::pos2(8.0, 600.0), egui::vec2(256.0, 192.0))
    );
    // Taller canvas: the PIP keeps its distance to the bottom edge.
    let tall = VirtualScreen::new(1280.0, 1200.0, 1.0);
    let r = window_screen_rect(&tall, etgold_cgame::multiview::pip_rect(0), false);
    assert_eq!(r.max.y, 1200.0 - 2.0 * (480.0 - 396.0));
    let main = window_screen_rect(&vs, etgold_cgame::multiview::main_rect(640.0), true);
    assert_eq!(main.size(), egui::vec2(1280.0, 960.0));
}

#[test]
fn overlay_lines_and_pulse() {
    let info = MvClientInfo {
        health: 80,
        ammo: 90,
        ammoclip: 30,
        sprint_time: 50,
        charge_time: -1,
        hint_time: 20,
        ..MvClientInfo::default()
    };
    let (left, ammo, extra) = window_overlay_lines(&info, PlayerClass::Engineer, false);
    assert_eq!(left, "^5E ^780");
    assert_eq!(ammo, "30^1/^790");
    assert_eq!(extra, ["^2S^750%", "^3W:^720%"]);
    let dead = MvClientInfo::default();
    assert_eq!(
        window_overlay_lines(&dead, PlayerClass::Medic, true).0,
        "^7M ^7*^10"
    );
    assert!((border_pulse(0) - 0.5).abs() < 1e-6);
    assert!(border_pulse(1024) > 1.3);
    assert!((border_pulse(2047) - 0.5).abs() < 1e-6);
}

#[test]
fn server_commands_are_registered_for_forwarding() {
    let names: Vec<&str> = MV_SERVER_COMMANDS.iter().map(|(n, _)| *n).collect();
    assert_eq!(names, ["mvadd", "mvall", "mvallies", "mvaxis", "mvnone"]);
    let local: Vec<&str> = MV_LOCAL_COMMANDS.iter().map(|(n, _)| *n).collect();
    for n in [
        "mvactivate",
        "mvnew",
        "mvdel",
        "mvhide",
        "mvshow",
        "mvswap",
        "mvtoggle",
    ] {
        assert!(local.contains(&n), "{n}");
    }
}

#[test]
fn viewed_bodies_leave_their_own_window_only() {
    let main = viewed_body_layers(true, None);
    assert!(!main.intersects(&RenderLayers::layer(0)));
    assert!(main.intersects(&RenderLayers::layer(MULTIVIEW_SCENE_LAYER)));
    assert!(!main.intersects(&RenderLayers::layer(SKY_PORTAL_SCENE_LAYER)));
    let pip1 = viewed_body_layers(false, Some(1));
    assert!(pip1.intersects(&RenderLayers::layer(0)));
    assert!(!pip1.intersects(&RenderLayers::layer(MULTIVIEW_SCENE_LAYER)));
    assert!(!pip1.intersects(&RenderLayers::layer(SKY_PORTAL_SCENE_LAYER)));
    assert!(!pip1.intersects(&RenderLayers::layer(pip_slot_layer(1))));
    for other in [0, 2, 3] {
        assert!(pip1.intersects(&RenderLayers::layer(pip_slot_layer(other))));
    }
    assert_eq!(viewed_body_layers(false, None), dynamic_scene_layers());
    assert!(
        !viewed_body_layers(false, None)
            .intersects(&RenderLayers::layer(SKY_PORTAL_SCENE_LAYER))
    );
    // Slot layers stay clear of the sky / UI layers.
    assert!(
        pip_slot_layer(MAX_PIP_CAMERAS - 1) < crate::render::occlusion::UI_CAMERA_RENDER_LAYER
    );
    assert!(pip_slot_layer(0) > crate::render::sky::SKY_MULTIVIEW_LAYER);
}

#[test]
fn multiview_hides_the_main_players_body_from_the_main_view_and_restores_it() {
    let mut app = App::new();
    app.init_resource::<MultiviewViews>()
        .add_systems(Update, hide_viewed_bodies_system);
    let root = app
        .world_mut()
        .spawn((LiveEntity { entity_num: 3 }, Transform::default()))
        .id();
    let body = app
        .world_mut()
        .spawn((Mesh3d(Handle::default()), ChildOf(root)))
        .id();
    let other = app
        .world_mut()
        .spawn((LiveEntity { entity_num: 4 }, Mesh3d(Handle::default())))
        .id();
    let now = 0;
    {
        let mut views = app.world_mut().resource_mut::<MultiviewViews>();
        views.state.process_client_list(1 << 3, now, 0);
        views.state.tick(now + 10_000);
    }
    assert_eq!(
        app.world().resource::<MultiviewViews>().state.main_pid(),
        Some(3)
    );
    app.update();
    let layers = |app: &App, e: Entity| app.world().get::<RenderLayers>(e).cloned();
    assert_eq!(layers(&app, body), Some(viewed_body_layers(true, None)));
    assert_eq!(layers(&app, other), None);

    app.world_mut().resource_mut::<MultiviewViews>().state = MultiviewState::default();
    app.update();
    assert_eq!(layers(&app, body), Some(dynamic_scene_layers()));
}

#[test]
fn pvs_hierarchy_layers_propagate_per_view_culling_and_exclude_sky_portal_and_flares() {
    use crate::render::flares::{FlareFade, FlareKind, FlareSource};

    let mut app = App::new();
    app.add_systems(Update, sync_pvs_hierarchy_layers_system);

    // Skybox-room `MiscGameModel` keeps `SKY_PORTAL_SCENE_LAYER` on its child meshes.
    let sky_prop_root = app
        .world_mut()
        .spawn((
            MiscGameModel {
                model: "models/sky_tower.md3".to_owned(),
            },
            RenderLayers::layer(SKY_PORTAL_SCENE_LAYER),
        ))
        .id();
    let sky_prop_mesh = app
        .world_mut()
        .spawn((
            Mesh3d(Handle::default()),
            RenderLayers::layer(0),
            ChildOf(sky_prop_root),
        ))
        .id();

    // Main-only `MiscGameModel` does not render in PIPs.
    let main_prop_root = app
        .world_mut()
        .spawn((
            MiscGameModel {
                model: "models/crate.md3".to_owned(),
            },
            RenderLayers::layer(0),
        ))
        .id();
    let main_prop_mesh = app
        .world_mut()
        .spawn((
            Mesh3d(Handle::default()),
            RenderLayers::layer(0),
            ChildOf(main_prop_root),
        ))
        .id();

    // `LiveEntity` strips `SKY_PORTAL_SCENE_LAYER` and leaves `FlareBillboard` on layer 0.
    let live_root = app
        .world_mut()
        .spawn((
            LiveEntity { entity_num: 10 },
            RenderLayers::from_layers(&[SKY_PORTAL_SCENE_LAYER, MULTIVIEW_SCENE_LAYER]),
        ))
        .id();
    let live_mesh = app
        .world_mut()
        .spawn((Mesh3d(Handle::default()), ChildOf(live_root)))
        .id();
    let corona = app
        .world_mut()
        .spawn((
            Mesh3d(Handle::default()),
            RenderLayers::layer(0),
            FlareBillboard {
                source: FlareSource {
                    origin: Vec3::ZERO,
                    color: Vec3::ONE,
                    scale: 1.0,
                    kind: FlareKind::Corona,
                },
                fade: FlareFade::default(),
                material: Handle::default(),
                applied: 0.0,
                shared: None,
                last_trace: None,
            },
            ChildOf(live_root),
        ))
        .id();

    app.update();
    let layers = |app: &App, e: Entity| app.world().get::<RenderLayers>(e).cloned();
    assert_eq!(
        layers(&app, sky_prop_mesh),
        Some(RenderLayers::layer(SKY_PORTAL_SCENE_LAYER))
    );
    assert_eq!(layers(&app, main_prop_mesh), Some(RenderLayers::layer(0)));
    assert_eq!(
        layers(&app, live_mesh),
        Some(RenderLayers::layer(MULTIVIEW_SCENE_LAYER))
    );
    assert_eq!(layers(&app, corona), Some(RenderLayers::layer(0)));

    // Adding a deeply nested weapon mesh after spawn still inherits the root's PVS layers.
    let slot = app.world_mut().spawn(ChildOf(live_root)).id();
    let weapon_mesh = app
        .world_mut()
        .spawn((Mesh3d(Handle::default()), ChildOf(slot)))
        .id();
    app.update();
    assert_eq!(
        layers(&app, weapon_mesh),
        Some(RenderLayers::layer(MULTIVIEW_SCENE_LAYER))
    );
}
