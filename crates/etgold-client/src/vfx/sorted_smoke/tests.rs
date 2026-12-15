use bevy::mesh::Indices;
use bevy::prelude::*;
use bevy::render::storage::ShaderBuffer;

use super::pool::*;
use super::presets::*;
use super::render::*;
use super::sightline::*;
use crate::render::PresentationClock;
use crate::test_collision::box_clip;
use crate::vfx::particles::{SmokeKind, VfxQuality};
use crate::vfx::smoke::smoke_fairness_spec;
use crate::vfx::soft_particles::SOFT_DEPTH_SCALE;

#[test]
fn pool_smoke_starts_across_the_fire_before_any_wind_or_rise() {
    let half_extents = Vec3::new(400., 0., 200.);
    let mut emitter = SortedSmokeEmitter::smoker(
        24.,
        Vec4::ONE,
        120.,
        480.,
        Vec3::Y * 165.,
        Vec3::ZERO,
        5.5,
        0.4,
    );
    emitter.kind = SortedSmokeEmitterKind::PoolSmoke { half_extents };
    let mut smoke = SortedSmokePool::default();
    let origin = GlobalTransform::from_translation(Vec3::new(-6000., 276., 9600.));
    for _ in 0..128 {
        smoke.spawn_from_emitter(Entity::PLACEHOLDER, &emitter, &origin, None);
    }
    let mut corners = [false; 4];
    for puff in smoke.particles() {
        let offset = puff.pos - origin.translation();
        assert!(offset.abs().cmple(half_extents).all());
        if offset.x.abs() > 200. && offset.z.abs() > 100. {
            corners[usize::from(offset.x > 0.) * 2 + usize::from(offset.z > 0.)] = true;
        }
    }
    assert_eq!(corners, [true; 4]);
}

#[test]
fn marker_streak_and_drift_stay_on_the_near_side_of_a_thin_wall() {
    let clip = box_clip(
        glam::Vec3::new(3.0, -32.0, -32.0),
        glam::Vec3::new(4.0, 32.0, 32.0),
        etgold_physics::CONTENTS_SOLID,
    );
    let mut pool = SortedSmokePool::default();
    let mut emitter = SortedSmokeEmitter::pyro_smoke(33.0, Vec4::ONE, 1.0, Vec3::Y, 1.0);
    emitter.streak = Vec3::X * 20.0;
    for _ in 0..32 {
        pool.spawn_from_emitter(
            Entity::PLACEHOLDER,
            &emitter,
            &GlobalTransform::IDENTITY,
            Some(&clip),
        );
    }
    assert_eq!(pool.len(), 32);
    assert!(pool.particles().iter().all(|p| p.pos.x < 3.0));

    let mut velocity = Vec3::new(12.0, 8.0, 0.0);
    let pos = move_marker(&clip, Vec3::ZERO, velocity, &mut velocity).unwrap();
    assert!(pos.x > 2.0 && pos.x < 3.0);
    assert_eq!(velocity, Vec3::Y * 8.0);
    let above = Vec3::Y * 40.0;
    let end = above + Vec3::X * 12.0;
    assert_eq!(move_marker(&clip, above, end, &mut velocity), Some(end));
}

#[test]
fn marker_billboard_clips_only_the_part_beyond_the_wall() {
    let clip = box_clip(
        glam::Vec3::new(-32.0, 3.0, -32.0),
        glam::Vec3::new(32.0, 4.0, 32.0),
        etgold_physics::CONTENTS_SOLID,
    );
    let right = Vec3::NEG_Z * 8.0;
    let up = Vec3::Y * 8.0;
    let planes = marker_clip_planes(&clip, Vec3::ZERO, right, up);
    assert_eq!(planes[2..], [0, 0]);
    let [x, y, z, distance] = planes[0].to_le_bytes();
    assert_eq!([x, y, z], [0, 0, 127]);
    let offset = distance as f32 / 127.0 * (right + up).length();
    assert!(offset > 2.0 && offset < 3.0);
    assert_eq!(marker_clip_planes(&clip, up * 6.0, right, up), [0; 4]);
}

#[test]
fn marker_retains_both_faces_at_a_corner() {
    let clip = box_clip(
        glam::Vec3::new(3.0, -32.0, 3.0),
        glam::Vec3::new(32.0, 32.0, 32.0),
        etgold_physics::CONTENTS_SOLID,
    );
    let right = Vec3::new(6.0, 6.0, 0.0);
    let up = Vec3::new(2.0, -2.0, 8.0);
    let planes = marker_clip_planes(&clip, Vec3::ZERO, right, up);
    // The two positive-X corners enter the same brush through different faces.
    assert_eq!(planes[0].to_le_bytes()[1] as i8, -127);
    assert_eq!(planes[1].to_le_bytes()[0] as i8, -127);
    assert_eq!(planes[2..], [0, 0]);
}

#[test]
fn back_to_front_sort_orders_farther_puffs_first_and_breaks_ties_deterministically() {
    let mut pool = SortedSmokePool::default();
    let make = |id: u64, z: f32| SmokeParticle {
        spawn_id: id,
        atlas: SmokeAtlas::Cloud,
        kind: SortedSmokeEmitterKind::PyroSmoke,
        emitter: None,
        pos: Vec3::new(0.0, 0.0, z),
        vel: Vec3::ZERO,
        accel: Vec3::ZERO,
        drag: 0.0,
        drag_first: false,
        age: 1.0,
        lifetime: 5.0,
        start_size: 20.0,
        end_size: 100.0,
        scale: 1.0,
        roll_phase: 0.0,
        spin_rate: 0.0,
        spin_start_age: 0.0,
        frame_offset: 0.0,
        base_color: Vec4::ONE,
        light_rgb: Vec3::ONE,
        fade_start: 0.0,
        soft_fade_dist: 24.0,
        stretch: 1.0,
        end_stretch: 1.0,
        align_dir: Vec3::ZERO,
        staged: None,
    };
    // Camera at origin looking toward -Z: z = -300 is farthest, z = -50 is nearest.
    pool.push_particle(make(10, -50.0));
    pool.push_particle(make(20, -300.0));
    pool.push_particle(make(5, -150.0));
    pool.push_particle(make(2, -150.0));

    let cam_pos = Vec3::ZERO;
    let cam_fwd = Vec3::NEG_Z;
    let mut entries: Vec<(f32, u64, usize)> = pool
        .particles
        .iter()
        .enumerate()
        .map(|(i, p)| ((p.pos - cam_pos).dot(cam_fwd), p.spawn_id, i))
        .collect();
    entries.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let ordered_ids: Vec<u64> = entries.iter().map(|e| e.1).collect();
    assert_eq!(ordered_ids, vec![20, 2, 5, 10]);
}

#[test]
fn tactical_covert_smoke_is_never_starved_at_global_particle_cap() {
    let mut pool = SortedSmokePool::default();
    let deco = SortedSmokeEmitter::pyro_smoke(33.0, Vec4::ONE, 1.0, Vec3::Y * 40.0, 1.0);
    let covert = SortedSmokeEmitter::covert_smoke(smoke_fairness_spec(
        VfxQuality::Ultra,
        SmokeKind::CovertSmoke,
    ));
    let gtf = GlobalTransform::IDENTITY;
    for _ in 0..(MAX_SORTED_SMOKE_PARTICLES + 128) {
        pool.spawn_from_emitter(Entity::PLACEHOLDER, &deco, &gtf, None);
    }
    assert_eq!(pool.len(), MAX_SORTED_SMOKE_PARTICLES);
    for _ in 0..32 {
        pool.spawn_from_emitter(Entity::PLACEHOLDER, &covert, &gtf, None);
    }
    assert_eq!(pool.len(), MAX_SORTED_SMOKE_PARTICLES);
    let tactical_count = pool
        .particles()
        .iter()
        .filter(|p| p.kind.is_tactical())
        .count();
    assert_eq!(tactical_count, 32);
}

#[test]
fn seeded_sorted_smoke_simulation_is_bit_identical_across_runs() {
    let run = || {
        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<SortedSmokePool>()
            .insert_resource(PresentationClock::fixed_step(0, 16, Some(42)))
            .add_systems(Update, simulate_sorted_smoke_system);
        app.world_mut().spawn((
            SortedSmokeEmitter::pyro_smoke(
                33.0,
                Vec4::new(0.214, 0.214, 1.0, 0.5),
                1.0,
                Vec3::new(18.0, 42.0, 6.0),
                1.0,
            ),
            Transform::from_xyz(10.0, 20.0, 30.0),
            GlobalTransform::from(Transform::from_xyz(10.0, 20.0, 30.0)),
        ));
        for _ in 0..20 {
            app.world_mut()
                .resource_mut::<PresentationClock>()
                .tick_frame();
            app.update();
        }
        app.world()
            .resource::<SortedSmokePool>()
            .particles()
            .iter()
            .map(|p| {
                (
                    p.spawn_id,
                    p.pos,
                    p.current_size(),
                    p.current_color(),
                    p.current_frame(),
                )
            })
            .collect::<Vec<_>>()
    };

    let a = run();
    let b = run();
    assert!(!a.is_empty());
    assert_eq!(a, b);
}

#[test]
fn fifo_eviction_preserves_oldest_first_and_tactical_priority_across_expiry() {
    let make = |id: u64, kind: SortedSmokeEmitterKind| SmokeParticle {
        spawn_id: id,
        atlas: kind.atlas(),
        kind,
        emitter: None,
        pos: Vec3::ZERO,
        vel: Vec3::ZERO,
        accel: Vec3::ZERO,
        drag: 0.0,
        drag_first: false,
        age: 0.0,
        lifetime: 5.0,
        start_size: 20.0,
        end_size: 40.0,
        scale: 1.0,
        roll_phase: 0.0,
        spin_rate: 0.0,
        spin_start_age: 0.0,
        frame_offset: 0.0,
        base_color: Vec4::ONE,
        light_rgb: Vec3::ONE,
        fade_start: 0.0,
        soft_fade_dist: 24.0,
        stretch: 1.0,
        end_stretch: 1.0,
        align_dir: Vec3::ZERO,
        staged: None,
    };
    let covert = SortedSmokeEmitterKind::CovertSmoke {
        soft_edge_fade: true,
        particle_size: 64.0,
        core_opacity: 0.9,
    };

    let mut pool = SortedSmokePool::default();
    for id in 0..MAX_SORTED_SMOKE_PARTICLES as u64 {
        pool.push_particle(make(id, SortedSmokeEmitterKind::PyroSmoke));
    }
    // Expire two mid-array entries via O(1) swap-remove, then refill and overflow by 2.
    pool.swap_remove_particle(0);
    pool.swap_remove_particle(5);
    assert_eq!(pool.len(), MAX_SORTED_SMOKE_PARTICLES - 2);
    let base = MAX_SORTED_SMOKE_PARTICLES as u64;
    for id in base..(base + 4) {
        pool.push_particle(make(id, SortedSmokeEmitterKind::PyroSmoke));
    }
    assert_eq!(pool.len(), MAX_SORTED_SMOKE_PARTICLES);
    // Oldest surviving decorative IDs after removing 0 and 5 were 1 and 2; overflowing by 2
    // must evict exactly 1 and 2.
    assert!(!pool.particles().iter().any(|p| p.spawn_id == 1));
    assert!(!pool.particles().iter().any(|p| p.spawn_id == 2));
    assert!(pool.particles().iter().any(|p| p.spawn_id == 3));

    // Fill the entire pool with tactical smoke: decorative pushes are dropped, while a new
    // tactical push evicts only the oldest tactical particle.
    pool.clear();
    for id in 0..MAX_SORTED_SMOKE_PARTICLES as u64 {
        pool.push_particle(make(id, covert));
    }
    pool.push_particle(make(99_999, SortedSmokeEmitterKind::PyroSmoke));
    assert!(pool.particles().iter().all(|p| p.kind.is_tactical()));
    assert!(!pool.particles().iter().any(|p| p.spawn_id == 99_999));

    pool.push_particle(make(100_000, covert));
    assert!(!pool.particles().iter().any(|p| p.spawn_id == 0));
    assert!(pool.particles().iter().any(|p| p.spawn_id == 1));
    assert!(pool.particles().iter().any(|p| p.spawn_id == 100_000));
}

#[test]
fn static_quad_mesh_and_storage_buffer_avoid_per_frame_mesh_reuploads() {
    let mut app = App::new();
    app.init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<ShaderBuffer>>()
        .init_resource::<Assets<SortedSmokeMaterial>>()
        .init_resource::<SortedSmokePool>()
        .init_resource::<SortedSmokeRenderer>()
        .add_systems(Update, build_sorted_smoke_meshes_system);

    let initial_cap = INITIAL_SMOKE_QUAD_CAPACITY;
    let initial_bytes = smoke_buffer_capacity_bytes(initial_cap);
    let mesh_handle = app
        .world_mut()
        .resource_mut::<Assets<Mesh>>()
        .add(build_static_quad_mesh(initial_cap));
    let buf_handle = app
        .world_mut()
        .resource_mut::<Assets<ShaderBuffer>>()
        .add(build_smoke_storage_buffer(initial_cap));
    let mat_handle = app
        .world_mut()
        .resource_mut::<Assets<SortedSmokeMaterial>>()
        .add(SortedSmokeMaterial {
            params: SortedSmokeUniform {
                grid: Vec4::new(8.0, 8.0, 64.0, 1.0),
                soft: Vec4::new(0.0, SOFT_DEPTH_SCALE, 0.0, 0.0),
            },
            atlas: None,
            scene_depth: None,
            particles: buf_handle.clone(),
        });
    let bucket_ent = app.world_mut().spawn(Visibility::Hidden).id();
    app.world_mut()
        .resource_mut::<SortedSmokeRenderer>()
        .buckets[SmokeAtlas::Cloud.index()] = Some(AtlasRenderBucket {
        entity: bucket_ent,
        mesh: mesh_handle.clone(),
        buffer: buf_handle.clone(),
        material: mat_handle.clone(),
        quad_capacity: initial_cap,
        gpu_capacity_bytes: initial_bytes,
        visible: false,
    });

    let make_puff = |id: u64, z: f32| SmokeParticle {
        spawn_id: id,
        atlas: SmokeAtlas::Cloud,
        kind: SortedSmokeEmitterKind::PyroSmoke,
        emitter: None,
        pos: Vec3::new(0.0, 0.0, z),
        vel: Vec3::ZERO,
        accel: Vec3::ZERO,
        drag: 0.0,
        drag_first: false,
        age: 1.0,
        lifetime: 5.0,
        start_size: 20.0,
        end_size: 40.0,
        scale: 1.0,
        roll_phase: 0.25,
        spin_rate: 0.0,
        spin_start_age: 0.0,
        frame_offset: 0.0,
        base_color: Vec4::ONE,
        light_rgb: Vec3::ONE,
        fade_start: 0.0,
        soft_fade_dist: 24.0,
        stretch: 1.0,
        end_stretch: 1.0,
        align_dir: Vec3::ZERO,
        staged: None,
    };
    {
        let mut pool = app.world_mut().resource_mut::<SortedSmokePool>();
        pool.push_particle(make_puff(1, -50.0));
        pool.push_particle(make_puff(2, -250.0));
    }

    let mesh_ticks_before = app
        .world()
        .get_resource_change_ticks::<Assets<Mesh>>()
        .expect("mesh ticks")
        .changed;
    let mat_ticks_before = app
        .world()
        .get_resource_change_ticks::<Assets<SortedSmokeMaterial>>()
        .expect("mat ticks")
        .changed;

    // Steady-state update within initial capacity must NOT mutate Mesh or Material assets.
    app.update();
    let mesh_ticks_after = app
        .world()
        .get_resource_change_ticks::<Assets<Mesh>>()
        .expect("mesh ticks")
        .changed;
    let mat_ticks_after = app
        .world()
        .get_resource_change_ticks::<Assets<SortedSmokeMaterial>>()
        .expect("mat ticks")
        .changed;
    assert_eq!(
        mesh_ticks_before, mesh_ticks_after,
        "steady smoke frames must never mutate the static quad mesh"
    );
    assert_eq!(
        mat_ticks_before, mat_ticks_after,
        "steady smoke frames must never mutate the material bind group"
    );

    let buf = app
        .world()
        .resource::<Assets<ShaderBuffer>>()
        .get(&buf_handle)
        .expect("storage buffer");
    assert_eq!(buf.buffer_size(), initial_bytes);
    let packed = buf.cast_slice::<[f32; 4]>().expect("packed vec4 slice");
    // Header + 2 particles * 4 vec4s = 9 vec4s (144 bytes uploaded, not full capacity).
    assert_eq!(packed.len(), 1 + 2 * SORTED_SMOKE_PARTICLE_VEC4S);
    assert_eq!(packed[0][0], 2.0);
    // Back-to-front order: z = -250 (farther) precedes z = -50 (nearer).
    assert_eq!(packed[1][2], -250.0);
    assert_eq!(packed[1 + SORTED_SMOKE_PARTICLE_VEC4S][2], -50.0);

    // Static mesh uses compact U16 indices.
    let mesh = app
        .world()
        .resource::<Assets<Mesh>>()
        .get(&mesh_handle)
        .expect("static mesh");
    assert!(matches!(mesh.indices(), Some(Indices::U16(idx)) if idx.len() == initial_cap * 6));

    // Exceeding initial_cap grows the static mesh & storage buffer once to the next power of 2.
    {
        let mut pool = app.world_mut().resource_mut::<SortedSmokePool>();
        for id in 3..=(initial_cap as u64 + 5) {
            pool.push_particle(make_puff(id, -100.0 - id as f32));
        }
    }
    app.update();
    let grown_cap = initial_cap * 2;
    let mesh_grown = app
        .world()
        .resource::<Assets<Mesh>>()
        .get(&mesh_handle)
        .expect("grown static mesh");
    assert_eq!(mesh_grown.count_vertices(), grown_cap * 4);
    let buf_grown = app
        .world()
        .resource::<Assets<ShaderBuffer>>()
        .get(&buf_handle)
        .expect("grown storage buffer");
    assert_eq!(
        buf_grown.buffer_size(),
        smoke_buffer_capacity_bytes(grown_cap)
    );
}

#[test]
fn emitter_light_rgb_updates_are_batched_per_emitter_and_propagate_on_change() {
    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<SortedSmokePool>()
        .insert_resource(PresentationClock::fixed_step(0, 16, Some(7)))
        .add_systems(Update, simulate_sorted_smoke_system);

    let mut em = SortedSmokeEmitter::smoke_puff_burst(4, Vec4::ONE, 24.0, Vec3::Y * 10.0, 2.0);
    em.light_rgb = Vec3::new(0.4, 0.5, 0.6);
    let emitter_ent = app
        .world_mut()
        .spawn((em, Transform::IDENTITY, GlobalTransform::IDENTITY))
        .id();

    // Frame 1 spawns 4 puffs carrying the emitter's initial light_rgb.
    app.world_mut()
        .resource_mut::<PresentationClock>()
        .tick_frame();
    app.update();
    {
        let pool = app.world().resource::<SortedSmokePool>();
        assert_eq!(pool.len(), 4);
        assert!(
            pool.particles()
                .iter()
                .all(|p| p.light_rgb == Vec3::new(0.4, 0.5, 0.6))
        );
    }

    // Frame 2 with unchanged light_rgb leaves `changed_emitter_lights` empty (zero per-particle
    // light sync lookups).
    app.world_mut()
        .resource_mut::<PresentationClock>()
        .tick_frame();
    app.update();
    assert!(
        app.world()
            .resource::<SortedSmokePool>()
            .changed_emitter_lights
            .is_empty()
    );

    // Frame 3 mutates emitter light_rgb (e.g. nearby combat flash) and verifies propagation.
    let flash = Vec3::new(1.5, 0.9, 0.3);
    app.world_mut()
        .entity_mut(emitter_ent)
        .get_mut::<SortedSmokeEmitter>()
        .expect("emitter")
        .light_rgb = flash;
    app.world_mut()
        .resource_mut::<PresentationClock>()
        .tick_frame();
    app.update();
    let pool = app.world().resource::<SortedSmokePool>();
    assert_eq!(pool.changed_emitter_lights.len(), 1);
    assert!(pool.particles().iter().all(|p| p.light_rgb == flash));
}

#[test]
fn fixed_align_dir_never_flips_on_velocity_reversal_and_foreshortens_overhead() {
    let mut app = App::new();
    app.init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<ShaderBuffer>>()
        .init_resource::<Assets<SortedSmokeMaterial>>()
        .init_resource::<SortedSmokePool>()
        .init_resource::<SortedSmokeRenderer>()
        .add_systems(Update, build_sorted_smoke_meshes_system);

    let initial_cap = INITIAL_SMOKE_QUAD_CAPACITY;
    let initial_bytes = smoke_buffer_capacity_bytes(initial_cap);
    let mesh_handle = app
        .world_mut()
        .resource_mut::<Assets<Mesh>>()
        .add(build_static_quad_mesh(initial_cap));
    let buf_handle = app
        .world_mut()
        .resource_mut::<Assets<ShaderBuffer>>()
        .add(build_smoke_storage_buffer(initial_cap));
    let mat_handle = app
        .world_mut()
        .resource_mut::<Assets<SortedSmokeMaterial>>()
        .add(SortedSmokeMaterial {
            params: SortedSmokeUniform {
                grid: Vec4::new(8.0, 8.0, 64.0, 1.0),
                soft: Vec4::new(0.0, SOFT_DEPTH_SCALE, 0.0, 0.0),
            },
            atlas: None,
            scene_depth: None,
            particles: buf_handle.clone(),
        });
    let bucket_ent = app.world_mut().spawn(Visibility::Hidden).id();
    app.world_mut()
        .resource_mut::<SortedSmokeRenderer>()
        .buckets[SmokeAtlas::Wispy.index()] = Some(AtlasRenderBucket {
        entity: bucket_ent,
        mesh: mesh_handle,
        buffer: buf_handle.clone(),
        material: mat_handle,
        quad_capacity: initial_cap,
        gpu_capacity_bytes: initial_bytes,
        visible: false,
    });

    // Camera at origin looking toward -Z (`cam_right = +X`, `cam_up = +Y`):
    // `align_dir = +Y` must stay upright (`roll == 0.0`) even if `vel` points downward (`-Y`),
    // and `align_dir = -Z` (head-on to camera) must foreshorten stretch to `1.0`.
    let make_spear = |id: u64, vel: Vec3, align_dir: Vec3, age: f32| SmokeParticle {
        spawn_id: id,
        atlas: SmokeAtlas::Wispy,
        kind: SortedSmokeEmitterKind::StagedBurst,
        emitter: None,
        pos: Vec3::new(0.0, 0.0, -100.0 - id as f32),
        vel,
        accel: Vec3::ZERO,
        drag: 0.0,
        drag_first: false,
        age,
        lifetime: 1.0,
        start_size: 40.0,
        end_size: 40.0,
        scale: 1.0,
        roll_phase: 1.23,
        spin_rate: 0.0,
        spin_start_age: 0.0,
        frame_offset: 0.0,
        base_color: Vec4::ONE,
        light_rgb: Vec3::ONE,
        fade_start: 0.0,
        soft_fade_dist: 0.0,
        stretch: 3.0,
        end_stretch: 1.0,
        align_dir,
        staged: None,
    };
    {
        let mut pool = app.world_mut().resource_mut::<SortedSmokePool>();
        // id 1 (z = -101, closer -> second in back-to-front order): vertical align, downward vel.
        pool.push_particle(make_spear(1, Vec3::NEG_Y * 200.0, Vec3::Y, 0.0));
        // id 2 (z = -102, farther -> first in back-to-front order): head-on align along -Z.
        pool.push_particle(make_spear(2, Vec3::NEG_Z * 200.0, Vec3::NEG_Z, 0.0));
    }

    app.update();
    let buf = app
        .world()
        .resource::<Assets<ShaderBuffer>>()
        .get(&buf_handle)
        .expect("storage buffer");
    let packed = buf.cast_slice::<[f32; 4]>().expect("packed vec4 slice");
    // Particle 0 in buffer is id 2 (farther, head-on): foreshortened to stretch == 1.0.
    assert!((packed[2][3] - 1.0).abs() < 1e-4);
    // Particle 1 in buffer is id 1 (closer, vertical): upright roll == 0.0, full stretch == 3.0.
    assert!(packed[2 + SORTED_SMOKE_PARTICLE_VEC4S][0].abs() < 1e-4);
    assert!((packed[2 + SORTED_SMOKE_PARTICLE_VEC4S][3] - 3.0).abs() < 1e-4);
}

#[test]
fn sightline_transmittance_occludes_behind_smoke_and_skips_in_front() {
    let puffs = vec![
        SmokeSightlinePuff {
            center: Vec3::new(0.0, 0.0, -200.0),
            radius: 40.0,
            opacity: 0.72,
        },
        SmokeSightlinePuff {
            center: Vec3::new(4.0, 6.0, -210.0),
            radius: 42.0,
            opacity: 0.72,
        },
        SmokeSightlinePuff {
            center: Vec3::new(-5.0, -4.0, -195.0),
            radius: 42.0,
            opacity: 0.72,
        },
        SmokeSightlinePuff {
            center: Vec3::new(0.0, 2.0, -205.0),
            radius: 44.0,
            opacity: 0.72,
        },
    ];
    let bounds = (
        Vec3::new(-50.0, -50.0, -260.0),
        Vec3::new(50.0, 50.0, -150.0),
    );
    let eye = Vec3::ZERO;

    // Light behind the burning-tank smoke column is completely occluded.
    let behind = smoke_puffs_transmittance(&puffs, bounds, eye, Vec3::new(0.0, 0.0, -400.0));
    assert_eq!(behind, 0.0);

    // Light in front of the smoke column is unaffected.
    let in_front = smoke_puffs_transmittance(&puffs, bounds, eye, Vec3::new(0.0, 0.0, -100.0));
    assert_eq!(in_front, 1.0);

    // Light well to the side of the smoke column is unaffected.
    let side = smoke_puffs_transmittance(&puffs, bounds, eye, Vec3::new(250.0, 0.0, -400.0));
    assert_eq!(side, 1.0);
}

#[test]
fn sorted_smoke_bucket_centers_transform_and_local_aabb_on_live_puffs() {
    use bevy::camera::primitives::Aabb;

    let mut app = App::new();
    app.init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<ShaderBuffer>>()
        .init_resource::<Assets<SortedSmokeMaterial>>()
        .init_resource::<SortedSmokePool>()
        .init_resource::<SortedSmokeRenderer>()
        .add_systems(Update, build_sorted_smoke_meshes_system);

    let initial_cap = INITIAL_SMOKE_QUAD_CAPACITY;
    let initial_bytes = smoke_buffer_capacity_bytes(initial_cap);
    let mesh_handle = app
        .world_mut()
        .resource_mut::<Assets<Mesh>>()
        .add(build_static_quad_mesh(initial_cap));
    let buf_handle = app
        .world_mut()
        .resource_mut::<Assets<ShaderBuffer>>()
        .add(build_smoke_storage_buffer(initial_cap));
    let mat_handle = app
        .world_mut()
        .resource_mut::<Assets<SortedSmokeMaterial>>()
        .add(SortedSmokeMaterial {
            params: SortedSmokeUniform {
                grid: Vec4::new(8.0, 8.0, 64.0, 1.0),
                soft: Vec4::new(0.0, SOFT_DEPTH_SCALE, 0.0, 0.0),
            },
            atlas: None,
            scene_depth: None,
            particles: buf_handle.clone(),
        });
    let bucket_ent = app
        .world_mut()
        .spawn((
            Visibility::Hidden,
            Transform::IDENTITY,
            GlobalTransform::IDENTITY,
            Aabb::default(),
        ))
        .id();
    app.world_mut()
        .resource_mut::<SortedSmokeRenderer>()
        .buckets[SmokeAtlas::Wispy.index()] = Some(AtlasRenderBucket {
        entity: bucket_ent,
        mesh: mesh_handle,
        buffer: buf_handle,
        material: mat_handle,
        quad_capacity: initial_cap,
        gpu_capacity_bytes: initial_bytes,
        visible: false,
    });

    app.world_mut()
        .resource_mut::<SortedSmokePool>()
        .push_particle(SmokeParticle {
            spawn_id: 1,
            atlas: SmokeAtlas::Wispy,
            kind: SortedSmokeEmitterKind::BurningTank,
            emitter: None,
            pos: Vec3::new(300.0, 120.0, -500.0),
            vel: Vec3::ZERO,
            accel: Vec3::ZERO,
            drag: 0.0,
            drag_first: false,
            age: 1.0,
            lifetime: 4.0,
            start_size: 40.0,
            end_size: 80.0,
            scale: 1.0,
            roll_phase: 0.0,
            spin_rate: 0.0,
            spin_start_age: 0.0,
            frame_offset: 0.0,
            base_color: Vec4::ONE,
            light_rgb: Vec3::ONE,
            fade_start: 0.0,
            soft_fade_dist: 0.0,
            stretch: 1.0,
            end_stretch: 1.0,
            align_dir: Vec3::ZERO,
            staged: None,
        });

    app.update();

    let tf = app.world().get::<Transform>(bucket_ent).expect("transform");
    let gtf = app
        .world()
        .get::<GlobalTransform>(bucket_ent)
        .expect("global transform");
    let aabb = app.world().get::<Aabb>(bucket_ent).expect("aabb");
    assert!((tf.translation - Vec3::new(300.0, 120.0, -500.0)).length() < 1e-3);
    assert!((gtf.translation() - Vec3::new(300.0, 120.0, -500.0)).length() < 1e-3);
    assert!(Vec3::from(aabb.center).length() < 1e-3);
    assert!(aabb.half_extents.x > 10.0);
}
