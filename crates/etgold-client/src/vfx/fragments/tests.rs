use super::caches::*;
use super::math::*;
use super::systems::*;
use crate::render::characters::EF_DEAD;
use crate::vfx::particles::EphemeralVfx;
use bevy::prelude::*;
use etgold_cgame::InterpolatedEntity;
use etgold_cgame::bg_public::EF_CROUCHING;
use etgold_cgame::events::EntityEvent;
use etgold_net::{EntityState, NATIVE_MAX_CLIENTS};

fn test_entity(
    number: i32,
    origin: glam::Vec3,
    state: etgold_net::EntityState,
) -> InterpolatedEntity {
    InterpolatedEntity {
        number,
        e_type: 1,
        e_flags: 0,
        origin,
        angles: glam::Vec3::ZERO,
        velocity: glam::Vec3::ZERO,
        inline_model_index: None,
        model_index: 0,
        weapon: 0,
        client_num: number,
        team_num: 0,
        teleported: false,
        state,
    }
}

#[test]
fn character_gibs_follow_cg_gib_player() {
    let models: Vec<String> = ["foot", "foot", "leg", "leg", "abdomen", "intestine"]
        .iter()
        .map(|m| format!("models/gibs/{m}.md3"))
        .collect();
    let origin = glam::Vec3::new(100.0, 0.0, 40.0);
    let gibs = launch_character_gibs(&models, origin, glam::Vec3::Z, || 0.5);
    // One gib per tag that has a model (6 models < 9 tags).
    assert_eq!(gibs.len(), 6);
    assert_eq!(gibs[0].0, "models/gibs/foot.md3");
    assert_eq!(gibs[0].1, origin + glam::Vec3::new(0.0, -6.0, -20.0));
    for (_, pos, vel) in &gibs {
        // Upward launch `GIB_JUMP + GIB_VELOCITY` plus a small spread away from the body.
        let spread = (*pos - origin).normalize() * (0.225 * GIB_VELOCITY);
        assert!((vel.z - (GIB_JUMP + GIB_VELOCITY + spread.z)).abs() < 1e-3);
        assert!(vel.truncate().length() < 0.3 * GIB_VELOCITY);
    }
    // No launch direction: the outward / upward fallback spray.
    let gibs = launch_character_gibs(&models, origin, glam::Vec3::ZERO, || 0.5);
    assert!(gibs.iter().all(|(_, _, v)| v.z > GIB_JUMP - 40.0));
    // Stock 2.60b has no `.gibs`: nothing launches (the burst keeps its fallback chunks).
    assert!(launch_character_gibs(&[], origin, glam::Vec3::Z, || 0.5).is_empty());
}

#[test]
fn lost_hat_flies_like_cg_lose_hat() {
    let v = lose_hat_velocity(glam::Vec3::X, || 0.25);
    assert!((v.x - GIB_VELOCITY).abs() < 1e-4);
    assert_eq!(v.y, 0.0);
    assert!((v.z - (GIB_JUMP - 50.0)).abs() < 1e-4);
    assert_eq!(mouth_height(0), 36.0);
    assert!(mouth_height(EF_CROUCHING) < mouth_height(0));
    assert!(mouth_height(EF_DEAD) < mouth_height(EF_CROUCHING));
}

#[test]
fn entity_event_changes_fire_once() {
    let ent = |number: i32, event: i32, parm: i32| {
        test_entity(
            number,
            glam::Vec3::ZERO,
            EntityState {
                event,
                event_parm: parm,
                ..EntityState::default()
            },
        )
    };
    let collect = |prev: &mut [Option<i32>; MAX_CLIENTS], frame: &[InterpolatedEntity]| {
        let mut fired = Vec::new();
        for_each_client_event(prev, frame, EntityEvent::LoseHat, |e| {
            fired.push((e.number, e.state.event_parm));
        });
        fired
    };
    let lose_hat = EntityEvent::LoseHat.as_raw();
    let mut prev = [None; MAX_CLIENTS];
    // Non-client entities (>= MAX_CLIENTS or < 0) are safely ignored.
    let frame = [
        ent(3, lose_hat, 7),
        ent(4, 0, 0),
        ent(64, lose_hat, 11),
        ent(-1, lose_hat, 12),
    ];
    assert_eq!(collect(&mut prev, &frame), [(3, 7)]);
    // The same event value on later frames is not re-fired.
    assert!(collect(&mut prev, &frame).is_empty());
    // A new occurrence toggles `EV_EVENT_BITS`.
    let frame = [ent(3, lose_hat | 0x100, 9)];
    assert_eq!(collect(&mut prev, &frame), [(3, 9)]);
    // Client 4 disappeared from the previous frame, so its slot was cleared by the bitmask.
    assert_eq!(prev[4], None);
    // Other events do not launch hats.
    let frame = [ent(3, EntityEvent::FireWeapon.as_raw(), 0)];
    assert!(collect(&mut prev, &frame).is_empty());
    // Client 3 leaves and later returns with the original raw value: fires again.
    assert!(collect(&mut prev, &[]).is_empty());
    assert_eq!(prev[3], None);
    let frame = [ent(3, lose_hat, 5)];
    assert_eq!(collect(&mut prev, &frame), [(3, 5)]);
}

#[test]
fn gib_launch_matches_vanilla_260b_and_etlegacy_formulas() {
    let origin = glam::Vec3::new(0.0, 0.0, 32.0);
    let head = origin + glam::Vec3::new(0.0, 0.0, 28.0);

    // Vanilla 2.60b: always adds `GIB_JUMP` on Z plus `GIB_VELOCITY * gdir`.
    let v_vanilla = gib_launch_velocity(head, origin, glam::Vec3::X, false, false, || 0.5);
    assert!((v_vanilla.x - GIB_VELOCITY).abs() < 1e-3);
    assert!((v_vanilla.z - (GIB_JUMP + 0.5 * GIB_VELOCITY)).abs() < 1e-3);

    // ET:Legacy: scales along `launch_dir`; `heavy_direct_gib` multiplies by 1.75x.
    let v_norm = gib_launch_velocity(head, origin, glam::Vec3::X, true, false, || 0.5);
    let v_heavy = gib_launch_velocity(head, origin, glam::Vec3::X, true, true, || 0.5);
    assert!(v_heavy.x > v_norm.x * 1.7 && v_heavy.x < v_norm.x * 1.8);

    // Lifetime (`15..=25` s) and angular velocity bounds (`CG_LaunchGib`).
    assert!((gib_lifetime_secs_rand(|| 0.0) - 15.0).abs() < 1e-4);
    assert!((gib_lifetime_secs_rand(|| 1.0) - 25.0).abs() < 1e-4);
    let mut s = 1u32;
    for _ in 0..32 {
        let w = gib_angular_velocity_bevy(|| next_u32(&mut s));
        let (wx, wy, wz) = (w.x.to_degrees(), w.y.to_degrees(), w.z.to_degrees());
        assert!((-20.001..=30.001).contains(&wx), "wx={wx}");
        assert!((-200.001..=300.001).contains(&wy), "wy={wy}");
        assert!((-30.001..=20.001).contains(&wz), "wz={wz}");
    }

    // Blood dot rays: ray 0 straight down `-64`, rays 1..6 diagonal `±(40..=80), ±40`.
    let dots = gib_blood_dot_endpoints(origin, || 0.5);
    assert_eq!(dots[0], origin + glam::Vec3::new(0.0, 0.0, -64.0));
    for p in &dots[1..] {
        let d = *p - origin;
        assert!((d.x.abs() - 60.0).abs() < 1e-3);
        assert!((d.y.abs() - 60.0).abs() < 1e-3);
        assert!((d.z.abs() - 40.0).abs() < 1e-3);
    }

    // Prone fallback poses lie near ground height rather than standing `z = +28`.
    let prone = fallback_gib_tag_poses(origin, 0.0, EF_DEAD);
    assert!(prone[8].unwrap().origin.z < origin.z);
}

#[test]
fn fragment_fade_shrinks_transform_only_during_final_second() {
    let mut app = App::new();
    app.add_systems(Update, tick_fragment_fade_system);

    let frag = app
        .world_mut()
        .spawn((
            Transform::from_scale(Vec3::splat(2.0)),
            EphemeralVfx { remaining_sec: 2.0 },
            FragmentFade::new(1.0),
        ))
        .id();

    // Above fade threshold: scale stays untouched.
    app.update();
    assert_eq!(
        app.world().get::<Transform>(frag).unwrap().scale,
        Vec3::splat(2.0)
    );

    // Halfway through final second: shrinks to half its original scale with zero material churn.
    app.world_mut()
        .get_mut::<EphemeralVfx>(frag)
        .unwrap()
        .remaining_sec = 0.5;
    app.update();
    let scale = app.world().get::<Transform>(frag).unwrap().scale;
    assert!((scale - Vec3::splat(1.0)).length() < 1e-4);
}

fn floor_clip_et() -> etgold_physics::ClipMap {
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspHeader, BspLeaf, BspModel, BspNode,
        BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
    };
    let mins = glam::Vec3::new(-512.0, -512.0, -64.0);
    let maxs = glam::Vec3::new(512.0, 512.0, 0.0);
    let mut planes = vec![BspPlane {
        normal: glam::Vec3::X,
        dist: 0.0,
    }];
    let mut brush_sides = Vec::new();
    for (normal, dist) in [
        (glam::Vec3::X, maxs.x),
        (-glam::Vec3::X, -mins.x),
        (glam::Vec3::Y, maxs.y),
        (-glam::Vec3::Y, -mins.y),
        (glam::Vec3::Z, maxs.z),
        (-glam::Vec3::Z, -mins.z),
    ] {
        brush_sides.push(BspBrushSide {
            plane_num: planes.len() as i32,
            shader_num: 0,
        });
        planes.push(BspPlane { normal, dist });
    }
    let leaf = |cluster: i32, lmins: [i32; 3], lmaxs: [i32; 3]| BspLeaf {
        cluster,
        area: 0,
        mins: lmins,
        maxs: lmaxs,
        first_leaf_face: 0,
        num_leaf_faces: 0,
        first_leaf_brush: 0,
        num_leaf_brushes: 1,
    };
    let bsp = etgold_bsp::BspMap {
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
            name: "textures/common/floor".to_owned(),
            surface_flags: 0,
            content_flags: etgold_physics::CONTENTS_SOLID as i32,
        }],
        planes,
        nodes: vec![BspNode {
            plane: 0,
            children: [-1, -2],
            mins: [-4096; 3],
            maxs: [4096; 3],
        }],
        leaves: vec![
            leaf(0, [0, -4096, -4096], [4096; 3]),
            leaf(1, [-4096; 3], [0, 4096, 4096]),
        ],
        leaf_faces: Vec::new(),
        leaf_brushes: vec![0],
        models: vec![BspModel {
            mins: glam::Vec3::splat(-4096.0),
            maxs: glam::Vec3::splat(4096.0),
            first_face: 0,
            num_faces: 0,
            first_brush: 0,
            num_brushes: 1,
        }],
        brushes: vec![BspBrush {
            first_side: 0,
            num_sides: 6,
            shader_num: 0,
        }],
        brush_sides,
        draw_verts: Vec::new(),
        draw_indexes: Vec::new(),
        fogs: Vec::new(),
        faces: Vec::new(),
        lightmaps: Vec::new(),
        light_grid: LightGrid::empty(),
        vis_data: BspVisData::default(),
    };
    etgold_physics::ClipMap::from_bsp(&bsp)
}

#[test]
fn gib_blood_splatter_enforces_per_gib_and_per_frame_caps() {
    let clip = floor_clip_et();
    let origin = glam::Vec3::new(0.0, 0.0, 10.0);
    let push = Some(glam::Vec3::NEG_Z);

    // Single gib: bounded by per-gib trace and decal caps.
    let mut frame_decals = 0usize;
    let mut emitted = Vec::new();
    let (traces, decals) = project_gib_blood_splatters(
        &clip,
        origin,
        push,
        &mut frame_decals,
        || 0.5,
        |ev| {
            emitted.push(ev);
        },
    );
    assert!(traces <= MAX_GIB_SPLATTER_TRACES_PER_GIB);
    assert!(decals <= MAX_GIB_SPLATTER_DECALS_PER_GIB);
    assert_eq!(decals, emitted.len());
    assert!(decals > 0);

    // 10-player multi-kill airstrike in one frame: bounded by the global per-frame decal cap.
    let mut frame_decals = 0usize;
    let mut total_emitted = 0usize;
    for i in 0..10 {
        let p = glam::Vec3::new((i as f32 - 5.0) * 16.0, 0.0, 10.0);
        let (t, d) = project_gib_blood_splatters(
            &clip,
            p,
            push,
            &mut frame_decals,
            || 0.5,
            |_| {
                total_emitted += 1;
            },
        );
        assert!(t <= MAX_GIB_SPLATTER_TRACES_PER_GIB);
        assert!(d <= MAX_GIB_SPLATTER_DECALS_PER_GIB);
    }
    assert_eq!(frame_decals, MAX_GIB_SPLATTER_DECALS_PER_FRAME);
    assert_eq!(total_emitted, MAX_GIB_SPLATTER_DECALS_PER_FRAME);

    // Further gibs in the same frame perform zero extra traces once budget is exhausted.
    let (extra_traces, extra_decals) = project_gib_blood_splatters(
        &clip,
        origin,
        push,
        &mut frame_decals,
        || 0.5,
        |_| {
            panic!("must not emit decals past per-frame cap");
        },
    );
    assert_eq!((extra_traces, extra_decals), (0, 0));
}

#[test]
fn lost_hat_ring_bounds_active_helmets_and_evicts_oldest() {
    fn spawn_batch(mut commands: Commands, mut ring: ResMut<LostHatRing>) {
        let mut rng = 0x1234_5678;
        for i in 0..(MAX_LOST_HATS + 5) {
            spawn_lost_hat(
                &mut commands,
                Some(&mut ring),
                FragmentModel {
                    path: "models/players/temperate/allied/soldier/helmet.md3".to_owned(),
                    skin: None,
                },
                glam::Vec3::new(i as f32, 0.0, 36.0),
                glam::Vec3::Z,
                &mut rng,
            );
        }
    }

    let mut app = App::new();
    app.init_resource::<LostHatRing>()
        .add_systems(Startup, spawn_batch);
    app.update();

    let mut q = app
        .world_mut()
        .query_filtered::<&Transform, With<FragmentModel>>();
    let xs: Vec<f32> = q.iter(app.world()).map(|tf| tf.translation.x).collect();
    assert_eq!(xs.len(), MAX_LOST_HATS);
    let oldest_kept = xs.iter().copied().fold(f32::INFINITY, f32::min);
    assert_eq!(oldest_kept, 5.0, "oldest 5 helmets must be evicted first");
}

#[test]
fn native_client_event_history_tracks_slots_64_to_127() {
    let ent = |number: i32, event: i32, parm: i32| InterpolatedEntity {
        number,
        e_type: 1,
        e_flags: 0,
        origin: glam::Vec3::ZERO,
        angles: glam::Vec3::ZERO,
        velocity: glam::Vec3::ZERO,
        inline_model_index: None,
        model_index: 0,
        weapon: 0,
        client_num: number,
        team_num: 0,
        teleported: false,
        state: EntityState {
            number,
            event,
            event_parm: parm,
            ..EntityState::default()
        },
    };
    let lose_hat = EntityEvent::LoseHat.as_raw();
    let mut history = ClientEventHistory::default();
    let frame = [
        ent(64, lose_hat, 10),
        ent(127, lose_hat, 20),
        ent(128, lose_hat, 30),
    ];

    // Classic 64-slot limit ignores slot 64.
    let mut classic_fired = Vec::new();
    for_each_client_event_in(
        &mut history.0,
        MAX_CLIENTS,
        &frame,
        EntityEvent::LoseHat,
        |e| {
            classic_fired.push((e.number, e.state.event_parm));
        },
    );
    assert!(classic_fired.is_empty());

    // Native 128-slot limit fires 64 and 127 while ignoring 128.
    let mut native_fired = Vec::new();
    for_each_client_event_in(
        &mut history.0,
        NATIVE_MAX_CLIENTS,
        &frame,
        EntityEvent::LoseHat,
        |e| {
            native_fired.push((e.number, e.state.event_parm));
        },
    );
    assert_eq!(native_fired, [(64, 10), (127, 20)]);

    // Absent slots clear via the u128 bitmask and fire again on re-entry.
    for_each_client_event_in(
        &mut history.0,
        NATIVE_MAX_CLIENTS,
        &[],
        EntityEvent::LoseHat,
        |_| {},
    );
    assert_eq!(history.0[64], None);
    assert_eq!(history.0[127], None);
}
