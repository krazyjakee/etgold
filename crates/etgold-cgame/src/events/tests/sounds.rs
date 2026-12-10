use super::*;

#[test]
fn ev_fire_weapon_39_routes_to_weapon_fire_sound() {
    assert_eq!(EntityEvent::from_raw(39), EntityEvent::FireWeapon);
    // Toggle bits must not affect decoding.
    assert_eq!(EntityEvent::from_raw(39 | 0x200), EntityEvent::FireWeapon);

    let sounds = Vec::new();
    let players = BTreeMap::new();
    let ctx = names_ctx(&sounds, &players);
    let mut dispatcher = EventDispatcher::new();
    let ent = EntityState {
        number: 7,
        weapon: WeaponId::Thompson.as_i32(),
        event: 39 | 0x100,
        ..EntityState::default()
    };
    let mut out = CGameOutput::new();
    dispatcher.dispatch_entity_events(&ent, Vec3::ZERO, &ctx, &mut out);

    let expected = WeaponId::Thompson.def().fire_sound_path;
    assert!(!expected.is_empty());
    assert!(out.audio.iter().any(|a| matches!(
        a,
        CGameAudioEvent::Spatial { sound_path, entity_num: Some(7), .. }
            if sound_path.as_ref() == expected
    )));
    assert!(out.vfx.iter().any(|v| v.kind == VfxKind::MuzzleFlash));
}

#[test]
fn overheat_medic_call_fx_sound_and_rumble_choose_expected_assets_and_shakes() {
    let sounds = test_sound_table(&[(15, "sound/world/transformer.wav")]);
    let names = BTreeMap::new();
    let ctx = names_ctx(&sounds, &names);
    let mut dispatcher = EventDispatcher::new();

    // Sten overheat -> sten_heat.wav + smoke puff.
    let sten = EntityState {
        number: 500,
        weapon: WeaponId::Sten.as_i32(),
        event: EntityEvent::WeapOverheat.as_raw(),
        ..EntityState::default()
    };
    let mut out = CGameOutput::new();
    dispatcher.dispatch_entity_events(&sten, Vec3::ZERO, &ctx, &mut out);
    assert!(out.audio.iter().any(|a| matches!(
        a,
        CGameAudioEvent::ChannelSound { sound_path, channel: CHAN_AUTO, .. }
            if sound_path.as_ref() == "sound/weapons/sten/sten_heat.wav"
    )));
    assert!(out.vfx.iter().any(|v| v.kind == VfxKind::SmokePlume));

    // Medic call chooses team-specific voice line (`CHAN_AUTO`, speech bus client-side).
    let axis_medic = EntityState {
        number: 501,
        team_num: 1,
        event: EntityEvent::MedicCall.as_raw(),
        ..EntityState::default()
    };
    let allies_medic = EntityState {
        number: 502,
        team_num: 2,
        event: EntityEvent::MedicCall.as_raw(),
        ..EntityState::default()
    };
    let mut out_axis = CGameOutput::new();
    let mut out_allies = CGameOutput::new();
    dispatcher.dispatch_entity_events(&axis_medic, Vec3::ZERO, &ctx, &mut out_axis);
    dispatcher.dispatch_entity_events(&allies_medic, Vec3::ZERO, &ctx, &mut out_allies);
    assert!(out_axis.audio.iter().any(|a| matches!(
        a,
        CGameAudioEvent::ChannelSound { sound_path, .. }
            if sound_path.as_ref() == "sound/chat/axis/medic.wav"
    )));
    assert!(out_allies.audio.iter().any(|a| matches!(
        a,
        CGameAudioEvent::ChannelSound { sound_path, .. }
            if sound_path.as_ref() == "sound/chat/allies/medic.wav"
    )));

    // FxSound uses the `fxSounds[FXTYPE_*]` table on `CHAN_VOICE`; out-of-range types are
    // wood (`CG_EntityEvent`).
    let fx_glass = EntityState {
        number: 503,
        event: EntityEvent::FxSound.as_raw(),
        event_parm: 1,
        ..EntityState::default()
    };
    let fx_custom = EntityState {
        number: 504,
        event: EntityEvent::FxSound.as_raw(),
        event_parm: 15,
        ..EntityState::default()
    };
    let mut out_fx = CGameOutput::new();
    dispatcher.dispatch_entity_events(&fx_glass, Vec3::ZERO, &ctx, &mut out_fx);
    dispatcher.dispatch_entity_events(&fx_custom, Vec3::ZERO, &ctx, &mut out_fx);
    assert!(out_fx.audio.iter().any(|a| matches!(
        a,
        CGameAudioEvent::ChannelSound { sound_path, channel: CHAN_VOICE, .. }
            if sound_path.starts_with("sound/world/glassbreak")
    )));
    assert!(out_fx.audio.iter().any(|a| matches!(
        a,
        CGameAudioEvent::ChannelSound { sound_path, .. }
            if sound_path.as_ref() == "sound/world/boardbreak.wav"
    )));

    // RumbleEfx feeds shake_log with a derived radius.
    let rumble = EntityState {
        number: 505,
        event: EntityEvent::RumbleEfx.as_raw(),
        angles: Vec3::new(2.0, 0.5, 0.0),
        ..EntityState::default()
    };
    let mut out_rumble = CGameOutput::new();
    dispatcher.dispatch_entity_events(&rumble, Vec3::new(1.0, 2.0, 3.0), &ctx, &mut out_rumble);
    assert_eq!(
        dispatcher.drain_shakes().collect::<Vec<_>>(),
        vec![(Vec3::new(1.0, 2.0, 3.0), 512)]
    );
}

#[test]
fn global_team_and_client_sounds_only_reach_their_team_and_client() {
    // `EV_GLOBAL_TEAM_SOUND` plays for `es->teamNum == viewed team`,
    // `EV_GLOBAL_CLIENT_SOUND` for `es->teamNum == cg.snap->ps.clientNum`.
    let sounds = test_sound_table(&[(3, "axis_hq_objective_taken")]);
    let ctx = EventContext {
        sound_table: &sounds,
        local_client_num: 4,
        local_team: Team::Axis,
        ..EventContext::default()
    };
    let mut dispatcher = EventDispatcher::new();
    let mut team = temp_event(100, EntityEvent::GlobalTeamSound, 3);
    team.team_num = Team::Allies as i32;
    assert!(
        fire(&mut dispatcher, &ctx, &team).audio.is_empty(),
        "Axis hears no Allied HQ"
    );
    let mut team = temp_event(101, EntityEvent::GlobalTeamSound, 3);
    team.team_num = Team::Axis as i32;
    assert_eq!(
        sounds_of(&fire(&mut dispatcher, &ctx, &team)),
        ["axis_hq_objective_taken"]
    );
    let mut client = temp_event(102, EntityEvent::GlobalClientSound, 3);
    client.team_num = 9;
    assert!(
        fire(&mut dispatcher, &ctx, &client).is_empty(),
        "not for client 9"
    );
    let mut client = temp_event(103, EntityEvent::GlobalClientSound, 3);
    client.team_num = 4;
    let out = fire(&mut dispatcher, &ctx, &client);
    assert!(
        matches!(&out.audio[..], [CGameAudioEvent::Global { .. }]),
        "buffered"
    );
}

#[test]
fn legacy_sound_indices_skip_the_cached_game_sounds() {
    use crate::game_assets::BuiltinAssets;

    let sounds = test_sound_table(&[(2, "sound/world/alarm.wav")]);
    let vanilla = BuiltinAssets::for_dialect(GameProfile::Etmain);
    let legacy = BuiltinAssets::for_dialect(GameProfile::Legacy);
    assert_eq!(
        game_sound(&sounds, vanilla, 2),
        Some("sound/world/alarm.wav")
    );
    // ET:Legacy `G_SoundIndex` = slot + `GAMESOUND_MAX`; lower indices are cached sounds.
    assert_eq!(
        game_sound(&sounds, legacy, 16),
        Some("sound/world/alarm.wav")
    );
    assert_eq!(
        game_sound(&sounds, legacy, 8),
        Some("sound/misc/vo_revive.wav")
    );
    assert_eq!(game_sound(&sounds, legacy, 0), None, "GAMESOUND_BLANK");
    assert_eq!(
        game_sound(&sounds, legacy, 2),
        Some("sound/player/gurp2.wav")
    );
}

#[test]
fn noquarter_sound_indices_skip_its_own_cached_game_sounds() {
    use crate::game_assets::BuiltinAssets;

    // A looping speaker registered second (`CS_SOUNDS + 2`) and, 34 slots on, an announcer line:
    // No Quarter's `G_SoundIndex` returns slot + `GAMESOUND_MAX` (34), so wire index 36 is the
    // speaker and must not be read as `CS_SOUNDS + 36`.
    let sounds = test_sound_table(&[
        (2, "sound/world/alarm.wav"),
        (36, "sound/vo/allies/hq_objective.wav"),
    ]);
    let noquarter = BuiltinAssets::for_dialect(GameProfile::NoQuarter);
    assert_eq!(
        game_sound(&sounds, noquarter, 36),
        Some("sound/world/alarm.wav")
    );
    assert_eq!(
        game_sound(&sounds, noquarter, 70),
        Some("sound/vo/allies/hq_objective.wav")
    );
    // `GAMESOUND_WORLD_BUILD` (7) and `GAMESOUND_MISC_REVIVE` (11) are the client's own.
    assert_eq!(
        game_sound(&sounds, noquarter, 7),
        Some("sound/world/build.wav")
    );
    assert_eq!(
        game_sound(&sounds, noquarter, 11),
        Some("sound/misc/vo_revive.wav")
    );
    assert_eq!(game_sound(&sounds, noquarter, -1), None);
}

#[test]
fn popup_messages_decode_objective_names_and_hq_voice() {
    // `effect1Time` type, `effect2Time` action, `effect3Time` `CS_OID_TRIGGERS`.
    let mut objectives = BTreeMap::new();
    objectives.insert(
        2,
        ObjectiveMarker {
            index: 2,
            name: "the Main Gate".to_owned(),
            owner: Team::Free,
            origin: Vec3::ZERO,
            state: crate::objectives::ObjectiveState::Active,
            constructible_stage: 0,
        },
    );
    let mut cs_strings = BTreeMap::new();
    cs_strings.insert(1, "the Gold Crate".to_owned());
    let mut players = BTreeMap::new();
    players.insert(6, test_player(6, "^1Spotter"));
    let ctx = EventContext {
        players: &players,
        objectives: &objectives,
        cs_strings: &cs_strings,
        own_team: Team::Allies,
        local_team: Team::Allies,
        server_time_ms: 1000,
        ..EventContext::default()
    };
    let mut dispatcher = EventDispatcher::new();
    let popup = |n: i32, kind: i32, sub: i32, index: i32, density: i32, team: i32| EntityState {
        effect1_time: kind,
        effect2_time: sub,
        effect3_time: index,
        density,
        team_num: team,
        ..temp_event(n, EntityEvent::PopupMessage, 0)
    };
    let out = fire(&mut dispatcher, &ctx, &popup(110, PM_DYNAMITE, 0, 2, 0, 1));
    assert_eq!(out.alerts[0].message, "Planted at the Main Gate.");
    assert_eq!(out.alerts[0].icon, Some(PopupIcon::Dynamite));
    assert_eq!(sounds_of(&out), ["axis_hq_dynamite_planted"]);
    let out = fire(
        &mut dispatcher,
        &ctx,
        &popup(111, PM_DESTRUCTION, 1, 2, 0, 2),
    );
    assert_eq!(out.alerts[0].message, "the Main Gate has been destroyed.");
    let out = fire(&mut dispatcher, &ctx, &popup(112, PM_OBJECTIVE, 2, 1, 0, 0));
    assert_eq!(out.alerts[0].message, "Allies have stolen the Gold Crate!");
    assert_eq!(sounds_of(&out), ["allies_hq_objective_taken"]);
    // An Axis mine spotted: Allied players see it, the Allied HQ speaks once per 10 s.
    let out = fire(&mut dispatcher, &ctx, &popup(113, PM_MINES, 1, 6, 0, 0));
    assert_eq!(out.alerts[0].message, "Spotted by ^1Spotter");
    assert_eq!(sounds_of(&out), ["allies_hq_mines_spotted"]);
    let out = fire(&mut dispatcher, &ctx, &popup(114, PM_MINES, 1, 6, 0, 0));
    assert!(out.audio.is_empty(), "landmine cue rate-limited");
    // Their own mine: nothing.
    let out = fire(&mut dispatcher, &ctx, &popup(115, PM_MINES, 2, 6, 0, 0));
    assert!(out.is_empty(), "{out:?}");
}

#[test]
fn arty_and_airstrike_messages_play_the_callers_hq_voice_over() {
    // `G_GlobalClientEvent` (`density`: 0 denied, 1 abort, 2 firing); the text is HQ
    // chat, `effect1Time` = don't buffer.
    let ctx = EventContext {
        local_team: Team::Axis,
        ..EventContext::default()
    };
    let mut dispatcher = EventDispatcher::new();
    let mut arty = temp_event(120, EntityEvent::ArtyMessage, 0);
    arty.density = 2;
    arty.effect1_time = 1;
    let out = fire(&mut dispatcher, &ctx, &arty);
    assert!(out.alerts.is_empty());
    assert!(matches!(
        &out.audio[..],
        [CGameAudioEvent::ChannelSound { sound_path, entity_num: -1, origin: None, .. }]
            if sound_path.as_ref() == "axis_hq_ffe"
    ));
    let mut air = temp_event(121, EntityEvent::AirstrikeMessage, 0);
    air.density = 1;
    let out = fire(&mut dispatcher, &ctx, &air);
    assert!(matches!(
        &out.audio[..],
        [CGameAudioEvent::Global { sound_path, .. }]
            if sound_path.as_ref() == "axis_hq_airstrike_abort"
    ));
}

#[test]
fn movement_sounds_take_cg_event_channels_variants_and_surfaces() {
    // Footsteps on `CHAN_BODY` cycle four clips (never the same twice in a
    // row); landings, water transitions and gibs on `CHAN_AUTO` / a fixed point.
    let ctx = EventContext::default();
    let mut dispatcher = EventDispatcher::new();
    let mut last = None;
    let mut seen = std::collections::BTreeSet::new();
    for i in 0..40 {
        let out = fire(
            &mut dispatcher,
            &ctx,
            &temp_event(130 + i, EntityEvent::Footstep, 2),
        );
        let [(path, channel)] = &sounds(&out)[..] else {
            panic!("one footstep: {out:?}");
        };
        assert_eq!(*channel, CHAN_BODY);
        assert!(path.starts_with("sound/player/footsteps/wood"), "{path}");
        assert_ne!(last.as_ref(), Some(path), "footstepcnt changes every step");
        seen.insert(path.clone());
        last = Some(path.clone());
    }
    assert_eq!(seen.len(), 4, "{seen:?}");
    let out = fire(
        &mut dispatcher,
        &ctx,
        &temp_event(180, EntityEvent::FallShort, 3),
    );
    assert_eq!(
        sounds(&out),
        [(
            "sound/player/footsteps/grass_jump.wav".to_owned(),
            CHAN_AUTO
        )]
    );
    let out = fire(
        &mut dispatcher,
        &ctx,
        &temp_event(181, EntityEvent::FallDmg25, 0),
    );
    assert_eq!(
        sounds_of(&out),
        [
            "sound/player/footsteps/stone_jump.wav",
            "sound/player/land_hurt.wav"
        ]
    );
    let expect = [
        (
            EntityEvent::WaterTouch,
            0,
            vec!["sound/player/water_in.wav"],
        ),
        (
            EntityEvent::WaterLeave,
            0,
            vec!["sound/player/water_out.wav"],
        ),
        (
            EntityEvent::WaterUnder,
            0,
            vec!["sound/player/water_un.wav"],
        ),
        (
            EntityEvent::WaterClear,
            0,
            vec!["sound/player/water_out.wav"],
        ),
        (
            EntityEvent::WaterClear,
            1,
            vec!["sound/player/water_out.wav", "sound/player/gasp.wav"],
        ),
    ];
    for (i, (ev, parm, paths)) in expect.into_iter().enumerate() {
        let out = fire(&mut dispatcher, &ctx, &temp_event(190 + i as i32, ev, parm));
        assert_eq!(sounds_of(&out), paths, "{ev:?}");
        assert!(sounds(&out).iter().all(|(_, c)| *c == CHAN_AUTO));
        // Entering / leaving water splashes; head-only transitions are half scale.
        let (kind, scale) = match ev {
            EntityEvent::WaterTouch => (VfxKind::WaterEnter, 1.0),
            EntityEvent::WaterUnder => (VfxKind::WaterEnter, 0.5),
            EntityEvent::WaterLeave => (VfxKind::WaterExit, 1.0),
            _ => (VfxKind::WaterExit, 0.5),
        };
        let splashes: Vec<_> = out.vfx.iter().map(|v| (v.kind, v.scale)).collect();
        assert_eq!(splashes, [(kind, scale)], "{ev:?}");
    }
    let out = fire(
        &mut dispatcher,
        &ctx,
        &temp_event(200, EntityEvent::GibPlayer, 0),
    );
    assert!(matches!(
        &out.audio[..],
        [CGameAudioEvent::Spatial { sound_path, entity_num: None, .. }]
            if sound_path.as_ref() == "sound/player/gib.wav"
    ));
    // Pain is silent in ET (`CG_PainEvent`).
    let out = fire(
        &mut dispatcher,
        &ctx,
        &temp_event(201, EntityEvent::Pain, 40),
    );
    assert!(out.audio.is_empty());
}

#[test]
fn weapon_sounds_follow_weap_scripts_skills_and_cut_rules() {
    // `.weap` `flashSound` variants, `lastShotSound`, `flashEchoSound` far away,
    // `reloadFastSound` with Light Weapons 2, `noAmmoSound`; `EV_STOPSTREAMINGSOUND` kills
    // the weapon channel only.
    let mut assets = WeaponAssetTable::new();
    assets
        .load_weap_text(
            WeaponId::Garand,
            r#"weaponDef { client {
                flashSound "sound/weapons/garand/m1_fire.wav"
                flashEchoSound "sound/weapons/garand/m1_far.wav"
                lastShotSound "sound/weapons/garand/m1_fire_last.wav"
            } }"#,
        )
        .unwrap();
    assets
        .load_weap_text(
            WeaponId::Mp40,
            r#"weaponDef { client {
                reloadSound "sound/weapons/mp40/mp40_reload.wav"
                reloadFastSound "sound/weapons/mp40/mp40_reload_fast.wav"
                noAmmoSound "sound/weapons/misc/fire_dry.wav"
            } }"#,
        )
        .unwrap();
    let mut players = BTreeMap::new();
    let mut skilled = test_player(3, "Light");
    skilled.skill_levels[SkillCategory::LightWeapons as usize] = 2;
    players.insert(3, skilled);
    let ctx = EventContext {
        players: &players,
        weapon_assets: &assets,
        view_origin: Vec3::ZERO,
        ..EventContext::default()
    };
    let mut dispatcher = EventDispatcher::new();
    let shot = |n, event, weapon: WeaponId, origin| EntityState {
        number: n,
        client_num: n,
        weapon: weapon.as_i32(),
        origin,
        pos: etgold_net::Trajectory {
            tr_base: origin,
            ..etgold_net::Trajectory::default()
        },
        ..temp_event(n, event, 0)
    };
    let near = fire(
        &mut dispatcher,
        &ctx,
        &shot(
            3,
            EntityEvent::FireWeapon,
            WeaponId::Garand,
            Vec3::new(100.0, 0.0, 0.0),
        ),
    );
    assert_eq!(sounds_of(&near), ["sound/weapons/garand/m1_fire.wav"]);
    let far = fire(
        &mut dispatcher,
        &ctx,
        &shot(
            4,
            EntityEvent::FireWeaponLastShot,
            WeaponId::Garand,
            Vec3::new(2000.0, 0.0, 0.0),
        ),
    );
    assert_eq!(
        sounds_of(&far),
        [
            "sound/weapons/garand/m1_fire_last.wav",
            "sound/weapons/garand/m1_far.wav"
        ]
    );
    assert!(
        matches!(
            &far.audio[1],
            CGameAudioEvent::Spatial { origin, entity_num: None, .. } if *origin == Vec3::new(64.0, 0.0, 0.0)
        ),
        "echo on a stick 64 units from the viewer"
    );
    let reload = fire(
        &mut dispatcher,
        &ctx,
        &shot(3, EntityEvent::FillClip, WeaponId::Mp40, Vec3::ZERO),
    );
    assert!(matches!(
        &reload.audio[..],
        [CGameAudioEvent::ChannelSound { sound_path, channel: CHAN_WEAPON, flags: SND_PAUSABLE, .. }]
            if sound_path.as_ref() == "sound/weapons/mp40/mp40_reload_fast.wav"
    ));
    let slow = fire(
        &mut dispatcher,
        &ctx,
        &shot(5, EntityEvent::FillClip, WeaponId::Mp40, Vec3::ZERO),
    );
    assert_eq!(sounds_of(&slow), ["sound/weapons/mp40/mp40_reload.wav"]);
    let stop = fire(
        &mut dispatcher,
        &ctx,
        &shot(
            5,
            EntityEvent::StopStreamingSound,
            WeaponId::Mp40,
            Vec3::ZERO,
        ),
    );
    assert!(matches!(
        &stop.audio[..],
        [CGameAudioEvent::ChannelSound { sound_path, channel: CHAN_WEAPON, flags: SND_CUTOFF_ALL, entity_num: 5, .. }]
            if sound_path.is_empty()
    ));
    // Explosions pick the weapon's clip and add its far clip beyond 1200 units.
    let mut blast = temp_event(140, EntityEvent::MissileMiss, 0);
    blast.weapon = WeaponId::Dynamite.as_i32();
    blast.origin = Vec3::new(3000.0, 0.0, 0.0);
    let out = fire(&mut dispatcher, &ctx, &blast);
    assert_eq!(
        sounds_of(&out),
        [
            "sound/weapons/dynamite/dynamite_expl.wav",
            "sound/weapons/dynamite/dynamite_expl_far.wav"
        ]
    );
    let mut bounce = temp_event(141, EntityEvent::GrenadeBounce, 2);
    bounce.weapon = WeaponId::GrenadeLauncher.as_i32();
    let out = fire(&mut dispatcher, &ctx, &bounce);
    assert!(sounds_of(&out)[0].starts_with("sound/weapons/grenade/bounce_wood"));
}

#[test]
fn change_weapon_2_resolves_switch_sound_on_alternate_weapon() {
    // `PM_BeginWeaponChange` emits `EV_CHANGE_WEAPON_2` while `es.weapon` is outgoing.
    let mut assets = WeaponAssetTable::new();
    assets
        .load_weap_text(
            WeaponId::MortarSet,
            r#"weaponDef { client { switchSound "sound/custom/mortar_deploy.wav" } }"#,
        )
        .unwrap();
    let ctx = EventContext {
        weapon_assets: &assets,
        ..EventContext::default()
    };
    let mut dispatcher = EventDispatcher::new();

    // Deploying mortar (`Mortar` -> `weap_alts = MortarSet`) plays `MortarSet`'s override.
    let mut deploy = temp_event(220, EntityEvent::ChangeWeapon2, 0);
    deploy.weapon = WeaponId::Mortar.as_i32();
    let out = fire(&mut dispatcher, &ctx, &deploy);
    assert_eq!(
        sounds_of(&out),
        [
            "sound/weapons/misc/change.wav",
            "sound/custom/mortar_deploy.wav"
        ]
    );

    // Undeploying mortar (`MortarSet` -> `weap_alts = Mortar`) falls back to `mortar_off.wav`.
    let mut undeploy = temp_event(221, EntityEvent::ChangeWeapon2, 0);
    undeploy.weapon = WeaponId::MortarSet.as_i32();
    let out = fire(&mut dispatcher, &ctx, &undeploy);
    assert_eq!(
        sounds_of(&out),
        [
            "sound/weapons/misc/change.wav",
            "sound/weapons/mortar/mortar_off.wav"
        ]
    );

    // Attaching silencer (`Luger` -> `SilencedLuger`) plays `silence_on.wav`, detaching plays
    // `silence_off.wav`.
    let mut attach = temp_event(222, EntityEvent::ChangeWeapon2, 0);
    attach.weapon = WeaponId::Luger.as_i32();
    let out = fire(&mut dispatcher, &ctx, &attach);
    assert_eq!(
        sounds_of(&out),
        [
            "sound/weapons/misc/change.wav",
            "sound/weapons/misc/silence_on.wav"
        ]
    );
    let mut detach = temp_event(223, EntityEvent::ChangeWeapon2, 0);
    detach.weapon = WeaponId::SilencedLuger.as_i32();
    let out = fire(&mut dispatcher, &ctx, &detach);
    assert_eq!(
        sounds_of(&out),
        [
            "sound/weapons/misc/change.wav",
            "sound/weapons/misc/silence_off.wav"
        ]
    );
}

#[test]
fn item_pickup_events_play_item_pickup_sound_by_profile_and_skip_empty() {
    // `EV_ITEM_PICKUP` / `EV_GLOBAL_ITEM_PICKUP` look up `ItemDef::pickup_sound`.
    let mut dispatcher = EventDispatcher::new();

    let legacy_ctx = EventContext {
        game_profile: GameProfile::Legacy,
        ..EventContext::default()
    };
    // Legacy index 2 = `item_health` -> `health_pickup.wav`.
    let health = temp_event(230, EntityEvent::ItemPickup, 2);
    assert_eq!(
        sounds_of(&fire(&mut dispatcher, &legacy_ctx, &health)),
        ["sound/misc/health_pickup.wav"]
    );
    // Legacy index 20 = `weapon_mp40` -> `w_pkup.wav`.
    let mp40 = temp_event(231, EntityEvent::ItemPickup, 20);
    assert_eq!(
        sounds_of(&fire(&mut dispatcher, &legacy_ctx, &mp40)),
        ["sound/misc/w_pkup.wav"]
    );
    // Legacy index 53 = `weapon_landmine` has empty `pickup_sound` -> silent even on global.
    let silent = temp_event(232, EntityEvent::GlobalItemPickup, 53);
    assert!(sounds_of(&fire(&mut dispatcher, &legacy_ctx, &silent)).is_empty());

    // Vanilla 2.60b `etmain`: index 1 = `item_treasure`, index 74 = `team_CTF_redflag` (silent).
    let etmain_ctx = EventContext {
        game_profile: GameProfile::Etmain,
        ..EventContext::default()
    };
    let gold = temp_event(233, EntityEvent::GlobalItemPickup, 1);
    assert_eq!(
        sounds_of(&fire(&mut dispatcher, &etmain_ctx, &gold)),
        ["sound/pickup/treasure/gold.wav"]
    );
    let red_flag = temp_event(234, EntityEvent::GlobalItemPickup, 74);
    assert!(sounds_of(&fire(&mut dispatcher, &etmain_ctx, &red_flag)).is_empty());
}
