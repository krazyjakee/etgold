use bevy::asset::RenderAssetUsages;
use bevy::image::ImageSampler;
use image::RgbaImage;

use super::assets::PROCEDURAL_BLOOD_VARIANTS;
use super::images::{
    MAX_DECAL_IMAGE_DIM, prepare_decal_rgba, procedural_blood_decal_image,
    validate_decal_image_dims,
};
use super::*;
use crate::vfx::mark_fragments::flat_mark;

#[test]
fn decals_expire_after_their_lifetime() {
    let mut pool = DecalPool::new(4);
    let gore = GoreSettings {
        mark_time_ms: 5000,
        ..GoreSettings::default()
    };
    let life = f64::from(gore.decal_lifetime_secs(DecalKind::BulletHole).unwrap());
    pool.push_with_expiry(
        Vec3::ZERO,
        Vec3::Y,
        3.0,
        DecalKind::BulletHole,
        None,
        Some(life),
    );
    pool.push(Vec3::ONE, Vec3::Y, 3.0, DecalKind::Footprint, None);
    assert!(pool.expire(4.99).is_empty());
    let removed = pool.expire(5.0);
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0].kind, DecalKind::BulletHole);
    assert_eq!(pool.len(), 1);
    // Expired slots no longer count as live decals.
    pool.push(Vec3::ONE, Vec3::Y, 3.0, DecalKind::Blood, None);
    pool.push(Vec3::ONE, Vec3::Y, 3.0, DecalKind::Blood, None);
    assert_eq!(pool.len(), 3);
}

#[test]
fn decal_pool_ring_buffer_wraps_and_evicts_oldest() {
    let mut pool = DecalPool::new(4);
    assert_eq!(pool.capacity(), 4);
    assert!(pool.is_empty());

    for i in 0..4 {
        let (slot, evicted) = pool.push(
            Vec3::new(i as f32, 0.0, 0.0),
            Vec3::Y,
            4.0,
            DecalKind::BulletHole,
            None,
        );
        assert_eq!(slot, i);
        assert!(evicted.is_none());
    }
    assert_eq!(pool.len(), 4);
    assert_eq!(pool.write_cursor(), 0);

    // 5th insertion wraps to slot 0 and evicts generation 1.
    let (slot, evicted) = pool.push(
        Vec3::new(99.0, 0.0, 0.0),
        Vec3::X,
        12.0,
        DecalKind::ScorchMark,
        None,
    );
    assert_eq!(slot, 0);
    let evicted = evicted.expect("slot 0 must be evicted on wrap");
    assert_eq!(evicted.generation, 1);
    assert_eq!(evicted.kind, DecalKind::BulletHole);
    assert_eq!(pool.len(), 4);
    assert_eq!(pool.write_cursor(), 1);
    assert_eq!(pool.get(0).expect("slot 0 occupied").generation, 5);
    assert_eq!(
        pool.get(0).expect("slot 0 occupied").kind,
        DecalKind::ScorchMark
    );
}

#[test]
fn decal_transform_offsets_along_normal_and_aligns_quad() {
    let pos = Vec3::new(10.0, 20.0, 30.0);
    let normal = Vec3::new(0.0, 0.0, -1.0);
    let tf = compute_decal_transform(pos, normal, 8.0, 3);

    // Offset strictly along surface normal to prevent z-fighting.
    let delta = tf.translation - pos;
    assert!(delta.dot(normal) >= DECAL_SURFACE_OFFSET);
    assert!((delta - normal * delta.dot(normal)).length() < 1e-5);

    // Local +Y of Plane3d quad must align with surface normal.
    let aligned_up = tf.rotation * Vec3::Y;
    assert!((aligned_up - normal).length() < 1e-4);
    assert!((tf.scale.x - 16.0).abs() < 1e-5);
    assert!((tf.scale.z - 16.0).abs() < 1e-5);
}

#[test]
fn decal_assets_cache_textured_alpha_materials_per_kind() {
    let mut app = App::new();
    app.init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<StandardMaterial>>()
        .init_resource::<Assets<Image>>()
        .add_systems(Startup, init_decal_assets);
    app.update();

    let assets = app.world().resource::<DecalAssets>();
    assert_eq!(assets.cached_material_count(), DecalKind::ALL.len());
    let materials = app.world().resource::<Assets<StandardMaterial>>();
    let images = app.world().resource::<Assets<Image>>();

    for kind in DecalKind::ALL {
        let h1 = assets.material_for(kind);
        let h2 = assets.material_for(kind);
        assert_eq!(h1, h2, "material handle for {kind:?} must be cached");
        let mat = materials.get(&h1).expect("material exists");
        assert_eq!(mat.alpha_mode, AlphaMode::Blend);
        let tex_handle = mat
            .base_color_texture
            .as_ref()
            .expect("decal must carry an alpha-masked texture, not a solid square");
        let img = images.get(tex_handle).expect("texture image exists");
        let data = img.data.as_ref().expect("image pixel buffer");
        // Corner pixel (0, 0) must be transparent so the quad never renders as a flat square.
        assert_eq!(data[3], 0, "corner pixel for {kind:?} must be transparent");
    }

    // Opaque luminance-masked JPEGs (e.g. burn_med_mrk.jpg) convert luminance into alpha.
    let mut jpg = RgbaImage::from_fn(2, 2, |x, _| {
        if x == 0 {
            image::Rgba([0, 0, 0, 255])
        } else {
            image::Rgba([240, 240, 240, 255])
        }
    });
    prepare_decal_rgba(&mut jpg, DecalKind::ScorchMark);
    assert_eq!(jpg.get_pixel(0, 0)[3], 0);
    assert!(jpg.get_pixel(1, 0)[3] > 200);

    // Blood decals expose multiple distinct variants and lift crushed dark-red stock TGAs.
    assert_eq!(assets.blood_variant_count(), PROCEDURAL_BLOOD_VARIANTS);
    assert_ne!(
        assets.material_for_slot(DecalKind::Blood, 0),
        assets.material_for_slot(DecalKind::Blood, 1)
    );
    let blood_img = procedural_blood_decal_image(0);
    assert_eq!(blood_img.texture_descriptor.size.width, 128);
    assert_eq!(blood_img.texture_descriptor.size.height, 128);
    assert_eq!(blood_img.texture_descriptor.mip_level_count, 8);
    match &blood_img.sampler {
        ImageSampler::Descriptor(desc) => assert_eq!(desc.anisotropy_clamp, 4),
        other => panic!("expected anisotropic descriptor sampler, got {other:?}"),
    }
    let blood_px = blood_img.data.as_ref().unwrap();
    assert_eq!(blood_px[3], 0, "blood corner must be transparent");
    let center_idx = ((64 * 128 + 64) * 4) as usize;
    assert!(blood_px[center_idx] > 40 && blood_px[center_idx + 3] > 180);

    let mut dark_tga = RgbaImage::from_fn(4, 4, |x, y| {
        if x == 0 && y == 0 {
            image::Rgba([0, 0, 0, 0])
        } else {
            image::Rgba([18, 0, 0, 240])
        }
    });
    prepare_decal_rgba(&mut dark_tga, DecalKind::Blood);
    assert_eq!(dark_tga.get_pixel(0, 0)[3], 0);
    assert!(
        dark_tga.get_pixel(2, 2)[0] >= 60,
        "crushed stock blood TGA must lift into a dark coagulated sRGB crimson"
    );
}

#[derive(Resource, Default)]
struct PvsChurn {
    added: usize,
    removed: usize,
}

fn count_pvs_churn(
    added: Query<(), Added<PvsCluster>>,
    mut removed: RemovedComponents<PvsCluster>,
    mut churn: ResMut<PvsChurn>,
) {
    churn.added += added.iter().count();
    churn.removed += removed.read().count();
}

/// Stand-in for `pvs_visibility_system` re-showing every PVS-visible batch.
fn force_pvs_visible(mut q: Query<&mut Visibility, With<PvsCluster>>) {
    for mut vis in &mut q {
        vis.set_if_neq(Visibility::Inherited);
    }
}

fn setup_decal_pool_app(capacity: usize) -> App {
    let mut app = App::new();
    app.init_resource::<Time>()
        .insert_resource(DecalPool::new(capacity))
        .insert_resource(GoreSettings {
            mark_time_ms: 1000,
            ..GoreSettings::default()
        })
        .init_resource::<PvsChurn>()
        .init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<StandardMaterial>>()
        .init_resource::<Assets<Image>>()
        .add_message::<SpawnDecalEvent>()
        .add_message::<LoadMapRequest>()
        .add_systems(Startup, init_decal_assets)
        .add_systems(
            Update,
            (
                count_pvs_churn,
                handle_spawn_decal_events,
                expire_decals,
                force_pvs_visible,
                hide_inactive_decals,
            )
                .chain(),
        );
    app.update();
    app
}

fn write_decals(app: &mut App, count: usize) {
    let mut messages = app.world_mut().resource_mut::<Messages<SpawnDecalEvent>>();
    for i in 0..count {
        messages.write(SpawnDecalEvent {
            pos: Vec3::new(i as f32 * 8.0, 0.0, 0.0),
            normal: Vec3::Y,
            radius: 3.0,
            kind: DecalKind::BulletHole,
            rotation: None,
        });
    }
}

fn decal_entities(app: &mut App) -> Vec<(Entity, PooledDecal, Visibility, bool)> {
    let mut q = app
        .world_mut()
        .query::<(Entity, &PooledDecal, &Visibility, Option<&PvsCluster>)>();
    q.iter(app.world())
        .map(|(e, state, vis, pvs)| (e, *state, *vis, pvs.is_some()))
        .collect()
}

#[test]
fn pooled_decal_reuse_never_churns_pvs_cluster() {
    let mut app = setup_decal_pool_app(4);
    write_decals(&mut app, 4);
    app.update();
    app.update();
    assert_eq!(app.world().resource::<PvsChurn>().added, 4);

    // Ring wrap reuses the four pooled entities in place for many more gunshots.
    for _ in 0..5 {
        write_decals(&mut app, 3);
        app.update();
    }
    app.update();
    let churn = app.world().resource::<PvsChurn>();
    assert_eq!(churn.added, 4, "pooled reuse must not re-add PvsCluster");
    assert_eq!(churn.removed, 0, "pooled reuse must not remove PvsCluster");
    let decals = decal_entities(&mut app);
    assert_eq!(decals.len(), 4);
    let all_active = decals.iter().all(|(_, s, _, pvs)| s.active && *pvs);
    assert!(all_active);

    // Expired decals stay hidden with PvsCluster attached even after a PVS re-show.
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(std::time::Duration::from_secs(2));
    app.update();
    app.update();
    let decals = decal_entities(&mut app);
    assert_eq!(decals.len(), 4);
    assert!(app.world().resource::<DecalPool>().is_empty());
    for (_, state, vis, has_pvs) in &decals {
        assert!(!state.active);
        assert_eq!(*vis, Visibility::Hidden);
        assert!(*has_pvs);
    }

    // Re-activating idle pooled decals still avoids any PvsCluster churn.
    write_decals(&mut app, 2);
    app.update();
    app.update();
    let churn = app.world().resource::<PvsChurn>();
    assert_eq!((churn.added, churn.removed), (4, 0));
    let decals = decal_entities(&mut app);
    assert_eq!(decals.len(), 4);
    assert_eq!(decals.iter().filter(|(_, s, _, _)| s.active).count(), 2);
    let idle_hidden = decals
        .iter()
        .all(|(_, s, vis, _)| s.active || *vis == Visibility::Hidden);
    assert!(idle_hidden);
}

#[test]
fn same_frame_decal_wrap_reuses_pending_entities_without_respawn() {
    let mut app = setup_decal_pool_app(2);
    // Five decals in one frame wrap a two-slot ring before any spawn command is applied.
    write_decals(&mut app, 5);
    app.update();
    app.update();
    let decals = decal_entities(&mut app);
    assert_eq!(
        decals.len(),
        2,
        "same-frame wrap must not spawn extra decals"
    );
    let all_live = decals
        .iter()
        .all(|(_, s, vis, pvs)| s.active && *vis == Visibility::Inherited && *pvs);
    assert!(all_live);
    assert_eq!(app.world().resource::<PvsChurn>().added, 2);
    assert_eq!(app.world().resource::<DecalPool>().len(), 2);
}

#[test]
fn decals_clear_across_map_transitions() {
    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<DecalPool>()
        .init_resource::<GoreSettings>()
        .init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<StandardMaterial>>()
        .init_resource::<Assets<Image>>()
        .add_message::<SpawnDecalEvent>()
        .add_message::<LoadMapRequest>()
        .add_systems(Startup, init_decal_assets)
        .add_systems(Update, (handle_spawn_decal_events, expire_decals).chain());

    app.update();
    app.world_mut()
        .resource_mut::<Messages<SpawnDecalEvent>>()
        .write(SpawnDecalEvent {
            pos: Vec3::new(10.0, 2.0, -5.0),
            normal: Vec3::Y,
            radius: 4.0,
            kind: DecalKind::BulletHoleMetal,
            rotation: None,
        });
    app.update();

    assert_eq!(app.world().resource::<DecalPool>().len(), 1);
    let decal_entity = app
        .world()
        .resource::<DecalPool>()
        .get(0)
        .and_then(|s| s.entity)
        .expect("spawned decal entity");
    assert!(app.world().get_entity(decal_entity).is_ok());

    // Switching maps via LoadMapRequest clears the pool and despawns old decal entities.
    app.world_mut()
        .resource_mut::<Messages<LoadMapRequest>>()
        .write(LoadMapRequest::new("goldrush"));
    app.update();

    assert!(app.world().resource::<DecalPool>().is_empty());
    assert!(app.world().get_entity(decal_entity).is_err());
}

#[test]
fn decals_fade_out_over_the_last_sixteenth_of_their_life() {
    assert!((decal_fade_window_secs(20.0) - 1.25).abs() < 1e-6);
    assert_eq!(decal_fade_alpha(10.0, 18.75, 20.0), 1.0);
    assert!((decal_fade_alpha(19.375, 18.75, 20.0) - 0.5).abs() < 1e-4);
    assert_eq!(decal_fade_alpha(20.0, 18.75, 20.0), 0.0);

    let mut app = setup_decal_pool_app(4);
    app.add_systems(Update, fade_decals.after(handle_spawn_decal_events));
    write_decals(&mut app, 1);
    app.update();
    app.update();
    let alpha = |app: &mut App| {
        let mut q = app
            .world_mut()
            .query_filtered::<&MeshMaterial3d<StandardMaterial>, With<PooledDecal>>();
        let handle = q.iter(app.world()).next().expect("decal").0.clone();
        let materials = app.world().resource::<Assets<StandardMaterial>>();
        materials
            .get(&handle)
            .expect("cached decal material")
            .base_color
            .to_srgba()
            .alpha
    };
    let initial = alpha(&mut app);
    assert!(initial > 0.9, "initial opaque mark, got {initial}");
    // `cg_markTime 1000`: the fade starts at 937.5 ms.
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(std::time::Duration::from_millis(970));
    app.update();
    let a = alpha(&mut app);
    assert!(
        a > 0.2 * initial && a < 0.8 * initial,
        "half-faded mark, got {a} (initial {initial})"
    );
}

#[test]
fn decal_meshes_lie_flush_in_the_impact_plane() {
    let projector = MarkProjector::new(glam::Vec3::new(64.0, 0.0, 32.0), glam::Vec3::X, 4.0, 0.3)
        .expect("valid projector");
    let fragments = flat_mark(&projector);
    let (mesh, aabb) = build_decal_mesh_with_aabb(&fragments, 0);
    assert_eq!(mesh.asset_usage, RenderAssetUsages::RENDER_WORLD);
    let Some(bevy::mesh::VertexAttributeValues::Float32x3(pos)) =
        mesh.attribute(Mesh::ATTRIBUTE_POSITION)
    else {
        panic!("positions");
    };
    for p in pos {
        // ET +X wall normal is Bevy +X; the mark floats just off the wall.
        assert!((p[0] - 64.0 - DECAL_SURFACE_OFFSET).abs() < 1e-4);
        let v = Vec3::from_array(*p);
        assert!(
            v.cmpge(Vec3::from(aabb.min()) - Vec3::splat(1e-4)).all()
                && v.cmple(Vec3::from(aabb.max()) + Vec3::splat(1e-4)).all(),
            "exact decal AABB must enclose every projected vertex"
        );
    }
    assert!(
        aabb.half_extents.x < 0.01,
        "planar wall decal AABB should hug the impact plane (got {:?})",
        aabb.half_extents
    );
}

#[test]
fn decal_validation_rejects_bad_dimensions_and_non_finite_events() {
    assert!(!validate_decal_image_dims(0, 16, 0));
    assert!(!validate_decal_image_dims(16, 0, 0));
    assert!(!validate_decal_image_dims(MAX_DECAL_IMAGE_DIM + 1, 1, 0));
    assert!(!validate_decal_image_dims(4, 4, 60));
    assert!(validate_decal_image_dims(4, 4, 64));

    let mut app = setup_decal_pool_app(4);
    {
        let mut msgs = app.world_mut().resource_mut::<Messages<SpawnDecalEvent>>();
        msgs.write(SpawnDecalEvent {
            pos: Vec3::new(f32::NAN, 0.0, 0.0),
            normal: Vec3::Y,
            radius: 4.0,
            kind: DecalKind::BulletHole,
            rotation: None,
        });
        msgs.write(SpawnDecalEvent {
            pos: Vec3::ZERO,
            normal: Vec3::new(0.0, f32::INFINITY, 0.0),
            radius: 4.0,
            kind: DecalKind::BulletHole,
            rotation: None,
        });
        msgs.write(SpawnDecalEvent {
            pos: Vec3::ZERO,
            normal: Vec3::Y,
            radius: f32::NAN,
            kind: DecalKind::BulletHole,
            rotation: None,
        });
        msgs.write(SpawnDecalEvent {
            pos: Vec3::ZERO,
            normal: Vec3::Y,
            radius: 4.0,
            kind: DecalKind::BulletHole,
            rotation: Some(f32::INFINITY),
        });
    }
    app.update();
    assert!(app.world().resource::<DecalPool>().is_empty());
}
