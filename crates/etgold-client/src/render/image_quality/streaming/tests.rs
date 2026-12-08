use std::cell::Cell;
use std::collections::HashSet;
use std::sync::Arc;

use bevy::ecs::message::MessageCursor;
use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;

use super::material_index::ImageMaterialIndex;
use super::*;
use crate::render::image_quality::{
    MipFilterMode, RenderCvarState, TextureLoadFlags, TextureQuality,
    build_downsampled_normal_mip_image, build_downsampled_r8_mip_image,
    build_downsampled_rgba_mip_image, build_texture_image_from_raw,
};
use crate::render::material::{Q3EnhancedExtension, Q3EnhancedMaterial};
use crate::render::presets::{RenderSettings, VisualPreset};

fn dummy_image_handle(images: &mut Assets<Image>) -> Handle<Image> {
    images.add(build_texture_image_from_raw(
        4,
        4,
        vec![128; 64],
        TextureFormat::Rgba8UnormSrgb,
        true,
    ))
}

fn make_entry(
    handle: Handle<Image>,
    path: &str,
    center: Vec3,
    clusters: Vec<i32>,
) -> TextureStreamEntry {
    TextureStreamEntry {
        handle,
        vfs_path: path.to_owned(),
        full_width: 2048,
        full_height: 2048,
        format: TextureFormat::Rgba8UnormSrgb,
        clamped: false,
        flags: TextureLoadFlags::default(),
        mip_filter: MipFilterMode::LinearHighQuality,
        compressed_dds: false,
        current_mip_skip: 2,
        base_mip_skip: 2,
        bounds: vec![StreamSurfaceBound {
            center,
            radius: 64.0,
            clusters,
        }],
        last_distance: f32::INFINITY,
        last_in_pvs: false,
        cooldown_remaining: 0.0,
        demoted_tail: None,
        in_flight_target_skip: None,
    }
}

#[test]
fn planner_throttles_stationary_camera_and_caches_pvs_per_cluster() {
    let mut images = Assets::<Image>::default();
    let h_a = dummy_image_handle(&mut images);
    let h_b = dummy_image_handle(&mut images);
    let mut state = TextureStreamingState::default();
    state.register_entry(make_entry(
        h_a.clone(),
        "textures/test/a",
        Vec3::new(3000.0, 0.0, 0.0),
        vec![1, 2],
    ));
    state.register_entry(make_entry(
        h_b.clone(),
        "textures/test/b",
        Vec3::new(4000.0, 0.0, 0.0),
        vec![3],
    ));

    let budget = 256 * 1024 * 1024;
    let pvs_calls = Cell::new(0usize);
    let pvs_check = |clusters: &[i32]| -> bool {
        pvs_calls.set(pvs_calls.get() + 1);
        clusters.contains(&1)
    };

    // First plan populates the per-cell PVS cache for cluster 10 (2 entries -> 2 calls).
    let _ = state.plan_frame_actions_throttled(Vec3::ZERO, 10, 0.016, budget, true, pvs_check);
    assert_eq!(pvs_calls.get(), 2);

    // Stationary steady-state camera across 30 frames (0.48s) performs ZERO extra PVS checks.
    for _ in 0..30 {
        let acts =
            state.plan_frame_actions_throttled(Vec3::ZERO, 10, 0.016, budget, true, pvs_check);
        assert!(acts.is_empty());
    }
    assert_eq!(pvs_calls.get(), 2);

    // Moving > 64 units within the SAME cluster triggers an immediate replan, yet still hits
    // the cached per-cell PVS flags (ZERO extra `is_cluster_visible` calls).
    let _ = state.plan_frame_actions_throttled(
        Vec3::new(100.0, 0.0, 0.0),
        10,
        0.016,
        budget,
        true,
        pvs_check,
    );
    assert_eq!(pvs_calls.get(), 2);

    // Crossing into a new cluster (11) refreshes the per-cell PVS cache once.
    let _ = state.plan_frame_actions_throttled(
        Vec3::new(100.0, 0.0, 0.0),
        11,
        0.016,
        budget,
        true,
        pvs_check,
    );
    assert_eq!(pvs_calls.get(), 4);

    // `sync_base_dim` only rewrites entries when `base_dim` actually changes.
    state.sync_base_dim(512);
    assert_eq!(state.entry(h_a.id()).unwrap().base_mip_skip, 2);
    state.sync_base_dim(256);
    assert_eq!(state.entry(h_a.id()).unwrap().base_mip_skip, 3);
}

#[test]
fn throttled_planner_runs_cadence_for_pending_promotions_and_cooldowns() {
    let mut images = Assets::<Image>::default();
    let h_near = dummy_image_handle(&mut images);
    let mut state = TextureStreamingState::default();
    state.register_entry(make_entry(
        h_near.clone(),
        "textures/test/near",
        Vec3::new(100.0, 0.0, 0.0),
        vec![1],
    ));
    let budget = 256 * 1024 * 1024;

    // Initial run promotes immediately.
    let first = state.plan_frame_actions_throttled(Vec3::ZERO, 1, 0.016, budget, true, |_| true);
    assert_eq!(
        first,
        vec![StreamAction::Promote {
            asset_id: h_near.id(),
            target_skip: 0,
        }]
    );
    state.mark_transition_complete(h_near.id(), 0);
    let cd_start = state.entry(h_near.id()).unwrap().cooldown_remaining;
    assert!(cd_start > 0.7);

    // Sub-100ms frame skips scanning and leaves cooldown untouched until cadence fires.
    let skipped = state.plan_frame_actions_throttled(Vec3::ZERO, 1, 0.016, budget, true, |_| true);
    assert!(skipped.is_empty());
    assert_eq!(
        state.entry(h_near.id()).unwrap().cooldown_remaining,
        cd_start
    );

    // Once accumulated dt reaches >= 0.1s, cadence fires and ticks the accumulated dt.
    let _ = state.plan_frame_actions_throttled(Vec3::ZERO, 1, 0.09, budget, true, |_| true);
    let cd_after = state.entry(h_near.id()).unwrap().cooldown_remaining;
    assert!(
        cd_after < cd_start - 0.09,
        "expected accumulated dt tick: before={cd_start}, after={cd_after}"
    );
}

#[test]
fn reverse_index_rebinds_only_affected_materials_and_updates_incrementally() {
    let mut images = Assets::<Image>::default();
    let img_mutated = dummy_image_handle(&mut images);
    let img_pbr = dummy_image_handle(&mut images);
    let img_unrelated = dummy_image_handle(&mut images);

    let mut q3_assets = Assets::<Q3EnhancedMaterial>::default();
    let q3_hit = q3_assets.add(Q3EnhancedMaterial {
        base: StandardMaterial {
            base_color_texture: Some(img_mutated.clone()),
            ..default()
        },
        extension: Default::default(),
    });
    let q3_pbr_hit = q3_assets.add(Q3EnhancedMaterial {
        base: StandardMaterial {
            base_color_texture: Some(img_unrelated.clone()),
            normal_map_texture: Some(img_pbr.clone()),
            ..default()
        },
        extension: Q3EnhancedExtension {
            height_texture: Some(img_pbr.clone()),
            ..default()
        },
    });
    let q3_miss = q3_assets.add(Q3EnhancedMaterial {
        base: StandardMaterial {
            base_color_texture: Some(img_unrelated.clone()),
            ..default()
        },
        extension: Default::default(),
    });

    let mut std_assets = Assets::<StandardMaterial>::default();
    let std_hit = std_assets.add(StandardMaterial {
        base_color_texture: Some(img_mutated.clone()),
        ..default()
    });
    let std_miss = std_assets.add(StandardMaterial {
        base_color_texture: Some(img_unrelated.clone()),
        ..default()
    });

    let mut index = ImageMaterialIndex::default();
    let mut q3_cur = MessageCursor::default();
    let mut std_cur = MessageCursor::default();
    let mut q3_events = Messages::<AssetEvent<Q3EnhancedMaterial>>::default();
    let std_events = Messages::<AssetEvent<StandardMaterial>>::default();

    index.sync_q3(&q3_assets, Some(&q3_events), &mut q3_cur);
    index.sync_std(&std_assets, Some(&std_events), &mut std_cur);

    // Mutating `img_mutated` + `img_pbr` touches ONLY `q3_hit`, `q3_pbr_hit` (deduplicated
    // even though it references `img_pbr` in two slots), and `std_hit` (3 total).
    let mut mutated = HashSet::new();
    mutated.insert(img_mutated.id());
    mutated.insert(img_pbr.id());
    let rebound = index.rebind_for_images(&mutated, Some(&mut q3_assets), Some(&mut std_assets));
    assert_eq!(rebound, 3);

    // Incremental `AssetEvent::Removed` removes `q3_hit` from the reverse index cleanly.
    q3_events.write(AssetEvent::Removed { id: q3_hit.id() });
    index.sync_q3(&q3_assets, Some(&q3_events), &mut q3_cur);
    let rebound_after_remove =
        index.rebind_for_images(&mutated, Some(&mut q3_assets), Some(&mut std_assets));
    assert_eq!(rebound_after_remove, 2);

    let _ = (q3_pbr_hit, q3_miss, std_hit, std_miss);
}

#[test]
fn streaming_system_rebinds_materials_once_on_deferred_frame_only() {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default()))
        .init_asset::<Image>()
        .init_asset::<Q3EnhancedMaterial>()
        .init_asset::<StandardMaterial>()
        .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
        .init_resource::<RenderCvarState>()
        .init_resource::<TextureStreamingState>()
        .add_systems(Update, update_texture_streaming_system);

    app.world_mut().spawn((
        Camera3d::default(),
        GlobalTransform::from_translation(Vec3::new(5000.0, 0.0, 0.0)),
    ));

    let (img_target, img_other) = {
        let mut images = app.world_mut().resource_mut::<Assets<Image>>();
        (
            dummy_image_handle(&mut images),
            dummy_image_handle(&mut images),
        )
    };
    let (q3_hit, q3_miss) = {
        let mut mats = app.world_mut().resource_mut::<Assets<Q3EnhancedMaterial>>();
        let hit = mats.add(Q3EnhancedMaterial {
            base: StandardMaterial {
                base_color_texture: Some(img_target.clone()),
                ..default()
            },
            extension: Default::default(),
        });
        let miss = mats.add(Q3EnhancedMaterial {
            base: StandardMaterial {
                base_color_texture: Some(img_other.clone()),
                ..default()
            },
            extension: Default::default(),
        });
        (hit, miss)
    };

    // Frame 1: seed the reverse index before any texture mutates.
    app.update();
    let mut q3_ev_cursor = MessageCursor::<AssetEvent<Q3EnhancedMaterial>>::default();
    let _ = q3_ev_cursor
        .read(
            app.world()
                .resource::<Messages<AssetEvent<Q3EnhancedMaterial>>>(),
        )
        .count();

    // Register `img_target` as currently promoted (`current_mip_skip = 0`) with a cached
    // reduced demotion tail matching `HardwareTier::High`'s `base_dim = 1024` (`mip_skip = 1`
    // for a 2048×2048 texture) so fast zero-I/O demotion triggers immediately at distance 5000u.
    let tail = StreamedMipTail::from_shared_bytes(
        4,
        4,
        1,
        TextureFormat::Rgba8UnormSrgb,
        1,
        Arc::from(vec![128; 64]),
    );
    let mut entry = make_entry(
        img_target.clone(),
        "textures/test/demote_me",
        Vec3::ZERO,
        vec![1],
    );
    entry.current_mip_skip = 0;
    entry.demoted_tail = Some(tail);
    app.world_mut()
        .resource_mut::<TextureStreamingState>()
        .register_entry(entry);

    // Frame 2: fast demotion mutates `img_target`, queues deferred rebind, and emits ZERO
    // same-frame `AssetEvent::Modified` on materials.
    app.update();
    let modified_f2: Vec<AssetId<Q3EnhancedMaterial>> = q3_ev_cursor
        .read(
            app.world()
                .resource::<Messages<AssetEvent<Q3EnhancedMaterial>>>(),
        )
        .filter_map(|e| match *e {
            AssetEvent::Modified { id } => Some(id),
            _ => None,
        })
        .collect();
    assert!(
        modified_f2.is_empty(),
        "same-frame rebind must be dropped: {modified_f2:?}"
    );

    // Frame 3: single deferred rebind pass marks ONLY `q3_hit` modified once (not `q3_miss`).
    app.update();
    let modified_f3: Vec<AssetId<Q3EnhancedMaterial>> = q3_ev_cursor
        .read(
            app.world()
                .resource::<Messages<AssetEvent<Q3EnhancedMaterial>>>(),
        )
        .filter_map(|e| match *e {
            AssetEvent::Modified { id } => Some(id),
            _ => None,
        })
        .collect();
    assert_eq!(modified_f3, vec![q3_hit.id()]);

    // Frame 4: no further redundant material modifications.
    app.update();
    let modified_f4: Vec<AssetId<Q3EnhancedMaterial>> = q3_ev_cursor
        .read(
            app.world()
                .resource::<Messages<AssetEvent<Q3EnhancedMaterial>>>(),
        )
        .filter_map(|e| match *e {
            AssetEvent::Modified { id } => Some(id),
            _ => None,
        })
        .collect();
    assert!(modified_f4.is_empty());
    let _ = q3_miss;
}

#[test]
fn fixed_pbr_vram_bytes_counts_against_streaming_budget() {
    let mut images = Assets::<Image>::default();
    let h = dummy_image_handle(&mut images);
    let mut state = TextureStreamingState::default();
    state.register_entry(make_entry(
        h.clone(),
        "textures/test/wall",
        Vec3::new(100.0, 0.0, 0.0),
        vec![1],
    ));
    // Total budget = 24 MiB. One 2K texture takes ~21.33 MiB promoted (1.33 MiB at skip 2).
    // With 16 MiB of fixed procedural PBR maps already resident, promoting to 2K (21.33 MiB)
    // would push residency to 37.33 MiB > 24 MiB, so planner must cap at intermediate mip 1
    // (~5.33 MiB -> 21.33 MiB <= 24 MiB)!
    let budget = 24 * 1024 * 1024;
    state.set_fixed_pbr_vram_bytes(16 * 1024 * 1024);
    let actions = state.plan_frame_actions(Vec3::ZERO, 0.016, budget, true, |_| true);
    assert_eq!(
        actions,
        vec![StreamAction::Promote {
            asset_id: h.id(),
            target_skip: 1,
        }]
    );
    state.mark_transition_complete(h.id(), 1);
    assert!(state.resident_vram_bytes() <= budget);
    assert!(state.resident_vram_bytes() > 16 * 1024 * 1024);
}

#[test]
fn direct_downsampled_mip_builders_skip_top_mips_and_preserve_linear_energy() {
    let checker = image::RgbaImage::from_fn(64, 64, |x, y| {
        if (x + y).is_multiple_of(2) {
            image::Rgba([255, 255, 255, 255])
        } else {
            image::Rgba([0, 0, 0, 255])
        }
    });
    let img = build_downsampled_rgba_mip_image(
        &checker,
        TextureFormat::Rgba8UnormSrgb,
        true,
        false,
        MipFilterMode::LinearHighQuality,
        2,
    );
    assert_eq!(img.texture_descriptor.size.width, 16);
    assert_eq!(img.texture_descriptor.size.height, 16);
    assert_eq!(img.texture_descriptor.mip_level_count, 5);
    // 50% linear light averages to ~188 sRGB, not naive 128.
    let r0 = img.data.as_ref().unwrap()[0];
    assert!((185..=190).contains(&r0), "expected linear ~188, got {r0}");

    // Direct normal downsample keeps unit Z-up normals.
    let flat_n = image::RgbaImage::from_pixel(32, 32, image::Rgba([128, 128, 255, 255]));
    let (n_img, lengths) =
        build_downsampled_normal_mip_image(&flat_n, MipFilterMode::LinearHighQuality, 1);
    assert_eq!(n_img.texture_descriptor.size.width, 16);
    assert_eq!(n_img.texture_descriptor.size.height, 16);
    assert_eq!(n_img.texture_descriptor.mip_level_count, 5);
    assert!(lengths.is_some());

    // Direct R8 downsample builds a compact 1-channel mip chain.
    let h_src = image::RgbaImage::from_pixel(32, 32, image::Rgba([200, 0, 0, 255]));
    let r8_img = build_downsampled_r8_mip_image(&h_src, 2);
    assert_eq!(r8_img.texture_descriptor.format, TextureFormat::R8Unorm);
    assert_eq!(r8_img.texture_descriptor.size.width, 8);
    assert_eq!(r8_img.texture_descriptor.size.height, 8);
    assert_eq!(r8_img.texture_descriptor.mip_level_count, 4);
    assert_eq!(r8_img.data.as_ref().unwrap()[0], 200);
}

#[test]
fn shared_mip_tail_reuses_single_arc_without_cloning_bytes() {
    let backing: Arc<[u8]> = Arc::from(vec![42u8; 64]);
    let tail = StreamedMipTail::from_shared_bytes(
        4,
        4,
        1,
        TextureFormat::Rgba8UnormSrgb,
        2,
        Arc::clone(&backing),
    );
    let tail_clone = tail.clone();
    assert_eq!(tail.memory_bytes(), 64);
    assert!(Arc::ptr_eq(
        tail.shared_bytes().expect("shared"),
        tail_clone.shared_bytes().expect("shared clone"),
    ));
    assert!(Arc::ptr_eq(&backing, tail.shared_bytes().expect("shared")));
    assert_eq!(Arc::strong_count(&backing), 3);

    let img = tail
        .to_bevy_image(TextureQuality::default().sampler_descriptor(false, false))
        .expect("image from shared tail");
    assert_eq!(img.data.as_deref(), Some(backing.as_ref()));
}
