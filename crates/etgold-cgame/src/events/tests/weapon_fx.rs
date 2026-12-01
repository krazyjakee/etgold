use super::*;

#[test]
fn bullet_pain_and_gib_emit_blood_impact_metal_bullet_hole_and_blood_splatter() {
    let sounds = Vec::new();
    let names = BTreeMap::new();
    let ctx = names_ctx(&sounds, &names);
    let mut dispatcher = EventDispatcher::new();

    // 1. A miss by the local client (shooter `otherEntityNum` 0, victim the world) ->
    //    a tracer from the muzzle to the impact (`es->pos.trBase`), sparks and a hole
    //    facing back along the shot (the client resolves metal / wood from the BSP).
    let impact = Vec3::new(100.0, 0.0, 32.0);
    let metal_bullet = EntityState {
        number: 600,
        event: EntityEvent::Bullet.as_raw(),
        other_entity_num: 0,
        other_entity_num2: 1022,
        ..EntityState::default()
    };
    let mut out_metal = CGameOutput::new();
    dispatcher.dispatch_entity_events(&metal_bullet, impact, &ctx, &mut out_metal);
    let tracer = out_metal
        .vfx
        .iter()
        .find(|v| v.kind == VfxKind::BulletTracer)
        .expect("tracer");
    assert_eq!(
        tracer.origin,
        Vec3::new(14.0, 0.0, 0.0),
        "muzzle: eye + 14 forward"
    );
    assert_eq!(tracer.direction_or_end, impact);
    let hole = out_metal
        .decals
        .iter()
        .find(|d| d.kind == DecalKind::BulletHole)
        .expect("hole");
    assert_eq!(hole.origin, impact);
    assert!(hole.normal.x < -0.9, "{:?}", hole.normal);
    assert!(
        out_metal
            .vfx
            .iter()
            .any(|v| v.kind == VfxKind::ImpactSparks)
    );
    assert!(!out_metal.vfx.iter().any(|v| v.kind == VfxKind::BloodImpact));

    // 2. Bullet hitting a client (`otherEntityNum2 < MAX_CLIENTS`) -> BloodImpact +
    //    BloodSplatter, never ImpactSparks.
    let flesh_bullet = EntityState {
        number: 601,
        event: EntityEvent::Bullet.as_raw(),
        other_entity_num: 0,
        other_entity_num2: 5,
        ..EntityState::default()
    };
    let mut out_flesh = CGameOutput::new();
    dispatcher.dispatch_entity_events(&flesh_bullet, Vec3::ZERO, &ctx, &mut out_flesh);
    assert!(out_flesh.vfx.iter().any(|v| v.kind == VfxKind::BloodImpact));
    assert!(
        out_flesh
            .decals
            .iter()
            .any(|d| d.kind == DecalKind::BloodSplatter)
    );
    assert!(
        !out_flesh
            .vfx
            .iter()
            .any(|v| v.kind == VfxKind::ImpactSparks)
    );

    // 3. Pain -> silent with no phantom blood/decals (`CG_PainEvent` only twitches).
    let pain = EntityState {
        number: 602,
        event: EntityEvent::Pain.as_raw(),
        event_parm: 20,
        ..EntityState::default()
    };
    let mut out_pain = CGameOutput::new();
    dispatcher.dispatch_entity_events(&pain, Vec3::new(4.0, 5.0, 6.0), &ctx, &mut out_pain);
    assert!(out_pain.is_empty());

    // 4. GibPlayer -> CGameGibEvent + gib sound, carrying body entity & ByteToDir(eventParm).
    let gib = EntityState {
        number: 603,
        event: EntityEvent::GibPlayer.as_raw(),
        event_parm: 2,
        ..EntityState::default()
    };
    let mut out_gib = CGameOutput::new();
    dispatcher.dispatch_entity_events(&gib, Vec3::new(8.0, 9.0, 10.0), &ctx, &mut out_gib);
    assert_eq!(out_gib.gibs.len(), 1);
    assert_eq!(out_gib.gibs[0].body_entity_num, 603);
    assert_eq!(out_gib.gibs[0].origin, Vec3::new(8.0, 9.0, 10.0));
    assert_eq!(out_gib.gibs[0].dir, decode_byte_dir(2));
    assert!(!out_gib.gibs[0].heavy_direct_gib);
    assert_ne!(decode_byte_dir(2), Vec3::Z);
    assert!(out_gib.vfx.is_empty());
    assert!(out_gib.decals.is_empty());

    // ET:Legacy temp-entity EV_GIB_PLAYER targets `other_entity_num` and `weapon != 0` sets
    // `heavy_direct_gib`.
    let temp_gib = EntityState {
        number: 604,
        e_type: ET_EVENTS_LEGACY + EntityEvent::GibPlayer.as_raw(),
        other_entity_num: 17,
        event_parm: 5,
        weapon: 1,
        ..EntityState::default()
    };
    let mut out_temp_gib = CGameOutput::new();
    dispatcher.dispatch_entity_events(&temp_gib, Vec3::new(1.0, 2.0, 3.0), &ctx, &mut out_temp_gib);
    assert_eq!(out_temp_gib.gibs.len(), 1);
    assert_eq!(out_temp_gib.gibs[0].body_entity_num, 17);
    assert_eq!(out_temp_gib.gibs[0].dir, decode_byte_dir(5));
    assert!(out_temp_gib.gibs[0].heavy_direct_gib);
}

#[test]
fn bullets_play_surface_impact_sounds() {
    // `CG_Bullet` impact clips at `es->pos.trBase` (stone for flesh / default).
    let ctx = EventContext::default();
    let mut dispatcher = EventDispatcher::new();
    let mut bullet = temp_event(150, EntityEvent::Bullet, 0);
    bullet.other_entity_num = 3;
    bullet.other_entity_num2 = 5; // a client: flesh
    let origin = Vec3::new(10.0, 20.0, 30.0);
    let mut out = CGameOutput::new();
    dispatcher.dispatch_entity_events(&bullet, origin, &ctx, &mut out);
    assert!(matches!(
        &out.audio[..],
        [CGameAudioEvent::Spatial { sound_path, origin: o, entity_num: None, .. }]
            if sound_path.starts_with("sound/weapons/impact/stone") && *o == origin
    ));
    assert_eq!(
        stock_bullet_impact_sound(sound_surface_from_flags(SURF_ROOF), 0),
        "sound/weapons/impact/metal1.wav"
    );
    assert_eq!(
        stock_bullet_impact_sound(sound_surface_from_flags(SURF_WOOD), 4),
        "sound/weapons/impact/wood5.wav"
    );
}

#[test]
fn bullet_modelindex_and_playerstate_player_hit_emit_hit_events() {
    let ctx = EventContext::default();
    let mut dispatcher = EventDispatcher::new();

    // Bullet hits carry `hitEvent_t` in `EV_BULLET`'s `modelindex` with shooter in
    // `otherEntityNum` (`g_weapon.c:3688-3692`, `cg_event.c:2548-2550`).
    let mut bullet = temp_event(151, EntityEvent::Bullet, 0);
    bullet.other_entity_num = 4;
    bullet.other_entity_num2 = 7;
    bullet.modelindex = 2; // HIT_HEADSHOT
    let mut out = CGameOutput::new();
    dispatcher.dispatch_entity_events(&bullet, Vec3::ZERO, &ctx, &mut out);
    assert_eq!(
        out.hits,
        vec![CGameHitEvent {
            attacker_client_num: 4,
            kind: HitEventKind::Head,
        }]
    );

    // Non-bullet hits (`G_AddEvent(attacker, EV_PLAYER_HIT, hitType)`) arrive on
    // `ps.events[]` and are emitted by `dispatch_player_events`.
    let mut ps = PlayerState {
        client_num: 4,
        event_sequence: 1,
        ..PlayerState::default()
    };
    let mut prime_out = CGameOutput::new();
    dispatcher.dispatch_player_events(&ps, &ctx, &mut prime_out);
    assert!(prime_out.hits.is_empty());

    ps.events[1] = EntityEvent::PlayerHit.as_raw();
    ps.event_parms[1] = 3; // HIT_BODYSHOT
    ps.event_sequence = 2;
    let mut ps_out = CGameOutput::new();
    dispatcher.dispatch_player_events(&ps, &ctx, &mut ps_out);
    assert_eq!(
        ps_out.hits,
        vec![CGameHitEvent {
            attacker_client_num: 4,
            kind: HitEventKind::Body,
        }]
    );
}

#[test]
fn fire_weapon_while_ef_zooming_suppresses_muzzle_flash_brass_and_light() {
    // Artillery calls through binoculars (`EF_ZOOMING`) emit no gun audio, VFX, or light.
    let ctx = EventContext::default();
    let mut dispatcher = EventDispatcher::new();
    for (slot, ev) in [
        (240, EntityEvent::FireWeapon),
        (241, EntityEvent::FireWeaponB),
        (242, EntityEvent::FireWeaponLastShot),
    ] {
        let mut ent = temp_event(slot, ev, 0);
        ent.weapon = WeaponId::Mp40.as_i32();
        ent.e_flags = EF_ZOOMING;
        let out = fire(&mut dispatcher, &ctx, &ent);
        assert!(out.audio.is_empty(), "{ev:?} emitted audio while zooming");
        assert!(out.vfx.is_empty(), "{ev:?} emitted vfx while zooming");
        assert!(out.lights.is_empty(), "{ev:?} emitted light while zooming");
        assert!(out.shots.is_empty(), "{ev:?} emitted shot while zooming");
    }
}

#[test]
fn mounted_mg42_tank_and_aagun_muzzle_points_and_browning_audio() {
    // Tracers originate at the barrel tip / AA barrel / tank flash, and Browning tanks
    // (`density & 8`) play Browning fire, echo, and overheat audio regardless of handheld gun.
    let interp_ent =
        |number: i32, e_type: i32, e_flags: i32, origin: Vec3, angles: Vec3, state: EntityState| {
            InterpolatedEntity {
                number,
                e_type,
                e_flags,
                origin,
                angles,
                velocity: Vec3::ZERO,
                inline_model_index: None,
                model_index: 0,
                weapon: state.weapon,
                client_num: state.client_num,
                team_num: state.team_num,
                teleported: false,
                state,
            }
        };
    let barrel = interp_ent(
        80,
        ET_MG42_BARREL,
        0,
        Vec3::new(100.0, 0.0, 48.0),
        Vec3::new(0.0, 90.0, 0.0),
        EntityState {
            number: 80,
            e_type: ET_MG42_BARREL,
            other_entity_num: 2,
            ..EntityState::default()
        },
    );
    let aagun = interp_ent(
        81,
        ET_AAGUN,
        0,
        Vec3::new(300.0, 0.0, 20.0),
        Vec3::ZERO,
        EntityState {
            number: 81,
            e_type: ET_AAGUN,
            other_entity_num: 3,
            // Previous barrel was `(1 + 3) % 4 = 0` (+64 fwd, +20 right, +40 up).
            modelindex2: 1,
            ..EntityState::default()
        },
    );
    let browning_tank = interp_ent(
        90,
        4,
        0,
        Vec3::new(1000.0, 0.0, 0.0),
        Vec3::ZERO,
        EntityState {
            number: 90,
            e_type: 4,
            density: 8,
            effect3_time: 91,
            ..EntityState::default()
        },
    );
    let browning_turret = interp_ent(
        91,
        4,
        0,
        Vec3::new(1000.0, 0.0, 64.0),
        Vec3::ZERO,
        EntityState {
            number: 91,
            e_type: 4,
            ..EntityState::default()
        },
    );
    let gunner = interp_ent(
        2,
        ET_PLAYER,
        EF_MG42_ACTIVE,
        Vec3::new(60.0, 0.0, 24.0),
        Vec3::new(0.0, 90.0, 0.0),
        EntityState {
            number: 2,
            e_type: ET_PLAYER,
            e_flags: EF_MG42_ACTIVE,
            ..EntityState::default()
        },
    );
    let aa_gunner = interp_ent(
        3,
        ET_PLAYER,
        EF_AAGUN_ACTIVE,
        Vec3::new(280.0, 0.0, 20.0),
        Vec3::ZERO,
        EntityState {
            number: 3,
            e_type: ET_PLAYER,
            e_flags: EF_AAGUN_ACTIVE,
            ..EntityState::default()
        },
    );
    let tank_gunner = interp_ent(
        4,
        ET_PLAYER,
        EF_MOUNTEDTANK,
        Vec3::new(1000.0, 0.0, 80.0),
        Vec3::ZERO,
        EntityState {
            number: 4,
            e_type: ET_PLAYER,
            e_flags: EF_MOUNTEDTANK,
            ..EntityState::default()
        },
    );
    let entities = [
        barrel,
        aagun,
        browning_tank,
        browning_turret,
        gunner,
        aa_gunner,
        tank_gunner,
    ];
    let mut tag_parents = BTreeMap::new();
    tag_parents.insert(4, 91); // player 4 attached to turret 91 -> hull 90 (`density & 8`)

    let ctx = EventContext {
        local_client_num: 1,
        view_origin: Vec3::ZERO,
        entities: &entities,
        tag_parents: &tag_parents,
        ..EventContext::default()
    };

    // Stationary MG42 barrel tip: `(100, 0, 48) + 40 * (0, 1, 0) = (100, 40, 48)`.
    let mg_tip = muzzle_point(&ctx, 2).expect("mg42 muzzle");
    assert!((mg_tip - Vec3::new(100.0, 40.0, 48.0)).length() < 1e-3);

    // AA gun barrel 0 offset: `(300, 0, 20) + (64, -20, 40)` (right is `-Y` at yaw 0).
    let aa_tip = muzzle_point(&ctx, 3).expect("aa muzzle");
    assert!((aa_tip - Vec3::new(364.0, -20.0, 60.0)).length() < 1e-3);

    // Tank gunner muzzle is offset to tank MG flash origin, not eye `(1000, 0, 120) + 14*X`.
    let tank_tip = muzzle_point(&ctx, 4).expect("tank muzzle");
    assert!((tank_tip - Vec3::new(1048.0, -8.0, 120.0)).length() < 1e-3);

    // Allied Browning tank fire + echo + overheat while holding handheld MP40.
    let mut dispatcher = EventDispatcher::new();
    let mut tank_fire = EntityState {
        number: 4,
        weapon: WeaponId::Mp40.as_i32(),
        e_flags: EF_MOUNTEDTANK,
        event: EntityEvent::MountedMg42Fire.as_raw() | 0x100,
        ..EntityState::default()
    };
    let mut out = CGameOutput::new();
    dispatcher.dispatch_entity_events(&tank_fire, Vec3::new(1000.0, 0.0, 80.0), &ctx, &mut out);
    assert_eq!(
        sounds_of(&out),
        [
            "sound/weapons/browning/browning_fire.wav",
            "sound/weapons/browning/browning_far.wav",
        ]
    );
    assert_eq!(out.shots[0].weapon, WeaponId::MobileBrowning);
    assert_eq!(out.shots[0].hand, ShotHand::Mounted);

    tank_fire.event = EntityEvent::WeapOverheat.as_raw() | 0x200;
    let mut heat_out = CGameOutput::new();
    dispatcher.dispatch_entity_events(
        &tank_fire,
        Vec3::new(1000.0, 0.0, 80.0),
        &ctx,
        &mut heat_out,
    );
    assert_eq!(
        sounds_of(&heat_out),
        ["sound/weapons/browning/browning_heat.wav"]
    );

    // Stationary MG42 overheat while holding MP40 plays `mg42_heat.wav`, not handheld audio.
    let mg_heat_ent = EntityState {
        number: 2,
        weapon: WeaponId::Mp40.as_i32(),
        e_flags: EF_MG42_ACTIVE,
        event: EntityEvent::WeapOverheat.as_raw() | 0x100,
        ..EntityState::default()
    };
    let mut mg_heat = CGameOutput::new();
    dispatcher.dispatch_entity_events(
        &mg_heat_ent,
        Vec3::new(100.0, 0.0, 48.0),
        &ctx,
        &mut mg_heat,
    );
    assert_eq!(sounds_of(&mg_heat), ["sound/weapons/mg42/mg42_heat.wav"]);
}

#[test]
fn knife_ground_and_player_stabs_emit_subtle_melee_impact_not_explosion() {
    let ctx = EventContext::default();
    let mut dispatcher = EventDispatcher::new();

    for (slot, weapon) in [(260, WeaponId::Knife), (261, WeaponId::KnifeKabar)] {
        // Stabbing ground/wall sends `EV_MISSILE_MISS` with `WP_KNIFE` / `WP_KNIFE_KABAR`.
        let mut ground_stab = temp_event(slot, EntityEvent::MissileMiss, 5); // +Z normal
        ground_stab.weapon = weapon.as_i32();
        ground_stab.origin = Vec3::new(16.0, 0.0, 0.0);
        let out = fire(&mut dispatcher, &ctx, &ground_stab);

        assert!(
            !out.vfx.iter().any(|v| v.kind == VfxKind::Explosion),
            "{weapon:?} ground stab must never emit an explosion"
        );
        assert!(
            out.lights.is_empty(),
            "{weapon:?} ground stab must emit no dynamic light"
        );
        assert!(
            !out.decals.iter().any(|d| d.kind == DecalKind::BlastScorch),
            "{weapon:?} ground stab must emit no blast scorch mark"
        );
        assert_eq!(out.vfx.len(), 1);
        assert_eq!(out.vfx[0].kind, VfxKind::ImpactSparks);
        assert!(
            out.vfx[0].scale <= 0.35,
            "{weapon:?} melee impact must stay subtle (got scale {})",
            out.vfx[0].scale
        );
        assert_eq!(out.decals.len(), 1);
        assert_eq!(out.decals[0].kind, DecalKind::BulletHole);
        assert!(
            out.decals[0].radius <= 2.0,
            "{weapon:?} knife mark radius must stay 1..2 units (got {})",
            out.decals[0].radius
        );
        assert_eq!(sounds_of(&out), ["sound/weapons/knife/knife_hitwall1.wav"]);

        // Beyond `impactMarkMaxRange` (384 units), skip the tiny wall mark.
        let mut far_stab = temp_event(slot + 10, EntityEvent::MissileMiss, 5);
        far_stab.weapon = weapon.as_i32();
        far_stab.origin = Vec3::new(500.0, 0.0, 0.0);
        let far_out = fire(&mut dispatcher, &ctx, &far_stab);
        assert!(
            far_out.decals.is_empty(),
            "{weapon:?} far stab (>384 u) must skip bullet hole mark"
        );

        // Stabbing a player sends `EV_MISSILE_HIT`: blood + flesh sound, never explosion.
        let mut player_stab = temp_event(slot + 20, EntityEvent::MissileHit, 5);
        player_stab.weapon = weapon.as_i32();
        let flesh_out = fire(&mut dispatcher, &ctx, &player_stab);
        assert!(
            !flesh_out.vfx.iter().any(|v| v.kind == VfxKind::Explosion),
            "{weapon:?} player stab must never emit an explosion"
        );
        assert!(flesh_out.lights.is_empty());
        assert!(flesh_out.vfx.iter().any(|v| v.kind == VfxKind::BloodImpact));
        assert!(
            flesh_out
                .decals
                .iter()
                .all(|d| d.kind == DecalKind::BloodSplatter)
        );
        assert!(
            sounds_of(&flesh_out)[0].starts_with("sound/weapons/knife/knife_hit"),
            "expected knife flesh hit clip, got {:?}",
            sounds_of(&flesh_out)
        );
    }
}
