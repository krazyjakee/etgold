//! ET reinforcement waves (`g_redlimbotime` / `g_bluelimbotime`, `CS_REINFSEEDS`) and the
//! `SetTeam` / `ClientDisconnect` lifecycle around them.

use etgold_physics::PmFlags;
use etgold_physics::bg_classes::{WP_DYNAMITE, WP_LANDMINE, WP_SATCHEL};
use glam::Vec3;

use super::super::combat::MOD_SWITCHTEAM;
use super::super::ordnance::{ET_EVENTS, EV_OBITUARY, PackKind, Path, ordnance_spec};
use super::{NativeVehicleGameHost, TestBridge, duel_test_world, run_to_next_wave, test_host};
use crate::game_abi::{GameEngineBridge, GameHost};
use crate::interest::EntityTeam;
use crate::territory::TerritoryHostEvent;
use crate::vehicles::OrdnanceKind;

/// `CS_LEVEL_START_TIME`.
const CS_LEVEL_START_TIME: u16 = 11;
/// `CS_REINFSEEDS`.
const CS_REINFSEEDS: u16 = 31;

fn in_limbo(host: &NativeVehicleGameHost, cid: i32) -> bool {
    host.players[&cid].pm_ps.pm_flags.contains(PmFlags::LIMBO)
}

fn alive(host: &NativeVehicleGameHost, cid: i32) -> bool {
    host.player_health(cid).is_some_and(|h| h > 0)
}

fn owns(host: &NativeVehicleGameHost, cid: i32, kind: OrdnanceKind) -> bool {
    host.ordnance
        .live
        .iter()
        .any(|o| o.owner == cid && o.spec.kind == kind)
}

#[test]
fn limbo_players_respawn_together_on_their_team_wave_and_wounded_wait_for_a_medic() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");

    // What cgame's reinforcement countdown reads: the level start and the seeded team offsets.
    assert_eq!(bridge.get_configstring(CS_LEVEL_START_TIME), "0");
    let seeds = bridge.get_configstring(CS_REINFSEEDS);
    assert_eq!(seeds.split(' ').count(), 10, "{seeds}");
    let w = host.reinforce;
    assert_eq!((w.axis_limbo_ms, w.allies_limbo_ms), (30_000, 30_000));
    for offset in [w.axis_offset_ms, w.allies_offset_ms] {
        assert!((0..16_000).contains(&offset) && offset % 1_000 == 0);
    }

    // Slot parity: 0 and 2 are Axis, 1 is Allies.
    for cid in [0, 1, 2] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    assert_eq!(host.players[&2].team, EntityTeam::Axis);
    assert_eq!(host.players[&1].team, EntityTeam::Allies);

    // Axis deploys whenever `(offset + t - level start) % g_redlimbotime` wraps.
    let wave = host
        .next_reinforce_ms(EntityTeam::Axis, 20_000)
        .expect("axis wave");
    assert_eq!((wave + w.axis_offset_ms).rem_euclid(30_000), 0);
    let start = wave - 12_000;
    host.run_frame(start, &mut bridge).expect("start");
    host.kill_player(0, start, bridge.collision_world());
    host.kill_player(1, start, bridge.collision_world());

    let mut deployed = None;
    let mut t = start;
    while t < wave + 31_000 {
        t += 50;
        if t == start + 900 {
            // Tap out once the 800 ms `respawnTime` lock is over.
            host.tap_out(0, t);
            assert!(in_limbo(&host, 0));
        }
        if t == start + 5_000 {
            host.cmd_kill(2, t, bridge.collision_world());
            assert!(in_limbo(&host, 2));
        }
        host.run_frame(t, &mut bridge).expect("frame");
        if t >= start + 5_000 {
            assert_eq!(
                alive(&host, 0),
                alive(&host, 2),
                "one wave deploys every limbo player of the team (t = {t})"
            );
        }
        if deployed.is_none() && alive(&host, 0) {
            deployed = Some(t);
        }
    }
    assert_eq!(deployed, Some(wave), "respawned exactly on the Axis wave");
    assert_eq!(
        host.client_player_state(0).origin,
        Vec3::new(-200.0, 0.0, 24.0)
    );
    // No respawn timer: the wounded Allies body still waits for a medic or a tap out, through
    // a full Allies cycle.
    assert!(host.player_health(1).is_some_and(|h| h <= 0));
    assert!(!in_limbo(&host, 1));
}

#[test]
fn team_switch_is_a_switchteam_death_into_limbo_and_planted_dynamite_survives() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    for cid in [0, 1] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    let now = 2_000;
    host.run_frame(now, &mut bridge).expect("frame");
    // A real pick on the connect team, so leaving it afterwards is a team switch.
    bridge.set_argv(&["team", "r", "2", "0", "0"]);
    host.client_command(0, &mut bridge).expect("engineer");
    assert!(alive(&host, 0));

    {
        let world = bridge.collision_world();
        for weapon in [WP_DYNAMITE, WP_SATCHEL, WP_LANDMINE] {
            let spec = ordnance_spec(weapon).expect("ordnance spec");
            host.launch_ordnance(0, spec, 0, now, world);
        }
        host.throw_pack(0, PackKind::Health, now, world);
    }
    for o in host
        .ordnance
        .live
        .iter_mut()
        .filter(|o| o.spec.kind == OrdnanceKind::Dynamite)
    {
        // Armed with pliers on the ground; the fuse stays well past the end of the test.
        o.origin = Vec3::new(-200.0, 0.0, 0.5);
        o.path = Path::stationary(o.origin, now);
        o.armed = true;
        o.armed_at_ms = now;
        o.fuse_at_ms = Some(now + 120_000);
        o.expire_at_ms = now + 120_000;
    }
    for kind in [
        OrdnanceKind::Dynamite,
        OrdnanceKind::Satchel,
        OrdnanceKind::Landmine,
    ] {
        assert!(owns(&host, 0, kind));
    }
    assert!(host.ordnance.packs.iter().any(|p| p.owner == 0));

    host.pending_territory_events.clear();
    bridge.set_argv(&["team", "b", "2", "0", "0"]);
    host.client_command(0, &mut bridge)
        .expect("switch to allies");
    assert_eq!(host.players[&0].team, EntityTeam::Allies);
    assert!(
        in_limbo(&host, 0) && !alive(&host, 0),
        "a MOD_SWITCHTEAM death straight into limbo, no free respawn"
    );
    let ents = host.snapshot_entities();
    assert!(!ents.iter().any(|e| e.number == 0), "no corpse");
    assert!(ents.iter().any(|e| e.e_type == ET_EVENTS + EV_OBITUARY
        && e.other_entity_num == 0
        && e.event_parm == MOD_SWITCHTEAM));
    assert!(
        !host
            .pending_territory_events
            .contains(&TerritoryHostEvent::PlayerDied { client_num: 0 }),
        "a team switch costs no Conquest ticket"
    );

    // `G_ExplodeMines` + `G_FadeItems(MOD_SATCHEL)` only: the armed charge and the pack stay.
    assert!(!owns(&host, 0, OrdnanceKind::Satchel));
    assert!(!owns(&host, 0, OrdnanceKind::Landmine));
    let charge = host
        .ordnance
        .live
        .iter()
        .find(|o| o.spec.kind == OrdnanceKind::Dynamite)
        .expect("planted dynamite survives the switch");
    assert!(charge.armed && charge.team == EntityTeam::Axis);
    assert!(host.ordnance.packs.iter().any(|p| p.owner == 0));

    // Deployed by the next Allies wave at the Allies spawn.
    let wave = run_to_next_wave(&mut host, &mut bridge, 0, now);
    assert!(wave > now && alive(&host, 0));
    assert_eq!(
        host.client_player_state(0).origin,
        Vec3::new(200.0, 0.0, 24.0)
    );

    // `ClientDisconnect` follows the same rules.
    {
        let world = bridge.collision_world();
        let spec = ordnance_spec(WP_SATCHEL).expect("satchel");
        host.launch_ordnance(0, spec, 0, wave, world);
    }
    assert!(owns(&host, 0, OrdnanceKind::Satchel));
    host.client_disconnect(0, &mut bridge).expect("disconnect");
    assert!(!owns(&host, 0, OrdnanceKind::Satchel));
    assert!(
        host.ordnance
            .live
            .iter()
            .any(|o| o.spec.kind == OrdnanceKind::Dynamite && o.armed),
        "leaving the server never defuses a planted charge"
    );
}
