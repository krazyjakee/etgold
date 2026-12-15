//! ET:Legacy projectile physics and fire-support limits on the Native host (#61, #54, #60,
//! #37-#40, #42): `G_BounceMissile` bounces off players, rifle grenades arming after 750 ms,
//! direct missile impact damage, mortar shells re-entering through the sky, and the per-team
//! airstrike / artillery budgets with their HQ refusals.

use etgold_bsp::{
    EGW_FORMAT_VERSION, EgwHeightfieldTile, EgwHeightfieldTileData, EgwManifest, EgwSunLight,
};
use etgold_physics::bg_classes::{
    PC_FIELDOPS, WP_GPG40, WP_GRENADE_LAUNCHER, WP_MORTAR_SET, WP_PANZERFAUST, WP_SMOKE_MARKER,
};
use etgold_physics::{EgwCollisionWorld, EgwHeightfieldData, SURF_NOIMPACT, SURF_SKY};
use glam::Vec3;

use super::super::combat::{Blast, DamageCause, GIB_HEALTH};
use super::super::ordnance::{
    ARMORED_HULL_EXPLOSIVE_SCALE, ET_EVENTS, EV_ARTYMESSAGE, EV_MISSILE_FALLING, EV_MISSILE_MISS,
    Launch, LiveOrdnance, Path, RIFLE_GRENADE_ARM_MS, means_of_death as mods, ordnance_spec,
};
use super::{
    NativeVehicleGameHost, TestBridge, custom_test_world, duel_test_world, make_solid_brush,
    test_host,
};
use crate::game_abi::{GameEngineBridge, GameHost};
use crate::interest::EntityTeam;

fn place(host: &mut NativeVehicleGameHost, cid: i32, origin: Vec3) {
    if let Some(p) = host.players.get_mut(&cid) {
        p.pm_ps.origin = origin;
        p.wire_ps.origin = origin;
    }
}

fn aim(host: &mut NativeVehicleGameHost, cid: i32, angles: Vec3) {
    if let Some(p) = host.players.get_mut(&cid) {
        p.pm_ps.view_angles = angles;
        p.wire_ps.viewangles = angles;
    }
}

fn has_event(host: &NativeVehicleGameHost, event: i32, weapon: i32) -> bool {
    host.snapshot_entities()
        .iter()
        .any(|e| e.e_type == ET_EVENTS + event && e.weapon == weapon)
}

fn live_weapon(host: &NativeVehicleGameHost, weapon: i32) -> Option<&LiveOrdnance> {
    host.ordnance.live.iter().find(|o| o.spec.weapon == weapon)
}

/// Axis client 0 at `(-200, 0, 24)` looking down +X, Allies client 1 at `enemy`.
fn duel(enemy: Vec3) -> (NativeVehicleGameHost, TestBridge) {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    host.client_begin(0, &mut bridge).expect("axis");
    host.client_begin(1, &mut bridge).expect("allies");
    place(&mut host, 0, Vec3::new(-200.0, 0.0, 24.0));
    aim(&mut host, 0, Vec3::ZERO);
    place(&mut host, 1, enemy);
    host.last_frame_time = 1_000;
    (host, bridge)
}

#[test]
fn grenades_bounce_off_players_instead_of_passing_through() {
    // The toss comes down through the enemy's box about 0.7 s later.
    let (mut host, mut bridge) = duel(Vec3::new(200.0, 0.0, 24.0));
    let grenade = ordnance_spec(WP_GRENADE_LAUNCHER).expect("grenade");
    host.launch_ordnance(0, grenade, 0, 1_000, bridge.collision_world());
    let (mut max_x, mut bounced_back, mut events) = (f32::MIN, false, 0);
    let mut t = 1_000;
    while t < 3_000 {
        t += 50;
        host.run_frame(t, &mut bridge).expect("frame");
        let g = live_weapon(&host, WP_GRENADE_LAUNCHER).expect("grenade still cooking");
        max_x = max_x.max(g.origin.x);
        bounced_back |= g.path.is_moving() && g.path.delta.x < 0.0;
        events = g.event_sequence;
    }
    // The enemy's box starts at x = 200 - 18; the grenade box is 4 units wide.
    assert!(max_x < 182.0, "went through the player: {max_x}");
    assert!(bounced_back, "reflected off the player's box");
    assert!(events > 0, "EV_GRENADE_BOUNCE");
    assert_eq!(
        host.player_health(1),
        Some(100),
        "grenades deal no impact damage"
    );
}

#[test]
fn rifle_grenades_bounce_until_armed_then_explode_on_contact() {
    // Fired 45 degrees down: it hits the ground right away, bounces, and only blows on the next
    // contact once 750 ms have passed since launch.
    let (mut host, mut bridge) = duel(Vec3::new(0.0, 1_500.0, 24.0));
    aim(&mut host, 0, Vec3::new(45.0, 0.0, 0.0));
    let gpg40 = ordnance_spec(WP_GPG40).expect("rifle grenade");
    host.launch_ordnance(0, gpg40, 0, 1_000, bridge.collision_world());
    let mut t = 1_000;
    while t < 1_000 + RIFLE_GRENADE_ARM_MS - 50 {
        t += 50;
        host.run_frame(t, &mut bridge).expect("frame");
        assert!(
            !has_event(&host, EV_MISSILE_MISS, WP_GPG40),
            "exploded unarmed at {t}"
        );
    }
    let nade = live_weapon(&host, WP_GPG40).expect("still bouncing before arming");
    assert!(nade.event_sequence > 0, "bounced off the ground");
    let mut exploded_at = None;
    while t < 5_100 && exploded_at.is_none() {
        t += 50;
        host.run_frame(t, &mut bridge).expect("frame");
        if live_weapon(&host, WP_GPG40).is_none() {
            assert!(has_event(&host, EV_MISSILE_MISS, WP_GPG40));
            exploded_at = Some(t);
        }
    }
    let exploded_at = exploded_at.expect("rifle grenade went off");
    assert!(exploded_at >= 1_000 + RIFLE_GRENADE_ARM_MS, "{exploded_at}");
}

#[test]
fn rockets_deal_direct_impact_damage_and_splash_skips_the_struck_player() {
    let (mut host, mut bridge) = duel(Vec3::new(200.0, 0.0, 24.0));
    host.client_begin(3, &mut bridge).expect("allies bystander");
    // 250 units behind the victim: only the 400 / 300 splash reaches the bystander.
    place(&mut host, 3, Vec3::new(430.0, 0.0, 24.0));
    let panzer = ordnance_spec(WP_PANZERFAUST).expect("panzer");
    host.launch_ordnance(0, panzer, 0, 1_000, bridge.collision_world());
    let mut t = 1_000;
    while t < 1_500 {
        t += 50;
        host.run_frame(t, &mut bridge).expect("frame");
    }
    // 400 direct: a take above 190 gibs.
    assert_eq!(host.player_health(1), Some(GIB_HEALTH - 1), "direct hit");
    let bystander = host.player_health(3).expect("bystander");
    assert!((1..100).contains(&bystander), "splash only: {bystander}");
    assert_eq!(host.player_health(0), Some(100), "shooter far away");

    // `G_RadiusDamage(.., ignore)`: the struck client takes no splash on top.
    host.respawn_player(1, t);
    place(&mut host, 1, Vec3::new(200.0, 0.0, 24.0));
    let world = bridge.collision_world();
    host.radius_damage(
        Blast {
            origin: Vec3::new(180.0, 0.0, 30.0),
            attacker: 0,
            attacker_team: EntityTeam::Axis,
            damage: 400.0,
            radius: 300.0,
            cause: DamageCause::new(mods::MOD_PANZERFAUST, WP_PANZERFAUST),
            direct_vehicle: None,
            tank_splash_scale: ARMORED_HULL_EXPLOSIVE_SCALE,
            ignore: Some(1),
        },
        t,
        world,
    );
    assert_eq!(host.player_health(1), Some(100));
}

#[test]
fn mortar_shells_fly_through_the_sky_and_come_back_down() {
    // A sky brush 600..700 units up over the whole play area.
    let mut sky = make_solid_brush([-3_000.0, -3_000.0, 600.0], [3_000.0, 3_000.0, 700.0]);
    for plane in &mut sky.planes {
        plane.surface_flags = SURF_SKY | SURF_NOIMPACT;
    }
    let ents = r#"
{ "classname" "team_CTF_redspawn" "origin" "-200 0 24" "angle" "0" }
{ "classname" "team_CTF_bluespawn" "origin" "200 0 24" "angle" "180" }
"#;
    let mut bridge = TestBridge::new(custom_test_world(ents, vec![sky]));
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    host.client_begin(0, &mut bridge).expect("axis");
    place(&mut host, 0, Vec3::new(-2_500.0, -2_500.0, 24.0));
    host.last_frame_time = 1_000;

    // Into the sky 0.5 s after launch, apex 1000 units up at 1.5 s, back below the sky at
    // 2.5 s, and on the ground about 3.08 s after launch, 924 units downrange.
    let spec = ordnance_spec(WP_MORTAR_SET).expect("mortar");
    let start = Vec3::new(0.0, 0.0, 100.0);
    let entity_num = host.ordnance.pool.alloc(1_000).expect("slot");
    let launch = Launch {
        start,
        path: Path::gravity(start, Vec3::new(300.0, 0.0, 1_200.0), 1_000),
    };
    let shell = LiveOrdnance::new(entity_num, spec, 0, EntityTeam::Axis, launch, 1_000);
    host.ordnance.live.push(shell);

    let mut t = 1_000;
    let mut was_in_sky = false;
    let mut whistles = 0;
    let mut first_whistle = None;
    let mut exploded_at = None;
    while t < 5_000 && exploded_at.is_none() {
        t += 50;
        host.run_frame(t, &mut bridge).expect("frame");
        match host
            .ordnance
            .live
            .iter()
            .find(|o| o.entity_num == entity_num)
        {
            Some(o) => {
                was_in_sky |= o.in_sky;
                // The shell carries no other events, so the slots count the whistles.
                whistles = o
                    .events
                    .iter()
                    .filter(|&&e| e == EV_MISSILE_FALLING)
                    .count();
                if whistles > 0 && first_whistle.is_none() {
                    first_whistle = Some(t);
                }
            }
            None => {
                assert!(
                    has_event(&host, EV_MISSILE_MISS, WP_MORTAR_SET),
                    "exploded at {t}"
                );
                exploded_at = Some(t);
            }
        }
    }
    assert!(was_in_sky, "the shell went through the sky surface");
    // G_RunMissile: re-entering through the sky arms the whistle (`count2 = 1`); it sounds once,
    // when the look-ahead trace along the descent meets the ground.
    assert_eq!(whistles, 1, "exactly one EV_MISSILE_FALLING");
    assert!(
        first_whistle.is_some_and(|w| w >= 3_500),
        "{first_whistle:?}"
    );
    let exploded_at = exploded_at.expect("the shell came back down");
    assert!((4_000..=4_200).contains(&exploded_at), "{exploded_at}");
}

#[test]
fn spent_fire_support_budgets_refuse_with_et_messages_and_the_canister_still_goes_off() {
    let (mut host, mut bridge) = duel(Vec3::new(0.0, 1_500.0, 24.0));
    host.set_player_class(0, PC_FIELDOPS);
    if let Some(p) = host.players.get_mut(&0) {
        p.pm_ps.class_weapon_time = -999_999;
        p.wire_ps.class_weapon_time = -999_999;
    }

    // Airstrike: the marker checks the team budget when it calls the strike.
    host.ordnance.fire_support.axis_airstrike = 200_000;
    let marker = ordnance_spec(WP_SMOKE_MARKER).expect("marker");
    host.launch_ordnance(0, marker, 0, 1_000, bridge.collision_world());
    let mut t = 1_000;
    while t < 2_550 {
        t += 50;
        host.run_frame(t, &mut bridge).expect("frame");
    }
    assert!(host.ordnance.strikes.is_empty() && host.ordnance.planes.is_empty());
    assert!(bridge.server_commands.iter().any(|(c, text)| *c == 0
        && text == "gamechat \"HQ: ^3All available planes are already en-route.\" 1"));
    // HUD: `ps.ammo[WP_ARTY] & NO_AIRSTRIKE`.
    assert_eq!(host.client_player_state(0).ammo[13] & 1, 1);
    // The refused canister still goes off 1 s later (140 / 140) and hurts an enemy on it.
    let canister = live_weapon(&host, WP_SMOKE_MARKER)
        .expect("canister")
        .origin;
    place(&mut host, 1, canister + Vec3::new(60.0, 0.0, 24.0));
    let mut went_off = false;
    while t < 3_700 {
        t += 50;
        host.run_frame(t, &mut bridge).expect("frame");
        went_off |= has_event(&host, EV_MISSILE_MISS, WP_SMOKE_MARKER);
    }
    assert!(went_off && live_weapon(&host, WP_SMOKE_MARKER).is_none());
    assert!(
        host.player_health(1).is_some_and(|h| h < 100),
        "canister splash"
    );

    // Artillery: "Insufficient fire support." and no charge used.
    host.ordnance.fire_support.axis_artillery = 200_000;
    aim(&mut host, 0, Vec3::new(4.0, 0.0, 0.0));
    host.call_artillery(0, t, bridge.collision_world());
    assert!(host.ordnance.strikes.is_empty());
    assert_eq!(host.client_player_state(0).class_weapon_time, -999_999);
    assert!(
        host.ordnance.server_commands.iter().any(|(c, text)| *c == 0
            && text == "gamechat \"Fire Mission: ^3Insufficient fire support.\" 1")
    );
    assert!(
        host.snapshot_entities()
            .iter()
            .any(|e| { e.e_type == ET_EVENTS + EV_ARTYMESSAGE && e.density == 0 })
    );

    // With budget left the mission is called and charges it.
    host.ordnance.fire_support.axis_artillery = 0;
    host.call_artillery(0, t + 50, bridge.collision_world());
    assert_eq!(host.ordnance.strikes.len(), 5);
    assert!(host.ordnance.fire_support.axis_artillery > 0);
    assert!(host.ordnance.server_commands.iter().any(|(c, text)| *c == 0
        && text == "gamechat \"Fire Mission: ^3Firing for effect!\" 1"));
}

fn sized_flat_world(entity_string: &str, half_extent: f32) -> EgwCollisionWorld {
    let res = 17u32;
    let tile = EgwHeightfieldTile {
        origin_xy: [-half_extent, -half_extent],
        tile_size: half_extent * 2.0,
        resolution: res,
        min_z: -64.0,
        max_z: 64.0,
        height_path: "maps/artillery_range_test/tile_0.ehf".to_owned(),
        splat_path: None,
        surface_flags: 0,
        material_layers: Vec::new(),
        layer_surface_flags: Vec::new(),
    };
    let data = EgwHeightfieldTileData {
        width: res,
        height: res,
        min_z: -64.0,
        max_z: 64.0,
        samples: vec![u16::MAX / 2; (res * res) as usize],
    };
    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        scenario: None,
        name: "artillery_range_test".to_owned(),
        world_mins: [-half_extent, -half_extent, -64.0],
        world_maxs: [half_extent, half_extent, 4_096.0],
        navmesh_path: None,
        grass_mask_path: None,
        entity_string: entity_string.to_owned(),
        territory_links: Vec::new(),
        interior_lightmaps: Vec::new(),
        sun: EgwSunLight::default(),
        probe_volume: None,
        command_map: None,
        tiles: vec![tile.clone()],
        instances: Vec::new(),
        collision_brushes: Vec::new(),
        inline_models: Vec::new(),
        portal_areas: Vec::new(),
        bsp_prefabs: Vec::new(),
        territories: Vec::new(),
        materials: Vec::new(),
        grass_layers: Vec::new(),
    };
    EgwCollisionWorld::from_manifest(&manifest, vec![EgwHeightfieldData::new(tile, data)])
}

#[test]
fn artillery_designation_range_scales_for_large_worlds_like_iron_valley() {
    let ents = r#"
{ "classname" "team_CTF_redspawn" "origin" "-10000 0 400" "angle" "0" }
{ "classname" "team_CTF_bluespawn" "origin" "10000 0 400" "angle" "180" }
"#;
    let compact = sized_flat_world(ents, 1_024.0);
    assert_eq!(crate::vehicles::artillery_range(&compact), 8_192.0);

    let iron_valley_sized = sized_flat_world(ents, 24_576.0);
    assert!(
        crate::vehicles::artillery_range(&iron_valley_sized) > 60_000.0,
        "large open maps must extend binocular artillery range past stock 8192u"
    );

    let mut bridge = TestBridge::new(iron_valley_sized);
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    host.client_begin(0, &mut bridge).expect("axis");
    if let Some(p) = host.players.get_mut(&0) {
        p.player_class = PC_FIELDOPS;
        p.pm_ps.class_weapon_time = -999_999;
        p.wire_ps.class_weapon_time = -999_999;
    }
    place(&mut host, 0, Vec3::new(-10_000.0, 0.0, 400.0));
    // From z ~= 440 looking down 1.5 deg hits flat z = 0 ground ~16,800 units ahead (> 8,192u).
    aim(&mut host, 0, Vec3::new(1.5, 0.0, 0.0));
    host.call_artillery(0, 1_000, bridge.collision_world());
    assert_eq!(host.ordnance.strikes.len(), 5);
    let spotter = host.ordnance.strikes[0].origin;
    assert!(
        spotter.distance(Vec3::new(-10_000.0, 0.0, 400.0)) > 12_000.0,
        "artillery target must land beyond 8192u on large worlds, got {spotter:?}"
    );
    assert!(host.ordnance.server_commands.iter().any(|(c, text)| *c == 0
        && text == "gamechat \"Fire Mission: ^3Firing for effect!\" 1"));
}
