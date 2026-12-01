use super::*;

#[test]
fn entity_loop_sound_emits_looping_tracks_motion_and_stops_when_cleared_or_gone() {
    use crate::engine_api::ScriptSpeakerAction;
    use crate::events::ET_EVENTS_LEGACY;

    let mut rt = CGameRuntime::default();
    let mut gs = Gamestate {
        client_num: 1,
        ..Gamestate::default()
    };
    gs.configstrings.insert(
        CS_SOUNDS + 4,
        "sound/vehicles/tank/tank_move.wav".to_owned(),
    );
    gs.configstrings.insert(
        CS_SOUNDS + 5,
        "sound/weapons/dynamite/dynamite_timer.wav".to_owned(),
    );
    rt.on_gamestate(&gs).expect("gamestate applied");

    let clipmap = ClipMap::empty();
    let make_ent = |number: i32, e_type: i32, loop_sound: i32, pos: Vec3| EntityState {
        number,
        e_type,
        loop_sound,
        pos: Trajectory {
            tr_type: TrajectoryType::Stationary,
            tr_base: pos,
            ..Trajectory::default()
        },
        ..EntityState::default()
    };

    // Frame 1: moving tank (ent 20) + ticking dynamite (ent 21) + obituary temp entity
    // with `loop_sound = 1` (headshot flag must NOT emit a looping sound) + AlertSpeaker.
    let mut obit = make_ent(
        200,
        ET_EVENTS_LEGACY + EntityEvent::Obituary.as_raw(),
        1,
        Vec3::ZERO,
    );
    obit.other_entity_num = 2;
    obit.other_entity_num2 = 1;
    let mut speaker = make_ent(
        201,
        ET_EVENTS_LEGACY + EntityEvent::AlertSpeaker.as_raw(),
        0,
        Vec3::ZERO,
    );
    speaker.other_entity_num = 3;
    speaker.other_entity_num2 = 2; // On
    let snap1 = Snapshot {
        server_time: 1000,
        message_num: 1,
        valid: true,
        player_state: PlayerState {
            client_num: 1,
            command_time: 1000,
            ..PlayerState::default()
        },
        entities: vec![
            // ET:Legacy `G_SoundIndex` = `CS_SOUNDS` slot + `GAMESOUND_MAX` (14).
            make_ent(20, 4, 18, Vec3::new(100.0, 0.0, 0.0)),
            make_ent(21, 3, 19, Vec3::new(200.0, 50.0, 10.0)),
            obit,
            speaker,
        ],
        ..Snapshot::default()
    };
    rt.on_snapshot(snap1).expect("snap1");
    let out1 = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1000,
                ..CGameFrameInput::default()
            },
        )
        .expect("frame 1");

    assert!(out1.audio.contains(&CGameAudioEvent::Looping {
        entity_num: 20,
        sound_path: "sound/vehicles/tank/tank_move.wav".to_owned(),
        origin: Vec3::new(100.0, 0.0, 0.0),
        volume: 1.0,
        range: 1250.0,
    }));
    assert!(out1.audio.contains(&CGameAudioEvent::Looping {
        entity_num: 21,
        sound_path: "sound/weapons/dynamite/dynamite_timer.wav".to_owned(),
        origin: Vec3::new(200.0, 50.0, 10.0),
        volume: 1.0,
        range: 1250.0,
    }));
    assert!(
        !out1.audio.iter().any(|a| matches!(
            a,
            CGameAudioEvent::Looping {
                entity_num: 200,
                ..
            }
        )),
        "temp event headshot loop_sound must not emit Looping"
    );
    assert!(out1.audio.contains(&CGameAudioEvent::AlertSpeaker {
        speaker_index: 3,
        action: ScriptSpeakerAction::On,
    }));

    // Frame 2: tank moved and still loops; dynamite cleared `loop_sound` -> StopEntity(21).
    let snap2 = Snapshot {
        server_time: 1050,
        message_num: 2,
        valid: true,
        player_state: PlayerState {
            client_num: 1,
            command_time: 1050,
            ..PlayerState::default()
        },
        entities: vec![
            make_ent(20, 4, 18, Vec3::new(140.0, 0.0, 0.0)),
            make_ent(21, 3, 0, Vec3::new(200.0, 50.0, 10.0)),
        ],
        ..Snapshot::default()
    };
    rt.on_snapshot(snap2).expect("snap2");
    let out2 = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1050,
                ..CGameFrameInput::default()
            },
        )
        .expect("frame 2");
    assert!(out2.audio.contains(&CGameAudioEvent::Looping {
        entity_num: 20,
        sound_path: "sound/vehicles/tank/tank_move.wav".to_owned(),
        origin: Vec3::new(140.0, 0.0, 0.0),
        volume: 1.0,
        range: 1250.0,
    }));
    assert!(
        out2.audio
            .contains(&CGameAudioEvent::StopEntity { entity_num: 21 })
    );

    // Frame 3: tank leaves snapshot / PVS -> StopEntity(20).
    let snap3 = Snapshot {
        server_time: 1100,
        message_num: 3,
        valid: true,
        player_state: PlayerState {
            client_num: 1,
            command_time: 1100,
            ..PlayerState::default()
        },
        entities: Vec::new(),
        ..Snapshot::default()
    };
    rt.on_snapshot(snap3).expect("snap3");
    let out3 = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1100,
                ..CGameFrameInput::default()
            },
        )
        .expect("frame 3");
    assert!(
        out3.audio
            .contains(&CGameAudioEvent::StopEntity { entity_num: 20 })
    );
}

/// frames of a playerstate with `event` as its newest predictable event (`seq`).
fn frame_with_event(
    rt: &mut CGameRuntime,
    seq: i32,
    event: EntityEvent,
    tweak: impl Fn(&mut PlayerState),
) -> CGameOutput {
    let mut ps = PlayerState {
        client_num: 0,
        command_time: 1000 + seq * 50,
        weapon: WeaponId::Mp40.as_i32(),
        event_sequence: seq,
        ..PlayerState::default()
    };
    ps.stats[0] = 100;
    let id = WeaponId::Mp40.as_i32() as usize;
    ps.weapons[id / 32] |= 1 << (id % 32);
    ps.ammo[id] = 30;
    ps.ammoclip[id] = 30;
    if seq > 0 {
        ps.events[((seq - 1) & 3) as usize] = event.as_raw();
    }
    tweak(&mut ps);
    rt.on_snapshot(Snapshot {
        server_time: 1000 + seq * 50,
        message_num: seq + 1,
        valid: true,
        player_state: ps,
        ..Snapshot::default()
    })
    .unwrap();
    rt.tick_frame(
        &ClipMap::empty(),
        CGameFrameInput {
            cg_time_ms: 1000 + seq * 50,
            dt_sec: 0.016,
            ..CGameFrameInput::default()
        },
    )
    .unwrap()
}

fn viewmodel_update(out: &CGameOutput) -> (WeaponId, Vec3, Vec3) {
    out.render
        .iter()
        .find_map(|r| match r {
            CGameRenderEvent::ViewModelUpdate {
                weapon,
                offset,
                angles_deg,
                ..
            } => Some((*weapon, *offset, *angles_deg)),
            _ => None,
        })
        .expect("first-person viewmodel")
}

/// weapon fire kicks the first-person weapon, and becoming unarmed emits
/// `WeaponId::None` cleanly before switching to another weapon.
#[test]
fn local_fire_event_and_unarmed_transitions_drive_the_viewmodel() {
    let mut rt = CGameRuntime::default();
    for seq in 0..3 {
        frame_with_event(&mut rt, seq, EntityEvent::None, |_| {});
    }
    let (weapon, offset, angles) =
        viewmodel_update(&frame_with_event(&mut rt, 3, EntityEvent::None, |_| {}));
    assert_eq!(weapon, WeaponId::Mp40);
    let (_, fired_offset, fired_angles) = viewmodel_update(&frame_with_event(
        &mut rt,
        4,
        EntityEvent::FireWeapon,
        |_| {},
    ));
    assert!(
        fired_offset != offset || fired_angles != angles,
        "recoil: {fired_offset:?} {fired_angles:?}"
    );

    // Becoming unarmed clears the emitted weapon instead of retaining MP40.
    let (unarmed_weapon, unarmed_offset, unarmed_angles) =
        viewmodel_update(&frame_with_event(&mut rt, 5, EntityEvent::None, |ps| {
            ps.weapon = WeaponId::None.as_i32();
        }));
    assert_eq!(unarmed_weapon, WeaponId::None);
    assert_eq!(unarmed_offset, Vec3::ZERO);
    assert_eq!(unarmed_angles, Vec3::ZERO);

    // Switching to a different weapon emits the new weapon.
    let (next_weapon, _, _) =
        viewmodel_update(&frame_with_event(&mut rt, 6, EntityEvent::None, |ps| {
            ps.weapon = WeaponId::Luger.as_i32();
        }));
    assert_eq!(next_weapon, WeaponId::Luger);
}

/// limbo without anyone to follow (`PM_SPECTATOR`) keeps the third-person death
/// camera but draws no local body (`BG_PlayerStateToEntityState` makes it `ET_INVISIBLE`);
/// a dead (not yet limbo) player still shows the body.
#[test]
fn limbo_spectator_draws_no_local_body() {
    use crate::predict::physics_pm_type_to_net;

    let local_body = |out: &CGameOutput| {
        out.render.iter().any(|r| {
            matches!(
                r,
                CGameRenderEvent::EntitySync {
                    entity_num: 0,
                    e_type: ET_PLAYER,
                    ..
                }
            )
        })
    };
    let mut rt = CGameRuntime::default();
    let dead = |ps: &mut PlayerState| {
        ps.stats[0] = 0;
        ps.pm_type = physics_pm_type_to_net(PmType::Dead);
    };
    frame_with_event(&mut rt, 0, EntityEvent::None, dead);
    assert!(local_body(&frame_with_event(
        &mut rt,
        0,
        EntityEvent::None,
        dead
    )));

    let limbo = |ps: &mut PlayerState| {
        ps.stats[0] = 0;
        ps.pm_type = physics_pm_type_to_net(PmType::Spectator);
        ps.pm_flags = PmFlags::LIMBO.bits() as i32;
    };
    let out = frame_with_event(&mut rt, 0, EntityEvent::None, limbo);
    let snap_ps = rt.prediction.predicted_player_state().clone();
    assert!(rt.view.rendering_third_person(&snap_ps));
    assert!(!local_body(&out));
}

#[test]
fn free_look_disables_bypass_when_prone_deployed_or_in_limbo() {
    // intermediate render frames must follow `predicted_ps.viewangles` whenever
    // `PM_UpdateViewAngles` clamps or skips look input.
    let base = PlayerState {
        weapon: WeaponId::Mp40.as_i32(),
        ..PlayerState::default()
    };
    assert!(allow_free_look(false, &base));
    assert!(!allow_free_look(true, &base));

    let mut limbo = base.clone();
    limbo.pm_flags = PmFlags::LIMBO.bits() as i32;
    assert!(!allow_free_look(false, &limbo));

    let mut prone = base.clone();
    prone.e_flags = EntityFlags::PRONE.bits() as i32;
    assert!(!allow_free_look(false, &prone));

    for set_weapon in [
        WeaponId::MortarSet,
        WeaponId::Mortar2Set,
        WeaponId::MobileMg42Set,
        WeaponId::MobileBrowningSet,
    ] {
        let mut deployed = base.clone();
        deployed.weapon = set_weapon.as_i32();
        assert!(
            !allow_free_look(false, &deployed),
            "{set_weapon:?} must disable free_look"
        );
    }
}

#[test]
fn weap_ready_firing_and_missile_loops_emit_and_transition() {
    // held weapon `readySound` / `firingSound` (1P, followed, 3P), projectile
    // `missileSound` (flight & removal, rifle-grenade flytime gate), and coexisting entity
    // `loopSound` + `.weap` script loops.
    let mut rt = CGameRuntime::default();
    let mut gs = Gamestate {
        client_num: 1,
        ..Gamestate::default()
    };
    gs.configstrings
        .insert(CS_SOUNDS + 4, "sound/world/hum.wav".to_owned());
    rt.on_gamestate(&gs).expect("gamestate applied");
    rt.weapon_assets
        .load_weap_text(
            WeaponId::Flamethrower,
            r#"weaponDef { client {
                readySound  "sound/weapons/flamethrower/flame_ready.wav"
                firingSound "sound/weapons/flamethrower/flame_fire.wav"
            } }"#,
        )
        .expect("flamethrower script");
    rt.weapon_assets
        .load_weap_text(
            WeaponId::Panzerfaust,
            r#"weaponDef { client {
                missileSound "sound/weapons/rocket/rocket_fly.wav"
            } }"#,
        )
        .expect("panzerfaust script");
    rt.weapon_assets
        .load_weap_text(
            WeaponId::Gpg40,
            r#"weaponDef { client {
                missileSound "sound/weapons/grenade/riflenade_fly.wav"
            } }"#,
        )
        .expect("gpg40 script");

    let clipmap = ClipMap::empty();
    let rocket = EntityState {
        number: 50,
        e_type: ET_MISSILE,
        weapon: WeaponId::Panzerfaust.as_i32(),
        origin: Vec3::new(300.0, 0.0, 50.0),
        pos: Trajectory {
            tr_type: TrajectoryType::Linear,
            tr_base: Vec3::new(300.0, 0.0, 50.0),
            tr_time: 1000,
            ..Trajectory::default()
        },
        ..EntityState::default()
    };
    let early_rn = EntityState {
        number: 51,
        e_type: ET_MISSILE,
        weapon: WeaponId::Gpg40.as_i32(),
        origin: Vec3::new(400.0, 0.0, 50.0),
        pos: Trajectory {
            tr_type: TrajectoryType::Gravity,
            tr_base: Vec3::new(400.0, 0.0, 50.0),
            tr_time: 900, // flytime 100 ms <= 300 ms -> silent
            ..Trajectory::default()
        },
        ..EntityState::default()
    };
    let mut other_player = EntityState {
        number: 3,
        e_type: ET_PLAYER,
        weapon: WeaponId::Flamethrower.as_i32(),
        // `CS_SOUNDS + 4 + GAMESOUND_MAX (14)`; coexists with `.weap` `readySound`.
        loop_sound: 18,
        origin: Vec3::new(100.0, 20.0, 0.0),
        pos: Trajectory {
            tr_type: TrajectoryType::Stationary,
            tr_base: Vec3::new(100.0, 20.0, 0.0),
            ..Trajectory::default()
        },
        ..EntityState::default()
    };

    // Frame 1: local 1P idle (`readySound`), 3P player with coexisting `loopSound` +
    // `readySound`, airborne rocket (`missileSound`), early rifle grenade (silent).
    let snap1 = Snapshot {
        server_time: 1000,
        message_num: 1,
        valid: true,
        player_state: PlayerState {
            client_num: 1,
            command_time: 1000,
            weapon: WeaponId::Flamethrower.as_i32(),
            origin: Vec3::new(10.0, 0.0, 0.0),
            ..PlayerState::default()
        },
        entities: vec![rocket, early_rn, other_player],
        ..Snapshot::default()
    };
    rt.on_snapshot(snap1).expect("snap1");
    let out1 = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1000,
                ..CGameFrameInput::default()
            },
        )
        .expect("frame 1");
    fn loops(out: &CGameOutput, ent: i32) -> Vec<&str> {
        out.audio
            .iter()
            .filter_map(|a| match a {
                CGameAudioEvent::Looping {
                    entity_num,
                    sound_path,
                    ..
                } if *entity_num == ent => Some(sound_path.as_str()),
                _ => None,
            })
            .collect()
    }
    assert_eq!(
        loops(&out1, 1),
        ["sound/weapons/flamethrower/flame_ready.wav"]
    );
    assert_eq!(
        loops(&out1, 3),
        [
            "sound/world/hum.wav",
            "sound/weapons/flamethrower/flame_ready.wav",
        ]
    );
    assert_eq!(loops(&out1, 50), ["sound/weapons/rocket/rocket_fly.wav"]);
    assert!(loops(&out1, 51).is_empty(), "rifle grenade waits 300 ms");

    // Frame 2: followed view (`PMF_FOLLOW`, client 2) transitions to `EF_FIRING`
    // (`firingSound`), rifle grenade passes 300 ms flytime, rocket removed -> `StopEntity(50)`.
    other_player.e_flags = EntityFlags::FIRING.bits() as i32;
    let snap2 = Snapshot {
        server_time: 1400,
        message_num: 2,
        valid: true,
        player_state: PlayerState {
            client_num: 2,
            command_time: 1400,
            pm_flags: PmFlags::FOLLOW.bits() as i32,
            weapon: WeaponId::Flamethrower.as_i32(),
            e_flags: EntityFlags::FIRING.bits() as i32,
            origin: Vec3::new(20.0, 0.0, 0.0),
            ..PlayerState::default()
        },
        entities: vec![early_rn, other_player],
        ..Snapshot::default()
    };
    rt.on_snapshot(snap2).expect("snap2");
    let out2 = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1400,
                ..CGameFrameInput::default()
            },
        )
        .expect("frame 2");
    assert_eq!(
        loops(&out2, 2),
        ["sound/weapons/flamethrower/flame_fire.wav"]
    );
    assert_eq!(
        loops(&out2, 3),
        [
            "sound/world/hum.wav",
            "sound/weapons/flamethrower/flame_fire.wav",
        ]
    );
    assert_eq!(
        loops(&out2, 51),
        ["sound/weapons/grenade/riflenade_fly.wav"]
    );
    assert!(
        out2.audio
            .contains(&CGameAudioEvent::StopEntity { entity_num: 50 }),
        "removed projectile must emit StopEntity"
    );
}

#[test]
fn artillery_parm_skips_recoil_and_batched_switch_preserves_weapon() {
    // nonzero `eventParm` on `EV_FIRE_WEAPON` (Field Ops artillery call) must not
    // kick the viewmodel or update `last_fired_weapon`; a batched `[FireWeapon, ChangeWeapon]`
    // must record the pre-switch weapon in `last_fired_weapon` and `out.shots`.
    let mut rt = CGameRuntime::default();
    let gs = Gamestate {
        client_num: 1,
        ..Gamestate::default()
    };
    rt.on_gamestate(&gs).expect("gamestate applied");
    let clipmap = ClipMap::empty();

    // Prime snapshot on MP40.
    let mut ps = PlayerState {
        client_num: 1,
        command_time: 1000,
        weapon: WeaponId::Mp40.as_i32(),
        event_sequence: 1,
        ..PlayerState::default()
    };
    rt.on_snapshot(Snapshot {
        server_time: 1000,
        message_num: 1,
        valid: true,
        player_state: ps.clone(),
        ..Snapshot::default()
    })
    .expect("prime");
    let _ = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1000,
                ..CGameFrameInput::default()
            },
        )
        .expect("prime tick");

    // Artillery request (`eventParm = 1`): zero recoil, no `last_fired_weapon`, no shots.
    ps.command_time = 1050;
    ps.events[1 & 3] = EntityEvent::FireWeapon.as_raw();
    ps.event_parms[1 & 3] = 1;
    ps.event_sequence = 2;
    rt.on_snapshot(Snapshot {
        server_time: 1050,
        message_num: 2,
        valid: true,
        player_state: ps.clone(),
        ..Snapshot::default()
    })
    .expect("arty snap");
    let arty_out = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1050,
                ..CGameFrameInput::default()
            },
        )
        .expect("arty tick");
    assert!(arty_out.shots.is_empty());
    assert_eq!(rt.weapon_selection.last_fired_weapon, 0);
    assert_eq!(rt.viewmodel.recoil_angles.x, 0.0);

    // Batched `[FireWeapon, ChangeWeapon]` while `ps.weapon` has moved to Luger.
    ps.command_time = 1100;
    ps.weapon = WeaponId::Luger.as_i32();
    ps.events[2 & 3] = EntityEvent::FireWeapon.as_raw();
    ps.event_parms[2 & 3] = 0;
    ps.events[3 & 3] = EntityEvent::ChangeWeapon.as_raw();
    ps.event_parms[3 & 3] = 0;
    ps.event_sequence = 4;
    rt.on_snapshot(Snapshot {
        server_time: 1100,
        message_num: 3,
        valid: true,
        player_state: ps,
        ..Snapshot::default()
    })
    .expect("batched snap");
    let batched_out = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1100,
                ..CGameFrameInput::default()
            },
        )
        .expect("batched tick");
    assert_eq!(batched_out.shots.len(), 1);
    assert_eq!(batched_out.shots[0].weapon, WeaponId::Mp40);
    assert_eq!(
        rt.weapon_selection.last_fired_weapon,
        WeaponId::Mp40.as_i32()
    );
    assert!(rt.viewmodel.recoil_angles.x < 0.0);
}

#[test]
fn satchel_charge_origin_tracks_viewed_client_locally_and_while_spectating() {
    // `ET_MISSILE` `WP_SATCHEL` ownership is in `s1.client_num`, matched against
    // `snap.ps.client_num` so both local Covert Ops and spectators see the planted satchel.
    let mut rt = CGameRuntime::default();
    let clipmap = ClipMap::empty();
    let mut ps = PlayerState {
        client_num: 4,
        weapon: WeaponId::SatchelDet.as_i32(),
        pm_flags: PmFlags::FOLLOW.bits() as i32,
        ..PlayerState::default()
    };
    ps.persistant[PERS_TEAM] = Team::Allies as i16;
    ps.stats[STAT_HEALTH] = 100;

    let mut foreign_satchel = etgold_net::EntityState {
        number: 80,
        e_type: ET_MISSILE,
        weapon: WeaponId::Satchel.as_i32(),
        client_num: 9,
        other_entity_num: 4, // decoy: old code checked other_entity_num!
        ..etgold_net::EntityState::default()
    };
    foreign_satchel.pos.tr_base = Vec3::new(100.0, 200.0, 30.0);

    let mut followed_satchel = etgold_net::EntityState {
        number: 81,
        e_type: ET_MISSILE,
        weapon: WeaponId::Satchel.as_i32(),
        client_num: 4,
        ..etgold_net::EntityState::default()
    };
    followed_satchel.pos.tr_base = Vec3::new(500.0, -100.0, 16.0);

    rt.on_snapshot(Snapshot {
        server_time: 2000,
        message_num: 1,
        valid: true,
        player_state: ps.clone(),
        entities: vec![foreign_satchel, followed_satchel],
        ..Snapshot::default()
    })
    .expect("snap");
    rt.tick_frame(
        &clipmap,
        CGameFrameInput {
            cg_time_ms: 2000,
            ..CGameFrameInput::default()
        },
    )
    .expect("tick");
    assert_eq!(
        rt.state.satchel_charge_origin,
        Some(Vec3::new(500.0, -100.0, 16.0))
    );

    // Once the satchel leaves the snapshot (detonated/defused), origin clears.
    rt.on_snapshot(Snapshot {
        server_time: 2050,
        message_num: 2,
        valid: true,
        player_state: ps,
        entities: vec![],
        ..Snapshot::default()
    })
    .expect("snap 2");
    rt.tick_frame(
        &clipmap,
        CGameFrameInput {
            cg_time_ms: 2050,
            ..CGameFrameInput::default()
        },
    )
    .expect("tick 2");
    assert_eq!(rt.state.satchel_charge_origin, None);
}

#[test]
fn player_revive_event_updates_cgame_state_last_revive_time() {
    // `EV_PLAYER_REVIVE` propagates `last_revive_time_ms` into `CGameState`.
    let mut rt = CGameRuntime::default();
    let clipmap = ClipMap::empty();
    let mut ps = PlayerState {
        client_num: 2,
        weapon: WeaponId::MedicSyringe.as_i32(),
        ..PlayerState::default()
    };
    ps.persistant[PERS_TEAM] = Team::Axis as i16;
    ps.stats[STAT_HEALTH] = 100;

    let revive_ent = etgold_net::EntityState {
        number: 90,
        e_type: et_events_base(rt.events.profile()) + EntityEvent::PlayerRevive.as_raw(),
        client_num: 2,
        event_parm: 5,
        ..etgold_net::EntityState::default()
    };
    rt.on_snapshot(Snapshot {
        server_time: 3100,
        message_num: 1,
        valid: true,
        player_state: ps,
        entities: vec![revive_ent],
        ..Snapshot::default()
    })
    .expect("revive snap");
    rt.tick_frame(
        &clipmap,
        CGameFrameInput {
            cg_time_ms: 3100,
            ..CGameFrameInput::default()
        },
    )
    .expect("revive tick");
    assert_eq!(rt.state.last_revive_time_ms, Some(3100));
}

#[test]
fn local_tick_interp_tracks_mover_without_tick_beat_jitter() {
    let mut interp = LocalTickInterp::default();
    let mut ps = PlayerState {
        client_num: 1,
        command_time: 1000,
        origin: Vec3::new(100.0, 0.0, 24.0),
        ..PlayerState::default()
    };
    let p0 = interp.sample(&ps, 1000, 0.0, 8, Vec3::ZERO, None, 0.0);
    assert!((p0.x - 100.0).abs() < 1e-4);

    // Standing still on a vehicle moving at 100 u/s (0.1 u/ms) while rendering at 250 FPS
    // (4 ms steps) with 8 ms usercmd ticks: view must track the vehicle 1:1 with zero lag.
    for &(render_ms, sub_ms, cmd_ms, prev_x, curr_x) in &[
        (1004, 0.0, 1000, 100.0, 100.4),
        (1008, 0.0, 1008, 100.4, 100.8),
        (1012, 0.5, 1008, 100.8, 101.25),
        (1016, 0.5, 1016, 101.25, 101.65),
    ] {
        ps.command_time = cmd_ms;
        ps.origin.x = curr_x;
        let step = Some((
            (Vec3::new(prev_x, 0.0, 0.0), Vec3::ZERO),
            (Vec3::new(curr_x, 0.0, 0.0), Vec3::ZERO),
        ));
        let view = interp.sample(&ps, render_ms, sub_ms, 8, Vec3::ZERO, step, 0.0);
        assert!(
            (view.x - curr_x).abs() < 1e-4,
            "render={render_ms}+{sub_ms} cmd={cmd_ms}: view={} expected={curr_x}",
            view.x
        );
    }

    // Mounted tank gunner (`EF_MOUNTEDTANK`) bypasses 1-tick pmove lag even without a step.
    ps.e_flags = EntityFlags::MOUNTEDTANK.bits() as i32;
    ps.command_time = 1024;
    ps.origin.x = 105.0;
    let mounted_view = interp.sample(&ps, 1024, 0.0, 8, Vec3::ZERO, None, 0.0);
    assert!((mounted_view.x - 105.0).abs() < 1e-4, "{mounted_view:?}");
}

#[test]
fn local_tick_interp_stair_and_uphill_steps_never_plunge_or_overshoot() {
    // 1-tick 16u stair step at 250 Hz render / 125 Hz tick: eye Z must stay continuous at
    // `alpha = 0` and glide monotonically upward over `STEP_TIME` (200 ms) while XY still
    // interpolates smoothly across the 8 ms tick.
    let mut interp = LocalTickInterp::default();
    let mut view = ViewState::default();
    let mut ps = PlayerState {
        client_num: 1,
        command_time: 1000,
        origin: Vec3::new(0.0, 0.0, 0.0),
        ..PlayerState::default()
    };
    let base = interp.sample(&ps, 1000, 0.0, 8, Vec3::ZERO, None, 0.0);
    assert!((base.z - 0.0).abs() < 1e-4);

    ps.command_time = 1008;
    ps.origin = Vec3::new(2.5, 0.0, 16.0);
    let (prev_origin, prev_cmd) = interp
        .pre_step_origin(&ps, Vec3::ZERO, None)
        .expect("cached origin");
    assert_eq!(prev_cmd, 1000);
    let dz = ps.origin.z - prev_origin.z;
    let absorbed = view.on_step(dz, 1008, 0.25, false);
    assert!((absorbed - 16.0).abs() < 1e-4);

    let v0 = interp.sample(&ps, 1008, 0.25, 8, Vec3::ZERO, None, absorbed);
    let eye0 = v0.z + view.step_and_land_offset_sub(1008, 0.25);
    assert!(
        eye0.abs() < 1e-4,
        "step start must stay continuous at 0.0, got {eye0}"
    );
    // Horizontal motion still sub-tick blends (`alpha = 0.25 / 8`).
    assert!(v0.x > 0.0 && v0.x < 0.2, "v0.x={}", v0.x);

    let v1 = interp.sample(&ps, 1012, 0.25, 8, Vec3::ZERO, None, 0.0);
    let eye1 = v1.z + view.step_and_land_offset_sub(1012, 0.25);
    assert!((eye1 - 0.32).abs() < 1e-3, "4 ms later eye1={eye1}");

    // 2-tick catch-up frame (60 Hz render / 125 Hz tick): stepping up 16u over 16 ms must not
    // plunge or overshoot `curr_origin.z`.
    let mut interp = LocalTickInterp::default();
    let mut view = ViewState::default();
    let mut ps = PlayerState {
        client_num: 1,
        command_time: 1000,
        origin: Vec3::ZERO,
        ..PlayerState::default()
    };
    let _ = interp.sample(&ps, 1000, 0.0, 8, Vec3::ZERO, None, 0.0);
    ps.command_time = 1016;
    ps.origin = Vec3::new(5.0, 0.0, 16.0);
    let absorbed = view.on_step(16.0, 1016, 0.5, false);
    let v = interp.sample(&ps, 1016, 0.5, 8, Vec3::ZERO, None, absorbed);
    let eye = v.z + view.step_and_land_offset_sub(1016, 0.5);
    assert!(
        (v.z - 16.0).abs() < 1e-4 && eye.abs() < 1e-4,
        "2-tick step v.z={} eye={eye}",
        v.z
    );

    // Uphill `EV_STEP_4` seam with exact `dz = 2.2`: zero downward dip.
    let mut interp = LocalTickInterp::default();
    let mut view = ViewState::default();
    let mut ps = PlayerState {
        client_num: 1,
        command_time: 1000,
        origin: Vec3::new(0.0, 0.0, 10.0),
        ..PlayerState::default()
    };
    let _ = interp.sample(&ps, 1000, 0.0, 8, Vec3::ZERO, None, 0.0);
    ps.command_time = 1008;
    ps.origin = Vec3::new(2.5, 0.0, 12.2);
    let absorbed = view.on_step(2.2, 1008, 0.0, false);
    let v = interp.sample(&ps, 1008, 0.0, 8, Vec3::ZERO, None, absorbed);
    let eye = v.z + view.step_and_land_offset_sub(1008, 0.0);
    assert!(
        (eye - 10.0).abs() < 1e-4,
        "uphill 2.2u seam must stay at 10.0 without dipping, got {eye}"
    );
}
