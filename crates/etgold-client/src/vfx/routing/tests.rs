use etgold_cgame::bg_public::{EF_MG42_ACTIVE, EF_MOUNTEDTANK};
use etgold_cgame::{CGameDecalEvent, CGameVfxEvent};

use super::brass::BrassShot;
use super::water::{PLAYER_EYE_Z, PLAYER_FEET_Z, water_entry_intensity, water_exit_intensity};
use super::*;
use crate::render::weapons::EjectBrassFunc;

fn ctx() -> VfxRouteCtx<'static> {
    VfxRouteCtx {
        clip: None,
        gore: GoreSettings {
            tracer_chance: 1.0,
            ..GoreSettings::default()
        },
        anchors: None,
        entities: &[],
        local: LocalShooter::default(),
    }
}

fn vfx(kind: VfxKind, scale: f32, color: [f32; 4]) -> CGameVfxEvent {
    CGameVfxEvent {
        kind,
        origin: glam::Vec3::new(10.0, 20.0, 30.0),
        direction_or_end: glam::Vec3::Z,
        scale,
        color,
        duration_ms: 900,
    }
}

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

fn brass_shot(func: EjectBrassFunc, weapon: i32) -> BrassShot {
    BrassShot {
        func,
        weapon,
        e_flags: 0,
        origin: glam::Vec3::new(100.0, 0.0, 0.0),
        // Facing +Y: forward +Y, left -X, up +Z.
        axis: etgold_models::angles_to_axis(glam::Vec3::new(0.0, 90.0, 0.0)),
        velocity: glam::Vec3::new(0.0, 0.0, 10.0),
        first_person: None,
        third_person_offset: glam::Vec3::ZERO,
        in_water: false,
    }
}

#[test]
fn brass_ejects_like_cg_machine_gun_eject_brass() {
    // `crandom() == 0` / `random() == 0.5`: velocity (-50, -100, 225) in view axes, i.e.
    // backwards and to the right (+X when facing +Y), plus the player's velocity.
    let shot = brass_shot(EjectBrassFunc::MachineGun, 8);
    let b = eject_brass(&shot, || 0.5);
    assert_eq!(b.model, BrassModel::SmallGun, "Thompson: small-gun brass");
    assert_eq!(
        b.pos, shot.origin,
        "no thirdPerson.ejectBrassOffset: the body origin"
    );
    assert!(
        (b.vel - glam::Vec3::new(100.0, -50.0, 235.0)).length() < 1e-3,
        "{}",
        b.vel
    );
    // Rifles and MGs throw the long shell; first person leaves from `tag_brass`.
    let fp = BrassShot {
        first_person: Some(glam::Vec3::new(1.0, 2.0, 3.0)),
        ..brass_shot(EjectBrassFunc::MachineGun, 30)
    };
    let b = eject_brass(&fp, || 0.5);
    assert_eq!(b.model, BrassModel::MachineGun, "mobile MG42");
    assert_eq!(b.pos, glam::Vec3::new(1.0, 2.0, 3.0));
    // Third-person offsets are along the shooter's axes (forward, left, up).
    let offset = BrassShot {
        third_person_offset: glam::Vec3::new(10.0, 0.0, 5.0),
        ..shot
    };
    let b = eject_brass(&offset, || 0.5);
    assert!((b.pos - glam::Vec3::new(100.0, 10.0, 5.0)).length() < 1e-4);
    // Under water the casing barely moves (`waterScale 0.1`).
    let wet = BrassShot {
        in_water: true,
        ..shot
    };
    let b = eject_brass(&wet, || 0.5);
    assert!((b.vel - glam::Vec3::new(10.0, -5.0, 32.5)).length() < 1e-3);
    // Mounted MG42: belt-fed rounds from the breech offset.
    let mounted = BrassShot {
        e_flags: EF_MG42_ACTIVE,
        ..shot
    };
    let b = eject_brass(&mounted, || 0.5);
    assert_eq!(b.model, BrassModel::MachineGun);
    assert!((b.pos - glam::Vec3::new(104.0, 25.0, 28.0)).length() < 1e-3);
    // `CG_PanzerFaustEjectBrass`: the tube flies right at 200 u/s.
    let pf = eject_brass(&brass_shot(EjectBrassFunc::PanzerFaust, 5), || 0.5);
    assert_eq!(pf.model, BrassModel::Panzerfaust);
    assert!((pf.vel - glam::Vec3::new(200.0, 16.0, 10.0)).length() < 1e-3);
    assert_eq!(BrassModel::Panzerfaust.size_scale(), 2.5);
    assert_eq!(BrassModel::Panzerfaust.lifetime_secs(2.5, 0.0), 20.0);
    assert_eq!(BrassModel::SmallGun.lifetime_secs(2.0, 1.0), 2.5);
}

#[test]
fn known_weap_brass_rides_the_shot_and_replaces_the_cgame_guess() {
    use crate::render::weapons::{FirstPersonBrass, ThirdPersonBrass};
    let origin = glam::Vec3::new(1.0, 2.0, 3.0);
    let mut out = CGameOutput::new();
    out.audio.push(etgold_cgame::CGameAudioEvent::Spatial {
        sound_path: "sound/weapons/mp40/mp40_fire.wav".into(),
        origin,
        entity_num: Some(4),
        volume: 1.0,
        max_distance: 2048.0,
    });
    for kind in [VfxKind::MuzzleFlash, VfxKind::BrassEject] {
        out.vfx.push(CGameVfxEvent {
            origin,
            ..vfx(kind, 1.0, [1.0; 4])
        });
    }
    let ent = test_entity(
        4,
        glam::Vec3::new(50.0, 0.0, 0.0),
        etgold_net::EntityState::default(),
    );
    let mut anchors = MuzzleAnchors::default();
    anchors.third_person_brass.insert(
        4,
        ThirdPersonBrass {
            func: EjectBrassFunc::MachineGun,
            weapon: 3,
            offset: glam::Vec3::ZERO,
        },
    );
    let body = ent.origin;
    let entities = [ent];
    let route = |anchors: &MuzzleAnchors| {
        let ctx = VfxRouteCtx {
            anchors: Some(anchors),
            entities: &entities,
            ..ctx()
        };
        route_cgame_vfx(&out, &ctx, &mut 1)
            .vfx
            .into_iter()
            .filter_map(|v| match v {
                SpawnVfxEvent::ShellCasing { pos, .. } => Some(pos),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    // Exactly one casing, from the shooter's body (not the cgame's breech guess).
    assert_eq!(route(&anchors), [et_to_bevy_pos(body)]);
    // First person: from the firing hand's `tag_brass` (`EV_FIRE_WEAPONB` -> slot 1).
    anchors.first_person_brass = Some(FirstPersonBrass {
        client: 4,
        func: EjectBrassFunc::MachineGun,
        weapon: 36,
        e_flags: 0,
        points: [glam::Vec3::splat(7.0), glam::Vec3::splat(9.0)],
        axis: glam::Mat3::IDENTITY,
        velocity: glam::Vec3::ZERO,
        origin: glam::Vec3::ZERO,
        third_person_offset: glam::Vec3::ZERO,
    });
    assert_eq!(route(&anchors), [et_to_bevy_pos(glam::Vec3::splat(7.0))]);
    anchors.akimbo_fire.insert(4, true);
    assert_eq!(route(&anchors), [et_to_bevy_pos(glam::Vec3::splat(9.0))]);
    // A weapon without `ejectBrassFunc` (unknown `.weap`): the cgame's brass event.
    assert_eq!(route(&MuzzleAnchors::default()).len(), 1);
}

#[test]
fn surface_flags_follow_the_sound_surface_table() {
    assert_eq!(
        impact_surface_from_flags(SURF_METAL | SURF_WOOD),
        ImpactSurface::Metal
    );
    assert_eq!(impact_surface_from_flags(SURF_WOOD), ImpactSurface::Wood);
    assert_eq!(impact_surface_from_flags(SURF_GRASS), ImpactSurface::Dirt);
    assert_eq!(impact_surface_from_flags(SURF_GRAVEL), ImpactSurface::Dirt);
    assert_eq!(impact_surface_from_flags(SURF_GLASS), ImpactSurface::Glass);
    assert_eq!(impact_surface_from_flags(SURF_SNOW), ImpactSurface::Snow);
    assert_eq!(
        impact_surface_from_flags(SURF_CARPET),
        ImpactSurface::Carpet
    );
    assert_eq!(impact_surface_from_flags(0), ImpactSurface::Stone);
    assert_eq!(ImpactSurface::Wood.decal_kind(), DecalKind::BulletHoleWood);
    assert_eq!(
        ImpactSurface::Glass.decal_kind(),
        DecalKind::BulletHoleGlass
    );
}

#[test]
fn blast_multipliers_become_world_radii_and_ordnance() {
    // #270: `1.5` must no longer be read as a 1.5-unit radius (0.45x crush).
    let (kind, radius) = explosion_for_scale(VfxKind::Explosion, 1.5);
    assert_eq!(kind, ExplosionKind::Satchel);
    assert!((radius / 128.0 * kind.scale_factor() - 1.5).abs() < 1e-4);
    assert_eq!(
        explosion_for_scale(VfxKind::Explosion, 1.0).0,
        ExplosionKind::Grenade
    );
    assert_eq!(
        explosion_for_scale(VfxKind::Explosion, 1.75).0,
        ExplosionKind::Dynamite
    );
    assert_eq!(
        explosion_for_scale(VfxKind::Explosion, 2.25).0,
        ExplosionKind::Airstrike
    );
    let (kind, radius) = explosion_for_scale(VfxKind::MortarBlast, 2.2);
    assert_eq!(kind, ExplosionKind::Mortar);
    assert!(radius > 128.0);
}

#[test]
fn rubble_smoke_and_unset_tracers_route_to_the_right_effects() {
    let mut out = CGameOutput::default();
    // EV_RUBBLE: material tint, not fire.
    out.vfx
        .push(vfx(VfxKind::MortarBlast, 1.3, [0.65, 0.6, 0.52, 0.9]));
    out.vfx
        .push(vfx(VfxKind::Explosion, 1.5, [1.0, 0.65, 0.2, 1.0]));
    // EV_WEAP_OVERHEAT steam: small, non-tactical.
    out.vfx
        .push(vfx(VfxKind::SmokePlume, 0.4, [0.85, 0.85, 0.85, 0.65]));
    // EV_SHARD glass debris keeps its colour.
    out.vfx
        .push(vfx(VfxKind::ImpactSparks, 1.1, [0.85, 0.92, 1.0, 0.9]));
    // EV_BULLET with an unset end point must not streak to the world origin.
    let mut tracer = vfx(VfxKind::BulletTracer, 1.0, [1.0, 0.9, 0.6, 0.9]);
    tracer.direction_or_end = glam::Vec3::ZERO;
    out.vfx.push(tracer);
    let routed = route_cgame_vfx(&out, &ctx(), &mut 1);
    assert!(matches!(routed.vfx[0], SpawnVfxEvent::Debris { .. }));
    assert!(matches!(
        routed.vfx[1],
        SpawnVfxEvent::Explosion {
            kind: ExplosionKind::Satchel,
            radius,
            ..
        } if radius > 100.0
    ));
    match routed.vfx[2] {
        SpawnVfxEvent::SmokePuff { radius, .. } => {
            assert!(radius < 16.0, "overheat steam stays small ({radius})");
        }
        ref other => panic!("smoke plume routed to {other:?}"),
    }
    assert!(matches!(routed.vfx[3], SpawnVfxEvent::Debris { .. }));
    assert_eq!(routed.vfx.len(), 4, "the unset tracer is dropped");
}

#[test]
fn decals_keep_rotation_for_footprints_only() {
    let mut out = CGameOutput::default();
    out.decals.push(CGameDecalEvent {
        kind: CgDecalKind::Footprint,
        origin: glam::Vec3::new(0.0, 0.0, 0.0),
        normal: glam::Vec3::Z,
        radius: 6.0,
    });
    out.decals.push(CGameDecalEvent {
        kind: CgDecalKind::BulletHole,
        origin: glam::Vec3::new(0.0, 0.0, 0.0),
        normal: glam::Vec3::X,
        radius: 3.0,
    });
    let mut c = ctx();
    c.local.yaw = 90.0;
    let routed = route_cgame_vfx(&out, &c, &mut 1);
    assert_eq!(routed.decals[0].kind, DecalKind::Footprint);
    let rot = routed.decals[0].rotation.expect("footprint heading");
    assert!((rot - std::f32::consts::FRAC_PI_2).abs() < 1e-4);
    assert_eq!(routed.decals[1].rotation, None);
}

#[test]
fn spark_and_fire_tints_are_recognised() {
    assert!(is_spark_tint([1.0, 0.85, 0.4, 1.0]));
    assert!(!is_spark_tint([0.72, 0.66, 0.56, 0.95]));
    assert!(is_fire_tint([1.0, 0.65, 0.2, 1.0]));
    assert!(!is_fire_tint([0.65, 0.6, 0.52, 0.9]));
}

#[test]
fn pliers_and_non_firearm_tools_suppress_muzzle_flash_and_emit_tool_sparks() {
    let origin = glam::Vec3::new(100.0, 50.0, 24.0);
    let mut out = CGameOutput::new();
    // Pliers emit no fire sound in stock weapon defs; origin matching still identifies local.
    out.vfx.push(CGameVfxEvent {
        origin,
        ..vfx(VfxKind::MuzzleFlash, 1.0, [1.0, 0.82, 0.45, 1.0])
    });

    let mut c = ctx();
    c.local = LocalShooter {
        client_num: 2,
        weapon: i32::from(WP_PLIERS),
        origin,
        eye: origin + glam::Vec3::Z * 26.0,
        view_angles: glam::Vec3::new(0.0, 90.0, 0.0),
        server_cursor_hint: 0,
        ..LocalShooter::default()
    };
    // Waving pliers in thin air or at non-pliers hints (e.g. HINT_DOOR = 4) must not spark.
    for idle_hint in [0, 3, 4, 13, 16, 45, 50] {
        c.local.server_cursor_hint = idle_hint;
        let routed = route_cgame_vfx(&out, &c, &mut 1);
        assert!(
            routed.vfx.is_empty(),
            "WP_PLIERS with non-interaction hint {idle_hint} must emit no sparks, got {:?}",
            routed.vfx
        );
    }

    // Actively interacting with a constructible/repair/dynamite/disarm/landmine target sparks.
    for active_hint in [38, 39, 41, 42, 44] {
        c.local.server_cursor_hint = active_hint;
        let routed = route_cgame_vfx(&out, &c, &mut 1);
        assert_eq!(routed.vfx.len(), 1);
        assert!(
            matches!(routed.vfx[0], SpawnVfxEvent::ToolSparks { .. }),
            "WP_PLIERS with active hint {active_hint} must route to subtle ToolSparks, got {:?}",
            routed.vfx
        );
    }

    // Other non-firearm tools (knife, syringe, binoculars, medkit, ammo, smoke) emit no flash.
    for tool in [1, 11, 12, 19, 20, 22, 29, 44, 48] {
        c.local.weapon = tool;
        let routed = route_cgame_vfx(&out, &c, &mut 1);
        assert!(
            routed.vfx.is_empty(),
            "non-firearm weapon {tool} must emit no gunfire flash, got {:?}",
            routed.vfx
        );
    }

    // Real firearms (MP40 = 3) still emit a MuzzleFlash.
    c.local.weapon = 3;
    let routed = route_cgame_vfx(&out, &c, &mut 1);
    assert!(matches!(
        routed.vfx.as_slice(),
        [SpawnVfxEvent::MuzzleFlash {
            weapon_id: 3,
            follow_local_muzzle: true,
            ..
        }]
    ));
}

#[test]
fn local_first_person_firing_vfx_reprojects_to_live_camera_while_strafing() {
    use crate::render::weapons::FirstPersonBrass;

    let prev_eye = glam::Vec3::new(0.0, 0.0, 50.0);
    let strafe_delta_et = glam::Vec3::new(14.0, 0.0, 0.0);
    let cur_eye = prev_eye + strafe_delta_et;
    let angles = glam::Vec3::new(0.0, 90.0, 0.0); // Facing North (+Y ET / -Z Bevy)

    let prev_muzzle_bevy = et_to_bevy_pos(prev_eye + glam::Vec3::new(4.0, 22.0, -3.0));
    let prev_brass_et = prev_eye + glam::Vec3::new(6.0, 12.0, -4.0);
    let anchors = MuzzleAnchors {
        first_person: Some((1, prev_muzzle_bevy, Vec3::NEG_Z)),
        first_person_brass: Some(FirstPersonBrass {
            client: 1,
            func: EjectBrassFunc::MachineGun,
            weapon: 3,
            e_flags: 0,
            points: [prev_brass_et, prev_brass_et],
            axis: etgold_models::angles_to_axis(angles),
            velocity: glam::Vec3::ZERO,
            origin: glam::Vec3::ZERO,
            third_person_offset: glam::Vec3::ZERO,
        }),
        ..MuzzleAnchors::default()
    };

    let lagged_snapshot_origin = glam::Vec3::new(-40.0, 0.0, 24.0);
    let mut out = CGameOutput::new();
    out.audio.push(etgold_cgame::CGameAudioEvent::Spatial {
        sound_path: "sound/weapons/mp40/mp40_fire.wav".into(),
        origin: lagged_snapshot_origin,
        entity_num: Some(1),
        volume: 1.0,
        max_distance: 1250.0,
    });
    out.vfx.push(CGameVfxEvent {
        origin: lagged_snapshot_origin,
        ..vfx(VfxKind::MuzzleFlash, 1.0, [1.0, 0.82, 0.45, 1.0])
    });
    out.vfx.push(CGameVfxEvent {
        origin: lagged_snapshot_origin,
        ..vfx(VfxKind::SmokePlume, 0.4, [0.85, 0.85, 0.85, 0.65])
    });

    let route_ctx = VfxRouteCtx {
        anchors: Some(&anchors),
        local: LocalShooter {
            client_num: 1,
            weapon: 3,
            origin: cur_eye - glam::Vec3::Z * 26.0,
            eye: cur_eye,
            view_angles: angles,
            velocity: glam::Vec3::new(320.0, 0.0, 0.0),
            yaw: 90.0,
            first_person: true,
            prev_camera: Some((prev_eye, angles)),
            server_cursor_hint: 0,
            e_flags: 0,
        },
        ..ctx()
    };
    let routed = route_cgame_vfx(&out, &route_ctx, &mut 1);
    let expected_muzzle = prev_muzzle_bevy + et_to_bevy_pos(strafe_delta_et);
    let expected_brass = et_to_bevy_pos(prev_brass_et + strafe_delta_et);

    let flash = routed
        .vfx
        .iter()
        .find_map(|v| match v {
            SpawnVfxEvent::MuzzleFlash {
                pos,
                follow_local_muzzle,
                ..
            } => Some((*pos, *follow_local_muzzle)),
            _ => None,
        })
        .expect("local muzzle flash");
    assert!(
        (flash.0 - expected_muzzle).length() < 1e-3,
        "flash must re-project to live strafed muzzle: got {}, want {expected_muzzle}",
        flash.0
    );
    assert!(flash.1, "local first-person flash must follow live muzzle");

    let brass_pos = routed
        .vfx
        .iter()
        .find_map(|v| match v {
            SpawnVfxEvent::ShellCasing { pos, .. } => Some(*pos),
            _ => None,
        })
        .expect("local shell casing");
    assert!(
        (brass_pos - expected_brass).length() < 1e-3,
        "brass must re-project to live strafed breech: got {brass_pos}, want {expected_brass}"
    );

    let smoke_pos = routed
        .vfx
        .iter()
        .find_map(|v| match v {
            SpawnVfxEvent::SmokePuff { pos, .. } => Some(*pos),
            _ => None,
        })
        .expect("local barrel smoke");
    assert!(
        (smoke_pos - expected_muzzle).length() < 1e-3,
        "barrel smoke must start at live strafed muzzle"
    );
}

#[test]
fn explicit_shots_route_overlapping_silent_akimbo_mounted_and_zoomed_shots() {
    use crate::render::weapons::FirstPersonBrass;
    use etgold_cgame::CGameShotEvent;

    let shared_origin = glam::Vec3::new(100.0, 200.0, 24.0);
    let mut anchors = MuzzleAnchors::default();
    anchors
        .entities
        .insert(4, (Vec3::new(10.0, 2.0, 3.0), Vec3::X));
    anchors
        .entities
        .insert(5, (Vec3::new(20.0, 2.0, 3.0), Vec3::Z));
    anchors.first_person = Some((1, Vec3::new(1.0, 2.0, 3.0), Vec3::NEG_Z));
    anchors.first_person_b = Some((Vec3::new(-1.0, 2.0, 3.0), Vec3::NEG_Z));
    anchors.first_person_brass = Some(FirstPersonBrass {
        client: 1,
        func: EjectBrassFunc::MachineGun,
        weapon: WeaponId::AkimboColt.as_i32(),
        e_flags: 0,
        points: [
            glam::Vec3::new(5.0, 0.0, 0.0),
            glam::Vec3::new(-5.0, 0.0, 0.0),
        ],
        axis: glam::Mat3::IDENTITY,
        velocity: glam::Vec3::ZERO,
        origin: shared_origin,
        third_person_offset: glam::Vec3::ZERO,
    });

    // #387: overlapping shooters at the same origin + consecutive akimbo hands in one frame.
    let mut out = CGameOutput::new();
    out.shots.push(CGameShotEvent {
        shooter_entity_num: 4,
        weapon: WeaponId::Mp40,
        hand: ShotHand::Main,
        e_flags: 0,
        origin: shared_origin,
        last_shot: false,
        mounted: false,
    });
    out.shots.push(CGameShotEvent {
        shooter_entity_num: 5,
        weapon: WeaponId::Kar98,
        hand: ShotHand::Main,
        e_flags: 0,
        origin: shared_origin,
        last_shot: false,
        mounted: false,
    });
    // Consecutive right + left akimbo shots for local player 1 even after `local.weapon`
    // switched to Luger (batched weapon switch).
    out.shots.push(CGameShotEvent {
        shooter_entity_num: 1,
        weapon: WeaponId::AkimboColt,
        hand: ShotHand::Main,
        e_flags: 0,
        origin: shared_origin,
        last_shot: false,
        mounted: false,
    });
    out.shots.push(CGameShotEvent {
        shooter_entity_num: 1,
        weapon: WeaponId::AkimboColt,
        hand: ShotHand::AkimboLeft,
        e_flags: 0,
        origin: shared_origin,
        last_shot: false,
        mounted: false,
    });

    let mut c = ctx();
    c.anchors = Some(&anchors);
    c.local = LocalShooter {
        client_num: 1,
        weapon: WeaponId::Luger.as_i32(), // switched after the shots
        origin: shared_origin,
        first_person: true,
        ..LocalShooter::default()
    };
    let routed = route_cgame_vfx(&out, &c, &mut 1);
    let flashes: Vec<(Vec3, u16)> = routed
        .vfx
        .iter()
        .filter_map(|v| match v {
            SpawnVfxEvent::MuzzleFlash { pos, weapon_id, .. } => Some((*pos, *weapon_id)),
            _ => None,
        })
        .collect();
    assert_eq!(
        flashes,
        vec![
            (Vec3::new(10.0, 2.0, 3.0), WeaponId::Mp40.as_i32() as u16),
            (Vec3::new(20.0, 2.0, 3.0), WeaponId::Kar98.as_i32() as u16),
            (
                Vec3::new(1.0, 2.0, 3.0),
                WeaponId::AkimboColt.as_i32() as u16
            ),
            (
                Vec3::new(-1.0, 2.0, 3.0),
                WeaponId::AkimboColt.as_i32() as u16
            ),
        ]
    );
    let local_brass: Vec<Vec3> = routed
        .vfx
        .iter()
        .filter_map(|v| match v {
            SpawnVfxEvent::ShellCasing { pos, .. } => Some(*pos),
            _ => None,
        })
        .collect();
    assert!(local_brass.contains(&et_to_bevy_pos(glam::Vec3::new(5.0, 0.0, 0.0))));
    assert!(local_brass.contains(&et_to_bevy_pos(glam::Vec3::new(-5.0, 0.0, 0.0))));

    // #411: `EF_ZOOMING` suppresses BOTH muzzle flash and brass ejection in routing.rs.
    let mut zoomed_out = CGameOutput::new();
    zoomed_out.shots.push(CGameShotEvent {
        shooter_entity_num: 1,
        weapon: WeaponId::Mp40,
        hand: ShotHand::Main,
        e_flags: EF_ZOOMING,
        origin: shared_origin,
        last_shot: false,
        mounted: false,
    });
    let zoomed = route_cgame_vfx(&zoomed_out, &c, &mut 1);
    assert!(
        zoomed.vfx.is_empty(),
        "EF_ZOOMING shot must emit no flash or brass, got {:?}",
        zoomed.vfx
    );

    // #399: 1P mounted tank MG passes real `EF_MOUNTEDTANK` flags so `eject_brass` hits the
    // mounted belt-fed `BrassModel::MachineGun` branch in first person, leaving the gun's
    // `tag_brass` (`cg_weapons.c:226-235`).
    let tank_anchors = MuzzleAnchors {
        first_person_brass: Some(FirstPersonBrass {
            client: 1,
            func: EjectBrassFunc::MachineGun,
            weapon: WeaponId::MobileMg42.as_i32(),
            e_flags: EF_MOUNTEDTANK,
            points: [glam::Vec3::new(99.0, 99.0, 99.0); 2],
            axis: glam::Mat3::IDENTITY,
            velocity: glam::Vec3::ZERO,
            origin: shared_origin,
            third_person_offset: glam::Vec3::ZERO,
        }),
        ..MuzzleAnchors::default()
    };
    let mut tank_out = CGameOutput::new();
    tank_out.shots.push(CGameShotEvent {
        shooter_entity_num: 1,
        weapon: WeaponId::MobileMg42,
        hand: ShotHand::Mounted,
        e_flags: EF_MOUNTEDTANK,
        origin: shared_origin,
        last_shot: false,
        mounted: true,
    });
    let mut tank_ctx = c;
    tank_ctx.anchors = Some(&tank_anchors);
    let tank_routed = route_cgame_vfx(&tank_out, &tank_ctx, &mut 1);
    // `isSelfFirstPerson`: the viewmodel's `tag_brass` point, not `origin` + breech offset.
    let expected_tank_breech = et_to_bevy_pos(glam::Vec3::new(99.0, 99.0, 99.0));
    let tank_casing = tank_routed
        .vfx
        .iter()
        .find_map(|v| match v {
            SpawnVfxEvent::ShellCasing { pos, model, .. } => Some((*pos, *model)),
            _ => None,
        })
        .expect("1P mounted tank MG must eject belt-fed brass");
    assert_eq!(tank_casing.1, BrassModel::MachineGun);
    assert!((tank_casing.0 - expected_tank_breech).length() < 1e-3);

    // Standalone `EV_MORTAREFX` flash (`density & 2`) must still route to `MortarFlash` even
    // when another player fired an explicit shot on the same frame.
    let mut mortar_out = CGameOutput::new();
    mortar_out.shots.push(CGameShotEvent {
        shooter_entity_num: 1,
        weapon: WeaponId::Mp40,
        hand: ShotHand::Main,
        e_flags: 0,
        origin: shared_origin,
        last_shot: false,
        mounted: false,
    });
    mortar_out.vfx.push(CGameVfxEvent {
        kind: VfxKind::MuzzleFlash,
        origin: glam::Vec3::new(300.0, 400.0, 50.0),
        direction_or_end: glam::Vec3::Z,
        scale: 1.4,
        color: [1.0, 1.0, 1.0, 1.0],
        duration_ms: 120,
    });
    let mortar_routed = route_cgame_vfx(&mortar_out, &tank_ctx, &mut 1);
    assert!(
        mortar_routed
            .vfx
            .iter()
            .any(|v| matches!(v, SpawnVfxEvent::MortarFlash { scale, .. } if *scale > 1.3)),
        "EV_MORTAREFX must emit MortarFlash even alongside player shots: {:?}",
        mortar_routed.vfx
    );
}

#[test]
fn melee_scale_impacts_route_to_subtle_melee_impact_while_bullets_keep_impact_sparks() {
    let mut out = CGameOutput::default();
    out.vfx
        .push(vfx(VfxKind::ImpactSparks, 0.25, [1.0, 0.85, 0.4, 1.0]));
    out.vfx
        .push(vfx(VfxKind::ImpactSparks, 0.8, [1.0, 0.85, 0.4, 1.0]));
    out.vfx
        .push(vfx(VfxKind::ImpactSparks, 1.0, [1.0, 0.92, 0.65, 1.0]));
    let routed = route_cgame_vfx(&out, &ctx(), &mut 1);
    assert_eq!(routed.vfx.len(), 3);
    assert!(matches!(
        routed.vfx[0],
        SpawnVfxEvent::MeleeImpact {
            surface: ImpactSurface::Stone,
            ..
        }
    ));
    assert!(matches!(
        routed.vfx[1],
        SpawnVfxEvent::ImpactSparks {
            surface: ImpactSurface::Stone,
            ..
        }
    ));
    assert!(matches!(routed.vfx[2], SpawnVfxEvent::ToolSparks { .. }));
}

#[test]
fn splash_intensity_follows_how_fast_the_body_meets_the_water() {
    let wade = water_entry_intensity(glam::Vec3::new(120.0, 0.0, 0.0));
    let jump = water_entry_intensity(glam::Vec3::new(250.0, 0.0, -270.0));
    let fall = water_entry_intensity(glam::Vec3::new(0.0, 0.0, -900.0));
    assert_eq!(wade, 0.25);
    assert!((0.8..1.2).contains(&jump), "{jump}");
    assert_eq!(fall, 2.0);
    // Rising out of the water does not count as hitting it, and falling straight down
    // beats running in at the same speed.
    assert_eq!(
        water_entry_intensity(glam::Vec3::new(0.0, 0.0, 600.0)),
        0.25
    );
    assert!(
        water_entry_intensity(glam::Vec3::new(0.0, 0.0, -400.0))
            > water_entry_intensity(glam::Vec3::new(400.0, 0.0, 0.0))
    );
    let walk_out = water_exit_intensity(glam::Vec3::new(60.0, 0.0, 0.0));
    let leap_out = water_exit_intensity(glam::Vec3::new(200.0, 0.0, 270.0));
    assert_eq!(walk_out, 0.2);
    assert!(leap_out > 0.8 && leap_out <= 1.2, "{leap_out}");
    // Leaving never throws up as much as a hard entry.
    assert!(water_exit_intensity(glam::Vec3::new(0.0, 0.0, 2000.0)) < fall);
    assert_eq!(water_entry_intensity(glam::Vec3::NAN), 0.25);
    assert_eq!(water_exit_intensity(glam::Vec3::NAN), 0.2);
}

#[test]
fn players_crossing_a_water_surface_splash_ripple_and_drip() {
    let origin = glam::Vec3::new(10.0, 20.0, 30.0);
    let swimmer = test_entity(
        7,
        origin,
        etgold_net::EntityState {
            number: 7,
            ..Default::default()
        },
    );
    let swimmer = InterpolatedEntity {
        velocity: glam::Vec3::new(150.0, 0.0, 200.0),
        ..swimmer
    };
    let entities = [swimmer];
    let route = |kind, scale, c: &VfxRouteCtx<'_>| {
        let mut out = CGameOutput::default();
        out.vfx.push(vfx(kind, scale, [0.85, 0.92, 1.0, 0.8]));
        route_cgame_vfx(&out, c, &mut 1)
    };
    let styles = |routed: &RoutedVfx| -> Vec<SplashStyle> {
        routed.splashes.iter().map(|s| s.style).collect()
    };

    // The first-person viewer jumping in: a hard splash at their feet without the centre
    // jet, foam and three staggered ripple trains, and no drips.
    let mut own = ctx();
    own.local.origin = origin;
    own.local.velocity = glam::Vec3::new(200.0, 0.0, -500.0);
    let routed = route(VfxKind::WaterEnter, 1.0, &own);
    let [
        SpawnVfxEvent::WaterSplash {
            pos,
            vel,
            intensity,
            exit: false,
            around_viewer: true,
        },
    ] = routed.vfx.as_slice()
    else {
        panic!("{:?}", routed.vfx);
    };
    assert_eq!(*pos, et_to_bevy_pos(origin + glam::Vec3::Z * PLAYER_FEET_Z));
    assert_eq!(*vel, et_to_bevy_pos(own.local.velocity));
    assert!(*intensity > 1.2, "{intensity}");
    assert_eq!(
        styles(&routed),
        [
            SplashStyle::Foam,
            SplashStyle::Ripples,
            SplashStyle::Ripples,
            SplashStyle::Ripples
        ]
    );
    let delays: Vec<f32> = routed.splashes.iter().map(|s| s.delay_sec).collect();
    assert_eq!(delays, [0.0, 0.0, 0.28, 0.6]);
    assert!(routed.splashes.iter().all(|s| s.pos == *pos));

    // Their head going under: nothing thrown up at eye level, only the surface stirs.
    let routed = route(VfxKind::WaterEnter, 0.5, &own);
    assert!(routed.vfx.is_empty(), "{:?}", routed.vfx);
    assert_eq!(routed.splashes.len(), 3);
    assert!(
        routed
            .splashes
            .iter()
            .all(|s| s.pos == et_to_bevy_pos(origin + glam::Vec3::Z * PLAYER_EYE_Z))
    );

    // Another player climbing out: a small splash leaning their way, ripples that reach
    // less far than an entry of the same intensity, and drips that follow them.
    let mut other = ctx();
    other.entities = &entities;
    other.local.origin = glam::Vec3::new(900.0, 0.0, 0.0);
    let routed = route(VfxKind::WaterExit, 1.0, &other);
    let [
        SpawnVfxEvent::WaterSplash {
            intensity,
            exit: true,
            around_viewer: false,
            ..
        },
        SpawnVfxEvent::WaterDrips {
            pos,
            follow: Some(7),
            offset,
            duration_sec,
            rate,
            ..
        },
    ] = routed.vfx.as_slice()
    else {
        panic!("{:?}", routed.vfx);
    };
    assert_eq!(*intensity, water_exit_intensity(entities[0].velocity));
    assert_eq!(*pos, et_to_bevy_pos(origin));
    assert!(offset.y > 0.0 && *duration_sec > 1.4 && *rate > 22.0);
    assert_eq!(
        styles(&routed),
        [
            SplashStyle::Foam,
            SplashStyle::Ripples,
            SplashStyle::Ripples
        ]
    );
    assert!(routed.splashes[1].radius < 34.0 + 46.0 * *intensity);

    // Their head coming back up: drips from head height for a shorter while.
    let routed = route(VfxKind::WaterExit, 0.5, &other);
    assert!(matches!(
        routed.vfx.as_slice(),
        [
            SpawnVfxEvent::WaterSplash { exit: true, .. },
            SpawnVfxEvent::WaterDrips {
                follow: Some(7),
                ..
            }
        ]
    ));
    // The viewer's own body out of the water: no drips on a body they cannot see, but the
    // same body in third person does drip.
    let routed = route(VfxKind::WaterExit, 1.0, &own);
    assert!(matches!(
        routed.vfx.as_slice(),
        [SpawnVfxEvent::WaterSplash { exit: true, .. }]
    ));
    own.local.first_person = false;
    let routed = route(VfxKind::WaterExit, 1.0, &own);
    assert!(matches!(
        routed.vfx.as_slice(),
        [
            SpawnVfxEvent::WaterSplash {
                around_viewer: false,
                ..
            },
            SpawnVfxEvent::WaterDrips { .. }
        ]
    ));
}

/// Builds a simple BSP [`ClipMap`] containing arbitrary axis-aligned `(mins, maxs, content_flags)`
/// brushes inside a single world leaf for water crossing / underwater blast routing tests.
fn test_brush_clip(boxes: &[(glam::Vec3, glam::Vec3, u32)]) -> ClipMap {
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspHeader, BspLeaf, BspModel, BspNode,
        BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
    };
    let mut planes = vec![BspPlane {
        normal: glam::Vec3::X,
        dist: 0.0,
    }];
    let mut shaders = Vec::with_capacity(boxes.len());
    let mut brushes = Vec::with_capacity(boxes.len());
    let mut brush_sides = Vec::with_capacity(boxes.len() * 6);
    let mut leaf_brushes = Vec::with_capacity(boxes.len());
    for (idx, &(bmins, bmaxs, content_flags)) in boxes.iter().enumerate() {
        let shader_num = idx as i32;
        shaders.push(BspShader {
            name: format!("test/brush_{idx}"),
            surface_flags: 0,
            content_flags: content_flags as i32,
        });
        let first_side = brush_sides.len() as i32;
        for (normal, dist) in [
            (glam::Vec3::X, bmaxs.x),
            (-glam::Vec3::X, -bmins.x),
            (glam::Vec3::Y, bmaxs.y),
            (-glam::Vec3::Y, -bmins.y),
            (glam::Vec3::Z, bmaxs.z),
            (-glam::Vec3::Z, -bmins.z),
        ] {
            brush_sides.push(BspBrushSide {
                plane_num: planes.len() as i32,
                shader_num,
            });
            planes.push(BspPlane { normal, dist });
        }
        brushes.push(BspBrush {
            first_side,
            num_sides: 6,
            shader_num,
        });
        leaf_brushes.push(idx as i32);
    }
    let leaf = |cluster: i32, mins: [i32; 3], maxs: [i32; 3]| BspLeaf {
        cluster,
        area: 0,
        mins,
        maxs,
        first_leaf_face: 0,
        num_leaf_faces: 0,
        first_leaf_brush: 0,
        num_leaf_brushes: leaf_brushes.len() as i32,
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
        shaders,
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
        leaf_brushes,
        models: vec![BspModel {
            mins: glam::Vec3::splat(-4096.0),
            maxs: glam::Vec3::splat(4096.0),
            first_face: 0,
            num_faces: 0,
            first_brush: 0,
            num_brushes: brushes.len() as i32,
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
fn bullet_shooting_water_produces_plume_ripples_bubbles_and_handles_riverbed_and_passthrough() {
    use etgold_physics::contents::{CONTENTS_LAVA, CONTENTS_SOLID, CONTENTS_WATER};

    // Pool from z = -128..0, with a solid riverbed from z = -256..-128.
    let clip = test_brush_clip(&[
        (
            glam::Vec3::new(-256.0, -256.0, -128.0),
            glam::Vec3::new(256.0, 256.0, 0.0),
            CONTENTS_WATER,
        ),
        (
            glam::Vec3::new(-256.0, -256.0, -256.0),
            glam::Vec3::new(256.0, 256.0, -128.0),
            CONTENTS_SOLID,
        ),
    ]);

    // 1. Shot from dry air hitting the solid riverbed (snapped slightly inside CONTENTS_SOLID):
    //    must still detect the water crossing at z = 0, emit WaterBulletSplash + BubbleTrail +
    //    Foam + staggered Ripples, and suppress dry ImpactSparks / BulletHole.
    let mut out = CGameOutput::default();
    let start = glam::Vec3::new(0.0, 0.0, 96.0);
    let riverbed_end = glam::Vec3::new(32.0, 0.0, -129.0);
    out.vfx.push(CGameVfxEvent {
        kind: VfxKind::BulletTracer,
        origin: start,
        direction_or_end: riverbed_end,
        scale: 1.0,
        color: [1.0, 0.9, 0.6, 0.9],
        duration_ms: 90,
    });
    out.vfx.push(CGameVfxEvent {
        kind: VfxKind::ImpactSparks,
        origin: riverbed_end,
        direction_or_end: glam::Vec3::Z,
        scale: 0.8,
        color: [1.0, 0.85, 0.4, 1.0],
        duration_ms: 200,
    });
    out.decals.push(CGameDecalEvent {
        kind: CgDecalKind::BulletHole,
        origin: riverbed_end,
        normal: glam::Vec3::Z,
        radius: 3.0,
    });

    let mut c = ctx();
    c.clip = Some(&clip);
    let routed = route_cgame_vfx(&out, &c, &mut 1);

    let bullet_splash = routed
        .vfx
        .iter()
        .find_map(|e| match e {
            SpawnVfxEvent::WaterBulletSplash { pos, normal, .. } => Some((*pos, *normal)),
            _ => None,
        })
        .expect("bullet water splash");
    assert!(
        bullet_splash.0.y.abs() < 1.0,
        "splash should sit on z=0 waterline (Bevy y=0), got {:?}",
        bullet_splash.0
    );
    assert!(bullet_splash.1.y > 0.9);
    assert!(
        routed
            .vfx
            .iter()
            .any(|e| matches!(e, SpawnVfxEvent::BubbleTrail { .. }))
    );
    assert!(
        !routed
            .vfx
            .iter()
            .any(|e| matches!(e, SpawnVfxEvent::ImpactSparks { .. })),
        "submerged riverbed impact must not emit dry sparks"
    );
    assert!(
        routed.decals.is_empty(),
        "submerged riverbed impact must not leave a dry bullet hole"
    );
    let styles: Vec<SplashStyle> = routed.splashes.iter().map(|s| s.style).collect();
    assert_eq!(
        styles,
        [
            SplashStyle::Foam,
            SplashStyle::Ripples,
            SplashStyle::Ripples
        ]
    );

    // 2. Pass-through shot across the water volume from dry air to dry air on the far side.
    let cross = water_crossing(
        &clip,
        glam::Vec3::new(-400.0, 0.0, -32.0),
        glam::Vec3::new(400.0, 0.0, -32.0),
    )
    .expect("pass-through shot crosses water");
    assert!(cross.surface.is_some());
    assert!(cross.exit_surface.is_some());
    assert!(cross.bubbles.is_some());
    assert!(!cross.impact_in_water);

    // 3. Lava volume never triggers a white-water bullet crossing.
    let lava_clip = test_brush_clip(&[(
        glam::Vec3::new(-128.0, -128.0, -128.0),
        glam::Vec3::new(128.0, 128.0, 0.0),
        CONTENTS_LAVA,
    )]);
    assert!(
        water_crossing(
            &lava_clip,
            glam::Vec3::new(0.0, 0.0, 64.0),
            glam::Vec3::new(0.0, 0.0, -64.0),
        )
        .is_none()
    );
}

#[test]
fn underwater_explosion_produces_ocean_blast_and_surface_geyser_above_waterline() {
    use etgold_physics::contents::{CONTENTS_SOLID, CONTENTS_WATER};

    // Open ocean water z = -160..0 over solid seabed z = -256..-160.
    let open_clip = test_brush_clip(&[
        (
            glam::Vec3::new(-512.0, -512.0, -160.0),
            glam::Vec3::new(512.0, 512.0, 0.0),
            CONTENTS_WATER,
        ),
        (
            glam::Vec3::new(-512.0, -512.0, -256.0),
            glam::Vec3::new(512.0, 512.0, -160.0),
            CONTENTS_SOLID,
        ),
    ]);

    let mut out = CGameOutput::default();
    // Detonation snapped right onto the submerged seabed (z = -160).
    out.vfx.push(CGameVfxEvent {
        kind: VfxKind::Explosion,
        origin: glam::Vec3::new(10.0, 20.0, -160.0),
        direction_or_end: glam::Vec3::Z,
        scale: 1.5,
        color: [1.0, 0.65, 0.2, 1.0],
        duration_ms: 650,
    });
    let mut c = ctx();
    c.clip = Some(&open_clip);
    let routed = route_cgame_vfx(&out, &c, &mut 1);

    let underwater = routed
        .vfx
        .iter()
        .find_map(|e| match e {
            SpawnVfxEvent::UnderwaterExplosion {
                pos,
                kind,
                surface_y,
                ..
            } => Some((*pos, *kind, *surface_y)),
            _ => None,
        })
        .expect("underwater explosion event");
    assert_eq!(underwater.1, ExplosionKind::Satchel);
    assert!(
        underwater.2.is_some_and(|sy| sy.abs() < 1.0),
        "surface_y must track the waterline z=0 (Bevy y=0), got {:?}",
        underwater.2
    );
    assert!(
        !routed
            .vfx
            .iter()
            .any(|e| matches!(e, SpawnVfxEvent::Explosion { .. })),
        "submerged detonation must route as UnderwaterExplosion, not dry air Explosion"
    );

    let plume = routed
        .vfx
        .iter()
        .find_map(|e| match e {
            SpawnVfxEvent::WaterBlastPlume { pos, intensity, .. } => Some((*pos, *intensity)),
            _ => None,
        })
        .expect("surface blast plume");
    assert!(
        plume.0.y.abs() < 1.0,
        "surface plume must spawn on waterline (Bevy y=0), not on seabed: {:?}",
        plume.0
    );
    assert!(plume.1 > 0.6);
    assert!(routed.splashes.len() >= 4);
    assert_eq!(routed.splashes[0].style, SplashStyle::Foam);
    assert!(
        routed.splashes[1..]
            .iter()
            .all(|s| s.style == SplashStyle::Ripples)
    );
    assert!(routed.splashes.iter().all(|s| s.pos.y.abs() < 1.0));

    // Completely flooded tunnel with a solid ceiling under water: still produces an
    // UnderwaterExplosion with `surface_y: None` and emits NO surface plume through the ceiling.
    let tunnel_clip = test_brush_clip(&[
        (
            glam::Vec3::new(-512.0, -512.0, -160.0),
            glam::Vec3::new(512.0, 512.0, 0.0),
            CONTENTS_WATER,
        ),
        (
            glam::Vec3::new(-512.0, -512.0, -32.0),
            glam::Vec3::new(512.0, 512.0, 64.0),
            CONTENTS_SOLID,
        ),
    ]);
    let mut c_tunnel = ctx();
    c_tunnel.clip = Some(&tunnel_clip);
    let mut tunnel_out = CGameOutput::default();
    tunnel_out.vfx.push(CGameVfxEvent {
        kind: VfxKind::Explosion,
        origin: glam::Vec3::new(0.0, 0.0, -96.0),
        direction_or_end: glam::Vec3::Z,
        scale: 1.0,
        color: [1.0, 0.65, 0.2, 1.0],
        duration_ms: 650,
    });
    let tunnel_routed = route_cgame_vfx(&tunnel_out, &c_tunnel, &mut 1);
    assert!(matches!(
        tunnel_routed.vfx.as_slice(),
        [SpawnVfxEvent::UnderwaterExplosion {
            surface_y: None,
            ..
        }]
    ));
    assert!(tunnel_routed.splashes.is_empty());
}

#[test]
fn first_person_tracers_clamp_point_blank_and_preserve_stationary_mg_origin() {
    let eye_et = glam::Vec3::new(0.0, 0.0, 48.0);
    let fp_muzzle_et = glam::Vec3::new(30.0, -5.0, 43.0);
    let fp_muzzle_bevy = et_to_bevy_pos(fp_muzzle_et);
    let anchors = MuzzleAnchors {
        first_person: Some((1, fp_muzzle_bevy, Vec3::X)),
        ..MuzzleAnchors::default()
    };

    // 1. Point-blank first-person shot (wall at x = 18 < muzzle x = 30) slides start back along
    //    the projection-invariant eye -> muzzle ray so it stays on the barrel pixel and aims
    //    forward.
    let close_impact_et = glam::Vec3::new(18.0, 0.0, 48.0);
    let mut out = CGameOutput::new();
    out.vfx.push(CGameVfxEvent {
        kind: VfxKind::BulletTracer,
        origin: eye_et + glam::Vec3::X * 14.0,
        direction_or_end: close_impact_et,
        scale: 1.0,
        color: [1.0, 0.9, 0.6, 0.9],
        duration_ms: 90,
    });
    let mut c = ctx();
    c.anchors = Some(&anchors);
    c.local = LocalShooter {
        client_num: 1,
        origin: eye_et - glam::Vec3::Z * 26.0,
        eye: eye_et,
        first_person: true,
        ..LocalShooter::default()
    };
    let routed = route_cgame_vfx(&out, &c, &mut 1);
    let (start, end, hand) = routed
        .vfx
        .iter()
        .find_map(|v| match *v {
            SpawnVfxEvent::Tracer {
                start,
                end,
                local_muzzle_hand,
                ..
            } => Some((start, end, local_muzzle_hand)),
            _ => None,
        })
        .expect("local first-person tracer");
    assert_eq!(hand, Some(false));
    assert!(
        start.x < end.x,
        "point-blank tracer must start ahead of impact: start={start}, end={end}"
    );
    let eye_bevy = et_to_bevy_pos(eye_et);
    assert!(
        ((start - eye_bevy).normalize() - (fp_muzzle_bevy - eye_bevy).normalize()).length() < 1e-4,
        "clamped start must remain on the exact eye -> tag_flash ray"
    );

    // 2. Stationary MG42 (`EF_MG42_ACTIVE`) has no viewmodel; keep cgame's world barrel tip
    //    instead of replacing it with the handheld rifle fallback offset.
    let mg_barrel_et = glam::Vec3::new(40.0, 0.0, 46.0);
    let far_impact_et = glam::Vec3::new(600.0, 0.0, 46.0);
    let mut mg_out = CGameOutput::new();
    mg_out.vfx.push(CGameVfxEvent {
        kind: VfxKind::BulletTracer,
        origin: mg_barrel_et,
        direction_or_end: far_impact_et,
        scale: 1.0,
        color: [1.0, 0.9, 0.6, 0.9],
        duration_ms: 90,
    });
    let mut c_mg = ctx();
    c_mg.local = LocalShooter {
        client_num: 1,
        origin: eye_et - glam::Vec3::Z * 26.0,
        eye: eye_et,
        first_person: true,
        e_flags: EF_MG42_ACTIVE,
        ..LocalShooter::default()
    };
    let mg_routed = route_cgame_vfx(&mg_out, &c_mg, &mut 1);
    let (mg_start, mg_hand) = mg_routed
        .vfx
        .iter()
        .find_map(|v| match *v {
            SpawnVfxEvent::Tracer {
                start,
                local_muzzle_hand,
                ..
            } => Some((start, local_muzzle_hand)),
            _ => None,
        })
        .expect("stationary mg42 tracer");
    assert_eq!(mg_hand, None);
    assert!((mg_start - et_to_bevy_pos(mg_barrel_et)).length() < 1e-4);
}
