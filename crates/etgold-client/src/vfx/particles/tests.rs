use super::pools::*;
use super::presets::*;
use super::spawn::*;
use super::tick::*;
use super::*;
use bevy_hanabi::{EffectMaterial, EffectSpawner, ParticleEffect, SpawnerSettings};

use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::fog::MapCollision;
use crate::render::visual_lab::VisualLabConfig;
use crate::vfx::decals::SpawnDecalEvent;
use crate::vfx::gore::GoreSettings;
use crate::vfx::lights::{CombatLightKind, SpawnCombatLightEvent};
use crate::vfx::particle_lighting::PARTICLE_LIGHT_PROP;
use crate::vfx::smoke::smoke_fairness_spec;
use crate::vfx::smoke::{ActiveSmokePlume, MAX_ACTIVE_SMOKE_PLUMES};
use crate::vfx::soft_particles::{SoftDepthParticle, SoftParticleDepth};

#[test]
fn vfx_quality_presets_scale_decorations_but_keep_covert_smoke_fair() {
    assert!(
        VfxQuality::Ultra.particle_density_scale() > VfxQuality::Enhanced.particle_density_scale()
    );
    assert!(
        VfxQuality::Enhanced.particle_density_scale()
            > VfxQuality::Classic.particle_density_scale()
    );
    assert!(VfxQuality::Ultra.soft_particles_enabled());
    assert!(VfxQuality::Enhanced.soft_particles_enabled());
    assert!(!VfxQuality::Classic.soft_particles_enabled());

    let ultra = smoke_fairness_spec(VfxQuality::Ultra, SmokeKind::CovertSmoke);
    let enhanced = smoke_fairness_spec(VfxQuality::Enhanced, SmokeKind::CovertSmoke);
    let classic = smoke_fairness_spec(VfxQuality::Classic, SmokeKind::CovertSmoke);

    // Competitive fairness invariant: occlusion radius & core opacity MUST be identical.
    assert!((ultra.occlusion_radius_scale - enhanced.occlusion_radius_scale).abs() < 1e-6);
    assert!((enhanced.occlusion_radius_scale - classic.occlusion_radius_scale).abs() < 1e-6);
    assert!((ultra.core_opacity - enhanced.core_opacity).abs() < 1e-6);
    assert!((enhanced.core_opacity - classic.core_opacity).abs() < 1e-6);

    // Classic uses larger hard-edge puffs to maintain identical silhouette with lower count.
    assert!(!classic.soft_edge_fade);
    assert!(enhanced.soft_edge_fade);
    assert!(classic.particle_size >= enhanced.particle_size);
}

fn setup_vfx_test_app(quality: VfxQuality, gore: GoreSettings) -> App {
    let mut app = App::new();
    app.insert_resource(quality)
        .insert_resource(gore)
        .init_resource::<Assets<EffectAsset>>()
        .init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<StandardMaterial>>()
        .add_message::<SpawnVfxEvent>()
        .add_message::<SpawnCombatLightEvent>()
        .add_systems(Startup, init_vfx_presets)
        .add_systems(Update, handle_spawn_vfx_events);
    app.update();
    app
}

#[test]
fn tracer_material_cache_reuses_handles_across_many_bullets() {
    let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
    let before_mats = app.world().resource::<Assets<StandardMaterial>>().len();

    let gold = Color::srgba(1.0, 0.9, 0.6, 0.8);
    let red = Color::srgba(1.0, 0.2, 0.1, 0.8);
    {
        let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
        for i in 0..25 {
            msgs.write(SpawnVfxEvent::Tracer {
                start: Vec3::new(0.0, 0.0, i as f32),
                end: Vec3::new(0.0, 0.0, i as f32 + 500.0),
                color: gold,
                local_muzzle_hand: None,
            });
        }
        for i in 0..10 {
            msgs.write(SpawnVfxEvent::Tracer {
                start: Vec3::new(10.0, 0.0, i as f32),
                end: Vec3::new(10.0, 0.0, i as f32 + 500.0),
                color: red,
                local_muzzle_hand: None,
            });
        }
    }
    app.update();

    let after_mats = app.world().resource::<Assets<StandardMaterial>>().len();
    assert_eq!(
        after_mats - before_mats,
        2,
        "35 tracers across 2 colors must allocate only 2 cached materials"
    );
    assert_eq!(
        app.world()
            .resource::<VfxEffectPresets>()
            .tracer_materials
            .entries
            .len(),
        2
    );
}

#[test]
fn combat_bursts_apply_vfx_quality_density_and_soft_particles() {
    let mut classic_app = setup_vfx_test_app(VfxQuality::Classic, GoreSettings::default());
    let mut ultra_app = setup_vfx_test_app(VfxQuality::Ultra, GoreSettings::default());

    for app in [&mut classic_app, &mut ultra_app] {
        app.world_mut()
            .resource_mut::<Messages<SpawnVfxEvent>>()
            .write(SpawnVfxEvent::Explosion {
                pos: Vec3::ZERO,
                normal: Vec3::Y,
                radius: 128.0,
                kind: ExplosionKind::Grenade,
                surface: ImpactSurface::Dirt,
            });
        app.update();
    }

    let classic_flash_expected = classic_app
        .world()
        .resource::<VfxEffectPresets>()
        .explosion_flash
        .clone();
    let ultra_flash_expected = ultra_app
        .world()
        .resource::<VfxEffectPresets>()
        .explosion_flash
        .clone();

    let mut q_classic = classic_app
        .world_mut()
        .query::<(&ParticleEffect, &EffectSpawner)>();
    let classic_effects: Vec<_> = q_classic.iter(classic_app.world()).collect();
    assert_eq!(classic_effects.len(), 1);
    assert_eq!(classic_effects[0].0.handle, classic_flash_expected);
    assert_eq!(
        classic_effects[0].1.settings.count(),
        scaled_burst_count(2.0, VfxQuality::Classic, 16).into()
    );

    let mut q_ultra = ultra_app
        .world_mut()
        .query::<(&ParticleEffect, &EffectSpawner)>();
    let ultra_effects: Vec<_> = q_ultra.iter(ultra_app.world()).collect();
    assert!(
        ultra_effects.len() > 1,
        "ultra explosions add embers and clods beyond the flash"
    );
    let ultra_flash = ultra_effects
        .iter()
        .find(|(pe, _)| pe.handle == ultra_flash_expected)
        .expect("ultra explosion emits flash burst");
    assert_eq!(
        ultra_flash.1.settings.count(),
        scaled_burst_count(2.0, VfxQuality::Ultra, 16).into()
    );

    let staged_count = |app: &mut App| -> usize {
        app.world_mut()
            .query::<&crate::vfx::sorted_smoke::SortedSmokeEmitter>()
            .iter(app.world())
            .find(|e| e.kind == crate::vfx::sorted_smoke::SortedSmokeEmitterKind::StagedBurst)
            .expect("explosion spawns staged volumetric burst")
            .staged
            .len()
    };
    let classic_staged = staged_count(&mut classic_app);
    let ultra_staged = staged_count(&mut ultra_app);
    assert!(
        ultra_staged > classic_staged,
        "ultra staged blast ({ultra_staged}) must scale above classic ({classic_staged})"
    );

    // Soft-particle preset selection: Classic picks the hard-edge blood puff asset while Ultra
    // picks the soft-faded variant and scales burst density.
    for app in [&mut classic_app, &mut ultra_app] {
        app.world_mut()
            .resource_mut::<Messages<SpawnVfxEvent>>()
            .write(SpawnVfxEvent::BloodPuff {
                pos: Vec3::ZERO,
                normal: Vec3::Y,
                scale: 1.0,
            });
        app.update();
    }
    let classic_blood_expected = classic_app
        .world()
        .resource::<VfxEffectPresets>()
        .blood_puff_classic
        .clone();
    let ultra_blood_expected = ultra_app
        .world()
        .resource::<VfxEffectPresets>()
        .blood_puff
        .clone();
    let mut q_classic = classic_app
        .world_mut()
        .query::<(&ParticleEffect, &EffectSpawner)>();
    let classic_blood = q_classic
        .iter(classic_app.world())
        .find(|(pe, _)| pe.handle == classic_blood_expected)
        .expect("classic blood puff uses hard-edge preset");
    assert_eq!(
        classic_blood.1.settings.count(),
        scaled_burst_count(18.0, VfxQuality::Classic, 96).into()
    );
    let mut q_ultra = ultra_app
        .world_mut()
        .query::<(&ParticleEffect, &EffectSpawner)>();
    let ultra_blood = q_ultra
        .iter(ultra_app.world())
        .find(|(pe, _)| pe.handle == ultra_blood_expected)
        .expect("ultra blood puff uses soft preset");
    assert_eq!(
        ultra_blood.1.settings.count(),
        scaled_burst_count(18.0, VfxQuality::Ultra, 96).into()
    );
}

#[test]
fn blood_and_gibs_spawn_crimson_effects_respecting_gore_and_never_orange_sparks() {
    let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
    let sparks_handle = app
        .world()
        .resource::<VfxEffectPresets>()
        .impact_sparks
        .clone();
    let blood_handle = app
        .world()
        .resource::<VfxEffectPresets>()
        .blood_puff
        .clone();
    let droplets_handle = app
        .world()
        .resource::<VfxEffectPresets>()
        .blood_droplets
        .clone();
    let charred_bits_handle = app
        .world()
        .resource::<VfxEffectPresets>()
        .blood_charred_bits
        .clone();
    let gib_handle = app.world().resource::<VfxEffectPresets>().gib_burst.clone();
    let gib_burnt_bits_handle = app
        .world()
        .resource::<VfxEffectPresets>()
        .gib_burnt_bits
        .clone();
    let gib_burnt_soot_handle = app
        .world()
        .resource::<VfxEffectPresets>()
        .gib_burnt_soot
        .clone();

    // Blood mist, droplets, gib bursts, and burnt/charred bits declare scene-lighting properties
    // so they react naturally to map shadows instead of glowing flat red in dark rooms.
    {
        let effects = app.world().resource::<Assets<EffectAsset>>();
        for h in [
            &blood_handle,
            &droplets_handle,
            &charred_bits_handle,
            &gib_handle,
            &gib_burnt_bits_handle,
            &gib_burnt_soot_handle,
        ] {
            let asset = effects.get(h).expect("blood/gib effect asset");
            assert!(
                asset
                    .properties()
                    .iter()
                    .any(|p| p.name() == PARTICLE_LIGHT_PROP),
                "{}: missing {PARTICLE_LIGHT_PROP}",
                asset.name
            );
        }
    }

    app.world_mut()
        .resource_mut::<Messages<SpawnVfxEvent>>()
        .write(SpawnVfxEvent::BloodPuff {
            pos: Vec3::ZERO,
            normal: Vec3::Y,
            scale: 1.0,
        });
    app.world_mut()
        .resource_mut::<Messages<SpawnVfxEvent>>()
        .write(SpawnVfxEvent::GibBurst {
            pos: Vec3::X * 20.0,
            normal: Vec3::Y,
            scale: 1.2,
        });
    app.world_mut()
        .resource_mut::<Messages<SpawnVfxEvent>>()
        .write(SpawnVfxEvent::ImpactSparks {
            pos: Vec3::Z * 10.0,
            normal: Vec3::Y,
            surface: ImpactSurface::Flesh,
        });
    app.update();

    let mut q = app.world_mut().query::<&ParticleEffect>();
    let handles: Vec<_> = q.iter(app.world()).map(|e| e.handle.clone()).collect();
    assert!(handles.contains(&blood_handle));
    assert!(handles.contains(&droplets_handle));
    assert!(handles.contains(&charred_bits_handle));
    assert!(handles.contains(&gib_handle));
    assert!(handles.contains(&gib_burnt_bits_handle));
    assert!(handles.contains(&gib_burnt_soot_handle));
    assert!(
        !handles.contains(&sparks_handle),
        "flesh/blood/gibs must NEVER emit orange metallic impact sparks"
    );

    // Disabling blood/gibs suppresses both BloodPuff and GibBurst.
    let mut no_gore_app = setup_vfx_test_app(
        VfxQuality::Enhanced,
        GoreSettings {
            show_blood: false,
            gibs: false,
            ..GoreSettings::default()
        },
    );
    no_gore_app
        .world_mut()
        .resource_mut::<Messages<SpawnVfxEvent>>()
        .write(SpawnVfxEvent::BloodPuff {
            pos: Vec3::ZERO,
            normal: Vec3::Y,
            scale: 1.0,
        });
    no_gore_app
        .world_mut()
        .resource_mut::<Messages<SpawnVfxEvent>>()
        .write(SpawnVfxEvent::GibBurst {
            pos: Vec3::ZERO,
            normal: Vec3::Y,
            scale: 1.0,
        });
    no_gore_app.update();

    let mut q_off = no_gore_app.world_mut().query::<&ParticleEffect>();
    assert_eq!(q_off.iter(no_gore_app.world()).count(), 0);
}

fn count_with<T: Component>(app: &mut App) -> usize {
    let mut q = app.world_mut().query_filtered::<(), With<T>>();
    q.iter(app.world()).count()
}

fn empty_bsp() -> etgold_bsp::BspMap {
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspHeader, BspMap, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
    };
    BspMap {
        header: BspHeader {
            magic: BSP_MAGIC,
            version: BSP_VERSION,
            lumps: [LumpDirEntry {
                offset: 0,
                length: 0,
            }; LUMP_COUNT],
        },
        entities: Vec::new(),
        shaders: Vec::new(),
        planes: Vec::new(),
        nodes: Vec::new(),
        leaves: Vec::new(),
        leaf_faces: Vec::new(),
        leaf_brushes: Vec::new(),
        models: Vec::new(),
        brushes: Vec::new(),
        brush_sides: Vec::new(),
        draw_verts: Vec::new(),
        draw_indexes: Vec::new(),
        fogs: Vec::new(),
        faces: Vec::new(),
        lightmaps: Vec::new(),
        light_grid: LightGrid::empty(),
        vis_data: BspVisData::default(),
    }
}

#[test]
fn vfx_entity_ring_evicts_oldest_and_forgets_expired() {
    let mut world = World::new();
    let ids: Vec<Entity> = (0..5).map(|_| world.spawn_empty().id()).collect();
    let mut ring = VfxEntityRing::new(3);
    assert_eq!(ring.push(ids[0]), None);
    assert_eq!(ring.push(ids[1]), None);
    assert_eq!(ring.push(ids[2]), None);
    assert_eq!(ring.push(ids[3]), Some(ids[0]));
    assert_eq!(ring.len(), 3);
    ring.retain_alive(|e| e != ids[1]);
    assert_eq!(ring.len(), 2);
    // Room freed by an expired entry means no eviction on the next push.
    assert_eq!(ring.push(ids[4]), None);
    assert_eq!(ring.drain(), vec![ids[2], ids[3], ids[4]]);
    assert!(ring.is_empty());
}

#[test]
fn shells_gibs_tracers_and_smoke_stay_within_fixed_caps() {
    let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());

    // Sustained automatic fire: 3 frames x 70 brass casings.
    let total_shells = 210;
    for frame in 0..3 {
        {
            let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
            for i in 0..70 {
                msgs.write(SpawnVfxEvent::ShellCasing {
                    pos: Vec3::new((frame * 70 + i) as f32, 0.0, 0.0),
                    vel: Vec3::Y,
                    model: BrassModel::SmallGun,
                });
            }
        }
        app.update();
    }
    app.update();
    let mut shells = app
        .world_mut()
        .query_filtered::<&Transform, With<ShellCasingPhysics>>();
    let xs: Vec<f32> = shells
        .iter(app.world())
        .map(|tf| tf.translation.x)
        .collect();
    assert_eq!(xs.len(), MAX_SHELL_CASINGS);
    let oldest_kept = xs.iter().copied().fold(f32::INFINITY, f32::min);
    assert_eq!(
        oldest_kept,
        (total_shells - MAX_SHELL_CASINGS) as f32,
        "the oldest casings must be the ones evicted"
    );

    {
        let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
        for i in 0..(MAX_TRACERS + 36) {
            msgs.write(SpawnVfxEvent::Tracer {
                start: Vec3::new(0.0, 0.0, i as f32),
                end: Vec3::new(0.0, 0.0, i as f32 + 900.0),
                color: Color::WHITE,
                local_muzzle_hand: None,
            });
        }
        for i in 0..(MAX_ACTIVE_SMOKE_PLUMES + 3) {
            msgs.write(SpawnVfxEvent::SmokePlume {
                pos: Vec3::new(i as f32 * 100.0, 0.0, 0.0),
                radius: 0.0,
                duration_sec: 15.0,
                kind: SmokeKind::CovertSmoke,
            });
        }
    }
    app.update();
    app.update();
    assert_eq!(count_with::<TracerBeam>(&mut app), MAX_TRACERS);
    assert_eq!(
        count_with::<ActiveSmokePlume>(&mut app),
        MAX_ACTIVE_SMOKE_PLUMES
    );
    let mut plumes = app.world_mut().query::<(
        &ActiveSmokePlume,
        Option<&crate::render::bsp_loader::PvsCluster>,
    )>();
    for (plume, pvs) in plumes.iter(app.world()) {
        assert!(pvs.is_some(), "smoke plumes spawn with a PvsCluster");
        assert!(
            plume.center.x >= 300.0,
            "the oldest smoke plumes must be evicted first"
        );
    }

    // Gib chunks (4 per burst at Enhanced) are capped independently of brass.
    let mut gib_app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
    {
        let mut msgs = gib_app
            .world_mut()
            .resource_mut::<Messages<SpawnVfxEvent>>();
        for i in 0..60 {
            msgs.write(SpawnVfxEvent::GibBurst {
                pos: Vec3::new(i as f32, 0.0, 0.0),
                normal: Vec3::Y,
                scale: 1.0,
            });
        }
    }
    gib_app.update();
    gib_app.update();
    assert_eq!(
        count_with::<ShellCasingPhysics>(&mut gib_app),
        MAX_GIB_CHUNKS
    );
}

#[test]
fn map_change_clears_pooled_bursts_and_transient_vfx() {
    let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
    app.insert_resource(LoadedMapAssets {
        bsp: Some(std::sync::Arc::new(empty_bsp())),
        ..Default::default()
    });
    app.update();

    {
        let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
        msgs.write(SpawnVfxEvent::Explosion {
            pos: Vec3::ZERO,
            normal: Vec3::Y,
            radius: 128.0,
            kind: ExplosionKind::Grenade,
            surface: ImpactSurface::Dirt,
        });
        msgs.write(SpawnVfxEvent::ShellCasing {
            pos: Vec3::ZERO,
            vel: Vec3::Y,
            model: BrassModel::SmallGun,
        });
        msgs.write(SpawnVfxEvent::SmokePlume {
            pos: Vec3::ZERO,
            radius: 0.0,
            duration_sec: 15.0,
            kind: SmokeKind::CovertSmoke,
        });
    }
    app.update();
    assert!(count_with::<PooledBurstEffect>(&mut app) > 0);
    assert_eq!(count_with::<PooledShellCasing>(&mut app), 1);
    assert!(count_with::<ExpCombatDebris>(&mut app) > 0);
    assert!(count_with::<ShellCasingPhysics>(&mut app) > 1);
    assert_eq!(count_with::<ActiveSmokePlume>(&mut app), 1);

    // Loading a different BSP releases every pooled emitter and transient entity.
    app.world_mut().resource_mut::<LoadedMapAssets>().bsp = Some(std::sync::Arc::new(empty_bsp()));
    app.update();
    assert_eq!(count_with::<PooledBurstEffect>(&mut app), 0);
    assert_eq!(count_with::<PooledShellCasing>(&mut app), 0);
    assert_eq!(count_with::<ExpCombatDebris>(&mut app), 0);
    assert_eq!(count_with::<ShellCasingPhysics>(&mut app), 0);
    assert_eq!(count_with::<ActiveSmokePlume>(&mut app), 0);

    // The pool rebuilds lazily on the new map.
    app.world_mut()
        .resource_mut::<Messages<SpawnVfxEvent>>()
        .write(SpawnVfxEvent::Explosion {
            pos: Vec3::ZERO,
            normal: Vec3::Y,
            radius: 128.0,
            kind: ExplosionKind::Grenade,
            surface: ImpactSurface::Dirt,
        });
    app.update();
    assert!(count_with::<PooledBurstEffect>(&mut app) > 0);
}

#[derive(Resource, Default)]
struct ChangedTransforms(usize);

fn count_changed_transforms(
    q: Query<(), (Changed<Transform>, With<TracerFlight>)>,
    mut n: ResMut<ChangedTransforms>,
) {
    n.0 = q.iter().count();
}

#[test]
fn tick_tracers_skips_stationary_beams() {
    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<ChangedTransforms>()
        .add_systems(Update, (tick_tracers, count_changed_transforms).chain());
    let still = app
        .world_mut()
        .spawn((
            Transform::from_xyz(1.0, 2.0, 3.0),
            TracerFlight {
                velocity: Vec3::ZERO,
                snap_local_muzzle: None,
            },
        ))
        .id();
    let moving = app
        .world_mut()
        .spawn((
            Transform::default(),
            TracerFlight {
                velocity: Vec3::new(0.0, 0.0, 4500.0),
                snap_local_muzzle: None,
            },
        ))
        .id();
    app.update();
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(std::time::Duration::from_millis(16));
    app.update();
    assert_eq!(app.world().resource::<ChangedTransforms>().0, 1);
    assert_eq!(
        app.world().get::<Transform>(still).unwrap().translation,
        Vec3::new(1.0, 2.0, 3.0)
    );
    assert!(app.world().get::<Transform>(moving).unwrap().translation.z > 0.0);
}

/// `r_expEnabled 1` + the given Visual Lab toggles, optionally with the scene-depth copy.
fn enable_visual_lab(app: &mut App, soft: bool, debris: bool, depth_target: bool) {
    app.insert_resource(VisualLabConfig {
        enabled: true,
        soft_particles: soft,
        combat_debris: debris,
        ..Default::default()
    });
    if depth_target {
        app.insert_resource(SoftParticleDepth {
            image: Some(Handle::default()),
            size: UVec2::new(640, 480),
        });
    }
}

#[test]
fn soft_particles_use_depth_variants_on_every_quality_and_keep_smoke_fair() {
    for quality in [VfxQuality::Classic, VfxQuality::Enhanced, VfxQuality::Ultra] {
        let mut app = setup_vfx_test_app(quality, GoreSettings::default());
        enable_visual_lab(&mut app, true, false, true);
        {
            let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
            msgs.write(SpawnVfxEvent::Explosion {
                pos: Vec3::ZERO,
                normal: Vec3::Y,
                radius: 128.0,
                kind: ExplosionKind::Grenade,
                surface: ImpactSurface::Dirt,
            });
            msgs.write(SpawnVfxEvent::FlamethrowerJet {
                pos: Vec3::ZERO,
                dir: Vec3::Z,
                follow_local_muzzle: false,
            });
            msgs.write(SpawnVfxEvent::SmokePlume {
                pos: Vec3::new(500.0, 0.0, 0.0),
                radius: 0.0,
                duration_sec: 15.0,
                kind: SmokeKind::CovertSmoke,
            });
        }
        app.update();
        let presets = app.world().resource::<VfxEffectPresets>();
        let presets = (
            presets.explosion_flash_soft_depth.clone(),
            presets.flamethrower_jet_soft_depth.clone(),
        );
        let mut q = app.world_mut().query::<(
            &ParticleEffect,
            Option<&EffectMaterial>,
            Has<SoftDepthParticle>,
        )>();
        let effects: Vec<_> = q
            .iter(app.world())
            .map(|(pe, m, soft)| (pe.handle.clone(), m.is_some(), soft))
            .collect();
        for h in [
            &presets.0, // fireball
            &presets.1, // flamethrower
        ] {
            let (_, has_mat, soft) = effects
                .iter()
                .find(|(eh, _, _)| eh == h)
                .unwrap_or_else(|| panic!("{quality:?}: depth-soft burst missing"));
            assert!(*has_mat && *soft);
        }
        // Covert Ops smoke uses the depth-sorted smoke renderer with `SoftDepthParticle` and
        // preserves identical gameplay occlusion across qualities.
        let mut plumes = app.world_mut().query::<(
            &ActiveSmokePlume,
            &crate::vfx::sorted_smoke::SortedSmokeEmitter,
            Has<SoftDepthParticle>,
        )>();
        let (plume, smoke_emitter, has_soft) = plumes.single(app.world()).unwrap();
        assert!(has_soft, "{quality:?}: covert smoke not depth-soft");
        let spec = smoke_fairness_spec(quality, SmokeKind::CovertSmoke);
        assert_eq!(
            smoke_emitter.kind,
            crate::vfx::sorted_smoke::SortedSmokeEmitterKind::CovertSmoke {
                soft_edge_fade: spec.soft_edge_fade,
                particle_size: spec.particle_size,
                core_opacity: spec.core_opacity,
            }
        );
        assert_eq!(plume.core_opacity, crate::vfx::COVERT_SMOKE_CORE_OPACITY);
        assert_eq!(spec.core_opacity, crate::vfx::COVERT_SMOKE_CORE_OPACITY);
        assert_eq!(
            plume.occlusion_radius,
            crate::vfx::COVERT_SMOKE_DEFAULT_RADIUS * spec.occlusion_radius_scale
        );
    }

    // Feature on but no depth copy yet (no camera): the old hard/round presets are used
    // (sprite-only `EffectMaterial` with 1 image, no depth texture slot or `SoftDepthParticle`).
    let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
    enable_visual_lab(&mut app, true, false, false);
    app.world_mut()
        .resource_mut::<Messages<SpawnVfxEvent>>()
        .write(SpawnVfxEvent::Explosion {
            pos: Vec3::ZERO,
            normal: Vec3::Y,
            radius: 128.0,
            kind: ExplosionKind::Grenade,
            surface: ImpactSurface::Dirt,
        });
    app.update();
    assert_eq!(count_with::<SoftDepthParticle>(&mut app), 0);
    {
        let mut mats = app.world_mut().query::<&EffectMaterial>();
        assert!(
            mats.iter(app.world()).all(|m| m.images.len() <= 1),
            "hard explosion emitters must not bind a depth texture"
        );
    }
}

#[test]
fn pooled_bursts_drop_the_depth_material_when_soft_particles_turn_off() {
    let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
    enable_visual_lab(&mut app, true, false, true);
    let explode = |app: &mut App| {
        let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
        for i in 0..BurstArchetype::ExplosionFlash.ring_capacity() {
            msgs.write(SpawnVfxEvent::Explosion {
                pos: Vec3::new(i as f32, 0.0, 0.0),
                normal: Vec3::Y,
                radius: 128.0,
                kind: ExplosionKind::Grenade,
                surface: ImpactSurface::Dirt,
            });
        }
    };
    explode(&mut app);
    app.update();
    let soft_count = count_with::<SoftDepthParticle>(&mut app);
    assert!(soft_count > 0);

    app.world_mut()
        .resource_mut::<VisualLabConfig>()
        .soft_particles = false;
    explode(&mut app);
    app.update();
    app.update();
    let flash = app
        .world()
        .resource::<VfxEffectPresets>()
        .explosion_flash
        .clone();
    let mut q = app
        .world_mut()
        .query_filtered::<(&ParticleEffect, Option<&EffectMaterial>), With<PooledBurstEffect>>();
    for (pe, mat) in q.iter(app.world()) {
        if pe.handle == flash {
            assert!(
                mat.is_none_or(|m| m.images.len() <= 1),
                "recycled hard burst kept the depth material"
            );
        }
    }
    let mut soft_pooled = app
        .world_mut()
        .query_filtered::<(), (With<PooledBurstEffect>, With<SoftDepthParticle>)>();
    assert_eq!(soft_pooled.iter(app.world()).count(), 0);
}

/// `#200` regression: turning `r_expSoftParticles` on mid-match recycled hard pooled
/// bursts by swapping their effect handle in place, and Hanabi dispatched the old pipeline
/// with the new depth material's bind group (wgpu validation error, the client quit). A
/// variant change must respawn the emitter: no entity ever changes its effect asset.
#[test]
fn pooled_bursts_respawn_instead_of_swapping_the_effect_variant_in_place() {
    let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
    enable_visual_lab(&mut app, false, false, false);
    let explode = |app: &mut App| {
        let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
        for i in 0..BurstArchetype::ExplosionFlash.ring_capacity() {
            msgs.write(SpawnVfxEvent::Explosion {
                pos: Vec3::new(i as f32, 0.0, 0.0),
                normal: Vec3::Y,
                radius: 128.0,
                kind: ExplosionKind::Grenade,
                surface: ImpactSurface::Dirt,
            });
        }
    };
    let snapshot = |app: &mut App| {
        let mut q = app
            .world_mut()
            .query_filtered::<(Entity, &ParticleEffect), With<PooledBurstEffect>>();
        q.iter(app.world())
            .map(|(e, pe)| (e, pe.handle.id()))
            .collect::<std::collections::HashMap<_, _>>()
    };
    explode(&mut app);
    app.update();
    let hard = snapshot(&mut app);
    assert!(!hard.is_empty());

    for soft in [true, false] {
        enable_visual_lab(&mut app, soft, false, soft);
        app.update();
        explode(&mut app);
        app.update();
        app.update();
        let now = snapshot(&mut app);
        for (entity, handle) in &now {
            if let Some(before) = hard.get(entity) {
                assert_eq!(
                    before, handle,
                    "pooled burst {entity} changed its effect asset"
                );
            }
        }
        let mut q = app.world_mut().query_filtered::<(
            &ParticleEffect,
            Option<&EffectMaterial>,
            Has<SoftDepthParticle>,
        ), With<PooledBurstEffect>>();
        let fireball = app
            .world()
            .resource::<VfxEffectPresets>()
            .explosion_fireball
            .clone();
        for (pe, mat, tagged) in q.iter(app.world()) {
            if pe.handle == fireball {
                assert!(
                    mat.is_none_or(|m| m.images.len() <= 1) && !tagged,
                    "hard burst with a depth material"
                );
            }
        }
    }
}

#[test]
fn combat_debris_pool_is_capped_and_unknown_surfaces_fall_back_to_neutral_chips() {
    let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
    enable_visual_lab(&mut app, false, true, false);
    for frame in 0..4 {
        {
            let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
            for i in 0..40 {
                msgs.write(SpawnVfxEvent::ImpactSparks {
                    pos: Vec3::new((frame * 40 + i) as f32, 0.0, 0.0),
                    normal: Vec3::Y,
                    surface: ImpactSurface::Stone,
                });
                msgs.write(SpawnVfxEvent::ShellCasing {
                    pos: Vec3::new(i as f32, 5.0, 0.0),
                    vel: Vec3::Y,
                    model: BrassModel::SmallGun,
                });
            }
        }
        app.update();
        assert!(
            count_with::<ExpCombatDebris>(&mut app) <= MAX_EXP_COMBAT_DEBRIS,
            "frame {frame}: debris pool exceeded its cap"
        );
        assert!(
            count_with::<ShellCasingPhysics>(&mut app) <= MAX_EXP_COMBAT_DEBRIS + MAX_SHELL_CASINGS
        );
    }
    assert_eq!(
        count_with::<ExpCombatDebris>(&mut app),
        MAX_EXP_COMBAT_DEBRIS
    );

    // Custom brushes without SURF_*STEPS map to stone: neutral stone chips (never wood /
    // snow), using the shared stone debris material.
    let surface = crate::vfx::routing::impact_surface_from_flags(0);
    assert_eq!(surface, ImpactSurface::Stone);
    let mut fresh = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
    enable_visual_lab(&mut fresh, false, true, false);
    fresh
        .world_mut()
        .resource_mut::<Messages<SpawnVfxEvent>>()
        .write(SpawnVfxEvent::ImpactSparks {
            pos: Vec3::ZERO,
            normal: Vec3::Y,
            surface,
        });
    fresh.update();
    let stone = fresh
        .world()
        .resource::<VfxEffectPresets>()
        .debris_stone_material
        .clone();
    let mut q = fresh
        .world_mut()
        .query_filtered::<&MeshMaterial3d<StandardMaterial>, With<ExpCombatDebris>>();
    let mats: Vec<_> = q.iter(fresh.world()).map(|m| m.0.clone()).collect();
    assert!(!mats.is_empty());
    assert!(mats.iter().all(|m| *m == stone));
}

fn effect_handles(app: &mut App) -> Vec<Handle<EffectAsset>> {
    let mut q = app.world_mut().query::<&ParticleEffect>();
    q.iter(app.world()).map(|pe| pe.handle.clone()).collect()
}

#[test]
fn non_metal_impacts_never_emit_orange_sparks() {
    for (surface, expected) in [
        (ImpactSurface::Stone, "dust"),
        (ImpactSurface::Wood, "wood"),
        (ImpactSurface::Dirt, "dirt"),
        (ImpactSurface::Snow, "snow"),
        (ImpactSurface::Glass, "glass"),
        (ImpactSurface::Metal, "sparks"),
    ] {
        let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
        app.world_mut()
            .resource_mut::<Messages<SpawnVfxEvent>>()
            .write(SpawnVfxEvent::ImpactSparks {
                pos: Vec3::ZERO,
                normal: Vec3::Y,
                surface,
            });
        app.update();
        let presets = app.world().resource::<VfxEffectPresets>().clone();
        let want = match expected {
            "dust" => presets.fx.impact_dust.clone(),
            "wood" => presets.fx.impact_wood.clone(),
            "dirt" => presets.fx.impact_dirt.clone(),
            "snow" => presets.fx.impact_snow.clone(),
            "glass" => presets.fx.impact_glass.clone(),
            _ => presets.impact_sparks.clone(),
        };
        let handles = effect_handles(&mut app);
        assert!(
            handles.contains(&want),
            "{surface:?} uses its {expected} burst"
        );
        assert_eq!(
            handles.contains(&presets.impact_sparks),
            surface == ImpactSurface::Metal,
            "{surface:?}: only metal sparks"
        );
    }
}

#[test]
fn major_blasts_add_shockwave_smoke_and_dirt_stages() {
    let mut app = setup_vfx_test_app(VfxQuality::Classic, GoreSettings::default());
    app.world_mut()
        .resource_mut::<Messages<SpawnVfxEvent>>()
        .write(SpawnVfxEvent::Explosion {
            pos: Vec3::ZERO,
            normal: Vec3::Y,
            radius: 128.0,
            kind: ExplosionKind::Dynamite,
            surface: ImpactSurface::Dirt,
        });
    app.update();
    let presets = app.world().resource::<VfxEffectPresets>().clone();
    let handles = effect_handles(&mut app);
    for stage in [presets.explosion_flash, presets.fx.blast_dirt] {
        assert!(handles.contains(&stage));
    }
    let mut staged = app
        .world_mut()
        .query::<&crate::vfx::sorted_smoke::SortedSmokeEmitter>();
    let emitter = staged
        .iter(app.world())
        .find(|e| e.kind == crate::vfx::sorted_smoke::SortedSmokeEmitterKind::StagedBurst)
        .expect("major blasts must spawn depth-sorted staged blast layers");
    assert!(
        emitter
            .staged
            .iter()
            .any(|p| p.atlas == crate::vfx::sorted_smoke::SmokeAtlas::Explosion),
        "staged blast must include sorted hero fireball lobes"
    );
    assert!(
        emitter
            .staged
            .iter()
            .any(|p| p.atlas == crate::vfx::sorted_smoke::SmokeAtlas::Cloud),
        "staged blast must include sorted shockwave dust & smoke"
    );
}

#[test]
fn brass_ejects_on_classic_and_gibs_bounce_and_linger() {
    let mut app = setup_vfx_test_app(VfxQuality::Classic, GoreSettings::default());
    {
        let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
        msgs.write(SpawnVfxEvent::ShellCasing {
            pos: Vec3::ZERO,
            vel: Vec3::X * 60.0 + Vec3::Y * 100.0,
            model: BrassModel::SmallGun,
        });
        msgs.write(SpawnVfxEvent::GibBurst {
            pos: Vec3::ZERO,
            normal: Vec3::Y,
            scale: 1.0,
        });
    }
    app.update();
    let mut q = app
        .world_mut()
        .query::<(&WorldBounce, &EphemeralVfx, Has<GibChunk>)>();
    let all: Vec<_> = q
        .iter(app.world())
        .map(|(b, e, g)| (b.bounces_remaining, e.remaining_sec, g))
        .collect();
    assert!(
        all.iter().any(|&(b, _, gib)| !gib && b > 0),
        "Classic brass spawns and bounces by default"
    );
    let gibs: Vec<_> = all.iter().filter(|(_, _, g)| *g).collect();
    assert!(!gibs.is_empty());
    assert!(gibs.iter().all(|(b, life, _)| *b > 0 && *life >= 5.0));
}

/// Clip map of one solid floor slab whose top is at ET `z = 0`.
fn floor_clip() -> etgold_physics::ClipMap {
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspHeader, BspLeaf, BspModel, BspNode,
        BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
    };
    let (mins, maxs) = (
        glam::Vec3::new(-512.0, -512.0, -64.0),
        glam::Vec3::splat(512.0),
    );
    let maxs = glam::Vec3::new(maxs.x, maxs.y, 0.0);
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
    let leaf = |cluster: i32, mins: [i32; 3], maxs: [i32; 3]| BspLeaf {
        cluster,
        area: 0,
        mins,
        maxs,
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
            name: "textures/common/stone".to_owned(),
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

/// `#200` regression: Visual Lab brass / impact debris used to keep falling after its last
/// bounce and sink through the floor; it must come to rest on it like default brass.
#[test]
fn combat_debris_comes_to_rest_on_the_floor_after_its_bounces() {
    let mut app = App::new();
    app.add_message::<SpawnDecalEvent>()
        .init_resource::<Time>()
        .insert_resource(MapCollision {
            clip: Some(std::sync::Arc::new(floor_clip())),
        })
        .add_systems(Update, tick_shell_casings);
    let debris = app
        .world_mut()
        .spawn((
            Transform::from_translation(Vec3::new(0.0, 40.0, 0.0)),
            ShellCasingPhysics {
                velocity: Vec3::new(60.0, 120.0, 0.0),
                angular_velocity: Vec3::new(14.0, 9.0, 18.0),
            },
            ExpCombatDebris {
                bounces_remaining: 3,
            },
        ))
        .id();
    for _ in 0..360 {
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_millis(8));
        app.update();
    }
    let default_brass = app
        .world_mut()
        .spawn((
            Transform::from_translation(Vec3::new(0.0, 40.0, 0.0)),
            ShellCasingPhysics {
                velocity: Vec3::new(60.0, 120.0, 0.0),
                angular_velocity: Vec3::ZERO,
            },
            WorldBounce {
                bounces_remaining: 3,
                bounce_factor: 0.4,
            },
        ))
        .id();
    for _ in 0..360 {
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_millis(8));
        app.update();
    }
    let brass_y = app
        .world()
        .get::<Transform>(default_brass)
        .unwrap()
        .translation
        .y;
    assert!(
        (0.0..4.0).contains(&brass_y),
        "default brass rests (y = {brass_y})"
    );
    let y = app.world().get::<Transform>(debris).unwrap().translation.y;
    let phys = app.world().get::<ShellCasingPhysics>(debris).unwrap();
    assert!(
        (0.0..4.0).contains(&y),
        "debris rests on the floor (y = {y})"
    );
    assert_eq!(phys.velocity, Vec3::ZERO);
    assert_eq!(
        app.world()
            .get::<ExpCombatDebris>(debris)
            .unwrap()
            .bounces_remaining,
        0
    );
}

#[test]
fn ordnance_snaps_to_the_nearest_cgame_multiplier() {
    for kind in ExplosionKind::ALL {
        assert_eq!(ExplosionKind::from_cgame_scale(kind.scale_factor()), kind);
    }
    assert_eq!(
        ExplosionKind::from_cgame_scale(0.2),
        ExplosionKind::SmokeMarkerPop
    );
    assert_eq!(
        ExplosionKind::from_cgame_scale(9.0),
        ExplosionKind::Airstrike
    );
    assert!(ExplosionKind::Dynamite.is_major() && !ExplosionKind::Grenade.is_major());
}

#[test]
fn pliers_and_tools_emit_no_muzzle_light_while_firearms_do() {
    let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
    let tool_sparks = app
        .world()
        .resource::<VfxEffectPresets>()
        .tool_sparks
        .clone();

    {
        let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
        msgs.write(SpawnVfxEvent::ToolSparks {
            pos: Vec3::new(10.0, 20.0, 30.0),
            normal: Vec3::Y,
        });
        msgs.write(SpawnVfxEvent::MuzzleFlash {
            pos: Vec3::new(10.0, 20.0, 30.0),
            dir: Vec3::NEG_Z,
            weapon_id: crate::vfx::routing::WP_PLIERS,
            follow_local_muzzle: true,
        });
        // Knife (1) and Syringe (11) must emit neither flash nor combat light.
        msgs.write(SpawnVfxEvent::MuzzleFlash {
            pos: Vec3::ZERO,
            dir: Vec3::NEG_Z,
            weapon_id: 1,
            follow_local_muzzle: true,
        });
        msgs.write(SpawnVfxEvent::MuzzleFlash {
            pos: Vec3::ZERO,
            dir: Vec3::NEG_Z,
            weapon_id: 11,
            follow_local_muzzle: true,
        });
    }
    app.update();

    let handles = effect_handles(&mut app);
    assert!(
        handles.contains(&tool_sparks),
        "WP_PLIERS must spawn subtle tool sparks"
    );
    let lights: Vec<_> = app
        .world()
        .resource::<Messages<SpawnCombatLightEvent>>()
        .iter_current_update_messages()
        .cloned()
        .collect();
    assert!(
        lights.is_empty(),
        "WP_PLIERS and tools must emit zero dynamic combat lights, got {lights:?}"
    );

    // Real firearm (MP40 = 3) emits ET:Legacy 320u dynamic combat light (the flame itself is
    // rendered by the stock 3D `*_flash.mdc` model, not a synthetic Hanabi dot burst).
    app.world_mut()
        .resource_mut::<Messages<SpawnVfxEvent>>()
        .write(SpawnVfxEvent::MuzzleFlash {
            pos: Vec3::new(5.0, 10.0, 15.0),
            dir: Vec3::NEG_Z,
            weapon_id: 3,
            follow_local_muzzle: false,
        });
    app.update();
    let firearm_lights: Vec<_> = app
        .world()
        .resource::<Messages<SpawnCombatLightEvent>>()
        .iter_current_update_messages()
        .cloned()
        .collect();
    assert_eq!(firearm_lights.len(), 1);
    assert_eq!(firearm_lights[0].kind, CombatLightKind::MuzzleFlash);
    assert!(
        (firearm_lights[0].range - crate::vfx::lights::MUZZLE_FLASH_DLIGHT_RANGE).abs() < 1e-3,
        "muzzle flash dlight range must match ET:Legacy 320u"
    );
    assert!(barrel_smoke_puff_spec(10, true).is_some(), "Sten 1P smoke");
    assert!(barrel_smoke_puff_spec(54, false).is_some(), "MP34 3P smoke");
    assert!(
        barrel_smoke_puff_spec(43, true).is_some(),
        "MortarSet smoke"
    );
    assert!(
        barrel_smoke_puff_spec(5, true).is_some(),
        "Panzerfaust smoke"
    );
    assert!(
        barrel_smoke_puff_spec(3, true).is_none(),
        "MP40 has no barrel smoke"
    );
}

#[test]
fn local_muzzle_flash_tracks_live_viewmodel_anchor_while_strafing() {
    let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
    app.init_resource::<Time>()
        .init_resource::<crate::render::weapons::MuzzleAnchors>()
        .add_systems(Update, tick_ephemeral_vfx.after(handle_spawn_vfx_events));

    let initial_muzzle = Vec3::new(10.0, 50.0, -20.0);
    app.world_mut()
        .resource_mut::<crate::render::weapons::MuzzleAnchors>()
        .first_person = Some((0, initial_muzzle, Vec3::NEG_Z));
    app.world_mut()
        .resource_mut::<Messages<SpawnVfxEvent>>()
        .write(SpawnVfxEvent::FlamethrowerJet {
            pos: Vec3::new(-100.0, 0.0, 0.0),
            dir: Vec3::X,
            follow_local_muzzle: true,
        });
    app.update();

    // Player strafes laterally during the muzzle flash's short lifetime.
    let strafed_muzzle = Vec3::new(32.0, 50.0, -20.0);
    app.world_mut()
        .resource_mut::<crate::render::weapons::MuzzleAnchors>()
        .first_person = Some((0, strafed_muzzle, Vec3::NEG_Z));
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(std::time::Duration::from_millis(16));
    app.update();

    let mut q = app.world_mut().query::<(&Transform, &LocalMuzzleFollow)>();
    let (tf, follow) = q
        .single(app.world())
        .expect("one active local muzzle flash emitter");
    assert!(follow.active);
    assert!(
        (tf.translation - strafed_muzzle).length() < 1e-4,
        "local muzzle flash must stay locked to live viewmodel anchor while strafing"
    );

    // `PostUpdate` sync snaps to the same-frame strafed anchor even when `MuzzleAnchors`
    // moves after `Update` (matching `sync_viewmodel_system` -> `TransformSystems::Propagate`).
    let post_update_muzzle = Vec3::new(48.0, 50.0, -20.0);
    app.add_systems(PostUpdate, sync_local_muzzle_vfx_system);
    app.world_mut()
        .resource_mut::<crate::render::weapons::MuzzleAnchors>()
        .first_person = Some((0, post_update_muzzle, Vec3::NEG_Z));
    app.update();
    let mut q = app.world_mut().query::<(&Transform, &LocalMuzzleFollow)>();
    let (tf, follow) = q
        .single(app.world())
        .expect("one active local muzzle flash emitter");
    assert!(follow.active);
    assert!(
        (tf.translation - post_update_muzzle).length() < 1e-4,
        "PostUpdate muzzle sync must lock emitter to same-frame viewmodel anchor"
    );
}

#[test]
fn pooled_tracers_and_shells_reuse_entities_in_place_and_clear_on_map_change() {
    let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
    app.init_resource::<Time>()
        .add_message::<SpawnDecalEvent>()
        .insert_resource(LoadedMapAssets {
            bsp: Some(std::sync::Arc::new(empty_bsp())),
            ..Default::default()
        })
        .add_systems(
            Update,
            (tick_tracers, tick_shell_casings, tick_ephemeral_vfx).after(handle_spawn_vfx_events),
        );
    app.update();

    {
        let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
        msgs.write(SpawnVfxEvent::Tracer {
            start: Vec3::ZERO,
            end: Vec3::new(0.0, 0.0, 50.0),
            color: Color::WHITE,
            local_muzzle_hand: None,
        });
        msgs.write(SpawnVfxEvent::ShellCasing {
            pos: Vec3::new(1.0, 2.0, 3.0),
            vel: Vec3::Y * 40.0,
            model: BrassModel::SmallGun,
        });
    }
    app.update();

    let tracer_id = app
        .world_mut()
        .query_filtered::<Entity, With<PooledTracer>>()
        .single(app.world())
        .expect("one pooled tracer");
    let shell_id = app
        .world_mut()
        .query_filtered::<Entity, With<PooledShellCasing>>()
        .single(app.world())
        .expect("one pooled shell casing");
    assert!(
        app.world()
            .get::<crate::vfx::fragments::FragmentModel>(shell_id)
            .is_none(),
        "pooled shell casings must not queue FragmentModel placeholder replacement"
    );

    // Expire both: they hide in place rather than despawning.
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(std::time::Duration::from_secs(10));
    app.update();
    assert_eq!(
        app.world().get::<Visibility>(tracer_id),
        Some(&Visibility::Hidden)
    );
    assert!(!app.world().get::<PooledTracer>(tracer_id).unwrap().active);
    assert_eq!(
        app.world().get::<Visibility>(shell_id),
        Some(&Visibility::Hidden)
    );
    assert!(
        !app.world()
            .get::<PooledShellCasing>(shell_id)
            .unwrap()
            .active
    );

    // Next shot reuses the exact same entities in place.
    {
        let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
        msgs.write(SpawnVfxEvent::Tracer {
            start: Vec3::X * 10.0,
            end: Vec3::new(10.0, 0.0, 80.0),
            color: Color::srgb(1.0, 0.5, 0.2),
            local_muzzle_hand: None,
        });
        msgs.write(SpawnVfxEvent::ShellCasing {
            pos: Vec3::new(20.0, 30.0, 40.0),
            vel: Vec3::X * 50.0,
            model: BrassModel::SmallGun,
        });
    }
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(std::time::Duration::from_millis(1));
    app.update();
    assert_eq!(
        app.world_mut()
            .query_filtered::<Entity, With<PooledTracer>>()
            .single(app.world())
            .unwrap(),
        tracer_id
    );
    assert_eq!(
        app.world().get::<Visibility>(tracer_id),
        Some(&Visibility::Inherited)
    );
    assert_eq!(
        app.world_mut()
            .query_filtered::<Entity, With<PooledShellCasing>>()
            .single(app.world())
            .unwrap(),
        shell_id
    );
    assert_eq!(
        app.world().get::<Visibility>(shell_id),
        Some(&Visibility::Inherited)
    );

    // Map swap despawns pooled tracers and pooled shell casings cleanly.
    app.world_mut().resource_mut::<LoadedMapAssets>().bsp = Some(std::sync::Arc::new(empty_bsp()));
    app.update();
    assert_eq!(count_with::<TracerBeam>(&mut app), 0);
    assert_eq!(count_with::<PooledShellCasing>(&mut app), 0);
}

#[test]
fn idle_vfx_frame_does_not_mark_presets_changed() {
    let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
    app.update();
    let before = app
        .world()
        .resource_ref::<VfxEffectPresets>()
        .last_changed();
    app.update();
    let after = app
        .world()
        .resource_ref::<VfxEffectPresets>()
        .last_changed();
    assert_eq!(
        before, after,
        "empty SpawnVfxEvent frames must not dereference ResMut<VfxEffectPresets>"
    );
}

#[test]
fn shell_casing_ballistics_are_frame_rate_independent_across_60_240_360_fps() {
    let simulate = |fps: u32| -> (Vec3, Vec3, Quat) {
        let mut app = App::new();
        app.add_message::<SpawnDecalEvent>()
            .init_resource::<Time>()
            .add_systems(Update, tick_shell_casings);
        let shell = app
            .world_mut()
            .spawn((
                Transform::from_translation(Vec3::new(0.0, 200.0, 0.0)),
                ShellCasingPhysics {
                    velocity: Vec3::new(80.0, 140.0, -45.0),
                    angular_velocity: Vec3::new(6.0, 10.0, -4.0),
                },
            ))
            .id();
        let step = std::time::Duration::from_secs_f64(1.0 / f64::from(fps));
        for _ in 0..fps {
            app.world_mut().resource_mut::<Time>().advance_by(step);
            app.update();
        }
        let tf = *app.world().get::<Transform>(shell).unwrap();
        let vel = app
            .world()
            .get::<ShellCasingPhysics>(shell)
            .unwrap()
            .velocity;
        (tf.translation, vel, tf.rotation)
    };

    let (p60, v60, r60) = simulate(60);
    let (p240, v240, r240) = simulate(240);
    let (p360, v360, r360) = simulate(360);

    // Exact closed-form kinematics after 1.0 s: y = 200 + 140*1 - 0.5*640*1^2 = 20.0.
    for (p, v, r) in [(p60, v60, r60), (p240, v240, r240), (p360, v360, r360)] {
        assert!((p.y - 20.0).abs() < 1e-2, "ballistic y={}", p.y);
        assert!((p - p60).length() < 1e-2, "pos diverged: {p:?} vs {p60:?}");
        assert!((v - v60).length() < 1e-2, "vel diverged: {v:?} vs {v60:?}");
        assert!(
            r.angle_between(r60) < 1e-2,
            "spin diverged: {} rad",
            r.angle_between(r60)
        );
    }

    // Huge single-frame hitch (5 s) is clamped to MAX_VISUAL_DT_SEC (0.1 s) for motion.
    let mut hitch_app = App::new();
    hitch_app
        .add_message::<SpawnDecalEvent>()
        .init_resource::<Time>()
        .add_systems(Update, tick_shell_casings);
    let shell = hitch_app
        .world_mut()
        .spawn((
            Transform::from_translation(Vec3::new(0.0, 200.0, 0.0)),
            ShellCasingPhysics {
                velocity: Vec3::ZERO,
                angular_velocity: Vec3::ZERO,
            },
        ))
        .id();
    hitch_app
        .world_mut()
        .resource_mut::<Time>()
        .advance_by(std::time::Duration::from_secs(5));
    hitch_app.update();
    let hitch_y = hitch_app
        .world()
        .get::<Transform>(shell)
        .unwrap()
        .translation
        .y;
    // 0.1 s drop from rest: 200 - 0.5 * 640 * 0.01 = 196.8 (not -7800).
    assert!((hitch_y - 196.8).abs() < 1e-2, "hitch y={hitch_y}");
}

fn water_clip() -> etgold_physics::ClipMap {
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspHeader, BspLeaf, BspModel, BspNode,
        BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
    };
    let mins = glam::Vec3::new(-4096.0, -4096.0, -4096.0);
    let maxs = glam::Vec3::new(4096.0, 4096.0, 4096.0);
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
    let leaf = |cluster: i32, mins: [i32; 3], maxs: [i32; 3]| BspLeaf {
        cluster,
        area: 0,
        mins,
        maxs,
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
            name: "textures/liquids/water".to_owned(),
            surface_flags: 0,
            content_flags: etgold_physics::contents::CONTENTS_WATER as i32,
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
            mins,
            maxs,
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

fn weap_dlight(
    weap: &etgold_models::WeaponFile,
    first_person: bool,
    cg_muzzle_flash: i32,
    cg_muzzle_flash_dlight: i32,
    underwater: bool,
) -> Option<Color> {
    muzzle_flash_dlight_color(
        weapon_has_flash_model(weap, first_person),
        weap.flash_dlight_color,
        first_person,
        (cg_muzzle_flash, cg_muzzle_flash_dlight),
        underwater,
    )
}

#[test]
fn silenced_flashless_underwater_and_cvar_gated_muzzle_dlights() {
    // Pure `.weap` rules: missing `flashModel`, missing `flashDlightColor`, zero RGB,
    // underwater (`MASK_WATER`), and `cg_muzzleFlash` / `cg_muzzleFlashDlight`.
    let silenced = etgold_models::WeaponFile {
        flash_dlight_color: Some([1.0, 0.6, 0.23]),
        ..etgold_models::WeaponFile::default()
    };
    assert!(
        weap_dlight(&silenced, true, 1, 0, false).is_none(),
        "silenced weapon without flashModel must emit no muzzle dlight"
    );

    let mut no_color = etgold_models::WeaponFile {
        first_person: etgold_models::WeaponViewModel {
            flash_model: Some("models/weapons2/mp40/v_mp40_flash.mdc".into()),
            ..etgold_models::WeaponViewModel::default()
        },
        ..etgold_models::WeaponFile::default()
    };
    assert!(
        weap_dlight(&no_color, true, 1, 0, false).is_none(),
        "missing flashDlightColor must not fall back to bright orange"
    );
    no_color.flash_dlight_color = Some([0.0, 0.0, 0.0]);
    assert!(
        weap_dlight(&no_color, true, 1, 0, false).is_none(),
        "zero RGB flashDlightColor must emit no muzzle dlight"
    );

    no_color.flash_dlight_color = Some([1.0, 0.6, 0.23]);
    assert!(weap_dlight(&no_color, true, 1, 0, false).is_some());
    assert!(
        weap_dlight(&no_color, true, 1, 0, true).is_none(),
        "underwater muzzle must emit no dlight"
    );
    assert!(weap_dlight(&no_color, true, 0, 0, false).is_none());
    assert!(weap_dlight(&no_color, true, 2, 0, false).is_none());
    assert!(weap_dlight(&no_color, true, 1, 1, false).is_none());
    assert!(weap_dlight(&no_color, true, 0, 2, false).is_some());
    assert!(weap_dlight(&no_color, true, 0, 3, false).is_none());
    no_color.third_person.flash_model = Some("models/weapons2/mp40/mp40_flash.mdc".into());
    assert!(weap_dlight(&no_color, false, 2, 0, false).is_some());
    assert!(weap_dlight(&no_color, false, 0, 3, false).is_some());

    // End-to-end Bevy app: silenced weapons (Sten = 10, Silenced Luger = 14,
    // Silenced Colt = 39, MP34 = 54) emit neither flash nor combat light.
    let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
    {
        let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
        for weapon_id in [10_u16, 14, 39, 45, 46, 54] {
            msgs.write(SpawnVfxEvent::MuzzleFlash {
                pos: Vec3::new(0.0, 20.0, 0.0),
                dir: Vec3::NEG_Z,
                weapon_id,
                follow_local_muzzle: true,
            });
        }
    }
    app.update();
    let lights: Vec<_> = app
        .world()
        .resource::<Messages<SpawnCombatLightEvent>>()
        .iter_current_update_messages()
        .cloned()
        .collect();
    assert!(
        lights.is_empty(),
        "silenced weapons must emit zero muzzle dlights, got {lights:?}"
    );

    // Underwater MP40 shot emits no muzzle dlight.
    app.insert_resource(MapCollision {
        clip: Some(std::sync::Arc::new(water_clip())),
    });
    app.world_mut()
        .resource_mut::<Messages<SpawnVfxEvent>>()
        .write(SpawnVfxEvent::MuzzleFlash {
            pos: Vec3::new(0.0, 20.0, 0.0),
            dir: Vec3::NEG_Z,
            weapon_id: 3,
            follow_local_muzzle: true,
        });
    app.update();
    let underwater_lights: Vec<_> = app
        .world()
        .resource::<Messages<SpawnCombatLightEvent>>()
        .iter_current_update_messages()
        .cloned()
        .collect();
    assert!(
        underwater_lights.is_empty(),
        "underwater muzzle flash must emit no dlight"
    );

    // Dry MP40 shot with `cg_muzzleFlashDlight 1` suppresses muzzle dlight.
    app.world_mut().remove_resource::<MapCollision>();
    let mut store = crate::ui::CvarStore::default();
    let _ = store
        .0
        .register("cg_muzzleFlashDlight", "1", etgold_cvar::CvarFlags::ARCHIVE);
    app.insert_resource(store);
    app.world_mut()
        .resource_mut::<Messages<SpawnVfxEvent>>()
        .write(SpawnVfxEvent::MuzzleFlash {
            pos: Vec3::new(0.0, 20.0, 0.0),
            dir: Vec3::NEG_Z,
            weapon_id: 3,
            follow_local_muzzle: true,
        });
    app.update();
    let cvar_lights: Vec<_> = app
        .world()
        .resource::<Messages<SpawnCombatLightEvent>>()
        .iter_current_update_messages()
        .cloned()
        .collect();
    assert!(
        cvar_lights.is_empty(),
        "cg_muzzleFlashDlight 1 must suppress muzzle dlight"
    );
}

#[test]
fn melee_impact_spawns_subtle_dust_without_explosion_debris_or_light() {
    let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
    let impact_dust = app
        .world()
        .resource::<VfxEffectPresets>()
        .fx
        .impact_dust
        .clone();
    let fireball = app
        .world()
        .resource::<VfxEffectPresets>()
        .explosion_fireball
        .clone();

    app.world_mut()
        .resource_mut::<Messages<SpawnVfxEvent>>()
        .write(SpawnVfxEvent::MeleeImpact {
            pos: Vec3::new(10.0, 0.0, 20.0),
            normal: Vec3::Y,
            surface: ImpactSurface::Dirt,
        });
    app.update();

    let handles = effect_handles(&mut app);
    assert!(
        handles.contains(&impact_dust),
        "melee ground hit must spawn a subtle dust puff"
    );
    assert!(
        !handles.contains(&fireball),
        "melee ground hit must never spawn an explosion fireball"
    );
    let lights: Vec<_> = app
        .world()
        .resource::<Messages<SpawnCombatLightEvent>>()
        .iter_current_update_messages()
        .cloned()
        .collect();
    assert!(
        lights.is_empty(),
        "melee ground hit must emit zero dynamic combat lights, got {lights:?}"
    );
    let mut debris_q = app.world_mut().query::<&ExpCombatDebris>();
    let debris_count = debris_q.iter(app.world()).count();
    assert_eq!(
        debris_count, 0,
        "melee ground hit must not spawn 3D bouncing debris chunks"
    );
}

/// Clip map of one brush box with configurable `content_flags` (ET Z-up mins/maxs).
fn box_clip(mins: glam::Vec3, maxs: glam::Vec3, content_flags: u32) -> etgold_physics::ClipMap {
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspHeader, BspLeaf, BspModel, BspNode,
        BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
    };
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
            name: "textures/common/box".to_owned(),
            surface_flags: 0,
            content_flags: content_flags as i32,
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
fn gib_chunk_settles_on_floor_with_single_blood_mark_and_bounces_off_walls() {
    // 1. Floor settling: DEFAULT_GRAVITY (800), stops blood trail, stamps 1 mark (16..=47 u).
    let mut app = App::new();
    app.add_message::<SpawnDecalEvent>()
        .init_resource::<Time>()
        .insert_resource(MapCollision {
            clip: Some(std::sync::Arc::new(floor_clip())),
        })
        .add_systems(Update, tick_shell_casings);
    let mut trail_id = Entity::PLACEHOLDER;
    let gib = app
        .world_mut()
        .spawn((
            Transform::from_translation(Vec3::new(0.0, 40.0, 0.0)),
            ShellCasingPhysics {
                velocity: Vec3::new(20.0, 120.0, 0.0),
                angular_velocity: Vec3::new(0.2, 2.0, 0.1),
            },
            WorldBounce {
                bounces_remaining: 1,
                bounce_factor: 0.3,
            },
            GibChunk::default(),
        ))
        .with_children(|c| {
            trail_id = c
                .spawn((
                    GibBloodTrail,
                    EffectSpawner::new(&SpawnerSettings::rate(36.0.into())),
                ))
                .id();
        })
        .id();

    let mut stamped = Vec::new();
    for _ in 0..240 {
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_millis(8));
        app.update();
        stamped.extend(
            app.world()
                .resource::<Messages<SpawnDecalEvent>>()
                .iter_current_update_messages()
                .cloned(),
        );
    }
    let gib_state = app.world().get::<GibChunk>(gib).unwrap();
    assert!(gib_state.stationary, "gib must settle on the floor");
    assert!(!gib_state.can_leave_mark, "LEMT_BLOOD cleared after mark");
    assert_eq!(
        app.world().get::<ShellCasingPhysics>(gib).unwrap().velocity,
        Vec3::ZERO
    );
    assert!(
        !app.world().get::<EffectSpawner>(trail_id).unwrap().active,
        "blood trail must stop on rest"
    );
    assert_eq!(stamped.len(), 1, "gib must stamp exactly one blood mark");
    assert_eq!(stamped[0].kind, DecalKind::Blood);
    assert!((16.0..=47.0).contains(&stamped[0].radius));

    // 2. Vertical wall bounce: never freezes against a vertical wall (n.y == 0).
    let wall = box_clip(
        glam::Vec3::new(20.0, -256.0, -256.0),
        glam::Vec3::new(64.0, 256.0, 256.0),
        etgold_physics::CONTENTS_SOLID,
    );
    let mut wall_app = App::new();
    wall_app
        .add_message::<SpawnDecalEvent>()
        .init_resource::<Time>()
        .insert_resource(MapCollision {
            clip: Some(std::sync::Arc::new(wall)),
        })
        .add_systems(Update, tick_shell_casings);
    let wall_gib = wall_app
        .world_mut()
        .spawn((
            Transform::from_translation(Vec3::new(10.0, 100.0, 0.0)),
            ShellCasingPhysics {
                velocity: Vec3::new(150.0, 0.0, 0.0),
                angular_velocity: Vec3::ZERO,
            },
            WorldBounce {
                bounces_remaining: 1,
                bounce_factor: 0.3,
            },
            GibChunk::default(),
        ))
        .id();
    for _ in 0..20 {
        wall_app
            .world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_millis(10));
        wall_app.update();
    }
    let wg = wall_app.world().get::<GibChunk>(wall_gib).unwrap();
    let wp = wall_app
        .world()
        .get::<ShellCasingPhysics>(wall_gib)
        .unwrap();
    assert!(!wg.stationary, "wall hit must not freeze gib mid-air");
    assert!(wp.velocity.x < 0.0, "must reflect away from wall");
    assert!(wp.velocity.y < 0.0, "must continue falling under gravity");

    // 3. CONTENTS_NODROP pit: despawns immediately on contact (`CG_AddFragment`).
    let nodrop = box_clip(
        glam::Vec3::new(-512.0, -512.0, -64.0),
        glam::Vec3::new(512.0, 512.0, 0.0),
        etgold_physics::CONTENTS_SOLID | etgold_physics::CONTENTS_NODROP,
    );
    let mut pit_app = App::new();
    pit_app
        .add_message::<SpawnDecalEvent>()
        .init_resource::<Time>()
        .insert_resource(MapCollision {
            clip: Some(std::sync::Arc::new(nodrop)),
        })
        .add_systems(Update, tick_shell_casings);
    let pit_gib = pit_app
        .world_mut()
        .spawn((
            Transform::from_translation(Vec3::new(0.0, 4.0, 0.0)),
            ShellCasingPhysics {
                velocity: Vec3::new(0.0, -200.0, 0.0),
                angular_velocity: Vec3::ZERO,
            },
            WorldBounce {
                bounces_remaining: 1,
                bounce_factor: 0.3,
            },
            GibChunk::default(),
        ))
        .id();
    for _ in 0..10 {
        pit_app
            .world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_millis(10));
        pit_app.update();
    }
    assert!(
        pit_app.world().get_entity(pit_gib).is_err(),
        "gib hitting CONTENTS_NODROP must despawn"
    );
}

#[test]
fn gib_blood_trails_are_globally_capped_and_skipped_on_scraps() {
    let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
    let make_chunk = |i: usize, is_main_chunk: bool| PlayerGibChunk {
        model: "models/gibs/skull.md3".to_owned(),
        pos: Vec3::new(i as f32, 20.0, 0.0),
        rotation: Quat::IDENTITY,
        velocity: Vec3::new(0.0, 120.0, 0.0),
        angular_velocity: Vec3::ZERO,
        lifetime_sec: 15.0,
        scale: 1.0,
        is_main_chunk,
    };

    // Shredded scraps never attach `GibBloodTrail` GPU emitters.
    let scraps: Vec<_> = (0..10).map(|i| make_chunk(i, false)).collect();
    app.world_mut()
        .resource_mut::<Messages<SpawnVfxEvent>>()
        .write(SpawnVfxEvent::PlayerGibs {
            chunks: scraps,
            on_fire: false,
        });
    app.update();
    assert_eq!(count_with::<GibChunk>(&mut app), 10);
    assert_eq!(count_with::<GibBloodTrail>(&mut app), 0);

    // Main body chunks attach blood trails up to the global `MAX_GIB_BLOOD_TRAILS` cap.
    let mains: Vec<_> = (0..(MAX_GIB_BLOOD_TRAILS + 12))
        .map(|i| make_chunk(100 + i, true))
        .collect();
    app.world_mut()
        .resource_mut::<Messages<SpawnVfxEvent>>()
        .write(SpawnVfxEvent::PlayerGibs {
            chunks: mains,
            on_fire: false,
        });
    app.update();
    app.update();
    assert_eq!(count_with::<GibBloodTrail>(&mut app), MAX_GIB_BLOOD_TRAILS);
}

#[test]
fn precached_gib_models_attach_directly_without_fragment_model_migration() {
    let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
    let cached_mesh = app
        .world_mut()
        .resource_mut::<Assets<Mesh>>()
        .add(Cuboid::new(2.0, 2.0, 2.0));
    let cached_mat = app
        .world_mut()
        .resource_mut::<Assets<StandardMaterial>>()
        .add(StandardMaterial::default());
    let parts = std::sync::Arc::new(vec![(
        cached_mesh,
        crate::render::models::ModelMaterial::Standard(cached_mat.clone()),
    )]);
    let mut gib_cache = crate::vfx::fragments::GibModelCache::default();
    gib_cache.insert("models/gibs/skull.md3", Some(parts));
    app.insert_resource(gib_cache);

    app.world_mut()
        .resource_mut::<Messages<SpawnVfxEvent>>()
        .write(SpawnVfxEvent::PlayerGibs {
            chunks: vec![PlayerGibChunk {
                model: "models/gibs/skull.md3".to_owned(),
                pos: Vec3::new(0.0, 20.0, 0.0),
                rotation: Quat::IDENTITY,
                velocity: Vec3::Y * 100.0,
                angular_velocity: Vec3::ZERO,
                lifetime_sec: 15.0,
                scale: 1.5,
                is_main_chunk: true,
            }],
            on_fire: false,
        });
    app.update();

    assert_eq!(count_with::<GibChunk>(&mut app), 1);
    assert_eq!(
        count_with::<crate::vfx::fragments::FragmentModel>(&mut app),
        0,
        "pre-cached gib chunks must not spawn a pending FragmentModel"
    );
    let mut q = app
        .world_mut()
        .query_filtered::<&MeshMaterial3d<StandardMaterial>, With<GibChunk>>();
    let mat = q.single(app.world()).expect("single gib chunk with mesh");
    assert_eq!(mat.0, cached_mat);
}

#[test]
fn bullet_water_splash_and_underwater_explosion_spawn_plumes_bubbles_and_light() {
    let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
    {
        let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
        msgs.write(SpawnVfxEvent::WaterBulletSplash {
            pos: Vec3::new(0.0, 0.0, 0.0),
            normal: Vec3::Y,
            dir: Vec3::new(0.8, -0.4, 0.0).normalize(),
            scale: 1.0,
        });
        // Non-finite inputs must be rejected cleanly without panicking.
        msgs.write(SpawnVfxEvent::WaterBulletSplash {
            pos: Vec3::NAN,
            normal: Vec3::NAN,
            dir: Vec3::NAN,
            scale: f32::NAN,
        });
        msgs.write(SpawnVfxEvent::WaterBlastPlume {
            pos: Vec3::new(40.0, 0.0, 0.0),
            normal: Vec3::Y,
            intensity: 1.6,
        });
        msgs.write(SpawnVfxEvent::UnderwaterExplosion {
            pos: Vec3::new(40.0, -72.0, 0.0),
            radius: 160.0,
            kind: ExplosionKind::Grenade,
            surface_y: Some(0.0),
        });
    }
    app.update();

    // Pooled GPU bursts (bullet plume/spray/mist + blast geyser + underwater fire/shockwave).
    assert!(count_with::<PooledBurstEffect>(&mut app) >= 6);
    // 3D wobbling bubbles beneath bullet entry + dense rising cluster from underwater blast.
    assert!(count_with::<UnderwaterBubble>(&mut app) >= 20);
    // Underwater blast emits its water-filtered combat light
    let lights: Vec<_> = app
        .world()
        .resource::<Messages<SpawnCombatLightEvent>>()
        .iter_current_update_messages()
        .cloned()
        .collect();
    assert_eq!(lights.len(), 1);
    assert_eq!(lights[0].kind, CombatLightKind::Explosion);
}

#[test]
fn pooled_first_person_tracer_starts_at_live_muzzle_without_spawn_frame_jump() {
    let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
    app.init_resource::<Time>()
        .init_resource::<crate::render::weapons::MuzzleAnchors>()
        .add_systems(Update, tick_tracers.before(handle_spawn_vfx_events))
        .add_systems(PostUpdate, sync_local_muzzle_vfx_system);
    app.update();

    // Populate and expire one pooled slot so the next shot exercises in-place pool reuse.
    app.world_mut()
        .resource_mut::<Messages<SpawnVfxEvent>>()
        .write(SpawnVfxEvent::Tracer {
            start: Vec3::ZERO,
            end: Vec3::new(0.0, 0.0, -500.0),
            color: Color::WHITE,
            local_muzzle_hand: None,
        });
    app.update();
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(std::time::Duration::from_secs(2));
    app.update();

    // Re-arm the pooled slot for a local first-person shot with a 16 ms frame delta and a
    // PostUpdate muzzle anchor that moved relative to the stale `start`.
    let live_muzzle = Vec3::new(5.0, -5.0, -24.0);
    let end = Vec3::new(0.0, 0.0, -800.0);
    app.world_mut()
        .resource_mut::<crate::render::weapons::MuzzleAnchors>()
        .first_person = Some((0, live_muzzle, Vec3::NEG_Z));
    app.world_mut()
        .resource_mut::<Messages<SpawnVfxEvent>>()
        .write(SpawnVfxEvent::Tracer {
            start: Vec3::new(0.0, 0.0, -14.0),
            end,
            color: Color::WHITE,
            local_muzzle_hand: Some(false),
        });
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(std::time::Duration::from_millis(16));
    app.update();

    let mut q = app.world_mut().query::<(&Transform, &TracerFlight)>();
    let (tf, flight) = q.single(app.world()).expect("one reused pooled tracer");
    assert!(
        flight.snap_local_muzzle.is_none(),
        "PostUpdate snap must be one-shot"
    );
    let dir = (end - live_muzzle).normalize();
    let tail = tf.translation - dir * (tf.scale.z * 0.5);
    assert!(
        (tail - live_muzzle).length() < 1e-3,
        "re-armed tracer must start at live muzzle on spawn frame: tail={tail}, want={live_muzzle}"
    );

    // On the following frame, the tracer advances downrange instead of staying pinned to the gun.
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(std::time::Duration::from_millis(16));
    app.update();
    let (tf_next, _) = q.single(app.world()).expect("active tracer");
    let tail_next = tf_next.translation - dir * (tf_next.scale.z * 0.5);
    assert!(
        (tail_next - live_muzzle).dot(dir) > 50.0,
        "tracer must fly downrange on frames after its spawn frame"
    );
}
