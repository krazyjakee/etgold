use std::collections::BTreeMap;

use etgold_net::{
    EntityState, MAX_GENTITIES, MAX_PS_EVENTS, NATIVE_MAX_GENTITIES, PlayerState, ProtocolProfile,
};
use etgold_physics::{
    GameProfile, SURF_CARPET, SURF_GRASS, SURF_GRAVEL, SURF_METAL, SURF_NOSTEPS, SURF_ROOF,
    SURF_SNOW, SURF_SPLASH, SURF_WOOD,
};
use glam::Vec3;

use crate::bg_public::{
    EF_AAGUN_ACTIVE, EF_MG42_ACTIVE, EF_MOUNTEDTANK, EF_ZOOMING, ET_AAGUN, ET_MG42_BARREL,
    ET_PLAYER,
};
use crate::classes::{PlayerClass, SK_NUM_SKILLS, SkillCategory, Team};
use crate::engine_api::{
    CGameAudioEvent, CGameHitEvent, CGameOutput, CHAN_AUTO, CHAN_BODY, CHAN_VOICE, CHAN_WEAPON,
    DecalKind, HitEventKind, PopupIcon, SND_CUTOFF_ALL, SND_PAUSABLE, ScriptSpeakerAction,
    ShotHand, VfxKind,
};
use crate::interp::InterpolatedEntity;
use crate::objectives::{ObjectiveMarker, PlayerInfo};
use crate::view::ViewHeightEvent;
use crate::weapons::{SoundSurface, WeaponAssetTable, WeaponId};

use super::muzzle::muzzle_point;
use super::popup::{PM_DESTRUCTION, PM_DYNAMITE, PM_MINES, PM_OBJECTIVE};
use super::sounds::stock_bullet_impact_sound;
use super::sounds::{bg_surface_for_footstep, sound_surface_from_flags};
use super::target_fx::DebrisMaterial;
use super::weapon_fx::explosion_vfx_scale;
use super::{
    ET_EVENTS_ETMAIN, ET_EVENTS_LEGACY, EV_EVENT_BITS, EntityEvent, EventContext, EventDispatcher,
    MeansOfDeath, PlayerEventWindow, check_playerstate_events, decode_byte_dir, game_sound,
};

mod effects;
mod sounds;
mod weapon_fx;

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
        raw_weapon: 0,
        raw_latched_weapon: 0,
        rank: 0,
        medals: 0,
        skill_levels: [0; SK_NUM_SKILLS],
        score: 0,
        ping: 0,
        kills: 0,
        deaths: 0,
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

    // The entity was already in the previous snapshot with an empty ring, so all three
    // ring events are new.
    let idle = EntityState {
        number: 1,
        weapon: WeaponId::Mp40.as_i32(),
        ..EntityState::default()
    };
    let mut out = CGameOutput::new();
    dispatcher.dispatch_entity_events(&idle, Vec3::new(10.0, 20.0, 30.0), &ctx, &mut out);
    assert!(out.is_empty());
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

/// `CG_ResetEntity`: a mover whose ring still holds its last open / close sounds must not
/// replay them when it comes back into the snapshot (phantom door sound walking past a
/// closed door), while events raised after that still play.
#[test]
fn entity_entering_the_snapshot_does_not_replay_stale_ring_events() {
    let mut dispatcher = EventDispatcher::new();
    let sound_table = test_sound_table(&[(7, "sound/movers/doors/door6_open.wav")]);
    let players = BTreeMap::new();
    let ctx = EventContext {
        sound_table: &sound_table,
        players: &players,
        server_time_ms: 60_000,
        target_effect: "",
        ..EventContext::default()
    };
    let mut door = EntityState {
        number: 300,
        e_type: crate::bg_public::ET_MOVER,
        event_sequence: 2,
        ..EntityState::default()
    };
    door.events[0] = EntityEvent::GeneralSound.as_raw();
    door.event_parms[0] = 7;
    door.events[1] = EntityEvent::GeneralSound.as_raw();
    door.event_parms[1] = 7;

    // First sight (connect, or the door entering the PVS): the ring is history.
    let mut out = CGameOutput::new();
    dispatcher.begin_entity_frame(60_000);
    dispatcher.dispatch_entity_events(&door, Vec3::ZERO, &ctx, &mut out);
    dispatcher.end_entity_frame();
    assert!(out.is_empty(), "{:?}", out.audio);

    // Out of the PVS for a frame, then back in with the same ring: still nothing.
    dispatcher.begin_entity_frame(60_050);
    dispatcher.end_entity_frame();
    dispatcher.begin_entity_frame(60_100);
    dispatcher.dispatch_entity_events(&door, Vec3::ZERO, &ctx, &mut out);
    dispatcher.end_entity_frame();
    assert!(out.is_empty(), "{:?}", out.audio);

    // The door really opens while in view: exactly that one event plays.
    door.events[2] = EntityEvent::GeneralSound.as_raw();
    door.event_parms[2] = 7;
    door.event_sequence = 3;
    dispatcher.begin_entity_frame(60_150);
    dispatcher.dispatch_entity_events(&door, Vec3::ZERO, &ctx, &mut out);
    dispatcher.end_entity_frame();
    assert_eq!(out.audio.len(), 1, "{:?}", out.audio);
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
    // Vanilla shifts from EV_JUMP (24) on, and again after EV_VENOM (62).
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
    // ETJump's own events map to safe internal equivalents rather than colliding with ET:Legacy
    // events sharing their numbers (`EV_UPHILLSTEP = 133` is ET:Legacy's `EV_PLAYER_REVIVE`),
    // and anything past the table becomes `EV_UNMAPPED`.
    for (wire, expected) in [
        (131, EntityEvent::PlayerTeleportIn),
        (132, EntityEvent::PlayerTeleportIn),
        (133, EntityEvent::Footstep),
        (134, EntityEvent::None),
        (135, EntityEvent::Footstep),
    ] {
        let internal = EntityEvent::internal_raw_from_wire(0x200 | wire, GameProfile::Etjump);
        assert_eq!(internal, 0x200 | expected.as_raw());
        assert_eq!(EntityEvent::from_raw(internal), expected);
    }
    let unmapped = EntityEvent::internal_raw_from_wire(0x200 | 136, GameProfile::Etjump);
    assert_eq!(unmapped, 0x200 | crate::events::EV_UNMAPPED);
    assert!(matches!(
        EntityEvent::from_raw(unmapped),
        EntityEvent::Unknown(_)
    ));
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
    assert_eq!(dispatcher.predictable_events[3], 16);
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
    let events: Vec<_> = dispatcher
        .drain_player_event_records()
        .map(|r| (r.event, r.parm))
        .collect();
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

/// Every sound path an output plays, with its `soundChannel_t` (`-1`: no slot / global).
fn sounds(out: &CGameOutput) -> Vec<(String, i32)> {
    out.audio
        .iter()
        .filter_map(|a| match a {
            CGameAudioEvent::ChannelSound {
                sound_path,
                channel,
                ..
            } => Some((sound_path.to_string(), *channel)),
            CGameAudioEvent::Spatial { sound_path, .. }
            | CGameAudioEvent::Global { sound_path, .. } => Some((sound_path.to_string(), -1)),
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

/// The server reuses a freed slot for an identical bullet impact (same shooter,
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

fn sounds_of(out: &CGameOutput) -> Vec<String> {
    sounds(out).into_iter().map(|(p, _)| p).collect()
}

#[test]
fn shot_records_preserve_shooter_weapon_hand_and_batched_switches() {
    // Explicit per-shot presentation records survive silent weapons, overlapping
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
fn player_revive_records_last_revive_time_only_for_viewed_client() {
    // `EV_PLAYER_REVIVE` records `last_revive_time_ms` when `ent.client_num == local`.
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
    assert_eq!(dispatcher.last_revive_time_ms, None);

    let mut local_revive = temp_event(251, EntityEvent::PlayerRevive, 1);
    local_revive.client_num = 3;
    let out_local = fire(&mut dispatcher, &ctx, &local_revive);
    assert_eq!(sounds_of(&out_local), ["sound/misc/vo_revive.wav"]);
    assert_eq!(dispatcher.last_revive_time_ms, Some(4200));
    assert_eq!(dispatcher.take_last_revive_time_ms(), Some(4200));
    assert_eq!(dispatcher.last_revive_time_ms, None);
}

#[test]
fn authoritative_pliers_build_sound_survives_prediction_eviction_and_u8_wrap() {
    const GAMESOUND_WORLD_BUILD: i32 = 11;

    let ctx = EventContext {
        game_assets: crate::game_assets::BuiltinAssets::for_dialect(GameProfile::Legacy),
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

#[test]
fn native_entity_slots_grow_lazily_and_retain_in_o1() {
    let ctx = EventContext::default();
    let mut dispatcher = EventDispatcher::new();
    assert_eq!(dispatcher.entity_seen.len(), MAX_GENTITIES);
    assert_eq!(dispatcher.last_single_event.slots.len(), MAX_GENTITIES);

    let fire_ent = |number: i32| EntityState {
        number,
        weapon: WeaponId::Mp40.as_i32(),
        event: EntityEvent::FireWeapon.as_raw(),
        ..EntityState::default()
    };

    // Classic entity (< 1024) keeps dense storage compact at MAX_GENTITIES.
    dispatcher.begin_entity_frame(1000);
    let out = fire(&mut dispatcher, &ctx, &fire_ent(100));
    assert!(!out.audio.is_empty());
    dispatcher.end_entity_frame();
    assert_eq!(dispatcher.entity_seen.len(), MAX_GENTITIES);
    assert_eq!(dispatcher.last_single_event.slots.len(), MAX_GENTITIES);

    // Native entities >= 1024 grow dense slots lazily to NATIVE_MAX_GENTITIES without using extra.
    dispatcher.begin_entity_frame(1050);
    for num in [1024, 4096, 8191] {
        let out = fire(&mut dispatcher, &ctx, &fire_ent(num));
        assert!(!out.audio.is_empty(), "entity {num} should fire");
    }
    dispatcher.end_entity_frame();
    assert_eq!(dispatcher.entity_seen.len(), NATIVE_MAX_GENTITIES);
    assert_eq!(
        dispatcher.last_single_event.slots.len(),
        NATIVE_MAX_GENTITIES
    );
    assert!(dispatcher.last_single_event.extra.is_empty());
    assert!(dispatcher.extra_seen.is_empty());

    // Repeated frame with same Native entities deduplicates cleanly.
    dispatcher.begin_entity_frame(1100);
    for num in [1024, 4096, 8191] {
        let out = fire(&mut dispatcher, &ctx, &fire_ent(num));
        assert!(out.audio.is_empty(), "entity {num} must deduplicate");
    }
    dispatcher.end_entity_frame();

    // Omitting entity 4096 for one frame resets its slot so it fires again on re-entry.
    dispatcher.begin_entity_frame(1150);
    let _ = fire(&mut dispatcher, &ctx, &fire_ent(1024));
    let _ = fire(&mut dispatcher, &ctx, &fire_ent(8191));
    dispatcher.end_entity_frame();

    dispatcher.begin_entity_frame(1200);
    assert!(
        !fire(&mut dispatcher, &ctx, &fire_ent(4096))
            .audio
            .is_empty(),
        "re-entering native entity must fire again after slot reset"
    );
    dispatcher.end_entity_frame();

    // Out-of-range entity numbers use the HashSet-backed extra map and retain/evict in O(1).
    dispatcher.begin_entity_frame(1250);
    let _ = fire(&mut dispatcher, &ctx, &fire_ent(-5));
    let _ = fire(&mut dispatcher, &ctx, &fire_ent(9000));
    dispatcher.end_entity_frame();
    assert!(dispatcher.last_single_event.extra.contains_key(&-5));
    assert!(dispatcher.last_single_event.extra.contains_key(&9000));

    dispatcher.begin_entity_frame(1300);
    let _ = fire(&mut dispatcher, &ctx, &fire_ent(-5));
    dispatcher.end_entity_frame();
    assert!(dispatcher.last_single_event.extra.contains_key(&-5));
    assert!(!dispatcher.last_single_event.extra.contains_key(&9000));
}
