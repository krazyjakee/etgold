use bevy::asset::RenderAssetUsages;
use bevy::mesh::PrimitiveTopology;

use super::*;

fn make_autosprite_quad() -> (Q3DeformedSurface, Mesh) {
    let quad = vec![
        glam::Vec3::new(0.0, -16.0, 16.0),
        glam::Vec3::new(0.0, 16.0, 16.0),
        glam::Vec3::new(0.0, 16.0, -16.0),
        glam::Vec3::new(0.0, -16.0, -16.0),
    ];
    let bevy_pos: Vec<[f32; 3]> = quad.iter().map(|&p| et_to_bevy_pos(p).to_array()).collect();
    let mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, bevy_pos)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[1.0_f32, 0.0, 0.0]; 4]);
    let surface = Q3DeformedSurface {
        deforms: vec![DeformVertexes::AutoSprite],
        et_positions: quad,
        et_normals: vec![glam::Vec3::X; 4],
        uvs: vec![
            glam::Vec2::new(0.0, 0.0),
            glam::Vec2::new(1.0, 0.0),
            glam::Vec2::new(1.0, 1.0),
            glam::Vec2::new(0.0, 1.0),
        ],
        quads: vec![0],
    };
    (surface, mesh)
}

#[test]
fn autosprite_view_epsilon_suppresses_sub_epsilon_jitter_and_rebuilds_on_real_turn() {
    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<Assets<Mesh>>()
        .add_systems(Update, update_q3_deforms_system);

    let (surface, mesh) = make_autosprite_quad();
    let handle = app.world_mut().resource_mut::<Assets<Mesh>>().add(mesh);
    app.world_mut()
        .spawn((surface, Mesh3d(handle.clone()), ViewVisibility::VISIBLE));
    let cam = app
        .world_mut()
        .spawn((Camera3d::default(), GlobalTransform::IDENTITY))
        .id();

    // First update writes the initial camera-facing stamp.
    app.update();
    let ticks_initial = app
        .world()
        .get_resource_change_ticks::<Assets<Mesh>>()
        .expect("ticks")
        .changed;

    // Sub-epsilon yaw jitter (0.0002 rad < AUTOSPRITE_VIEW_AXIS_EPSILON = 1e-3) must NOT
    // mutate `Assets<Mesh>` or trigger a GPU vertex re-upload.
    app.world_mut()
        .entity_mut(cam)
        .insert(GlobalTransform::from(Transform::from_rotation(
            Quat::from_rotation_y(0.0002),
        )));
    app.update();
    let ticks_after_jitter = app
        .world()
        .get_resource_change_ticks::<Assets<Mesh>>()
        .expect("ticks")
        .changed;
    assert_eq!(
        ticks_initial, ticks_after_jitter,
        "sub-epsilon camera jitter must not rebuild autosprite mesh"
    );

    // Genuine camera turn (0.25 rad >> epsilon) must rebuild and mutate `Assets<Mesh>`.
    app.world_mut()
        .entity_mut(cam)
        .insert(GlobalTransform::from(Transform::from_rotation(
            Quat::from_rotation_y(0.25),
        )));
    app.update();
    let ticks_after_turn = app
        .world()
        .get_resource_change_ticks::<Assets<Mesh>>()
        .expect("ticks")
        .changed;
    assert_ne!(
        ticks_after_jitter, ticks_after_turn,
        "real camera turn must rebuild autosprite mesh"
    );
}

#[test]
fn model_deform_skips_redundant_writes_within_same_time_bucket_and_tracks_reposing() {
    let deforms = [DeformVertexes::Wave {
        div: 100.0,
        wave: WaveForm {
            func: WaveFunc::Sin,
            base: 0.0,
            amplitude: 4.0,
            phase: 0.0,
            freq: 1.0,
        },
    }];
    let rest = [
        glam::Vec3::new(0.0, 0.0, 0.0),
        glam::Vec3::new(32.0, 0.0, 0.0),
    ];
    let surface =
        Q3DeformedSurface::for_model(&deforms, &rest, &[glam::Vec3::Z; 2], &[glam::Vec2::ZERO; 2])
            .expect("wave deform animates");

    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(
        Mesh::ATTRIBUTE_POSITION,
        rest.iter()
            .map(|&p| et_to_bevy_pos(p).to_array())
            .collect::<Vec<_>>(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0_f32, 1.0, 0.0]; 2]);

    let mut model_deform = Q3ModelDeform::new(surface);
    let mut pos_scratch = Vec::new();
    let mut nrm_scratch = Vec::new();

    // First write at t = 0.100 s populates the mesh and dirty key.
    assert!(model_deform.needs_update(&mesh, 0.100, DEFORM_NEAR_HZ));
    assert!(model_deform.apply_if_dirty(
        &mut mesh,
        0.100,
        DEFORM_NEAR_HZ,
        &mut pos_scratch,
        &mut nrm_scratch,
    ));

    // Sub-bucket step (+2 ms, still inside 60 Hz bucket 6) skips without rewriting.
    assert!(!model_deform.needs_update(&mesh, 0.102, DEFORM_NEAR_HZ));
    assert!(!model_deform.apply_if_dirty(
        &mut mesh,
        0.102,
        DEFORM_NEAR_HZ,
        &mut pos_scratch,
        &mut nrm_scratch,
    ));

    // Advancing into the next quantized bucket (+20 ms -> bucket 7) re-evaluates in-place.
    assert!(model_deform.needs_update(&mesh, 0.120, DEFORM_NEAR_HZ));
    assert!(model_deform.apply_if_dirty(
        &mut mesh,
        0.120,
        DEFORM_NEAR_HZ,
        &mut pos_scratch,
        &mut nrm_scratch,
    ));

    // External re-posing within the exact same time bucket is detected via position digest.
    if let Some(VertexAttributeValues::Float32x3(buf)) =
        mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
    {
        buf[0] = [10.0, 20.0, 30.0];
    }
    assert!(model_deform.needs_update(&mesh, 0.120, DEFORM_NEAR_HZ));
    assert!(model_deform.apply_if_dirty(
        &mut mesh,
        0.120,
        DEFORM_NEAR_HZ,
        &mut pos_scratch,
        &mut nrm_scratch,
    ));
}

#[test]
fn world_deform_gates_by_distance_cadence_and_visibility_without_mutating_mesh() {
    assert_eq!(deform_cadence_for_dist_sq(0.0), Some(DEFORM_NEAR_HZ));
    assert_eq!(
        deform_cadence_for_dist_sq(2000.0 * 2000.0),
        Some(DEFORM_FAR_HZ)
    );
    assert_eq!(deform_cadence_for_dist_sq(5000.0 * 5000.0), None);

    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<Assets<Mesh>>()
        .add_systems(Update, update_q3_deforms_system);

    let mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0_f32, 0.0, 0.0]]);
    let handle = app.world_mut().resource_mut::<Assets<Mesh>>().add(mesh);
    let surface = Q3DeformedSurface {
        deforms: vec![DeformVertexes::Move {
            offset: glam::Vec3::new(0.0, 0.0, 8.0),
            wave: WaveForm {
                func: WaveFunc::Sin,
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

    // Spawn camera at origin and deformed batch beyond DEFORM_MAX_DISTANCE_SQ (5000 units).
    app.world_mut()
        .spawn((Camera3d::default(), GlobalTransform::IDENTITY));
    app.world_mut().spawn((
        surface,
        Mesh3d(handle),
        GlobalTransform::from(Transform::from_xyz(5000.0, 0.0, 0.0)),
        ViewVisibility::VISIBLE,
    ));

    let ticks_before = app
        .world()
        .get_resource_change_ticks::<Assets<Mesh>>()
        .expect("ticks")
        .changed;
    app.update();
    let ticks_after = app
        .world()
        .get_resource_change_ticks::<Assets<Mesh>>()
        .expect("ticks")
        .changed;
    assert_eq!(
        ticks_before, ticks_after,
        "out-of-range deformed batch must never call Assets<Mesh>::get_mut"
    );
}
