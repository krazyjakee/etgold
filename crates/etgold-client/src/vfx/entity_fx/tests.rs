use etgold_cgame::bg_public::{
    EF_AAGUN_ACTIVE, EF_MG42_ACTIVE, EF_MOUNTEDTANK, EF_ZOOMING, ET_FLAMEBARREL, ET_SMOKER,
    PW_INVULNERABLE,
};
use etgold_models::WeaponFile;
use etgold_net::EntityState;
use etgold_physics::contents::CONTENTS_WATER;

use super::desires::*;
use super::*;
use crate::render::characters::{EF_DEAD, EF_FIRING};
use crate::render::weapons::EF_PRONE_MOVING;
use crate::vfx::lights::CombatLightKind;

fn entity(e_type: i32, weapon: i32, f: impl FnOnce(&mut EntityState)) -> InterpolatedEntity {
    let mut state = EntityState {
        e_type,
        weapon,
        ..Default::default()
    };
    f(&mut state);
    InterpolatedEntity {
        number: 77,
        e_type,
        e_flags: state.e_flags,
        origin: glam::Vec3::new(100.0, 200.0, 50.0),
        angles: glam::Vec3::ZERO,
        velocity: glam::Vec3::new(0.0, 0.0, 0.0),
        inline_model_index: None,
        model_index: 0,
        weapon,
        client_num: 0,
        team_num: state.team_num,
        teleported: false,
        state,
    }
}

fn kinds(d: &[FxDesire]) -> Vec<EntityFxKind> {
    d.iter().map(|d| d.kind).collect()
}

fn desires_for(ent: &InterpolatedEntity, cg_time: i32) -> Vec<FxDesire> {
    let mut out = Vec::new();
    entity_fx_desires(ent, cg_time, None, None, None, None, &mut out);
    out
}

#[test]
fn native_fire_covers_the_hazard_floor_and_regular_smokers_stay_smoke_only() {
    use crate::bridge::world::ET_FIRE_COLUMN_SMOKE;

    let mut pool = entity(ET_FIRE_COLUMN_SMOKE, 0, |s| {
        s.origin2 = glam::Vec3::new(800., 600., 160.);
        s.effect1_time = etgold_net::protocol::NATIVE_FIRE_AREA;
    });
    let fx = desires_for(&pool, 12345);
    assert_eq!(kinds(&fx), [EntityFxKind::AreaFire, EntityFxKind::Smoker]);
    assert_eq!(fx[0].pos, Vec3::new(100., 58., -200.));
    assert_eq!(fx[0].spread, Vec3::new(400., 0., 300.));
    assert!(fx[0].light.is_some() && fx[1].dir.y > 0.);
    assert_eq!(fx[1].pool_half_extents, Some(fx[0].spread));
    assert!(fx[1].pos.y - fx[1].size * 0.5 > fx[0].pos.y);
    pool.state.origin2.x = f32::NAN;
    assert!(desires_for(&pool, 12345).is_empty());
    pool.state.origin2 = glam::Vec3::splat(f32::MAX);
    let large = desires_for(&pool, 12345);
    assert!(large[0].rate <= 440. && large[1].rate <= 24.);
    assert_eq!(
        large[1].pool_half_extents,
        Some(Vec3::new(1024., 0., 1024.))
    );
    pool.state.effect1_time = 0;
    let regular = desires_for(&pool, 12345);
    assert_eq!(kinds(&regular), [EntityFxKind::Smoker]);
    assert_eq!(regular[0].smoker_kind(), SortedSmokeEmitterKind::Smoker);
}

#[test]
fn smoke_bomb_grows_a_tactical_cloud_from_effect1time() {
    let idle = entity(ET_MISSILE, WP_SMOKE_BOMB, |s| s.effect1_time = 0);
    assert!(desires_for(&idle, 0).is_empty());
    let live = entity(ET_MISSILE, WP_SMOKE_BOMB, |s| s.effect1_time = 400);
    let d = desires_for(&live, 0);
    assert_eq!(kinds(&d), vec![EntityFxKind::CovertSmoke]);
    assert!((d[0].radius - 240.0).abs() < 1e-3);
    assert!(d[0].pos.y > et_to_bevy_pos(live.origin).y + 31.0);
}

#[test]
fn smoke_marker_is_team_tinted() {
    let axis = entity(ET_MISSILE, WP_SMOKE_MARKER, |s| s.team_num = 1);
    let allies = entity(ET_MISSILE, WP_SMOKE_MARKER, |s| s.team_num = TEAM_ALLIES);
    let a = desires_for(&axis, 0);
    let b = desires_for(&allies, 0);
    assert_eq!(kinds(&a), vec![EntityFxKind::MarkerSmoke]);
    let (ra, rb) = (a[0].tint.to_srgba(), b[0].tint.to_srgba());
    assert!(ra.red > ra.blue, "axis marker smoke is red");
    assert!(rb.blue > rb.red, "allied marker smoke is blue");
}

#[test]
fn flying_rockets_trail_smoke_and_light_but_resting_ones_do_not() {
    let flying = entity(ET_MISSILE, WP_PANZERFAUST, |s| {
        s.pos.tr_type = TrajectoryType::Linear;
    });
    let d = desires_for(&flying, 0);
    assert_eq!(kinds(&d), vec![EntityFxKind::RocketTrail]);
    assert!(matches!(d[0].light, Some((CombatLightKind::Rocket, ..))));
    let resting = entity(ET_MISSILE, WP_PANZERFAUST, |_| {});
    assert!(desires_for(&resting, 0).is_empty());
    let barrel = entity(ET_FLAMEBARREL, 0, |s| {
        s.pos.tr_type = TrajectoryType::Gravity
    });
    assert_eq!(
        kinds(&desires_for(&barrel, 0)),
        vec![EntityFxKind::RocketTrail, EntityFxKind::BarrelFire]
    );
}

#[test]
fn burning_players_flamethrowers_chunks_and_smokers_emit() {
    let burning = entity(ET_PLAYER, 0, |s| {
        s.on_fire_start = 900;
        s.on_fire_end = 2000;
    });
    assert!(kinds(&desires_for(&burning, 1000)).contains(&EntityFxKind::BodyFire));
    assert!(!kinds(&desires_for(&burning, 2500)).contains(&EntityFxKind::BodyFire));

    let firing = entity(ET_PLAYER, WP_FLAMETHROWER, |s| s.e_flags = EF_FIRING);
    let d = desires_for(&firing, 0);
    assert_eq!(
        kinds(&d),
        vec![EntityFxKind::FlameStream, EntityFxKind::FlamePilot]
    );
    assert!(d[0].dir.length() > 0.9, "jet follows the view direction");
    assert!(
        d[1].speed > 100.0,
        "firing blue nozzle cone projects forward"
    );

    let mut chunk = entity(ET_FLAMETHROWER_CHUNK, 0, |_| {});
    chunk.number = 75;
    let d = desires_for(&chunk, 0);
    assert_eq!(kinds(&d), vec![EntityFxKind::FlameChunk]);
    assert!(matches!(
        d[0].light,
        Some((CombatLightKind::Flamethrower, ..))
    ));

    let smoker = entity(ET_SMOKER, 0, |s| {
        s.time = 4000;
        s.constant_light = 100;
        s.density = 3;
    });
    let d = desires_for(&smoker, 0);
    assert_eq!(kinds(&d), vec![EntityFxKind::Smoker]);
    assert!((d[0].rate - 10.0).abs() < 1e-3);
    assert!((d[0].life - 4.0).abs() < 1e-3);

    // `SP_target_smoke` defaults (glider's crash smoke, `spawnflags 5`): black puffs, 5 s
    // life fading from 2 s, 24 -> 96 half-size, rising 50 u/s with +-24 u/s sideways jitter.
    let black = entity(ET_SMOKER, 0, |s| {
        s.time = 5000;
        s.time2 = 2000;
        s.angles2 = glam::Vec3::new(24.0, 96.0, 50.0);
        s.constant_light = 100;
        s.origin2 = glam::Vec3::Z;
    });
    let d = &desires_for(&black, 0)[0];
    assert!((d.life - 5.0).abs() < 1e-3);
    assert!((d.fade - 0.4).abs() < 1e-3);
    assert_eq!((d.size, d.size_end), (48.0, 192.0));
    assert!((d.dir - Vec3::new(0.0, 50.0, 0.0)).length() < 1e-3);
    assert_eq!(d.spread, Vec3::new(24.0, 0.0, 24.0));
    assert_eq!(d.tint, Color::BLACK);

    // `spawnflags 2` white smoke with reversed gravity (`spawnflags 8` -> `frame 1`).
    let white = entity(ET_SMOKER, 0, |s| {
        s.density = 4;
        s.frame = 1;
        s.time = 5000;
        s.angles2 = glam::Vec3::new(24.0, 96.0, 50.0);
        s.constant_light = 100;
    });
    let d = &desires_for(&white, 0)[0];
    assert!(d.dir.y < -49.0, "frame 1 sinks");
    assert_ne!(d.tint, Color::BLACK);

    let wreck = entity(0, 0, |s| s.e_flags = EF_SMOKINGBLACK);
    assert_eq!(
        kinds(&desires_for(&wreck, 0)),
        vec![EntityFxKind::BurningWreck]
    );
}

fn water_clip() -> ClipMap {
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
            content_flags: CONTENTS_WATER as i32,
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
    ClipMap::from_bsp(&bsp)
}

#[test]
fn weap_missile_dlight_drives_projectile_lights() {
    let custom = WeaponFile {
        missile_trail_func: Some("GrenadeTrail".to_owned()),
        missile_dlight: Some(160.0),
        missile_dlight_color: Some([0.2, 0.8, 1.0]),
        ..WeaponFile::default()
    };

    let grenade = entity(ET_MISSILE, WP_GRENADE_LAUNCHER, |s| {
        s.pos.tr_type = TrajectoryType::Gravity;
    });
    let mut out = Vec::new();
    entity_fx_desires(&grenade, 0, None, Some(&custom), None, None, &mut out);
    assert_eq!(kinds(&out), vec![EntityFxKind::Smoking]);
    let Some((kind, color, _, range)) = out[0].light else {
        panic!("expected .weap missileDlight on grenade");
    };
    assert_eq!(kind, CombatLightKind::Rocket);
    assert!((range - 160.0).abs() < 1e-4);
    let rgba = color.to_srgba();
    assert!((rgba.red - 0.2).abs() < 1e-4);
    assert!((rgba.green - 0.8).abs() < 1e-4);
    assert!((rgba.blue - 1.0).abs() < 1e-4);

    // `.weap` with zero `missileDlight` suppresses rocket light even on panzerfaust.
    let unlit = WeaponFile {
        missile_trail_func: Some("RocketTrail".to_owned()),
        missile_dlight: Some(0.0),
        missile_dlight_color: Some([1.0, 0.5, 0.1]),
        ..WeaponFile::default()
    };
    assert!(missile_dlight_spec(WP_PANZERFAUST, Some(&unlit)).is_none());

    // `.weap` with radius but missing/zero color produces no light (`smokemarker.weap`).
    let mut zero_color = WeaponFile {
        missile_dlight: Some(200.0),
        ..WeaponFile::default()
    };
    assert!(missile_dlight_spec(WP_SMOKE_MARKER, Some(&zero_color)).is_none());
    zero_color.missile_dlight_color = Some([0.0, 0.0, 0.0]);
    assert!(missile_dlight_spec(WP_SMOKE_MARKER, Some(&zero_color)).is_none());
}

#[test]
fn triggered_landmine_emits_one_second_team_colored_warning_smoke() {
    let armed = entity(ET_MISSILE, WP_LANDMINE, |s| {
        s.effect1_time = 1;
        s.team_num = TEAM_ALLIES;
    });
    let mut out = Vec::new();
    entity_fx_desires(&armed, 5000, None, None, None, None, &mut out);
    assert!(
        out.is_empty(),
        "armed-but-untriggered landmine emits no smoke"
    );

    let triggered_allied = entity(ET_MISSILE, WP_LANDMINE, |s| {
        s.effect1_time = 2;
        s.team_num = TEAM_ALLIES;
    });
    let triggered_axis = entity(ET_MISSILE, WP_LANDMINE, |s| {
        s.effect1_time = 2;
        s.team_num = 1;
    });

    // Within the 1000 ms burst window: emits team-colored MarkerSmoke.
    out.clear();
    entity_fx_desires(
        &triggered_allied,
        5500,
        None,
        None,
        Some(5000),
        None,
        &mut out,
    );
    assert_eq!(kinds(&out), vec![EntityFxKind::MarkerSmoke]);
    let allied_c = out[0].tint.to_srgba();
    assert!(allied_c.blue > allied_c.red, "allied mine smoke is blue");

    out.clear();
    entity_fx_desires(
        &triggered_axis,
        6000,
        None,
        None,
        Some(5000),
        None,
        &mut out,
    );
    assert_eq!(kinds(&out), vec![EntityFxKind::MarkerSmoke]);
    let axis_c = out[0].tint.to_srgba();
    assert!(axis_c.red > axis_c.blue, "axis mine smoke is red");

    // After 1000 ms: warning smoke burst stops.
    out.clear();
    entity_fx_desires(
        &triggered_allied,
        6001,
        None,
        None,
        Some(5000),
        None,
        &mut out,
    );
    assert!(out.is_empty(), "landmine warning smoke stops after 1 s");
}

#[test]
fn grenades_and_riflenades_emit_flight_smoke_underwater_bubbles_and_weap_trail() {
    let water = water_clip();
    for weapon in [WP_GRENADE_LAUNCHER, WP_GRENADE_PINEAPPLE, WP_GPG40, WP_M7] {
        let moving = entity(ET_MISSILE, weapon, |s| {
            s.pos.tr_type = TrajectoryType::Gravity;
        });
        // In air: light flight smoke trail (`CG_GrenadeTrail`).
        let air = desires_for(&moving, 0);
        assert_eq!(
            kinds(&air),
            vec![EntityFxKind::Smoking],
            "weapon {weapon} should emit airborne grenade trail"
        );

        // Underwater: bubble trail (`EntityFxKind::Bubbles`).
        let mut sub = Vec::new();
        entity_fx_desires(&moving, 0, Some(&water), None, None, None, &mut sub);
        assert_eq!(
            kinds(&sub),
            vec![EntityFxKind::Bubbles],
            "weapon {weapon} should emit underwater bubbles"
        );

        // Stationary on ground: no trail.
        let resting = entity(ET_MISSILE, weapon, |_| {});
        assert!(desires_for(&resting, 0).is_empty());
    }

    // `.weap` `missileTrailFunc` override drives the trail kind.
    let rocket_weap = WeaponFile {
        missile_trail_func: Some("RocketTrail".to_owned()),
        ..WeaponFile::default()
    };
    let gpg40 = entity(ET_MISSILE, WP_GPG40, |s| {
        s.pos.tr_type = TrajectoryType::Gravity;
    });
    let mut out = Vec::new();
    entity_fx_desires(&gpg40, 0, None, Some(&rocket_weap), None, None, &mut out);
    assert_eq!(kinds(&out), vec![EntityFxKind::RocketTrail]);
}

#[test]
fn flamethrower_stream_gating_pilot_light_and_local_player_burning() {
    // #401: underwater, prone-crawling, mounted, and zooming players emit neither flame jet
    // nor firelight; loaded non-firing flamethrower emits an idle pilot flame; a burning
    // local player populates `on_fire_start`/`on_fire_end` for 3P BodyFire/BodySmoke.
    let water = water_clip();

    // Underwater firing -> suppressed (no FlameStream, no firelight, no pilot).
    let firing = entity(ET_PLAYER, WP_FLAMETHROWER, |s| s.e_flags = EF_FIRING);
    let mut out = Vec::new();
    entity_fx_desires(
        &firing,
        1000,
        Some(&water),
        None,
        None,
        Some(true),
        &mut out,
    );
    assert!(
        out.is_empty(),
        "underwater flamethrower must emit no flame jet or light: {out:?}"
    );

    // Prone-crawling, mounted, or zooming while firing -> suppressed.
    for blocker in [
        EF_PRONE_MOVING,
        EF_ZOOMING,
        EF_MG42_ACTIVE,
        EF_AAGUN_ACTIVE,
        EF_MOUNTEDTANK,
        EF_DEAD,
    ] {
        let blocked = entity(ET_PLAYER, WP_FLAMETHROWER, |s| {
            s.e_flags = EF_FIRING | blocker;
        });
        out.clear();
        entity_fx_desires(&blocked, 1000, None, None, None, Some(true), &mut out);
        assert!(
            out.is_empty(),
            "flamethrower blocked by flag {blocker:#x} must emit nothing: {out:?}"
        );
    }

    // Idle loaded flamethrower in air emits a tight blue pilot light (`cg_flamethrower.c`:
    // 80 u blue dlight, not the 320 u orange stream firelight).
    let idle = entity(ET_PLAYER, WP_FLAMETHROWER, |_| {});
    out.clear();
    entity_fx_desires(&idle, 1000, None, None, None, Some(true), &mut out);
    assert_eq!(kinds(&out), vec![EntityFxKind::FlamePilot]);
    let Some((CombatLightKind::Flamethrower, pilot_color, _, pilot_range)) = out[0].light else {
        panic!("expected subtle 80u blue pilot light");
    };
    assert!(pilot_range <= 80.0, "pilot light stays tightly local");
    let rgba = pilot_color.to_srgba();
    assert!(rgba.blue > rgba.red, "pilot light is cool blue");
    assert!(out[0].size < 10.0, "pilot flame stays small");
    assert!(
        out[0].speed > 0.0 && out[0].speed < 100.0,
        "idle pilot flame stays compact"
    );

    // Drag-compensated stream lifetime scales smoothly with wall reach and stays 1.0 in open air.
    assert!((flame_stream_life_scale(420.0, false) - 1.0).abs() < 1e-4);
    let near = flame_stream_life_scale(80.0, true);
    let mid = flame_stream_life_scale(220.0, true);
    assert!(near >= 0.18 && near < mid && mid <= 1.0);

    // Sustained post-fire barrel smoke durations match ET:Legacy `cg_weapons.c:2533-2553`.
    assert_eq!(
        post_fire_barrel_smoke_window(etgold_cgame::WeaponId::MortarSet).map(|w| w.0),
        Some(0.80)
    );
    assert_eq!(
        post_fire_barrel_smoke_window(etgold_cgame::WeaponId::Panzerfaust).map(|w| w.0),
        Some(1.00)
    );
    assert_eq!(
        post_fire_barrel_smoke_window(etgold_cgame::WeaponId::Bazooka).map(|w| w.0),
        Some(1.91)
    );
    assert!(post_fire_barrel_smoke_window(etgold_cgame::WeaponId::Mp40).is_none());

    // Idle unloaded local flamethrower emits no pilot light; underwater idle also suppressed.
    out.clear();
    entity_fx_desires(&idle, 1000, None, None, None, Some(false), &mut out);
    assert!(out.is_empty());
    entity_fx_desires(&idle, 1000, Some(&water), None, None, Some(true), &mut out);
    assert!(out.is_empty());

    // Burning local player (`ps.on_fire_start`) populates `on_fire_start`/`on_fire_end` so
    // third-person view renders `BodyFire` + `BodySmoke` for 2000 ms (unless invulnerable).
    let mut ps = etgold_net::PlayerState {
        client_num: 2,
        on_fire_start: 1000,
        ..Default::default()
    };
    let local_burning = local_player_entity_from_ps(&ps, 1500);
    assert_eq!(local_burning.state.on_fire_start, 1000);
    assert_eq!(local_burning.state.on_fire_end, 3000);
    out.clear();
    entity_fx_desires(&local_burning, 1500, None, None, None, None, &mut out);
    assert_eq!(
        kinds(&out),
        vec![EntityFxKind::BodyFire, EntityFxKind::BodySmoke]
    );
    // After 2000 ms burn window ends.
    out.clear();
    entity_fx_desires(&local_burning, 3001, None, None, None, None, &mut out);
    assert!(out.is_empty());
    // Spawn-shielded (`PW_INVULNERABLE`) local player does not burn.
    ps.powerups[PW_INVULNERABLE] = 5000;
    let local_invuln = local_player_entity_from_ps(&ps, 1500);
    out.clear();
    entity_fx_desires(&local_invuln, 1500, None, None, None, None, &mut out);
    assert!(out.is_empty());
}
