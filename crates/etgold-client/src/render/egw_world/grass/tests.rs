use super::mesh::{fbm_2d, normalize_splat, splat_edge_signal};
use super::*;

#[test]
fn grass_shadows_follow_quality_and_chunk_bounds() {
    use bevy::pbr::MaterialExtension;

    assert!(EgwGrassExtension::enable_shadows());
    let mut settings = RenderSettings::default();
    for quality in 0..=3 {
        settings.overrides.shadow_quality = Some(quality);
        assert_eq!(grass_shadows_enabled(Some(&settings)), quality >= 2);
    }

    let extents = Vec3::splat(GRASS_CHUNK_SIZE * 0.5);
    let near = Vec3::X * (extents.x + 832.0);
    let band = Vec3::X * (extents.x + 960.0);
    assert!(grass_shadow_in_range(near, extents, true));
    assert!(!grass_shadow_in_range(band, extents, true));
    assert!(grass_shadow_in_range(band, extents, false));
    assert!(!grass_shadow_in_range(band * 2.0, extents, false));
}

#[test]
fn grass_enable_respects_software_tier_and_env() {
    assert!(grass_enabled(Some(HardwareTier::High), None));
    assert!(grass_enabled(Some(HardwareTier::Mid), None));
    assert!(!grass_enabled(Some(HardwareTier::Low), None));
    assert!(grass_enabled(Some(HardwareTier::Low), Some("1")));
    assert!(!grass_enabled(Some(HardwareTier::Software), None));
    assert!(!grass_enabled(Some(HardwareTier::High), Some("0")));
    assert!(!grass_enabled(None, Some("off")));
}

#[test]
fn splat_normalizes_like_the_terrain_shader() {
    // Channels past the tile's material count are ignored, the rest sum to one.
    assert_eq!(
        normalize_splat([0.5, 0.5, 1.0, 1.0], 2),
        [0.5, 0.5, 0.0, 0.0]
    );
    // An empty splat shows the first terrain layer, exactly as the terrain renders it.
    assert_eq!(normalize_splat([0.0; 4], 4), [1.0, 0.0, 0.0, 0.0]);
}

#[test]
fn splat_edge_signal_peaks_at_material_transitions() {
    // Layer grows on channel B only (wherever that material sits in the splat).
    let weights = [0.0, 0.0, 1.0, 0.0];
    assert_eq!(splat_edge_signal([0.0, 0.0, 1.0, 0.0], weights), 0.0);
    assert_eq!(splat_edge_signal([1.0, 0.0, 0.0, 0.0], weights), 0.0);
    assert!((splat_edge_signal([0.5, 0.0, 0.5, 0.0], weights) - 1.0).abs() < 1e-6);
}

#[test]
fn fbm_noise_is_deterministic_and_bounded() {
    let a = fbm_2d(1.25, -3.5, 42);
    let b = fbm_2d(1.25, -3.5, 42);
    assert_eq!(a, b);
    assert!((-1.05..=1.05).contains(&a));
}

#[test]
fn spawned_chunk_seeds_global_transform_before_propagation() {
    use bevy::ecs::world::CommandQueue;

    let mut world = World::new();
    let origin = Vec3::new(3_072.0, 0.0, -2_048.0);
    let mut pending_children = vec![
        (
            Handle::<Mesh>::default(),
            Handle::<EgwGrassMaterial>::default(),
            Aabb::default(),
            3400.0,
        ),
        (
            Handle::<Mesh>::default(),
            Handle::<EgwGrassMaterial>::default(),
            Aabb::default(),
            4200.0,
        ),
    ];

    let mut queue = CommandQueue::default();
    let mut commands = Commands::new(&mut queue, &world);
    let root = spawn_grass_chunk(&mut commands, origin, &mut pending_children);
    queue.apply(&mut world);

    assert!(pending_children.is_empty());
    let root_gt = world
        .get::<GlobalTransform>(root)
        .expect("chunk root should carry GlobalTransform");
    assert_eq!(root_gt.translation(), origin);

    let children: Vec<Entity> = world
        .get::<Children>(root)
        .expect("chunk root should have layer children")
        .iter()
        .collect();
    assert_eq!(children.len(), 2);
    for (child, fade_end) in children.into_iter().zip([3400.0, 4200.0]) {
        let range = world
            .get::<bevy::camera::visibility::VisibilityRange>(child)
            .expect("each grass layer has its own draw distance");
        assert_eq!(range.end_margin.end, fade_end);
        let child_tf = world
            .get::<Transform>(child)
            .expect("chunk child should carry Transform");
        let child_gt = world
            .get::<GlobalTransform>(child)
            .expect("chunk child should carry GlobalTransform");
        assert_eq!(*child_tf, Transform::IDENTITY);
        assert_eq!(child_gt.translation(), origin);
    }
}
