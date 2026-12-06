use super::*;

#[test]
fn ev_effect_routes_target_effect_spawnflags_and_cs_targeteffect_debris() {
    let sounds = Vec::new();
    let names = BTreeMap::new();
    let effect = |num: i32, flags: i32, frame: i32, shader: &str| {
        let ent = EntityState {
            number: num,
            e_type: ET_EVENTS_LEGACY + EntityEvent::Effect.as_raw(),
            event_parm: flags,
            frame,
            density: 100,
            ..EntityState::default()
        };
        let ctx = EventContext {
            target_effect: shader,
            ..names_ctx(&sounds, &names)
        };
        let mut out = CGameOutput::new();
        EventDispatcher::new().dispatch_entity_events(&ent, Vec3::ONE, &ctx, &mut out);
        out
    };
    let kinds = |out: &CGameOutput| out.vfx.iter().map(|v| v.kind).collect::<Vec<_>>();
    let sound = |out: &CGameOutput, path: &str| {
        out.audio.iter().any(|a| {
            matches!(a, CGameAudioEvent::Spatial { sound_path, .. } if sound_path.as_ref() == path)
        })
    };

    // Fire: the dynamite explosion and nothing else, even with other flags set.
    let fire = effect(400, 1 | 8 | 16, 0, "");
    assert_eq!(kinds(&fire), vec![VfxKind::Explosion]);
    assert!(sound(&fire, "sound/weapons/dynamite/dynamite_expl.wav"));

    // Explode: forced black smoke, explosion, burn mark and the rocket explosion sound.
    let explode = effect(401, 2, 0, "");
    assert_eq!(
        kinds(&explode),
        vec![VfxKind::SmokePlume, VfxKind::Explosion]
    );
    assert!(explode.vfx.iter().all(|v| v.direction_or_end == Vec3::Z));
    assert!(
        explode
            .decals
            .iter()
            .any(|d| d.kind == DecalKind::BlastScorch)
    );
    assert!(sound(&explode, "sound/weapons/rocket/rocket_expl.wav"));

    // Rubble: `CS_TARGETEFFECT` picks the debris material over the `type` key...
    let glass = effect(402, 8, 5, "glass/window_c");
    assert_eq!(
        kinds(&glass),
        vec![VfxKind::MortarBlast, VfxKind::ImpactSparks]
    );
    assert!(
        glass
            .vfx
            .iter()
            .all(|v| v.color == DebrisMaterial::Glass.tint())
    );
    assert!(sound(&glass, "sound/world/glassbreak1.wav"));
    // ... and the `type` key (`frame`) applies without one.
    let stone = effect(403, 8, 5, "");
    assert!(
        stone
            .vfx
            .iter()
            .all(|v| v.color == DebrisMaterial::Stone.tint())
    );
    let unnamed = effect(404, 8, 2, "props/misc_a");
    assert!(
        unnamed
            .vfx
            .iter()
            .all(|v| v.color == DebrisMaterial::Metal.tint())
    );

    // Gore and debris trails; no flags, no effect.
    assert_eq!(kinds(&effect(405, 16, 0, "")), vec![VfxKind::Gibs]);
    assert_eq!(kinds(&effect(406, 64, 0, "")), vec![VfxKind::ImpactSparks]);
    assert!(effect(407, 0, 0, "wood").is_empty());

    assert_eq!(
        DebrisMaterial::from_shader_name(" Wood/Crate_A "),
        Some(DebrisMaterial::Wood)
    );
    assert_eq!(DebrisMaterial::from_shader_name(""), None);
    assert_eq!(DebrisMaterial::from_fx_type(6), DebrisMaterial::Fabric);
    assert_eq!(DebrisMaterial::from_fx_type(42), DebrisMaterial::Wood);
}

#[test]
fn ev_alert_speaker_emits_toggle_off_and_on_commands() {
    let sounds = Vec::new();
    let names = BTreeMap::new();
    let ctx = names_ctx(&sounds, &names);
    let mut dispatcher = EventDispatcher::new();

    for (num, action_code, expected) in [
        (300, 0, ScriptSpeakerAction::Toggle),
        (301, 1, ScriptSpeakerAction::Off),
        (302, 2, ScriptSpeakerAction::On),
        (303, 99, ScriptSpeakerAction::Toggle),
    ] {
        let ent = EntityState {
            number: num,
            e_type: ET_EVENTS_LEGACY + EntityEvent::AlertSpeaker.as_raw(),
            other_entity_num: 4,
            other_entity_num2: action_code,
            ..EntityState::default()
        };
        let mut out = CGameOutput::new();
        dispatcher.dispatch_entity_events(&ent, Vec3::ZERO, &ctx, &mut out);
        assert_eq!(
            out.audio,
            vec![CGameAudioEvent::AlertSpeaker {
                speaker_index: 4,
                action: expected,
            }]
        );
    }

    // Negative speaker indices are ignored cleanly.
    let bad = EntityState {
        number: 304,
        e_type: ET_EVENTS_LEGACY + EntityEvent::AlertSpeaker.as_raw(),
        other_entity_num: -1,
        other_entity_num2: 2,
        ..EntityState::default()
    };
    let mut out = CGameOutput::new();
    dispatcher.dispatch_entity_events(&bad, Vec3::ZERO, &ctx, &mut out);
    assert!(out.audio.is_empty());
}

#[test]
fn all_42_previously_dropped_entity_events_produce_effects() {
    let sounds = test_sound_table(&[(12, "sound/world/alarm_01.wav")]);
    let names = BTreeMap::new();
    let ctx = names_ctx(&sounds, &names);

    let all_42 = [
        EntityEvent::WeapOverheat,
        EntityEvent::ChangeWeapon,
        EntityEvent::ChangeWeapon2,
        EntityEvent::GunSparks,
        EntityEvent::FlamethrowerEffect,
        EntityEvent::Spinup,
        EntityEvent::FireWeaponAaGun,
        EntityEvent::Mg42Fixed,
        EntityEvent::MortarEfx,
        EntityEvent::PlayerHit,
        EntityEvent::PlayerRevive,
        EntityEvent::LoseHat,
        EntityEvent::Shake,
        EntityEvent::RumbleEfx,
        EntityEvent::MedicCall,
        EntityEvent::DisguiseSound,
        EntityEvent::BuildDecayedSound,
        EntityEvent::ShoveSound,
        EntityEvent::AlertSpeaker,
        EntityEvent::PopupMessage,
        EntityEvent::ArtyMessage,
        EntityEvent::AirstrikeMessage,
        EntityEvent::FlagIndicator,
        EntityEvent::MissileFalling,
        EntityEvent::FxSound,
        EntityEvent::Explode,
        EntityEvent::Rubble,
        EntityEvent::Debris,
        EntityEvent::Shard,
        EntityEvent::Junk,
        EntityEvent::Effect,
        EntityEvent::Emitter,
        EntityEvent::OilParticles,
        EntityEvent::OilSlick,
        EntityEvent::OilSlickRemove,
        EntityEvent::SnowFlurry,
        EntityEvent::Dust,
        EntityEvent::BodyDp,
        EntityEvent::Step4,
        EntityEvent::Step8,
        EntityEvent::Step12,
        EntityEvent::Step16,
    ];
    assert_eq!(all_42.len(), 42);

    let mut dispatcher = EventDispatcher::new();
    for (i, &ev) in all_42.iter().enumerate() {
        let ent = EntityState {
            number: 400 + i as i32,
            event: ev.as_raw(),
            event_parm: 2,
            weapon: WeaponId::Sten.as_i32(),
            other_entity_num: 1,
            other_entity_num2: 2,
            on_fire_start: 300,
            density: if ev == EntityEvent::MortarEfx { 3 } else { 0 },
            angles: Vec3::new(1.5, 0.5, 0.0),
            angles2: Vec3::new(0.0, 1.0, 0.0),
            team_num: 1,
            ..EntityState::default()
        };
        let mut out = CGameOutput::new();
        dispatcher.dispatch_entity_events(&ent, Vec3::new(10.0, 20.0, 30.0), &ctx, &mut out);
        let shakes: Vec<_> = dispatcher.drain_shakes().collect();
        // `EV_PLAYER_HIT` emits only a `CGameHitEvent` (no world blood/flesh audio/VFX).
        if ev == EntityEvent::PlayerHit {
            assert_eq!(
                out.hits,
                vec![CGameHitEvent {
                    attacker_client_num: ent.client_num,
                    kind: HitEventKind::Head,
                }]
            );
            assert!(out.audio.is_empty() && out.vfx.is_empty() && out.decals.is_empty());
            continue;
        }
        // Events that intentionally emit no `CGameOutput` (handled elsewhere or state-only):
        // - `EV_LOSE_HAT`: helmet fragment launched in `etgold-client::vfx::fragments`
        // - `EV_BODY_DP`: resets `playerEntity_t` only (`cg_event.c:2164`)
        // - `EV_OILSLICKREMOVE`: removes/fades an existing slick
        if matches!(
            ev,
            EntityEvent::LoseHat | EntityEvent::BodyDp | EntityEvent::OilSlickRemove
        ) {
            assert!(
                out.is_empty(),
                "EntityEvent::{ev:?} must not emit phantom CGameOutput: {out:?}"
            );
            continue;
        }
        if let Some(ViewHeightEvent::Step(_)) = ev.view_height_event() {
            // `EV_STEP_*` is silent; it only smooths the predicted client's view.
            assert!(
                out.is_empty(),
                "EntityEvent::{ev:?} must be silent: {out:?}"
            );
            continue;
        }
        assert!(
            !out.is_empty() || !shakes.is_empty(),
            "EntityEvent::{ev:?} produced no output or camera shake"
        );
    }
}

#[test]
fn byte_dirs_follow_q_math_and_explosions_scale_by_weapon() {
    // `ByteToDir` (`bytedirs[5]` = +Z, out of range = zero).
    assert_eq!(decode_byte_dir(5), Vec3::Z);
    assert!((decode_byte_dir(0) - Vec3::new(-0.525731, 0.0, 0.850651)).length() < 1e-6);
    assert_eq!(decode_byte_dir(162), Vec3::ZERO);
    assert_eq!(decode_byte_dir(-1), Vec3::ZERO);
    // Blast sizes for the client's explosion kinds.
    let scale = |event, weapon: WeaponId| explosion_vfx_scale(event, weapon.as_i32());
    assert_eq!(scale(EntityEvent::MissileMiss, WeaponId::SmokeMarker), 0.7);
    assert_eq!(scale(EntityEvent::MissileMiss, WeaponId::Gpg40), 0.85);
    assert_eq!(
        scale(EntityEvent::MissileMiss, WeaponId::GrenadeLauncher),
        1.0
    );
    assert_eq!(scale(EntityEvent::MissileMiss, WeaponId::Dynamite), 1.75);
    assert_eq!(scale(EntityEvent::MissileMiss, WeaponId::Mortar), 1.9);
    assert_eq!(scale(EntityEvent::MissileMiss, WeaponId::Artillery), 2.05);
    assert_eq!(scale(EntityEvent::MissileMissLarge, WeaponId::None), 2.25);
    assert_eq!(
        scale(EntityEvent::MissileMissLarge, WeaponId::SmokeMarker),
        2.25
    );
}

#[test]
fn grenade_bounce_and_impacts_use_weap_surface_tables() {
    // `BG_SurfaceForFootstep` -> `CG_GetSoundSurfaceIndex` against `.weap` tables.
    assert_eq!(bg_surface_for_footstep(1), SURF_METAL);
    assert_eq!(bg_surface_for_footstep(2), SURF_WOOD);
    assert_eq!(bg_surface_for_footstep(3), SURF_GRASS);
    assert_eq!(bg_surface_for_footstep(4), SURF_GRAVEL);
    assert_eq!(bg_surface_for_footstep(5), SURF_SPLASH);
    assert_eq!(bg_surface_for_footstep(6), SURF_ROOF);
    assert_eq!(bg_surface_for_footstep(7), SURF_SNOW);
    assert_eq!(bg_surface_for_footstep(8), SURF_CARPET);
    assert_eq!(bg_surface_for_footstep(9), SURF_NOSTEPS);
    assert_eq!(
        sound_surface_from_flags(bg_surface_for_footstep(4)),
        SoundSurface::Gravel
    );

    let mut assets = WeaponAssetTable::new();
    assets
        .load_weap_text(
            WeaponId::Landmine,
            r#"weaponDef {
                client {
                    missileBouncingSound {
                        default "sound/custom/mine_default.wav"
                        gravel  "sound/custom/mine_gravel.wav"
                    }
                    impactSoundRange  650
                    impactSoundVolume 96
                    impactSound {
                        default "sound/custom/mine_boom.wav"
                        far     "sound/custom/mine_far.wav"
                    }
                }
            }"#,
        )
        .unwrap();
    assets
        .load_weap_text(
            WeaponId::Mp40,
            r#"weaponDef {
                client {
                    impactSoundVolume 100
                    impactSound {
                        default "sound/custom/mp40_stone.wav"
                        flesh   "sound/custom/mp40_flesh.wav"
                    }
                }
            }"#,
        )
        .unwrap();

    let ctx = EventContext {
        weapon_assets: &assets,
        ..EventContext::default()
    };
    let mut dispatcher = EventDispatcher::new();

    // Landmine bouncing on `FOOTSTEP_GRAVEL` (4) uses `.weap` gravel override instead of
    // ignoring surface flags.
    let mut mine_bounce = temp_event(200, EntityEvent::GrenadeBounce, 4);
    mine_bounce.weapon = WeaponId::Landmine.as_i32();
    let out = fire(&mut dispatcher, &ctx, &mine_bounce);
    assert_eq!(sounds_of(&out), ["sound/custom/mine_gravel.wav"]);

    // Landmine bouncing on `FOOTSTEP_WOOD` (2) falls back to its `.weap` `default`.
    let mut mine_wood = temp_event(201, EntityEvent::GrenadeBounce, 2);
    mine_wood.weapon = WeaponId::Landmine.as_i32();
    let out = fire(&mut dispatcher, &ctx, &mine_wood);
    assert_eq!(sounds_of(&out), ["sound/custom/mine_default.wav"]);

    // Distant landmine explosion honors `.weap` `impactSound`, `far`, `impactSoundRange`, and
    // `impactSoundVolume`.
    let mut blast = temp_event(202, EntityEvent::MissileMiss, 0);
    blast.weapon = WeaponId::Landmine.as_i32();
    blast.origin = Vec3::new(3000.0, 0.0, 0.0);
    let out = fire(&mut dispatcher, &ctx, &blast);
    assert_eq!(
        sounds_of(&out),
        ["sound/custom/mine_boom.wav", "sound/custom/mine_far.wav"]
    );
    if let CGameAudioEvent::Spatial { volume, .. } = &out.audio[0] {
        assert!((volume - 96.0 / 127.0).abs() < 1e-4, "{volume}");
    } else {
        panic!("expected spatial close explosion sound");
    }
    if let CGameAudioEvent::Spatial { origin, .. } = &out.audio[1] {
        assert!((origin.x - 650.0).abs() < 1e-3, "{origin:?}");
    } else {
        panic!("expected spatial far explosion sound");
    }

    // Bullet flesh hit consults `.weap` `impactSound` `flesh` and `impactSoundVolume`.
    let mut bullet = temp_event(203, EntityEvent::Bullet, 0);
    bullet.weapon = WeaponId::Mp40.as_i32();
    bullet.other_entity_num = 3;
    bullet.other_entity_num2 = 5;
    let out = fire(&mut dispatcher, &ctx, &bullet);
    assert_eq!(sounds_of(&out), ["sound/custom/mp40_flesh.wav"]);
    if let CGameAudioEvent::Spatial { volume, .. } = &out.audio[0] {
        assert!((volume - 100.0 / 127.0).abs() < 1e-4, "{volume}");
    } else {
        panic!("expected spatial bullet impact sound");
    }
}

#[test]
fn mortar_impact_and_miss_emit_no_phantom_blast_or_light() {
    // `EV_MORTAR_IMPACT` / `EV_MORTAR_MISS` only mark the HUD; no VFX, decal, or light.
    let ctx = EventContext::default();
    let mut dispatcher = EventDispatcher::new();
    for (slot, ev) in [
        (210, EntityEvent::MortarImpact),
        (211, EntityEvent::MortarMiss),
    ] {
        let mut ent = temp_event(slot, ev, 5);
        ent.weapon = WeaponId::MortarSet.as_i32();
        let out = fire(&mut dispatcher, &ctx, &ent);
        assert!(out.vfx.is_empty(), "{ev:?} emitted vfx: {:?}", out.vfx);
        assert!(
            out.decals.is_empty(),
            "{ev:?} emitted decals: {:?}",
            out.decals
        );
        assert!(
            out.lights.is_empty(),
            "{ev:?} emitted lights: {:?}",
            out.lights
        );
        assert!(
            out.audio.is_empty(),
            "{ev:?} emitted audio: {:?}",
            out.audio
        );
    }
}

#[test]
fn flamethrower_effect_uses_apos_tr_base_euler_angles() {
    // `EV_FLAMETHROWER_EFFECT` aims along `ent.apos.tr_base` Euler orientation
    // (`cg_event.c:2692`), ignoring `ent.angles2`.
    let ctx = EventContext::default();
    let mut dispatcher = EventDispatcher::new();
    let mut ent = temp_event(245, EntityEvent::FlamethrowerEffect, 0);
    ent.angles2 = Vec3::NEG_X; // decoy that must be ignored
    ent.apos.tr_base = Vec3::new(0.0, 90.0, 0.0); // yaw 90 deg -> +Y
    let out = fire(&mut dispatcher, &ctx, &ent);
    let stream = out
        .vfx
        .iter()
        .find(|v| v.kind == VfxKind::FlameStream)
        .expect("flamethrower effect stream");
    assert!(
        (stream.direction_or_end - Vec3::Y).length() < 1e-4,
        "expected +Y from apos.tr_base yaw 90, got {:?}",
        stream.direction_or_end
    );
}

#[test]
fn explode_non_explosive_missiles_and_lightweight_events_match_etlegacy() {
    let sounds = test_sound_table(&[(7, "sound/custom/crate_break.wav")]);
    let names = BTreeMap::new();
    let ctx = names_ctx(&sounds, &names);
    let mut dispatcher = EventDispatcher::new();

    // `EV_EXPLODE` (`func_explosive` -> `CG_Explode` / `CG_Explodef`): material debris +
    // `CG_GetSoundFx`, never a fireball explosion, scorch crater, or dynamic light.
    let mut glass_break = temp_event(290, EntityEvent::Explode, 5);
    glass_break.frame = 1; // FXTYPE_GLASS
    glass_break.density = 100;
    let out = fire(&mut dispatcher, &ctx, &glass_break);
    assert!(
        !out.vfx.iter().any(|v| v.kind == VfxKind::Explosion),
        "EV_EXPLODE must emit material debris, not a fireball"
    );
    assert!(out.decals.is_empty());
    assert!(out.lights.is_empty());
    assert_eq!(out.vfx.len(), 1);
    assert_eq!(out.vfx[0].kind, VfxKind::MortarBlast);
    assert_eq!(out.vfx[0].color, DebrisMaterial::Glass.tint());
    assert!(sounds_of(&out)[0].starts_with("sound/world/glassbreak"));

    // `dl_intensity == -1` suppresses sound; `dl_intensity > 0` plays `CS_SOUNDS`.
    let mut silent_break = temp_event(291, EntityEvent::Explode, 5);
    silent_break.dl_intensity = -1;
    assert!(fire(&mut dispatcher, &ctx, &silent_break).audio.is_empty());

    let mut custom_break = temp_event(292, EntityEvent::Explode, 5);
    custom_break.dl_intensity = 7;
    assert_eq!(
        sounds_of(&fire(&mut dispatcher, &ctx, &custom_break)),
        ["sound/custom/crate_break.wav"]
    );

    // Non-explosive weapons on `EV_MISSILE_MISS` never detonate.
    for (slot, weapon) in [
        (293, WeaponId::None),
        (294, WeaponId::Pliers),
        (295, WeaponId::Medpack),
        (296, WeaponId::SmokeGrenade),
        (297, WeaponId::Flamethrower),
    ] {
        let mut ev = temp_event(slot, EntityEvent::MissileMiss, 5);
        ev.weapon = weapon.as_i32();
        assert!(
            fire(&mut dispatcher, &ctx, &ev).is_empty(),
            "non-explosive {weapon:?} on EV_MISSILE_MISS must not explode"
        );
    }

    // `EV_MG42_FIXED` plays `mg_constructed.wav` with zero phantom sparks.
    let mg_fixed = fire(
        &mut dispatcher,
        &ctx,
        &temp_event(298, EntityEvent::Mg42Fixed, 0),
    );
    assert_eq!(sounds_of(&mg_fixed), ["sound/world/mg_constructed.wav"]);
    assert!(mg_fixed.vfx.is_empty());

    // `EV_MORTAREFX` gates smoke (`density & 1`) and flash/dlight (`density & 2`), no sound.
    let mut mortar_none = temp_event(299, EntityEvent::MortarEfx, 0);
    mortar_none.density = 0;
    assert!(fire(&mut dispatcher, &ctx, &mortar_none).is_empty());

    let mut mortar_smoke = temp_event(300, EntityEvent::MortarEfx, 0);
    mortar_smoke.density = 1;
    let ms = fire(&mut dispatcher, &ctx, &mortar_smoke);
    assert!(ms.audio.is_empty() && ms.lights.is_empty());
    assert_eq!(ms.vfx.len(), 1);
    assert_eq!(ms.vfx[0].kind, VfxKind::SmokePlume);

    let mut mortar_flash = temp_event(301, EntityEvent::MortarEfx, 0);
    mortar_flash.density = 2;
    let mf = fire(&mut dispatcher, &ctx, &mortar_flash);
    assert!(mf.audio.is_empty());
    assert_eq!(mf.lights.len(), 1);
    assert_eq!(mf.vfx.len(), 1);
    assert_eq!(mf.vfx[0].kind, VfxKind::MuzzleFlash);

    // `EV_SPINUP` falls back to weapon-specific stock sounds when no `.weap` is loaded.
    let mut mortar_spin = temp_event(306, EntityEvent::Spinup, 0);
    mortar_spin.weapon = WeaponId::MortarSet.as_i32();
    assert_eq!(
        sounds_of(&fire(&mut dispatcher, &ctx, &mortar_spin)),
        ["sound/weapons/mortar/mortar_fire.wav"]
    );
    let mut satchel_spin = temp_event(307, EntityEvent::Spinup, 0);
    satchel_spin.weapon = WeaponId::SatchelDet.as_i32();
    assert_eq!(
        sounds_of(&fire(&mut dispatcher, &ctx, &satchel_spin)),
        ["sound/weapons/satchel/remote_fire.wav"]
    );

    // `EV_LOSE_HAT`, `EV_BODY_DP`, `EV_OILSLICKREMOVE`, and `EV_PAIN` emit no phantom VFX.
    for (slot, ev) in [
        (302, EntityEvent::LoseHat),
        (303, EntityEvent::BodyDp),
        (304, EntityEvent::OilSlickRemove),
        (305, EntityEvent::Pain),
    ] {
        assert!(
            fire(&mut dispatcher, &ctx, &temp_event(slot, ev, 5)).is_empty(),
            "{ev:?} must emit no phantom CGameOutput"
        );
    }
}

#[test]
fn health_and_ammo_pickups_emit_pickup_vfx_even_when_quiet() {
    let ctx = EventContext {
        game_profile: GameProfile::Legacy,
        ..EventContext::default()
    };
    let mut dispatcher = EventDispatcher::new();
    let kinds = |out: &CGameOutput| out.vfx.iter().map(|v| v.kind).collect::<Vec<_>>();
    // Legacy index 2 = `item_health`; quiet pickups still burst.
    for (slot, ev) in [
        (240, EntityEvent::ItemPickup),
        (241, EntityEvent::ItemPickupQuiet),
    ] {
        let out = fire(&mut dispatcher, &ctx, &temp_event(slot, ev, 2));
        assert_eq!(kinds(&out), [VfxKind::HealthPickup], "{ev:?}");
    }
    // Field Ops ammo pack (`weapon_magicammo`).
    let ammo = (1..256)
        .find(|&i| {
            crate::items::item_by_index_for(i, true)
                .is_some_and(|it| it.classname == "weapon_magicammo")
        })
        .expect("weapon_magicammo in the legacy item table");
    let out = fire(
        &mut dispatcher,
        &ctx,
        &temp_event(242, EntityEvent::ItemPickup, ammo),
    );
    assert_eq!(kinds(&out), [VfxKind::AmmoPickup]);
    // Legacy index 20 = `weapon_mp40`: a plain weapon pickup draws nothing.
    let out = fire(
        &mut dispatcher,
        &ctx,
        &temp_event(243, EntityEvent::ItemPickup, 20),
    );
    assert!(kinds(&out).is_empty());
}
