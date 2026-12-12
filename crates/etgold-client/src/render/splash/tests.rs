use bevy::light::NotShadowReceiver;
use bevy::mesh::Indices;

use super::*;

#[test]
fn splash_grows_and_fades() {
    let ring = |t: f32| splash_style_curve(SplashStyle::Ring, t, 20.0, 0.8);
    let (s0, a0) = ring(0.0);
    let (s1, a1) = ring(1.0);
    assert!((s0 - 6.0).abs() < 1e-5 && (a0 - 0.8).abs() < 1e-5);
    assert!((s1 - 20.0).abs() < 1e-5 && a1.abs() < 1e-5);
    assert_eq!(ring(2.0), ring(1.0));
}

#[test]
fn ripples_and_foam_fade_in_spread_and_die_out() {
    for style in [SplashStyle::Ripples, SplashStyle::Foam] {
        let (s0, a0) = splash_style_curve(style, 0.0, 40.0, 0.6);
        let (s_mid, a_mid) = splash_style_curve(style, 0.3, 40.0, 0.6);
        let (s1, a1) = splash_style_curve(style, 1.0, 40.0, 0.6);
        // Nothing pops in at full strength, and nothing is left at the end.
        assert!(a0.abs() < 1e-5 && a1.abs() < 1e-5, "{style:?}");
        assert!(a_mid > 0.1 && a_mid < 0.6, "{style:?}");
        assert!(s0 < s_mid && s_mid < s1, "{style:?}");
        assert!((s1 - 40.0).abs() < 1e-4, "{style:?}");
        // Most of the spreading happens early.
        assert!(s_mid - s0 > (s1 - s0) * 0.45, "{style:?}");
        let (s_nan, a_nan) = splash_style_curve(style, f32::NAN, f32::NAN, f32::NAN);
        assert!(s_nan.is_finite() && a_nan.is_finite());
    }
    // Ripples run out from the body; foam stays close to where it formed.
    let ripples = splash_style_curve(SplashStyle::Ripples, 0.0, 40.0, 0.6).0;
    let foam = splash_style_curve(SplashStyle::Foam, 0.0, 40.0, 0.6).0;
    assert!(ripples < foam);
}

#[test]
fn soft_meshes_feather_every_band_to_nothing() {
    let segments = SOFT_MESH_SEGMENTS;
    for profile in [RIPPLE_PROFILE, FOAM_PROFILE] {
        // The rim is always transparent, so the mesh never ends in a hard edge.
        assert_eq!(profile.last().map(|p| p.1), Some(0.0));
        assert!(profile.windows(2).all(|w| w[0].0 < w[1].0));
        let mesh = radial_profile_mesh(profile, segments);
        let vertices = profile.len() * (segments as usize + 1);
        assert_eq!(mesh.count_vertices(), vertices);
        assert!(mesh.attribute(Mesh::ATTRIBUTE_COLOR).is_some());
        let Some(Indices::U32(indices)) = mesh.indices() else {
            panic!("u32 indices");
        };
        assert_eq!(indices.len(), (profile.len() - 1) * segments as usize * 6);
        assert!(indices.iter().all(|&i| (i as usize) < vertices));
    }
}

#[test]
fn delayed_splashes_stay_hidden_until_their_turn() {
    let mut app = App::new();
    app.init_resource::<WaterSplashAssets>()
        .init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<StandardMaterial>>()
        .init_resource::<Time>()
        .add_message::<WaterSplashEvent>()
        .add_systems(
            Update,
            (spawn_water_splashes_system, animate_water_splashes_system).chain(),
        );
    let event = |delay_sec| WaterSplashEvent {
        pos: Vec3::ZERO,
        normal: Vec3::Y,
        radius: 30.0,
        duration_sec: 2.0,
        color: [0.9, 0.95, 1.0, 0.5],
        style: SplashStyle::Ripples,
        delay_sec,
    };
    {
        let mut msgs = app.world_mut().resource_mut::<Messages<WaterSplashEvent>>();
        msgs.write(event(0.0));
        msgs.write(event(0.25));
    }
    let visible = |app: &mut App| {
        let mut q = app.world_mut().query::<(&WaterSplash, &Visibility)>();
        let mut rows: Vec<_> = q
            .iter(app.world())
            .map(|(s, v)| (s.age, *v == Visibility::Hidden))
            .collect();
        rows.sort_by(|a, b| a.0.total_cmp(&b.0));
        rows
    };
    app.update();
    app.update();
    let rows = visible(&mut app);
    assert_eq!(rows.len(), 2);
    // The delayed train is still waiting (negative age, hidden); the first already shows.
    assert!(rows[0].0 < 0.0 && rows[0].1);
    assert!(rows[1].0 >= 0.0 && !rows[1].1);

    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(std::time::Duration::from_millis(300));
    app.update();
    let rows = visible(&mut app);
    assert!(rows.iter().all(|&(age, hidden)| age >= 0.0 && !hidden));
}

#[test]
fn water_splashes_are_capped_and_oldest_evicted() {
    let mut app = App::new();
    app.init_resource::<WaterSplashAssets>()
        .init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<StandardMaterial>>()
        .add_message::<WaterSplashEvent>()
        .add_systems(Update, spawn_water_splashes_system);

    let total = MAX_WATER_SPLASHES + 20;
    for frame in 0..2 {
        {
            let mut msgs = app.world_mut().resource_mut::<Messages<WaterSplashEvent>>();
            for i in 0..total / 2 {
                msgs.write(WaterSplashEvent {
                    pos: Vec3::new((frame * (total / 2) + i) as f32, 0.0, 0.0),
                    normal: Vec3::Y,
                    radius: 16.0,
                    duration_sec: 5.0,
                    color: [0.8, 0.9, 1.0, 0.7],
                    style: SplashStyle::Ring,
                    delay_sec: 0.0,
                });
            }
        }
        app.update();
    }

    let mut q = app
        .world_mut()
        .query_filtered::<(&Transform, Has<NotShadowReceiver>), With<WaterSplash>>();
    let rows: Vec<(f32, bool)> = q
        .iter(app.world())
        .map(|(tf, no_shadow)| (tf.translation.x, no_shadow))
        .collect();
    assert_eq!(rows.len(), MAX_WATER_SPLASHES);
    assert!(rows.iter().all(|&(_, no_shadow)| no_shadow));
    let oldest_kept = rows.iter().map(|&(x, _)| x).fold(f32::INFINITY, f32::min);
    assert_eq!(oldest_kept, (total - MAX_WATER_SPLASHES) as f32);

    // Ring mesh is GPU-only (RENDER_WORLD) and cached material uses linear RGBA.
    let assets = app.world().resource::<WaterSplashAssets>();
    let ring_handle = assets.ring.as_ref().expect("ring mesh");
    let ring = app
        .world()
        .resource::<Assets<Mesh>>()
        .get(ring_handle)
        .unwrap();
    assert_eq!(ring.asset_usage, RenderAssetUsages::RENDER_WORLD);
    let mat_handle = assets.materials.values().next().expect("cached material");
    let mat = app
        .world()
        .resource::<Assets<StandardMaterial>>()
        .get(mat_handle)
        .unwrap();
    assert!(matches!(mat.base_color, Color::LinearRgba(_)));
}

#[test]
fn splash_materials_quantize_prune_clear_and_reject_non_finite_events() {
    let mut app = App::new();
    app.init_resource::<WaterSplashAssets>()
        .init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<StandardMaterial>>()
        .add_message::<WaterSplashEvent>()
        .add_systems(Update, spawn_water_splashes_system);

    // Non-finite position is skipped; non-finite radius/duration/color are sanitized.
    {
        let mut msgs = app.world_mut().resource_mut::<Messages<WaterSplashEvent>>();
        msgs.write(WaterSplashEvent {
            pos: Vec3::new(f32::NAN, 0.0, 0.0),
            normal: Vec3::Y,
            radius: 16.0,
            duration_sec: 1.0,
            color: [0.5, 0.5, 0.5, 0.8],
            style: SplashStyle::Ring,
            delay_sec: 0.0,
        });
        msgs.write(WaterSplashEvent {
            pos: Vec3::new(10.0, 20.0, 30.0),
            normal: Vec3::NAN,
            radius: f32::INFINITY,
            duration_sec: f32::NAN,
            color: [f32::NAN, f32::NEG_INFINITY, 0.5, 0.8],
            style: SplashStyle::Ripples,
            delay_sec: f32::NAN,
        });
    }
    app.update();
    let mut q = app.world_mut().query::<(&Transform, &WaterSplash)>();
    let spawned: Vec<_> = q.iter(app.world()).collect();
    assert_eq!(spawned.len(), 1);
    assert!(spawned[0].0.translation.is_finite() && spawned[0].0.scale.is_finite());
    assert!(spawned[0].1.duration.is_finite() && spawned[0].1.radius.is_finite());

    // Populate > SPLASH_MATERIAL_PRUNE_THRESHOLD unreferenced entries and verify pruning + clear.
    let mut assets = WaterSplashAssets::default();
    let mut mats = Assets::<StandardMaterial>::default();
    for i in 0..80_u32 {
        let r = (i % 32) as f32 / 31.0;
        let g = ((i / 32) % 32) as f32 / 31.0;
        let _ = assets.material_for(&mut mats, [r, g, 0.5, 1.0], 8);
    }
    assert!(assets.materials.len() <= SPLASH_MATERIAL_PRUNE_THRESHOLD + 1);
    assets.clear();
    assert!(assets.materials.is_empty());
    assert!(assets.live.is_empty());
}
