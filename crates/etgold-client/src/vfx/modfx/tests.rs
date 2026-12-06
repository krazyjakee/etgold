use super::*;

#[test]
fn pickups_explosions_gibs_and_blood_become_events() {
    let pickup = occurrence_of(&SpawnVfxEvent::ItemPickup {
        pos: Vec3::ONE,
        health: true,
    })
    .expect("pickup");
    assert_eq!(pickup.event, EtgfxEvent::ItemPickup);
    assert_eq!(pickup.filters, vec!["health"]);

    let blast = occurrence_of(&SpawnVfxEvent::Explosion {
        pos: Vec3::ZERO,
        normal: Vec3::Y,
        radius: 128.0,
        kind: ExplosionKind::Dynamite,
        surface: crate::vfx::particles::ImpactSurface::Dirt,
    })
    .expect("explosion");
    assert_eq!(blast.filters, vec!["dynamite"]);
    assert!(blast.power > 1.0 && blast.power <= MAX_POWER);

    let blood = occurrence_of(&SpawnVfxEvent::BloodPuff {
        pos: Vec3::ZERO,
        normal: Vec3::ZERO,
        scale: 1.0,
    })
    .expect("blood");
    assert_eq!(blood.dir, Vec3::Y, "degenerate normals point up");
    assert!(
        occurrence_of(&SpawnVfxEvent::ItemPickup {
            pos: Vec3::NAN,
            health: false,
        })
        .is_none()
    );
}

#[test]
fn suppression_is_local_and_short_lived() {
    let mut modfx = ModFx {
        enabled: true,
        set: Arc::new(EtgfxSet::from_sources([(
            "scripts/t.etgfx",
            "effect a { count 1 }\non gib { spawn a\nsuppress blood }",
        )])),
        now: 10.0,
        ..ModFx::default()
    };
    modfx.windows.push_back(SuppressWindow {
        pos: Vec3::ZERO,
        until: 10.2,
        stock: StockEffectMask::from_slice(&[StockEffect::Blood]),
    });
    assert!(modfx.suppresses(StockEffect::Blood, Vec3::new(50.0, 0.0, 0.0)));
    assert!(!modfx.suppresses(StockEffect::Blood, Vec3::new(500.0, 0.0, 0.0)));
    assert!(!modfx.suppresses(StockEffect::Gibs, Vec3::ZERO));
    assert!(modfx.suppresses_decal(DecalKind::Blood, Vec3::ZERO));
    modfx.now = 11.0;
    assert!(!modfx.suppresses(StockEffect::Blood, Vec3::ZERO));
    modfx.now = 10.0;
    modfx.enabled = false;
    assert!(!modfx.suppresses(StockEffect::Blood, Vec3::ZERO));
}

#[test]
fn effect_blocks_compile() {
    let set = EtgfxSet::from_sources([(
        "scripts/t.etgfx",
        "effect a { count 10 20\nvelocity cone 30 50 100\ngravity -200\ndrag 1\nblend add }\n\
         effect b { velocity direction 0 0 1 80\norient velocity }\n\
         effect c { color 0 1 0 0 1\ncolor 1 0 0 1 0 }",
    )]);
    assert_eq!(set.effects().len(), 3);
    for (i, def) in set.effects().iter().enumerate() {
        let asset = build_effect_asset(def, &format!("slot_{i}"), 64);
        assert_eq!(asset.capacity(), 64);
    }
}

fn setup_modfx_test_app(script: &str) -> App {
    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<VfxQuality>()
        .init_resource::<Assets<EffectAsset>>()
        .add_message::<SpawnVfxEvent>()
        .add_systems(
            Update,
            (
                spawn_mod_fx_system,
                crate::vfx::particles::tick_ephemeral_vfx.after(spawn_mod_fx_system),
            ),
        );
    let set = EtgfxSet::from_sources([("scripts/test.etgfx", script)]);
    let mut effects = HashMap::new();
    {
        let mut assets = app.world_mut().resource_mut::<Assets<EffectAsset>>();
        for (idx, def) in set.effects().iter().enumerate() {
            let capacity = ((def.count.max as f32) * MAX_POWER)
                .ceil()
                .clamp(1.0, MAX_EMITTER_CAPACITY as f32) as u32;
            let slot = format!("test_slot_{idx}");
            effects.insert(
                def.name.clone(),
                CompiledEffect {
                    asset: assets.add(build_effect_asset(def, &slot, capacity)),
                    material: EffectMaterial::default(),
                    count: (def.count.min, def.count.max.max(def.count.min)),
                    capacity,
                    lifetime_secs: def.lifetime.max.max(def.lifetime.min) + 0.5,
                },
            );
        }
    }
    app.insert_resource(ModFx {
        enabled: true,
        set: Arc::new(set),
        effects,
        now: 1.0,
        ..ModFx::default()
    });
    app
}

fn pooled_modfx_entities(app: &mut App) -> Vec<Entity> {
    let mut q = app
        .world_mut()
        .query_filtered::<Entity, With<PooledModFxEmitter>>();
    q.iter(app.world()).collect()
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
fn pooled_emitters_rearm_in_place_without_spawn_despawn_churn() {
    let mut app = setup_modfx_test_app(
        "effect spark { count 8\nlifetime 1.0 }\non blood { spawn spark\nsuppress blood }",
    );
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(std::time::Duration::from_secs(1));
    app.world_mut()
        .resource_mut::<Messages<SpawnVfxEvent>>()
        .write(SpawnVfxEvent::BloodPuff {
            pos: Vec3::new(10.0, 2.0, -4.0),
            normal: Vec3::X,
            scale: 1.0,
        });
    app.update();

    let spawned = pooled_modfx_entities(&mut app);
    assert_eq!(spawned.len(), 1);
    let entity = spawned[0];
    assert_eq!(
        *app.world().get::<Transform>(entity).unwrap(),
        Transform::from_translation(Vec3::new(10.0, 2.0, -4.0))
    );
    assert_eq!(
        *app.world().get::<Visibility>(entity).unwrap(),
        Visibility::Inherited
    );
    let props = app.world().get::<EffectProperties>(entity).unwrap();
    assert_eq!(
        props.get_stored(POWER_PROP),
        Some(bevy_hanabi::Value::from(1.0_f32))
    );
    assert_eq!(
        props.get_stored(DIR_PROP),
        Some(bevy_hanabi::Value::from(Vec3::X))
    );

    // Expire the burst: `tick_ephemeral_vfx` hides the idle emitter in place instead of
    // despawning it.
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(std::time::Duration::from_secs(4));
    app.world_mut().resource_mut::<ModFx>().now = 5.0;
    app.update();
    assert_eq!(pooled_modfx_entities(&mut app), vec![entity]);
    assert_eq!(
        *app.world().get::<Visibility>(entity).unwrap(),
        Visibility::Hidden
    );

    // Next event re-arms the exact same entity in place with updated transform and properties.
    app.world_mut()
        .resource_mut::<Messages<SpawnVfxEvent>>()
        .write(SpawnVfxEvent::BloodPuff {
            pos: Vec3::new(25.0, 4.0, -8.0),
            normal: Vec3::Z,
            scale: 1.5,
        });
    app.update();
    assert_eq!(pooled_modfx_entities(&mut app), vec![entity]);
    assert_eq!(
        *app.world().get::<Visibility>(entity).unwrap(),
        Visibility::Inherited
    );
    assert_eq!(
        *app.world().get::<Transform>(entity).unwrap(),
        Transform::from_translation(Vec3::new(25.0, 4.0, -8.0))
    );
    let props = app.world().get::<EffectProperties>(entity).unwrap();
    assert_eq!(
        props.get_stored(POWER_PROP),
        Some(bevy_hanabi::Value::from(1.5_f32))
    );
    assert_eq!(
        props.get_stored(DIR_PROP),
        Some(bevy_hanabi::Value::from(Vec3::Z))
    );
    assert!(
        app.world()
            .get::<PooledBurstEffect>(entity)
            .unwrap()
            .expires_at_secs
            > 5.0
    );
}

#[test]
fn pooled_emitters_respect_cap_and_reuse_oldest_in_place() {
    use std::collections::HashSet;

    let mut app =
        setup_modfx_test_app("effect hit { count 6\nlifetime 2.0 }\non blood { spawn hit }");

    // Warm up the pool to its exact cap across frames while all bursts remain active.
    for i in 0..MAX_MOD_FX_EMITTERS {
        app.world_mut()
            .resource_mut::<Messages<SpawnVfxEvent>>()
            .write(SpawnVfxEvent::BloodPuff {
                pos: Vec3::new(i as f32, 0.0, 0.0),
                normal: Vec3::Y,
                scale: 1.0,
            });
        app.update();
    }
    let warm_entities: HashSet<Entity> = pooled_modfx_entities(&mut app).into_iter().collect();
    assert_eq!(warm_entities.len(), MAX_MOD_FX_EMITTERS);

    // Fire twice the pool cap more events: total count stays bounded and the exact entity set
    // is preserved (zero spawn/despawn churn).
    for i in 0..(MAX_MOD_FX_EMITTERS * 2) {
        app.world_mut()
            .resource_mut::<Messages<SpawnVfxEvent>>()
            .write(SpawnVfxEvent::BloodPuff {
                pos: Vec3::new(1000.0 + i as f32, 2.0, -3.0),
                normal: Vec3::X,
                scale: 1.25,
            });
        app.update();
    }
    let after_entities: HashSet<Entity> = pooled_modfx_entities(&mut app).into_iter().collect();
    assert_eq!(after_entities.len(), MAX_MOD_FX_EMITTERS);
    assert_eq!(after_entities, warm_entities);
}

#[test]
fn pool_resets_cleanly_on_generation_change_disable_map_change_and_epoch_reset() {
    let mut app = setup_modfx_test_app(
        "effect spark { count 4\nlifetime 2.0 }\non blood { spawn spark\nsuppress blood }",
    );
    app.insert_resource(LoadedMapAssets {
        bsp: Some(Arc::new(empty_bsp())),
        ..Default::default()
    });
    app.insert_resource(PresentationClock::frozen(1_000, Some(42)));

    let fire_one = |app: &mut App| {
        app.world_mut()
            .resource_mut::<Messages<SpawnVfxEvent>>()
            .write(SpawnVfxEvent::BloodPuff {
                pos: Vec3::ZERO,
                normal: Vec3::Y,
                scale: 1.0,
            });
        app.update();
    };

    // 1. Mod / VFS reload (generation bump) drains pooled emitters and suppress windows.
    fire_one(&mut app);
    assert_eq!(pooled_modfx_entities(&mut app).len(), 1);
    assert!(!app.world().resource::<ModFx>().windows.is_empty());
    app.world_mut().resource_mut::<ModFx>().generation += 1;
    app.update();
    assert!(pooled_modfx_entities(&mut app).is_empty());
    assert!(app.world().resource::<ModFx>().windows.is_empty());

    // 2. Disabling `cg_modEffects` drains pooled emitters and suppress windows.
    fire_one(&mut app);
    assert_eq!(pooled_modfx_entities(&mut app).len(), 1);
    app.world_mut().resource_mut::<ModFx>().enabled = false;
    app.update();
    assert!(pooled_modfx_entities(&mut app).is_empty());
    assert!(app.world().resource::<ModFx>().windows.is_empty());

    // 3. Map BSP swap drains pooled emitters cleanly.
    app.world_mut().resource_mut::<ModFx>().enabled = true;
    fire_one(&mut app);
    assert_eq!(pooled_modfx_entities(&mut app).len(), 1);
    app.world_mut().resource_mut::<LoadedMapAssets>().bsp = Some(Arc::new(empty_bsp()));
    app.update();
    assert!(pooled_modfx_entities(&mut app).is_empty());

    // 4. PresentationClock epoch reset drains pooled emitters cleanly.
    fire_one(&mut app);
    assert_eq!(pooled_modfx_entities(&mut app).len(), 1);
    app.world_mut().resource_mut::<PresentationClock>().reset();
    app.update();
    assert!(pooled_modfx_entities(&mut app).is_empty());
}

#[test]
fn suppress_window_bitmask_covers_all_stock_effects_without_cloning() {
    assert!(StockEffectMask::from_slice(&[]).is_empty());
    for effect in StockEffect::ALL {
        let mask = StockEffectMask::from_slice(&[effect]);
        assert!(!mask.is_empty());
        for probe in StockEffect::ALL {
            assert_eq!(mask.contains(probe), probe == effect);
        }
    }
    let all = StockEffectMask::from_slice(&StockEffect::ALL);
    for effect in StockEffect::ALL {
        assert!(all.contains(effect));
    }

    let mut app = setup_modfx_test_app(
        "effect a { count 2 }\non blood { spawn a\nsuppress blood\nsuppress sparks }",
    );
    for i in 0..(MAX_SUPPRESS_WINDOWS + 8) {
        app.world_mut()
            .resource_mut::<Messages<SpawnVfxEvent>>()
            .write(SpawnVfxEvent::BloodPuff {
                pos: Vec3::new(i as f32 * 500.0, 0.0, 0.0),
                normal: Vec3::Y,
                scale: 1.0,
            });
    }
    app.update();
    let modfx = app.world().resource::<ModFx>();
    assert_eq!(modfx.windows.len(), MAX_SUPPRESS_WINDOWS);
    let newest_pos = Vec3::new((MAX_SUPPRESS_WINDOWS + 7) as f32 * 500.0, 0.0, 0.0);
    assert!(modfx.suppresses(StockEffect::Blood, newest_pos));
    assert!(modfx.suppresses(StockEffect::Sparks, newest_pos));
    assert!(modfx.suppresses_decal(DecalKind::Blood, newest_pos));
    assert!(!modfx.suppresses(StockEffect::Gibs, newest_pos));
    assert!(!modfx.suppresses(StockEffect::Explosion, newest_pos));
    // Oldest windows beyond `MAX_SUPPRESS_WINDOWS` were evicted cleanly.
    assert!(!modfx.suppresses(StockEffect::Blood, Vec3::ZERO));
}
