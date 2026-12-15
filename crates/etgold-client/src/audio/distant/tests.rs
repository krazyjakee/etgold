use std::borrow::Cow;
use std::collections::HashMap;
use std::time::Duration;

use bevy::prelude::*;
use bevy_seedling::prelude::{SamplePlayer, SpatialListener3D};
use etgold_bsp::{
    BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspEntity, BspHeader, BspLeaf, BspMap,
    BspModel, BspNode, BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
};
use etgold_net::far_noise::{FarNoise, FarNoiseKind};
use etgold_physics::{CONTENTS_SOLID, ClipMap};

use super::model::*;
use super::system::{
    DistantAudio, EXPLOSION_PRIORITY_BOOST, LocalDistantRequest, MAX_FAR_ENGINES, MAX_QUEUED_SHOTS,
    MAX_SHOT_SPAWNS_PER_FRAME, insert_top_far_engine, update_distant_audio,
};
use crate::audio::buses::DistantSpatialPool;
use crate::audio::cache::SoundCache;
use crate::audio::channels::NO_MUFFLE_CUTOFF_HZ;
use crate::audio::playback::EmitterMuffleCutoff;
use crate::audio::scripts::AudioRng;
use crate::render::coords::et_to_bevy_pos;

#[test]
fn far_gain_is_flat_near_then_rolls_off_to_silence_at_range() {
    let g = |d| far_distance_gain(d, 3_000.0, 16_000.0);
    assert_eq!(g(0.0), 1.0);
    assert_eq!(g(3_000.0), 1.0);
    // Monotonic falloff with a sensible level a few km out.
    let mut prev = 1.0;
    for d in [
        4_000.0, 6_000.0, 8_000.0, 10_000.0, 12_000.0, 14_000.0, 15_900.0,
    ] {
        let cur = g(d);
        assert!(cur < prev, "gain must fall at {d}");
        prev = cur;
    }
    assert!(g(6_000.0) > 0.5);
    assert_eq!(g(16_000.0), 0.0);
    assert_eq!(g(f32::NAN), 0.0);
}

#[test]
fn far_sounds_get_duller_with_distance_and_occlusion() {
    let near = far_cutoff_hz(3_500.0, 3_000.0, 16_000.0, false);
    let far = far_cutoff_hz(15_000.0, 3_000.0, 16_000.0, false);
    assert!(near > 4_000.0 && (120.0..800.0).contains(&far));
    assert!(near < NO_MUFFLE_CUTOFF_HZ);
    let hidden = far_cutoff_hz(500.0, 3_000.0, 16_000.0, true);
    assert!(hidden <= OCCLUDED_CUTOFF_HZ);
}

#[test]
fn sound_arrives_after_its_flight_time() {
    assert_eq!(propagation_delay_secs(0.0), 0.0);
    let d = propagation_delay_secs(SPEED_OF_SOUND_UPS / 2.0);
    assert!((d - 0.5).abs() < 1e-4);
    assert_eq!(propagation_delay_secs(1.0e6), MAX_PROPAGATION_DELAY_SECS);
}

#[test]
fn snapshot_covered_sounds_are_not_doubled() {
    use FarNoiseKind::*;
    // A visible shooter inside the stock echo window is already heard.
    assert!(covered_by_snapshot(Gunfire, 2_000.0, SourceView::Player));
    assert!(!covered_by_snapshot(Gunfire, 5_000.0, SourceView::Player));
    // A hidden (LOS-culled) shooter is only heard through the far layer, even close by.
    assert!(!covered_by_snapshot(Gunfire, 600.0, SourceView::Hidden));
    // Explosion temp events reach the client within the stock far distance.
    assert!(covered_by_snapshot(Explosion, 7_000.0, SourceView::Hidden));
    assert!(!covered_by_snapshot(Explosion, 9_000.0, SourceView::Hidden));
    assert!(covered_by_snapshot(Cannon, 1_000.0, SourceView::Vehicle));
    assert!(!covered_by_snapshot(Cannon, 1_000.0, SourceView::Hidden));
}

#[test]
fn far_engine_hands_over_from_the_near_loop() {
    // In the snapshot: silent where the near loop is loud, rising as it fades out.
    assert_eq!(far_engine_gain(500.0, 15, true), 0.0);
    let mid = far_engine_gain(1_500.0, 15, true);
    let edge = far_engine_gain(ENGINE_HANDOVER_END, 15, true);
    assert!(mid > 0.0 && edge > mid);
    // Hidden behind a hill: the far layer carries it at any distance.
    assert!(far_engine_gain(500.0, 15, false) > edge);
    // Idle engines are quieter than flat-out ones; far beyond range is silent.
    assert!(far_engine_gain(3_000.0, 0, false) < far_engine_gain(3_000.0, 15, false));
    assert_eq!(far_engine_gain(FAR_ENGINE_RANGE, 15, false), 0.0);
    assert!(far_engine_speed(15) > far_engine_speed(0));
    assert!(far_engine_cutoff_hz(500.0, true) <= OCCLUDED_CUTOFF_HZ);
}

#[test]
fn stock_far_samples_by_weapon() {
    assert_eq!(
        far_gunfire_sample(8),
        Some("sound/weapons/thompson/thompson_far.wav")
    );
    assert_eq!(
        far_gunfire_sample(30),
        Some("sound/weapons/mg42/mg42_far.wav")
    );
    assert_eq!(far_gunfire_sample(5), None);
    assert_eq!(
        far_gunfire_sample(99),
        Some("sound/weapons/mp40/mp40_far.wav")
    );
    assert_eq!(
        far_explosion_sample(15, true),
        "sound/weapons/dynamite/dynamite_expl_far.wav"
    );
    assert_eq!(
        far_explosion_sample(0, true),
        "sound/weapons/artillery/artillery_expl_far.wav"
    );
    let cannon = FarNoise {
        kind: FarNoiseKind::Cannon,
        origin: glam::Vec3::ZERO,
        intensity: 1,
        source: Some(640),
        weapon: 0,
        vehicle_def_wire_id: 0,
    };
    assert_eq!(oneshot_sample(&cannon), Some(FAR_CANNON_SAMPLE));
    assert!(oneshot_level(FarNoiseKind::Explosion, 1) > oneshot_level(FarNoiseKind::Gunfire, 3));
}

#[test]
fn bursts_spread_over_the_server_window() {
    assert_eq!(burst_offsets(1), vec![0.0]);
    let four = burst_offsets(4);
    assert_eq!(four.len(), 4);
    assert!((four[1] - GUNFIRE_WINDOW_SECS / 4.0).abs() < 1e-6);
    assert_eq!(burst_offsets(15).len(), usize::from(MAX_SHOTS_PER_CUE));
    assert_eq!(burst_offsets(0).len(), 1);
}

#[test]
fn far_engines_glide_to_sparse_positions_and_snap_on_teleport() {
    let a = glam::Vec3::ZERO;
    let b = glam::Vec3::new(256.0, 0.0, 0.0);
    let step = glide_toward(a, b, 0.1, 1.5);
    assert!(step.x > 0.0 && step.x < 256.0);
    let far = glam::Vec3::new(9_000.0, 0.0, 0.0);
    assert_eq!(glide_toward(a, far, 0.1, 1.5), far);
}

fn synthetic_bsp_clip(boxes: &[(glam::Vec3, glam::Vec3)]) -> ClipMap {
    let mut planes = vec![BspPlane {
        normal: glam::Vec3::X,
        dist: 0.0,
    }];
    let mut brush_sides = Vec::new();
    let mut brushes = Vec::new();
    for &(mins, maxs) in boxes {
        let first_side = brush_sides.len() as i32;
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
        brushes.push(BspBrush {
            first_side,
            num_sides: 6,
            shader_num: 0,
        });
    }
    let num_brushes = brushes.len() as i32;
    let leaf = |cluster: i32, mins: [i32; 3], maxs: [i32; 3]| BspLeaf {
        cluster,
        area: 0,
        mins,
        maxs,
        first_leaf_face: 0,
        num_leaf_faces: 0,
        first_leaf_brush: 0,
        num_leaf_brushes: num_brushes,
    };
    let mut worldspawn = HashMap::new();
    worldspawn.insert("classname".to_owned(), "worldspawn".to_owned());
    let bsp = BspMap {
        header: BspHeader {
            magic: BSP_MAGIC,
            version: BSP_VERSION,
            lumps: [LumpDirEntry {
                offset: 0,
                length: 0,
            }; LUMP_COUNT],
        },
        entities: vec![BspEntity {
            properties: worldspawn,
        }],
        shaders: vec![BspShader {
            name: "textures/common/stone".to_owned(),
            surface_flags: 0,
            content_flags: CONTENTS_SOLID as i32,
        }],
        planes,
        nodes: vec![BspNode {
            plane: 0,
            children: [-1, -2],
            mins: [-8192, -8192, -4096],
            maxs: [8192, 8192, 4096],
        }],
        leaves: vec![
            leaf(0, [0, -8192, -4096], [8192, 8192, 4096]),
            leaf(1, [-8192, -8192, -4096], [0, 8192, 4096]),
        ],
        leaf_faces: Vec::new(),
        leaf_brushes: (0..num_brushes).collect(),
        models: vec![BspModel {
            mins: glam::Vec3::new(-8192.0, -8192.0, -4096.0),
            maxs: glam::Vec3::new(8192.0, 8192.0, 4096.0),
            first_face: 0,
            num_faces: 0,
            first_brush: 0,
            num_brushes,
        }],
        brushes,
        brush_sides,
        draw_verts: Vec::new(),
        draw_indexes: Vec::new(),
        fogs: Vec::new(),
        faces: Vec::new(),
        lightmaps: Vec::new(),
        light_grid: LightGrid::empty(),
        vis_data: BspVisData::default(),
    };
    ClipMap::from_bsp(&bsp)
}

#[test]
fn loud_sound_classification_covers_combat_and_excludes_quiet_and_far_clips() {
    for path in [
        "sound/weapons/mp40/mp40_fire.wav",
        "sound/weapons/thompson/thompson_fire.wav",
        "sound/weapons/garand/m1_fire_last.wav",
        "sound/weapons/mg42/mg42_fire.wav",
        "sound/weapons/browning/browning_fire.wav",
        "sound/weapons/luger/luger_fire.wav",
        "sound/weapons/mp34/mp34_fire.wav",
    ] {
        assert_eq!(
            classify_loud_sound(path, 1.0),
            Some(LoudSoundCategory::Gunfire),
            "{path}"
        );
    }

    for path in [
        "sound/weapons/rocket/rocket_fire.wav",
        "sound/weapons/mortar/mortar_fire.wav",
        "sound/weapons/garand/m1_fire_grenade.wav",
        "sound/vehicles/misc/20mm_fire.wav",
    ] {
        assert_eq!(
            classify_loud_sound(path, 1.0),
            Some(LoudSoundCategory::HeavyWeapon),
            "{path}"
        );
    }

    for path in [
        "sound/vehicles/tank/tank_fire.wav",
        "sound/custom/gunboat_cannon.wav",
    ] {
        assert_eq!(
            classify_loud_sound(path, 1.0),
            Some(LoudSoundCategory::Cannon),
            "{path}"
        );
    }

    assert_eq!(
        classify_loud_sound("sound/weapons/grenade/gren_expl.wav", 1.0),
        Some(LoudSoundCategory::Explosion { large: false })
    );
    assert_eq!(
        classify_loud_sound("sound/weapons/landmine/mine_expl.wav", 1.0),
        Some(LoudSoundCategory::Explosion { large: false })
    );
    for path in [
        "sound/weapons/dynamite/dynamite_expl.wav",
        "sound/weapons/artillery/artillery_expl_1.wav",
        "sound/weapons/airstrike/airstrike_expl_2.wav",
        "sound/weapons/mortar/mortar_expl.wav",
        "sound/weapons/rocket/rocket_expl.wav",
        "sound/weapons/satchel/satchel_expl.wav",
    ] {
        assert_eq!(
            classify_loud_sound(path, 1.0),
            Some(LoudSoundCategory::Explosion { large: true }),
            "{path}"
        );
    }

    assert_eq!(
        classify_loud_sound("sound/world/alarm.wav", 1.0),
        Some(LoudSoundCategory::LoudWorld)
    );
    assert_eq!(
        classify_loud_sound("sound/world/siren.wav", 1.0),
        Some(LoudSoundCategory::LoudWorld)
    );

    // Quiet, silenced, non-combat, generic, and already-distant clips must be excluded.
    for quiet in [
        "sound/weapons/luger/luger_silence.wav",
        "sound/weapons/colt/colt_silence.wav",
        "sound/weapons/garand/m1_fire_silence.wav",
        "sound/weapons/k43/k43_fire_silence.wav",
        "sound/weapons/sten/sten_fire.wav",
        "sound/weapons/knife/knife_slash1.wav",
        "sound/weapons/flamethrower/flame_fire.wav",
        "sound/weapons/mp40/mp40_reload.wav",
        "sound/weapons/impact/metal1.wav",
        "sound/weapons/grenade/bounce_hard1.wav",
        "sound/weapons/mg42/mg42_heat.wav",
        "sound/weapons/satchel/remote_fire.wav",
        "sound/weapons/misc/fire_dry.wav",
        "sound/weapons/rocket/rocket_charge.wav",
        "sound/weapons/rocket/rocket_fly.wav",
        "sound/weapons/mp40/mp40_far.wav",
        "sound/weapons/dynamite/dynamite_expl_far.wav",
        "sound/player/footsteps/stone1.wav",
        "sound/chat/allies/medic.wav",
        "sound/world/wind.wav",
        "sound/world/door.wav",
        "sound/far/spatial.wav",
        "sound/far/entity.wav",
    ] {
        assert_eq!(classify_loud_sound(quiet, 1.0), None, "{quiet}");
    }
    assert_eq!(
        classify_loud_sound("sound/weapons/mp40/mp40_fire.wav", 0.0),
        None
    );
    assert_eq!(
        classify_loud_sound("sound/weapons/mp40/mp40_fire.wav", f32::NAN),
        None
    );
}

#[test]
fn preferred_far_sample_prefers_stock_far_and_falls_back_when_absent() {
    assert_eq!(
        preferred_far_sample("sound/weapons/mp40/mp40_fire.wav"),
        Some("sound/weapons/mp40/mp40_far.wav")
    );
    assert_eq!(
        preferred_far_sample("sound/weapons/garand/m1_fire_last.wav"),
        Some("sound/weapons/garand/m1_far.wav")
    );
    assert_eq!(
        preferred_far_sample("sound/weapons/grenade/gren_expl.wav"),
        Some("sound/weapons/grenade/gren_expl_far.wav")
    );
    assert_eq!(
        preferred_far_sample("sound/weapons/rocket/rocket_expl.wav"),
        Some("sound/weapons/rocket/rocket_expl_far.wav")
    );
    // Uncovered loud sounds return `None` so callers fall back to lowpassed source playback.
    for uncovered in [
        "sound/weapons/rocket/rocket_fire.wav",
        "sound/weapons/mortar/mortar_fire.wav",
        "sound/weapons/garand/m1_fire_grenade.wav",
        "sound/vehicles/misc/20mm_fire.wav",
        "sound/vehicles/tank/tank_fire.wav",
        "sound/weapons/mp34/mp34_fire.wav",
    ] {
        assert_eq!(preferred_far_sample(uncovered), None, "{uncovered}");
    }
}

#[test]
fn paired_stock_echo_matches_weapon_and_explosion_sticks_only() {
    let listener = glam::Vec3::ZERO;
    let shooter = glam::Vec3::new(2_500.0, 0.0, 0.0);
    // `CG_FireWeapon` places `flashEchoSound` 64 u toward the shooter (third-person may offset).
    assert!(is_paired_stock_echo(
        true,
        "sound/weapons/thompson/thompson_fire.wav",
        shooter,
        "sound/weapons/thompson/thompson_far.wav",
        glam::Vec3::new(64.0, 0.0, 0.0),
        listener,
    ));
    assert!(is_paired_stock_echo(
        true,
        "sound/custom/mp40_a.wav",
        shooter,
        "sound/custom/mp40_far.wav",
        glam::Vec3::new(160.0, 20.0, 0.0),
        listener,
    ));
    // Explosion `far` stick along the blast ray (400..800 u).
    let blast = glam::Vec3::new(3_500.0, 0.0, 0.0);
    assert!(is_paired_stock_echo(
        false,
        "sound/weapons/dynamite/dynamite_expl.wav",
        blast,
        "sound/weapons/dynamite/dynamite_expl_far.wav",
        glam::Vec3::new(400.0, 0.0, 0.0),
        listener,
    ));
    // Opposite direction explosion stick must not pair.
    assert!(!is_paired_stock_echo(
        false,
        "sound/weapons/dynamite/dynamite_expl.wav",
        blast,
        "sound/weapons/dynamite/dynamite_expl_far.wav",
        glam::Vec3::new(-400.0, 0.0, 0.0),
        listener,
    ));
    // Non-far clip (even in a `sound/far/` folder) never pairs.
    assert!(!is_paired_stock_echo(
        true,
        "sound/weapons/thompson/thompson_fire.wav",
        shooter,
        "sound/far/spatial.wav",
        glam::Vec3::new(64.0, 0.0, 0.0),
        listener,
    ));
}

#[test]
fn los_gating_makes_direct_outdoor_louder_cleaner_and_longer_range_than_occluded() {
    let direct = evaluate_distant_sound(
        LoudSoundCategory::Gunfire,
        2_500.0,
        1.0,
        LineOfSight::Direct,
        true,
    )
    .expect("direct gunfire audible at 2500 u");
    let near = evaluate_distant_sound(
        LoudSoundCategory::Gunfire,
        2_500.0,
        1.0,
        LineOfSight::NearLos,
        true,
    )
    .expect("near-LOS gunfire audible at 2500 u");
    let occluded = evaluate_distant_sound(
        LoudSoundCategory::Gunfire,
        2_500.0,
        1.0,
        LineOfSight::OccludedOutdoor,
        true,
    )
    .expect("outdoor occluded gunfire muffled at 2500 u");

    assert!(direct.gain > near.gain && near.gain > occluded.gain);
    assert!(direct.cutoff_hz > near.cutoff_hz && near.cutoff_hz > occluded.cutoff_hz);
    assert!(occluded.cutoff_hz <= OCCLUDED_OUTDOOR_CUTOFF_HZ);
    assert!((direct.delay_secs - 2_500.0 / SPEED_OF_SOUND_UPS).abs() < 1e-4);

    // Direct outdoor LOS carries farther than occluded terrain/bunker paths.
    assert!(
        evaluate_distant_sound(
            LoudSoundCategory::Gunfire,
            6_500.0,
            1.0,
            LineOfSight::Direct,
            true
        )
        .is_some()
    );
    assert!(
        evaluate_distant_sound(
            LoudSoundCategory::Gunfire,
            6_500.0,
            1.0,
            LineOfSight::OccludedOutdoor,
            true
        )
        .is_none()
    );

    // Deep indoor occlusion silences distant gunfire, while large blasts remain a muffled rumble.
    assert!(
        evaluate_distant_sound(
            LoudSoundCategory::Gunfire,
            2_500.0,
            1.0,
            LineOfSight::OccludedIndoor,
            true
        )
        .is_none()
    );
    let indoor_blast = evaluate_distant_sound(
        LoudSoundCategory::Explosion { large: true },
        2_500.0,
        1.0,
        LineOfSight::OccludedIndoor,
        true,
    )
    .expect("large blast rumbles faintly indoors");
    let outdoor_blast = evaluate_distant_sound(
        LoudSoundCategory::Explosion { large: true },
        2_500.0,
        1.0,
        LineOfSight::Direct,
        true,
    )
    .unwrap();
    assert!(indoor_blast.gain < outdoor_blast.gain);
    assert!(indoor_blast.cutoff_hz <= OCCLUDED_INDOOR_CUTOFF_HZ + 50.0);

    // Non-baked source fallback is slightly softer in the highs than a baked `*_far.wav`.
    let fallback = evaluate_distant_sound(
        LoudSoundCategory::Gunfire,
        2_500.0,
        1.0,
        LineOfSight::Direct,
        false,
    )
    .unwrap();
    assert!(fallback.cutoff_hz < direct.cutoff_hz && fallback.cutoff_hz > occluded.cutoff_hz);

    // Degenerate values degrade to `None`.
    assert!(
        evaluate_distant_sound(
            LoudSoundCategory::Gunfire,
            f32::NAN,
            1.0,
            LineOfSight::Direct,
            true
        )
        .is_none()
    );
    assert!(
        evaluate_distant_sound(
            LoudSoundCategory::Gunfire,
            2_500.0,
            0.0,
            LineOfSight::Direct,
            true
        )
        .is_none()
    );
}

#[test]
fn bsp_los_probe_distinguishes_open_near_occluded_outdoor_and_indoor() {
    let listener = glam::Vec3::new(-1_000.0, 0.0, 48.0);
    let emitter = glam::Vec3::new(1_000.0, 0.0, 16.0);

    // 1. Open ocean/beach: unobstructed direct LOS.
    let open = synthetic_bsp_clip(&[]);
    assert_eq!(
        probe_distant_los(&open, listener, emitter, 0.0),
        LineOfSight::Direct
    );

    // 2. Low sandbag/parapet (z = 0..72) blocks the direct ray but the grazing ray clears it.
    let parapet = synthetic_bsp_clip(&[(
        glam::Vec3::new(100.0, -512.0, 0.0),
        glam::Vec3::new(160.0, 512.0, 72.0),
    )]);
    assert_eq!(
        probe_distant_los(&parapet, listener, emitter, 0.0),
        LineOfSight::NearLos
    );

    // 3. Tall concrete wall (z = 0..256) blocks both rays, with open sky above both ends.
    let tall_wall = synthetic_bsp_clip(&[(
        glam::Vec3::new(100.0, -512.0, 0.0),
        glam::Vec3::new(160.0, 512.0, 256.0),
    )]);
    assert_eq!(
        probe_distant_los(&tall_wall, listener, emitter, 0.0),
        LineOfSight::OccludedOutdoor
    );
    // Same tall wall when the listener is deep inside a bunker -> `OccludedIndoor`.
    assert_eq!(
        probe_distant_los(&tall_wall, listener, emitter, 0.9),
        LineOfSight::OccludedIndoor
    );

    // 4. Roofed bunker hiding the emitter from the outdoor listener -> `OccludedIndoor`.
    let roofed_bunker = synthetic_bsp_clip(&[
        (
            glam::Vec3::new(100.0, -512.0, 0.0),
            glam::Vec3::new(160.0, 512.0, 256.0),
        ),
        (
            glam::Vec3::new(800.0, -512.0, 140.0),
            glam::Vec3::new(1_200.0, 512.0, 180.0),
        ),
    ]);
    assert_eq!(
        probe_distant_los(&roofed_bunker, listener, emitter, 0.0),
        LineOfSight::OccludedIndoor
    );
}

#[test]
fn deduplication_prevents_doubling_between_local_and_native_far_noise() {
    let mut audio = DistantAudio::default();
    let mut rng = AudioRng::default();
    let listener = glam::Vec3::ZERO;

    // 1. Native `FarNoise` arrives first (at 5000 u, beyond `STOCK_ECHO_MAX_DISTANCE`).
    let native_shot = FarNoise {
        kind: FarNoiseKind::Gunfire,
        origin: glam::Vec3::new(5_000.0, 0.0, 0.0),
        intensity: 1,
        source: Some(7),
        weapon: 8,
        vehicle_def_wire_id: 0,
    };
    assert!(audio.schedule_native_oneshot(
        &mut rng,
        &native_shot,
        SourceView::Player,
        false,
        listener,
        1.0,
    ));
    // Matching local snapshot gunfire from shooter 7 right afterward must be suppressed.
    assert!(!audio.schedule_local_oneshot(
        LocalDistantRequest {
            kind: DistantDedupKind::Gunfire,
            entity_num: Some(7),
            path: Cow::Borrowed("sound/weapons/thompson/thompson_far.wav"),
            fallback_path: None,
            pos_et: glam::Vec3::new(5_040.0, 20.0, 0.0),
            gain: 0.4,
            cutoff_hz: 4_000.0,
            delay_secs: 0.37,
            priority_boost: 0.0,
        },
        &mut rng,
        1.05,
    ));
    // A *different* shooter (entity 8) standing nearby must still play!
    assert!(audio.schedule_local_oneshot(
        LocalDistantRequest {
            kind: DistantDedupKind::Gunfire,
            entity_num: Some(8),
            path: Cow::Borrowed("sound/weapons/mp40/mp40_far.wav"),
            fallback_path: None,
            pos_et: glam::Vec3::new(5_040.0, 20.0, 0.0),
            gain: 0.4,
            cutoff_hz: 4_000.0,
            delay_secs: 0.37,
            priority_boost: 0.0,
        },
        &mut rng,
        1.05,
    ));

    // 2. Local explosion arrives first (at 9000 u); quantized Native `FarNoise` explosion is
    //    skipped.
    assert!(audio.schedule_local_oneshot(
        LocalDistantRequest {
            kind: DistantDedupKind::Explosion,
            entity_num: None,
            path: Cow::Borrowed("sound/weapons/artillery/artillery_expl_far.wav"),
            fallback_path: None,
            pos_et: glam::Vec3::new(9_000.0, 100.0, 0.0),
            gain: 0.7,
            cutoff_hz: 3_000.0,
            delay_secs: 0.66,
            priority_boost: EXPLOSION_PRIORITY_BOOST,
        },
        &mut rng,
        2.0,
    ));
    let native_blast = FarNoise {
        kind: FarNoiseKind::Explosion,
        origin: glam::Vec3::new(9_088.0, 0.0, 0.0), // 256 u grid quantization offset
        intensity: 1,
        source: None,
        weapon: 13,
        vehicle_def_wire_id: 0,
    };
    assert!(!audio.schedule_native_oneshot(
        &mut rng,
        &native_blast,
        SourceView::Hidden,
        false,
        listener,
        2.05,
    ));

    // 3. Local per-source cooldown prevents sub-cooldown flooding then allows sustained fire.
    assert!(!audio.schedule_local_oneshot(
        LocalDistantRequest {
            kind: DistantDedupKind::Gunfire,
            entity_num: Some(8),
            path: Cow::Borrowed("sound/weapons/mp40/mp40_far.wav"),
            fallback_path: None,
            pos_et: glam::Vec3::new(5_040.0, 20.0, 0.0),
            gain: 0.4,
            cutoff_hz: 4_000.0,
            delay_secs: 0.37,
            priority_boost: 0.0,
        },
        &mut rng,
        1.07,
    ));
    assert!(audio.schedule_local_oneshot(
        LocalDistantRequest {
            kind: DistantDedupKind::Gunfire,
            entity_num: Some(8),
            path: Cow::Borrowed("sound/weapons/mp40/mp40_far.wav"),
            fallback_path: None,
            pos_et: glam::Vec3::new(5_040.0, 20.0, 0.0),
            gain: 0.4,
            cutoff_hz: 4_000.0,
            delay_secs: 0.37,
            priority_boost: 0.0,
        },
        &mut rng,
        1.20,
    ));
}

#[test]
fn queue_and_per_frame_spawn_budgets_remain_bounded_and_fallback_works() {
    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<DistantAudio>()
        .init_resource::<SoundCache>()
        .init_resource::<AudioRng>()
        .add_systems(Update, update_distant_audio);

    // Preload ONLY the source fire clip (not `mp40_far.wav`) to verify graceful fallback.
    app.world_mut()
        .resource_mut::<SoundCache>()
        .insert_preloaded("sound/weapons/mp40/mp40_fire.wav", Handle::default());
    app.world_mut()
        .resource_mut::<SoundCache>()
        .insert_preloaded(
            "sound/weapons/dynamite/dynamite_expl.wav",
            Handle::default(),
        );
    app.world_mut().spawn((
        SpatialListener3D,
        GlobalTransform::from_translation(Vec3::ZERO),
    ));

    // Flood 60 distant shots + 2 loud explosions (well past `MAX_QUEUED_SHOTS`).
    {
        let mut audio = app.world_mut().resource_mut::<DistantAudio>();
        let mut rng = AudioRng::default();
        for i in 0..60 {
            audio.schedule_local_oneshot(
                LocalDistantRequest {
                    kind: DistantDedupKind::Gunfire,
                    entity_num: Some(10 + i),
                    path: Cow::Borrowed("sound/weapons/mp40/mp40_far.wav"),
                    fallback_path: Some(Cow::Borrowed("sound/weapons/mp40/mp40_fire.wav")),
                    pos_et: glam::Vec3::new(2_500.0, (i as f32) * 10.0, 0.0),
                    gain: 0.30,
                    cutoff_hz: 4_200.0,
                    delay_secs: 0.20,
                    priority_boost: 0.0,
                },
                &mut rng,
                0.0,
            );
        }
        for i in 0..2 {
            audio.schedule_local_oneshot(
                LocalDistantRequest {
                    kind: DistantDedupKind::Explosion,
                    entity_num: None,
                    path: Cow::Borrowed("sound/weapons/dynamite/dynamite_expl_far.wav"),
                    fallback_path: Some(Cow::Borrowed("sound/weapons/dynamite/dynamite_expl.wav")),
                    pos_et: glam::Vec3::new(3_000.0, (i as f32) * 600.0, 0.0),
                    gain: 0.75,
                    cutoff_hz: 3_500.0,
                    delay_secs: 0.22,
                    priority_boost: EXPLOSION_PRIORITY_BOOST,
                },
                &mut rng,
                0.0,
            );
        }
        assert_eq!(audio.queued_len(), MAX_QUEUED_SHOTS);
        assert_eq!(
            audio
                .queued_shots()
                .iter()
                .filter(|s| s.priority_boost > 0.0)
                .count(),
            2,
            "explosions must survive queue truncation over quieter gunfire"
        );
    }

    // Before propagation delay elapses: 0 voices spawned.
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(Duration::from_millis(100));
    app.update();
    assert_eq!(
        app.world_mut()
            .query_filtered::<&SamplePlayer, With<DistantSpatialPool>>()
            .iter(app.world())
            .count(),
        0
    );

    // Once due: at most `MAX_SHOT_SPAWNS_PER_FRAME` spawn per frame, using fallback cleanly.
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(Duration::from_millis(150));
    app.update();
    let spawned: Vec<(Vec3, f32)> = app
        .world_mut()
        .query_filtered::<(&Transform, &EmitterMuffleCutoff), With<DistantSpatialPool>>()
        .iter(app.world())
        .map(|(tf, muffle)| (tf.translation, muffle.0))
        .collect();
    assert_eq!(spawned.len(), MAX_SHOT_SPAWNS_PER_FRAME);
    // Explosions were prioritized first and placed at their true Bevy-converted positions.
    let expected_blast = et_to_bevy_pos(glam::Vec3::new(3_000.0, 0.0, 0.0));
    assert!(
        spawned
            .iter()
            .any(|(pos, _)| pos.distance(expected_blast) < 1e-3),
        "prioritized blast must spawn at true emitter position: {spawned:?}"
    );
    assert_eq!(
        app.world().resource::<SoundCache>().missing_count(),
        0,
        "optional far-clip fallback must not pollute missing tombstones"
    );
}

#[test]
fn top_far_engine_stack_ranking_keeps_loudest_entries() {
    let mut top: [Option<(i32, f32)>; MAX_FAR_ENGINES] = [None; MAX_FAR_ENGINES];
    for &(ent, gain) in &[
        (1, 0.2),
        (2, 0.9),
        (3, 0.5),
        (4, 0.1),
        (5, 0.8),
        (6, 0.6),
        (7, 0.7),
        (8, 0.4),
        (9, 0.3),
    ] {
        insert_top_far_engine(&mut top, ent, gain);
    }
    let ids: Vec<i32> = top.iter().flatten().map(|&(n, _)| n).collect();
    assert_eq!(ids, vec![2, 5, 7, 6, 3, 8]);
}
