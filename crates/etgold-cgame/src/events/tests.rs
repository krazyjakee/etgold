use std::collections::BTreeMap;

use etgold_net::{EntityState, MAX_PS_EVENTS, PlayerState, ProtocolProfile};
use etgold_physics::{
    GameProfile, SURF_CARPET, SURF_GRASS, SURF_GRAVEL, SURF_METAL, SURF_NOSTEPS, SURF_ROOF,
    SURF_SNOW, SURF_SPLASH, SURF_WOOD,
};
use glam::Vec3;

use super::dispatch::*;
use super::muzzle::*;
use super::sounds::*;
use super::target_fx::*;
use super::types::*;
use crate::classes::SkillCategory;
use crate::classes::{PlayerClass, SK_NUM_SKILLS, Team};
use crate::engine_api::*;
use crate::entity_const::*;
use crate::interp::InterpolatedEntity;
use crate::objectives::{ObjectiveMarker, PlayerInfo};
use crate::view::ViewHeightEvent;
use crate::weapons::{SoundSurface, WeaponAssetTable, WeaponId};

fn test_player(client_num: i32, name: &str) -> PlayerInfo {
    PlayerInfo {
        client_num,
        name: name.to_owned(),
        clean_name: name.to_owned(),
        team: Team::Allies,
        class: PlayerClass::Soldier,
        latched_class: PlayerClass::Soldier,
        weapon: WeaponId::None,
        latched_weapon: WeaponId::None,
        rank: 0,
        medals: 0,
        skill_levels: [0; SK_NUM_SKILLS],
        score: 0,
        ping: 0,
        disguised_name: None,
        disguised_rank: 0,
        fireteam_id: None,
        character: None,
    }
}

fn test_sound_table(entries: &[(usize, &str)]) -> Vec<Option<String>> {
    let mut table = Vec::new();
    for &(idx, path) in entries {
        if idx >= table.len() {
            table.resize_with(idx + 1, || None);
        }
        table[idx] = Some(path.to_owned());
    }
    table
}

#[test]
fn event_dispatcher_decodes_combat_sound_and_obituary_without_duplicates() {
    let mut dispatcher = EventDispatcher::new();
    let sound_table = test_sound_table(&[(5, "sound/vo/axis/hq_dynamite_planted.wav")]);
    let mut players = BTreeMap::new();
    players.insert(1, test_player(1, "Hans"));
    players.insert(2, test_player(2, "Ryan"));
    let ctx = EventContext {
        sound_table: &sound_table,
        players: &players,
        server_time_ms: 12_000,
        target_effect: "",
        ..EventContext::default()
    };

    // 1. Fire weapon + global sound + obituary in entity event ring.
    let mut ent = EntityState {
        number: 1,
        weapon: WeaponId::Mp40.as_i32(),
        other_entity_num: 2,
        other_entity_num2: 1,
        event: EntityEvent::FireWeapon.as_raw() | 0x100,
        event_sequence: 3,
        ..EntityState::default()
    };
    ent.events[0] = EntityEvent::GlobalSound.as_raw();
    ent.event_parms[0] = 5;
    ent.events[1] = EntityEvent::Obituary.as_raw();
    ent.event_parms[1] = MeansOfDeath::Mp40.as_i32(); // MOD_MP40 = 8
    ent.events[2] = EntityEvent::MortarImpact.as_raw();
    ent.event_parms[2] = 0;

    let mut out = CGameOutput::new();
    dispatcher.dispatch_entity_events(&ent, Vec3::new(10.0, 20.0, 30.0), &ctx, &mut out);

    // Fire + global sound; `EV_MORTAR_IMPACT` only marks the shot (no sound, blast VFX,
    // scorch decal, or light — actual blast comes from `EV_MISSILE_MISS`).
    assert_eq!(out.audio.len(), 2, "{:?}", out.audio);
    assert!(out.vfx.iter().any(|v| v.kind == VfxKind::MuzzleFlash));
    assert!(!out.vfx.iter().any(|v| v.kind == VfxKind::MortarBlast));
    assert!(!out.decals.iter().any(|d| d.kind == DecalKind::BlastScorch));
    assert_eq!(out.lights.len(), 1);
    assert_eq!(out.kill_feed.len(), 1);
    assert_eq!(out.kill_feed[0].attacker_name.as_deref(), Some("Hans"));
    assert_eq!(out.kill_feed[0].victim_name, "Ryan");
    assert_eq!(out.kill_feed[0].means_of_death, MeansOfDeath::Mp40);
    assert!(!out.kill_feed[0].headshot);
    assert_eq!(out.kill_feed[0].weapon, WeaponId::Mp40);

    // 2. Re-dispatching identical snapshot state emits zero duplicate events!
    let mut out_dup = CGameOutput::new();
    dispatcher.dispatch_entity_events(&ent, Vec3::new(10.0, 20.0, 30.0), &ctx, &mut out_dup);
    assert!(out_dup.is_empty());
}

fn names_ctx<'a>(
    sound_table: &'a Vec<Option<String>>,
    players: &'a BTreeMap<i32, PlayerInfo>,
) -> EventContext<'a> {
    EventContext {
        sound_table,
        players,
        server_time_ms: 34_000,
        target_effect: "",
        ..EventContext::default()
    }
}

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
        CGameAudioEvent::Spatial { sound_path, entity_num: Some(7), .. } if sound_path == expected
    )));
    assert!(out.vfx.iter().any(|v| v.kind == VfxKind::MuzzleFlash));
}

#[test]
fn ev_obituary_temp_entity_decodes_victim_attacker_and_mod() {
    // Synthetic `G_TempEntity(EV_OBITUARY)` as etlded sends it (g_combat.c `player_die`):
    // eType = ET_EVENTS + EV_OBITUARY, otherEntityNum = victim, otherEntityNum2 = attacker,
    // eventParm = meansOfDeath_t.
    let sounds = Vec::new();
    let mut players = BTreeMap::new();
    players.insert(3, test_player(3, "Victim"));
    players.insert(9, test_player(9, "Attacker"));
    let ctx = names_ctx(&sounds, &players);

    // EV_OBITUARY is 68 on ET:Legacy and 70 on vanilla (after EV_JUMP and EV_VENOM).
    for (profile, et_events, obituary) in [
        (ProtocolProfile::EtLegacy, ET_EVENTS_LEGACY, 68),
        (ProtocolProfile::Et260b, ET_EVENTS_ETMAIN, 70),
    ] {
        let mut dispatcher = EventDispatcher::with_profile(profile);
        let ent = EntityState {
            number: 200,
            e_type: et_events + obituary,
            other_entity_num: 3,
            other_entity_num2: 9,
            event_parm: 50, // MOD_K43
            loop_sound: 1,  // headshot
            weapon: WeaponId::K43.as_i32(),
            ..EntityState::default()
        };
        let mut out = CGameOutput::new();
        dispatcher.dispatch_entity_events(&ent, Vec3::ZERO, &ctx, &mut out);

        assert_eq!(out.kill_feed.len(), 1, "{profile:?}");
        let kill = &out.kill_feed[0];
        assert_eq!(kill.victim_client_num, 3);
        assert_eq!(kill.victim_name, "Victim");
        assert_eq!(kill.attacker_client_num, Some(9));
        assert_eq!(kill.attacker_name.as_deref(), Some("Attacker"));
        assert_eq!(kill.means_of_death, MeansOfDeath::K43);
        assert_eq!(kill.means_of_death.reference_name(), Some("MOD_K43"));
        assert_eq!(kill.means_of_death.display_name(), "K43");
        assert!(!kill.is_suicide);
        assert_eq!(kill.timestamp_ms, 34_000);
        assert!(kill.headshot);
        assert_eq!(kill.weapon, WeaponId::K43);
        // The obituary is only reported through the kill feed, not as a popup alert.
        assert!(out.alerts.is_empty());

        // Temp events fire exactly once while the entity persists across snapshots.
        let mut dup = CGameOutput::new();
        dispatcher.dispatch_entity_events(&ent, Vec3::ZERO, &ctx, &mut dup);
        assert!(dup.is_empty());
    }
}

#[test]
fn obituary_mod_values_follow_bg_public() {
    assert_eq!(MeansOfDeath::from_i32(1), MeansOfDeath::Machinegun);
    assert_eq!(MeansOfDeath::from_i32(5), MeansOfDeath::Knife);
    assert_eq!(MeansOfDeath::from_i32(8), MeansOfDeath::Mp40);
    assert_eq!(MeansOfDeath::from_i32(67), MeansOfDeath::Unknown(67));
    assert_eq!(MeansOfDeath::ALL.len(), 67); // MOD_NUM_MODS
}

#[test]
fn protocol_profile_hook_limits_legacy_only_events() {
    assert_eq!(
        EntityEvent::from_raw_for_profile(129, ProtocolProfile::Et260b),
        EntityEvent::MedicCall
    );
    assert_eq!(
        EntityEvent::from_raw_for_profile(130, ProtocolProfile::Et260b),
        EntityEvent::Unknown(130)
    );
    // #306: vanilla shifts from EV_JUMP (24) on, and again after EV_VENOM (62).
    for (wire, ev) in [
        (23, EntityEvent::FallDmg50),
        (24, EntityEvent::Jump),
        (25, EntityEvent::WaterTouch),
        (40, EntityEvent::FireWeapon),
        (58, EntityEvent::BulletHitWall),
        (62, EntityEvent::Venom),
        (63, EntityEvent::Bullet),
        (69, EntityEvent::Death3),
        (70, EntityEvent::Obituary),
        (71, EntityEvent::StopStreamingSound),
        (126, EntityEvent::PopupMessage),
        (24 | EV_EVENT_BITS, EntityEvent::Jump),
    ] {
        assert_eq!(
            EntityEvent::from_raw_for_profile(wire, ProtocolProfile::Et260b),
            ev,
            "vanilla {wire}"
        );
    }
    // Vanilla-only events are unknown on ET:Legacy servers; the internal table keeps them.
    assert_eq!(
        EntityEvent::from_raw_for_profile(65, ProtocolProfile::EtLegacy),
        EntityEvent::Unknown(65)
    );
    assert_eq!(EntityEvent::from_raw(65), EntityEvent::Death1);
    assert_eq!(
        EntityEvent::internal_raw_from_wire(0x100 | 70, GameProfile::Etmain),
        0x100 | 68
    );
    assert_eq!(
        EntityEvent::internal_raw_from_wire(24, GameProfile::Etmain),
        EntityEvent::Jump.as_raw()
    );
    assert_eq!(
        EntityEvent::internal_raw_from_wire(70, GameProfile::Legacy),
        70
    );
    assert_eq!(
        EntityEvent::from_raw_for_profile(128, ProtocolProfile::EtLegacy),
        EntityEvent::ShoveSound
    );
    assert_eq!(
        EntityEvent::from_raw_for_profile(133, ProtocolProfile::EtLegacy),
        EntityEvent::PlayerRevive
    );
    assert_eq!(
        EntityEvent::from_raw_for_profile(134, ProtocolProfile::EtLegacy),
        EntityEvent::Unknown(134)
    );
}

fn window(seq: i32, events: [i32; MAX_PS_EVENTS]) -> PlayerEventWindow {
    PlayerEventWindow {
        client_num: 0,
        event_sequence: seq,
        events,
        event_parms: [0; MAX_PS_EVENTS],
        weapon: 0,
    }
}

#[test]
fn predictable_events_fire_once_and_reissue_server_corrections() {
    // Predicted footstep (seq 0) and landing (seq 1).
    let ops = window(0, [0; 4]);
    let ps = window(2, [1, 16, 0, 0]);
    let (ev, len) = check_playerstate_events(&ps, &ops);
    assert_eq!(&ev[..len], &[(0, 1, 0), (1, 16, 0)]);

    // Re-predicting the same commands from an older snapshot yields the same window:
    // nothing fires again.
    assert_eq!(check_playerstate_events(&ps, &ps).1, 0);

    // The server says seq 1 was a fall-damage landing instead: reissued once.
    let corrected = window(2, [1, 20, 0, 0]);
    let (ev, len) = check_playerstate_events(&corrected, &ps);
    assert_eq!(&ev[..len], &[(1, 20, 0)]);
    assert_eq!(check_playerstate_events(&corrected, &corrected).1, 0);
}

#[test]
fn dispatcher_primes_on_first_state_and_counts_issued_events() {
    let sounds = Vec::new();
    let players = BTreeMap::new();
    let ctx = EventContext {
        sound_table: &sounds,
        players: &players,
        server_time_ms: 0,
        target_effect: "",
        ..EventContext::default()
    };
    let mut dispatcher = EventDispatcher::new();
    let mut ps = PlayerState {
        event_sequence: 3,
        events: [1, 1, 1, 0],
        ..PlayerState::default()
    };
    let mut out = CGameOutput::new();
    dispatcher.dispatch_player_events(&ps, &ctx, &mut out);
    assert_eq!(
        dispatcher.issued_player_event_count(),
        0,
        "first state only primes"
    );

    ps.event_sequence = 4;
    ps.events[3] = 16;
    dispatcher.dispatch_player_events(&ps, &ctx, &mut out);
    dispatcher.dispatch_player_events(&ps, &ctx, &mut out);
    assert_eq!(dispatcher.issued_player_event_count(), 1);
    assert_eq!(dispatcher.predictable_event(3), 16);
}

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
        out.audio
            .iter()
            .any(|a| matches!(a, CGameAudioEvent::Spatial { sound_path, .. } if sound_path == path))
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
        let shakes = dispatcher.take_shakes();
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
fn step_events_are_silent_and_drive_view_smoothing() {
    let sounds = Vec::new();
    let names = BTreeMap::new();
    let ctx = names_ctx(&sounds, &names);
    let mut dispatcher = EventDispatcher::new();
    let mut ps = PlayerState::default();
    let mut out = CGameOutput::new();
    dispatcher.dispatch_player_events(&ps, &ctx, &mut out);
    ps.events[0] = EntityEvent::Step12.as_raw();
    ps.event_sequence = 1;
    dispatcher.dispatch_player_events(&ps, &ctx, &mut out);
    assert!(
        out.audio.is_empty(),
        "no phantom stone footsteps: {:?}",
        out.audio
    );
    let events = dispatcher.take_player_events();
    assert_eq!(events, vec![(EntityEvent::Step12, 0)]);
    assert_eq!(
        events[0].0.view_height_event(),
        Some(ViewHeightEvent::Step(12))
    );
    assert_eq!(
        EntityEvent::FallShort.view_height_event(),
        Some(ViewHeightEvent::Land(-8))
    );
    assert_eq!(
        EntityEvent::FallDmg15.view_height_event(),
        Some(ViewHeightEvent::Land(-16))
    );
    assert_eq!(
        EntityEvent::FallDmg50.view_height_event(),
        Some(ViewHeightEvent::Land(-24))
    );
    assert_eq!(EntityEvent::FallNdie.view_height_event(), None);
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
            if sound_path == "sound/weapons/sten/sten_heat.wav"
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
            if sound_path == "sound/chat/axis/medic.wav"
    )));
    assert!(out_allies.audio.iter().any(|a| matches!(
        a,
        CGameAudioEvent::ChannelSound { sound_path, .. }
            if sound_path == "sound/chat/allies/medic.wav"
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
            if sound_path == "sound/world/boardbreak.wav"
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
        dispatcher.take_shakes(),
        vec![(Vec3::new(1.0, 2.0, 3.0), 512)]
    );
}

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

/// Every sound path an output plays, with its `soundChannel_t` (`-1`: no slot / global).
fn sounds(out: &CGameOutput) -> Vec<(String, i32)> {
    out.audio
        .iter()
        .filter_map(|a| match a {
            CGameAudioEvent::ChannelSound {
                sound_path,
                channel,
                ..
            } => Some((sound_path.clone(), *channel)),
            CGameAudioEvent::Spatial { sound_path, .. }
            | CGameAudioEvent::Global { sound_path, .. } => Some((sound_path.clone(), -1)),
            _ => None,
        })
        .collect()
}

fn fire(
    dispatcher: &mut EventDispatcher,
    ctx: &EventContext<'_>,
    ent: &EntityState,
) -> CGameOutput {
    let mut out = CGameOutput::new();
    dispatcher.dispatch_entity_events(ent, ent.origin, ctx, &mut out);
    out
}

fn temp_event(number: i32, event: EntityEvent, parm: i32) -> EntityState {
    EntityState {
        number,
        e_type: ET_EVENTS_LEGACY + event.as_raw(),
        event_parm: parm,
        ..EntityState::default()
    }
}

/// #267: the server reuses a freed slot for an identical bullet impact (same shooter,
/// same direction byte); it must fire again once the slot was absent from a snapshot,
/// while a temp entity that persists across snapshots fires once.
#[test]
fn identical_temp_events_in_a_reused_slot_fire_again() {
    let sounds = Vec::new();
    let players = BTreeMap::new();
    let ctx = names_ctx(&sounds, &players);
    let mut dispatcher = EventDispatcher::new();
    let mut bullet = temp_event(200, EntityEvent::BulletHitWall, 12);
    bullet.other_entity_num = 3;
    let frame = |d: &mut EventDispatcher, snap_time: i32, ents: &[&EntityState]| {
        d.begin_entity_frame(snap_time);
        let fired = ents
            .iter()
            .filter(|e| !fire(d, &ctx, e).decals.is_empty())
            .count();
        d.end_entity_frame();
        fired
    };

    assert_eq!(frame(&mut dispatcher, 1000, &[&bullet]), 1);
    // Same entity persisting (two frames of one snapshot, then the next snapshot).
    assert_eq!(frame(&mut dispatcher, 1000, &[&bullet]), 0);
    assert_eq!(frame(&mut dispatcher, 1050, &[&bullet]), 0);
    // Freed: the slot is missing from a snapshot, then reused for the same event.
    assert_eq!(frame(&mut dispatcher, 1100, &[]), 0);
    assert_eq!(frame(&mut dispatcher, 2200, &[&bullet]), 1);
    assert_eq!(frame(&mut dispatcher, 2250, &[&bullet]), 0);

    // The empty snapshot was lost: `G_Spawn` reuses no slot within 1000 ms, so the same
    // key that much later is a new event.
    assert_eq!(frame(&mut dispatcher, 3200, &[&bullet]), 1);
    assert_eq!(frame(&mut dispatcher, 3500, &[&bullet]), 0);
}

#[test]
fn global_team_and_client_sounds_only_reach_their_team_and_client() {
    // #271: `EV_GLOBAL_TEAM_SOUND` plays for `es->teamNum == viewed team`,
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

fn sounds_of(out: &CGameOutput) -> Vec<String> {
    sounds(out).into_iter().map(|(p, _)| p).collect()
}

#[test]
fn legacy_sound_indices_skip_the_cached_game_sounds() {
    let sounds = test_sound_table(&[(2, "sound/world/alarm.wav")]);
    assert_eq!(game_sound(&sounds, false, 2), Some("sound/world/alarm.wav"));
    // ET:Legacy `G_SoundIndex` = slot + `GAMESOUND_MAX`; lower indices are cached sounds.
    assert_eq!(game_sound(&sounds, true, 16), Some("sound/world/alarm.wav"));
    assert_eq!(
        game_sound(&sounds, true, 8),
        Some("sound/misc/vo_revive.wav")
    );
    assert_eq!(game_sound(&sounds, true, 0), None, "GAMESOUND_BLANK");
    assert_eq!(game_sound(&sounds, true, 2), Some("sound/player/gurp2.wav"));
}

#[test]
fn popup_messages_decode_objective_names_and_hq_voice() {
    // #271: `effect1Time` type, `effect2Time` action, `effect3Time` `CS_OID_TRIGGERS`.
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
    // #271: `G_GlobalClientEvent` (`density`: 0 denied, 1 abort, 2 firing); the text is HQ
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
            if sound_path == "axis_hq_ffe"
    ));
    let mut air = temp_event(121, EntityEvent::AirstrikeMessage, 0);
    air.density = 1;
    let out = fire(&mut dispatcher, &ctx, &air);
    assert!(matches!(
        &out.audio[..],
        [CGameAudioEvent::Global { sound_path, .. }] if sound_path == "axis_hq_airstrike_abort"
    ));
}

#[test]
fn movement_sounds_take_cg_event_channels_variants_and_surfaces() {
    // #292 / #295: footsteps on `CHAN_BODY` cycle four clips (never the same twice in a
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
    }
    let out = fire(
        &mut dispatcher,
        &ctx,
        &temp_event(200, EntityEvent::GibPlayer, 0),
    );
    assert!(matches!(
        &out.audio[..],
        [CGameAudioEvent::Spatial { sound_path, entity_num: None, .. }]
            if sound_path == "sound/player/gib.wav"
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
    // #291: `.weap` `flashSound` variants, `lastShotSound`, `flashEchoSound` far away,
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
            if sound_path == "sound/weapons/mp40/mp40_reload_fast.wav"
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
fn bullets_play_surface_impact_sounds() {
    // #291: `CG_Bullet` impact clips at `es->pos.trBase` (stone for flesh / default).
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
fn byte_dirs_follow_q_math_and_explosions_scale_by_weapon() {
    // #266: `ByteToDir` (`bytedirs[5]` = +Z, out of range = zero).
    assert_eq!(decode_byte_dir(5), Vec3::Z);
    assert!((decode_byte_dir(0) - Vec3::new(-0.525731, 0.0, 0.850651)).length() < 1e-6);
    assert_eq!(decode_byte_dir(162), Vec3::ZERO);
    assert_eq!(decode_byte_dir(-1), Vec3::ZERO);
    // #270: blast sizes for the client's explosion kinds.
    let scale = |event, weapon: WeaponId| explosion_vfx_scale(event, weapon.as_i32());
    assert_eq!(
        scale(EntityEvent::MissileMiss, WeaponId::GrenadeLauncher),
        1.0
    );
    assert_eq!(scale(EntityEvent::MissileMiss, WeaponId::Dynamite), 1.75);
    assert_eq!(scale(EntityEvent::MissileMiss, WeaponId::Mortar), 2.0);
    assert_eq!(scale(EntityEvent::MissileMissLarge, WeaponId::None), 2.25);
}

#[test]
fn grenade_bounce_and_impacts_use_weap_surface_tables() {
    // #398: `BG_SurfaceForFootstep` -> `CG_GetSoundSurfaceIndex` against `.weap` tables.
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
    // #406: `EV_MORTAR_IMPACT` / `EV_MORTAR_MISS` only mark the HUD; no VFX, decal, or light.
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
fn change_weapon_2_resolves_switch_sound_on_alternate_weapon() {
    // #409: `PM_BeginWeaponChange` emits `EV_CHANGE_WEAPON_2` while `es.weapon` is outgoing.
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
    // #410: `EV_ITEM_PICKUP` / `EV_GLOBAL_ITEM_PICKUP` look up `ItemDef::pickup_sound`.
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

#[test]
fn fire_weapon_while_ef_zooming_suppresses_muzzle_flash_brass_and_light() {
    // #411: artillery calls through binoculars (`EF_ZOOMING`) emit no gun audio, VFX, or light.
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
fn shot_records_preserve_shooter_weapon_hand_and_batched_switches() {
    // #387: explicit per-shot presentation records survive silent weapons, overlapping
    // shooters at one origin, consecutive akimbo hands, batched weapon switches, and
    // artillery requests (`eventParm != 0`).
    let ctx = EventContext::default();
    let mut dispatcher = EventDispatcher::new();
    let shared_origin = Vec3::new(100.0, 200.0, 24.0);

    // Silent weapon (`WP_PLIERS`) and overlapping shooter at the exact same origin.
    let mut out = CGameOutput::new();
    let silent = EntityState {
        number: 4,
        weapon: WeaponId::Pliers.as_i32(),
        event: EntityEvent::FireWeapon.as_raw() | 0x100,
        ..EntityState::default()
    };
    let rifle = EntityState {
        number: 5,
        weapon: WeaponId::Kar98.as_i32(),
        event: EntityEvent::FireWeapon.as_raw() | 0x100,
        ..EntityState::default()
    };
    dispatcher.dispatch_entity_events(&silent, shared_origin, &ctx, &mut out);
    dispatcher.dispatch_entity_events(&rifle, shared_origin, &ctx, &mut out);
    assert_eq!(out.shots.len(), 2);
    assert_eq!(out.shots[0].shooter_entity_num, 4);
    assert_eq!(out.shots[0].weapon, WeaponId::Pliers);
    assert_eq!(out.shots[0].hand, ShotHand::Main);
    assert_eq!(out.shots[1].shooter_entity_num, 5);
    assert_eq!(out.shots[1].weapon, WeaponId::Kar98);

    // Prime local playerstate on MP40, then batch `[FireWeapon, ChangeWeapon]` while the
    // final `ps.weapon` is already Luger -> the shot must retain MP40 audio & shot record.
    let mut ps = PlayerState {
        client_num: 1,
        weapon: WeaponId::Mp40.as_i32(),
        origin: shared_origin,
        event_sequence: 10,
        ..PlayerState::default()
    };
    let mut prime = CGameOutput::new();
    dispatcher.dispatch_player_events(&ps, &ctx, &mut prime);

    ps.weapon = WeaponId::Luger.as_i32();
    ps.events[10 & 3] = EntityEvent::FireWeapon.as_raw();
    ps.events[11 & 3] = EntityEvent::ChangeWeapon.as_raw();
    ps.event_sequence = 12;
    let mut batched = CGameOutput::new();
    dispatcher.dispatch_player_events(&ps, &ctx, &mut batched);
    assert_eq!(batched.shots.len(), 1);
    assert_eq!(batched.shots[0].weapon, WeaponId::Mp40);
    assert!(
        sounds_of(&batched)
            .iter()
            .any(|s| s.contains("mp40_fire.wav")),
        "batched shot must use pre-switch MP40 fire sound, got {:?}",
        sounds_of(&batched)
    );
    let recs: Vec<_> = dispatcher.drain_player_event_records().collect();
    assert_eq!(recs.len(), 2);
    assert_eq!(
        (recs[0].event, recs[0].weapon),
        (EntityEvent::FireWeapon, WeaponId::Mp40.as_i32())
    );

    // Consecutive akimbo shots in both hands (`EV_FIRE_WEAPON` then `EV_FIRE_WEAPONB`) in
    // one batch preserve both hands in order.
    ps.weapon = WeaponId::AkimboLuger.as_i32();
    ps.events[12 & 3] = EntityEvent::FireWeapon.as_raw();
    ps.events[13 & 3] = EntityEvent::FireWeaponB.as_raw();
    ps.event_sequence = 14;
    let mut akimbo = CGameOutput::new();
    dispatcher.dispatch_player_events(&ps, &ctx, &mut akimbo);
    assert_eq!(akimbo.shots.len(), 2);
    assert_eq!(akimbo.shots[0].hand, ShotHand::Main);
    assert_eq!(akimbo.shots[1].hand, ShotHand::AkimboLeft);
    let _ = dispatcher.drain_player_event_records().count();

    // Field Ops binocular artillery request (`eventParm != 0`) gates BEFORE shot record and
    // player event log.
    ps.events[14 & 3] = EntityEvent::FireWeapon.as_raw();
    ps.event_parms[14 & 3] = 1;
    ps.event_sequence = 15;
    let mut arty = CGameOutput::new();
    dispatcher.dispatch_player_events(&ps, &ctx, &mut arty);
    assert!(arty.shots.is_empty());
    assert!(arty.audio.is_empty());
    assert!(arty.vfx.is_empty());
    assert_eq!(dispatcher.drain_player_event_records().count(), 0);
}

#[test]
fn mounted_mg42_tank_and_aagun_muzzle_points_and_browning_audio() {
    // #399: tracers originate at the barrel tip / AA barrel / tank flash, and Browning tanks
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
fn flamethrower_effect_uses_apos_tr_base_euler_angles() {
    // #401: `EV_FLAMETHROWER_EFFECT` aims along `ent.apos.tr_base` Euler orientation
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
fn player_revive_records_last_revive_time_only_for_viewed_client() {
    // #395: `EV_PLAYER_REVIVE` records `last_revive_time_ms` when `ent.client_num == local`.
    let mut dispatcher = EventDispatcher::new();
    let ctx = EventContext {
        local_client_num: 3,
        server_time_ms: 4200,
        ..EventContext::default()
    };

    let mut other_revive = temp_event(250, EntityEvent::PlayerRevive, 1);
    other_revive.client_num = 5;
    let out_other = fire(&mut dispatcher, &ctx, &other_revive);
    assert_eq!(sounds_of(&out_other), ["sound/misc/vo_revive.wav"]);
    assert_eq!(dispatcher.last_revive_time_ms(), None);

    let mut local_revive = temp_event(251, EntityEvent::PlayerRevive, 1);
    local_revive.client_num = 3;
    let out_local = fire(&mut dispatcher, &ctx, &local_revive);
    assert_eq!(sounds_of(&out_local), ["sound/misc/vo_revive.wav"]);
    assert_eq!(dispatcher.last_revive_time_ms(), Some(4200));
    assert_eq!(dispatcher.take_last_revive_time_ms(), Some(4200));
    assert_eq!(dispatcher.last_revive_time_ms(), None);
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
fn authoritative_pliers_build_sound_survives_prediction_eviction_and_u8_wrap() {
    const GAMESOUND_WORLD_BUILD: i32 = 11;

    let ctx = EventContext {
        legacy_game_sounds: true,
        ..EventContext::default()
    };
    let mut dispatcher = EventDispatcher::new();

    // Prime both authoritative and predicted cursors near the 8-bit wire wraparound.
    let mut auth = PlayerState {
        client_num: 2,
        weapon: WeaponId::Pliers.as_i32(),
        event_sequence: 254,
        ..PlayerState::default()
    };
    let mut prime = CGameOutput::new();
    dispatcher.dispatch_authoritative_player_events(&auth, &ctx, &mut prime);
    dispatcher.dispatch_player_events(&auth, &ctx, &mut prime);
    assert!(prime.audio.is_empty());

    // Server `TryConstructing` appends `EV_FIRE_WEAPON` (254) and
    // `EV_GENERAL_SOUND(GAMESOUND_WORLD_BUILD)` (255), wrapping `eventSequence` to 0 on wire.
    auth.events[254 & 3] = EntityEvent::FireWeapon.as_raw();
    auth.events[255 & 3] = EntityEvent::GeneralSound.as_raw();
    auth.event_parms[255 & 3] = GAMESOUND_WORLD_BUILD;
    auth.event_sequence = 0;

    // Client prediction replays 4 unacknowledged 50 ms `WP_PLIERS` shots on top of `auth`,
    // evicting slot `255 & 3` from `predicted.events[]` completely.
    let mut predicted = auth.clone();
    for seq in 0..4_i32 {
        predicted.events[(seq as usize) & 3] = EntityEvent::FireWeapon.as_raw();
        predicted.event_parms[(seq as usize) & 3] = 0;
    }
    predicted.event_sequence = 4;

    let mut evicted_out = CGameOutput::new();
    dispatcher.dispatch_authoritative_player_events(&auth, &ctx, &mut evicted_out);
    dispatcher.dispatch_player_events(&predicted, &ctx, &mut evicted_out);
    assert_eq!(
        sounds_of(&evicted_out),
        ["sound/world/build.wav"],
        "authoritative repair sound must play when predicted pliers shots evict it"
    );

    // Low-ping case: `EV_MG42_FIXED` survives into `predicted.events[]` and must play once
    // (no duplicate across authoritative + predicted dispatch).
    auth.events[0] = EntityEvent::FireWeapon.as_raw();
    auth.events[1] = EntityEvent::Mg42Fixed.as_raw();
    auth.event_parms[1] = 0;
    auth.event_sequence = 2;

    let mut survived = auth.clone();
    survived.events[2] = EntityEvent::FireWeapon.as_raw();
    survived.event_sequence = 3;

    let mut low_ping_out = CGameOutput::new();
    dispatcher.dispatch_authoritative_player_events(&auth, &ctx, &mut low_ping_out);
    dispatcher.dispatch_player_events(&survived, &ctx, &mut low_ping_out);
    assert_eq!(
        sounds_of(&low_ping_out),
        ["sound/world/mg_constructed.wav"],
        "server-only event surviving prediction must play exactly once"
    );

    // `check_playerstate_events` handles 8-bit `255 -> 0` wraparound and parm overrides.
    let ops = window(255, [39, 39, 39, 39]);
    let mut wrapped = window(1, [50, 39, 39, 39]);
    wrapped.event_parms[0] = GAMESOUND_WORLD_BUILD;
    let (ev, len) = check_playerstate_events(&wrapped, &ops);
    assert_eq!(
        &ev[..len],
        &[(255, 39, 0), (256, 50, GAMESOUND_WORLD_BUILD)]
    );
}
