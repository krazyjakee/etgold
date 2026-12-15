use std::collections::HashMap;

use glam::Vec3;

use super::wire::{
    ME_CONSTRUCT, ME_LANDMINE, ME_PLAYER, ME_PLAYER_REVIVE, ME_RADAR_CONTACT, MapEntity,
    SCORE_BUFFER, ScoreRow, TINFO_BUFFER, TeamInfoRow, entnfo_command, push_map_entity,
    score_commands, tinfo_commands,
};
use super::{TEAM_LOS_FRUSTUM_DEG, TeamSighting, in_view_frustum};
use crate::interest::EntityTeam;

fn row(client_num: i32) -> ScoreRow {
    ScoreRow {
        client_num,
        xp: 12,
        ping: 50,
        time_min: 3,
        powerups: 0,
        flags: 0,
        respawns_left: -1,
    }
}

#[test]
fn score_rows_follow_g_send_score_add() {
    let rows = [
        row(0),
        ScoreRow {
            client_num: 5,
            xp: 0,
            ping: 999,
            time_min: 0,
            powerups: 2,
            flags: 3,
            respawns_left: -2,
        },
    ];
    assert_eq!(
        score_commands([1, 2], &rows),
        vec!["sc0 1 2 2 0 12 50 3 0 0 -1 5 0 999 0 2 3 -2".to_owned()]
    );
    assert_eq!(score_commands([0, 0], &[]), vec!["sc0 0 0 0".to_owned()]);
}

#[test]
fn sc0_holds_33_rows_and_the_rest_go_to_sc1() {
    let rows: Vec<ScoreRow> = (0..40).map(row).collect();
    let cmds = score_commands([0, 0], &rows);
    assert_eq!(cmds.len(), 2);
    assert!(cmds[0].starts_with("sc0 0 0 33 0 12 "));
    assert!(cmds[1].starts_with("sc1 7 33 12 50 3 0 0 -1 34 "));
    // Every row is sent exactly once, 7 values each.
    let values = |s: &str, skip: usize| s.split(' ').count() - skip;
    assert_eq!(values(&cmds[0], 4), 33 * 7);
    assert_eq!(values(&cmds[1], 2), 7 * 7);
}

#[test]
fn score_buffer_overflow_spills_into_more_sc1_chunks() {
    let big = ScoreRow {
        client_num: 100,
        xp: 1_000_000_000,
        ping: 999,
        time_min: 100_000,
        powerups: 1_000_000_000,
        flags: 3,
        respawns_left: -2,
    };
    let rows = [big; 90];
    let cmds = score_commands([0, 0], &rows);
    assert!(cmds.len() >= 3);
    let mut total = 0;
    for (i, cmd) in cmds.iter().enumerate() {
        let tokens: Vec<&str> = cmd.split(' ').collect();
        let header = if i == 0 { 4 } else { 2 };
        assert_eq!(tokens[0], if i == 0 { "sc0" } else { "sc1" });
        let count: usize = tokens[header - 1].parse().unwrap();
        assert_eq!(tokens.len() - header, count * 7);
        // The rows fit `char buffer[987]` (+ the short header).
        assert!(cmd.len() < SCORE_BUFFER + 32, "{}", cmd.len());
        total += count;
    }
    assert_eq!(total, 90);
}

#[test]
fn tinfo_uses_the_legacy_seven_value_rows() {
    let rows = [
        TeamInfoRow {
            client_num: 2,
            location: [-130, 4096, 24],
            health: 87,
            powerups: 2,
            ping: 40,
        },
        TeamInfoRow {
            client_num: 7,
            location: [0, 0, 0],
            health: -1,
            powerups: 0,
            ping: 0,
        },
    ];
    assert_eq!(
        tinfo_commands(&rows),
        vec!["tinfo 2 2 -130 4096 24 87 2 40 7 0 0 0 -1 0 0".to_owned()]
    );
    assert_eq!(tinfo_commands(&[]), vec!["tinfo 0".to_owned()]);
}

#[test]
fn large_teams_split_tinfo_below_the_buffer() {
    let rows: Vec<TeamInfoRow> = (0..100)
        .map(|c| TeamInfoRow {
            client_num: c,
            location: [-12_345, -23_456, -1_234],
            health: 100,
            powerups: 0,
            ping: 999,
        })
        .collect();
    let cmds = tinfo_commands(&rows);
    assert!(cmds.len() > 1);
    let mut total = 0;
    for cmd in &cmds {
        let mut it = cmd.split(' ');
        assert_eq!(it.next(), Some("tinfo"));
        let n: usize = it.next().unwrap().parse().unwrap();
        assert_eq!(it.count(), n * 7);
        assert!(cmd.len() <= TINFO_BUFFER + 10);
        total += n;
    }
    assert_eq!(total, 100);
}

#[test]
fn map_entities_are_quantized_like_g_push_map_entity_to_buffer() {
    let player = MapEntity {
        ent_num: 3,
        kind: ME_PLAYER,
        org: Vec3::new(-200.0, 300.0, 513.0),
        yaw: -90,
        data: 3,
    };
    let mut buf = String::new();
    push_map_entity(&mut buf, &player, false);
    // `(int)-200 / 128` truncates toward zero.
    assert_eq!(buf, " 0 -1 2 -90 3");
    buf.clear();
    push_map_entity(&mut buf, &player, true);
    assert_eq!(buf, " 0 -1 2 4 -90 3");

    let construct = MapEntity {
        kind: ME_CONSTRUCT,
        data: 77,
        ..player
    };
    buf.clear();
    push_map_entity(&mut buf, &construct, false);
    assert_eq!(buf, " 4 -1 2 77");
}

#[test]
fn entnfo_lists_go_in_the_viewers_team_block() {
    let ents = [
        MapEntity {
            ent_num: 1,
            kind: ME_PLAYER_REVIVE,
            org: Vec3::new(128.0, 256.0, 0.0),
            yaw: 45,
            data: 1,
        },
        MapEntity {
            ent_num: 900,
            kind: ME_LANDMINE,
            org: Vec3::new(1024.0, -1024.0, 0.0),
            yaw: 0,
            data: 2,
        },
        MapEntity {
            ent_num: 4,
            kind: ME_RADAR_CONTACT,
            org: Vec3::new(0.0, 0.0, 0.0),
            yaw: 10,
            data: 4,
        },
    ];
    let (own, radar) = ents.split_at(2);
    // Own entries in the viewer's block, radar contacts in the enemy block (Axis first).
    assert_eq!(
        entnfo_command(EntityTeam::Axis, own, radar, false).as_deref(),
        Some("entnfo 2 1 1 1 2 45 1 7 8 -8 0 2 64 0 0 10 4")
    );
    assert_eq!(
        entnfo_command(EntityTeam::Allies, own, radar, false).as_deref(),
        Some("entnfo 1 2 64 0 0 10 4 1 1 2 45 1 7 8 -8 0 2")
    );
    assert_eq!(
        entnfo_command(EntityTeam::Allies, &own[..1], &[], false).as_deref(),
        Some("entnfo 0 1 1 1 2 45 1")
    );
    assert_eq!(entnfo_command(EntityTeam::Axis, &[], &[], false), None);
}

#[test]
fn entnfo_stays_below_the_server_command_limit() {
    let ents: Vec<MapEntity> = (0..200)
        .map(|c| MapEntity {
            ent_num: c,
            kind: ME_PLAYER,
            org: Vec3::new(-65_000.0, -65_000.0, 0.0),
            yaw: -179,
            data: c,
        })
        .collect();
    let cmd = entnfo_command(EntityTeam::Allies, &ents, &ents[..5], false).unwrap();
    assert!(cmd.len() < 1022, "{}", cmd.len());
    let mut it = cmd.split(' ');
    assert_eq!(it.next(), Some("entnfo"));
    let axis: usize = it.next().unwrap().parse().unwrap();
    let allies: usize = it.next().unwrap().parse().unwrap();
    // The own list fills the budget first; the radar contacts no longer fit.
    assert_eq!(axis, 0);
    assert!(allies > 0);
    assert_eq!(it.count(), (axis + allies) * 5);
}

#[test]
fn covert_frustum_is_the_wide_g_setup_frustum_view() {
    let eye = Vec3::new(0.0, 0.0, 40.0);
    let ahead = Vec3::ZERO; // yaw 0 looks down +X
    assert!(in_view_frustum(
        eye,
        ahead,
        TEAM_LOS_FRUSTUM_DEG,
        Vec3::new(500.0, 0.0, 40.0)
    ));
    // 45 degrees off-axis is inside the 106.27 degree view, 60 degrees is not.
    assert!(in_view_frustum(
        eye,
        ahead,
        TEAM_LOS_FRUSTUM_DEG,
        Vec3::new(500.0, 500.0, 40.0)
    ));
    assert!(!in_view_frustum(
        eye,
        ahead,
        TEAM_LOS_FRUSTUM_DEG,
        Vec3::new(500.0, 866.0, 40.0)
    ));
    assert!(!in_view_frustum(
        eye,
        ahead,
        TEAM_LOS_FRUSTUM_DEG,
        Vec3::new(-500.0, 0.0, 40.0)
    ));
    // Radius 0: a point on the eye itself is culled (`dist <= radius`).
    assert!(!in_view_frustum(eye, ahead, TEAM_LOS_FRUSTUM_DEG, eye));
}

#[test]
fn team_sighting_requires_another_teammate_for_passive_minimap_visibility() {
    let mut sightings = HashMap::new();
    TeamSighting::record(&mut sightings, 10, 1);
    let s = sightings[&10];
    assert!(
        !s.seen_by_other_teammate(1),
        "sole observer does not get a passive minimap reveal from their own sight"
    );
    assert!(
        s.seen_by_other_teammate(2),
        "another teammate sees the enemy sighted by client 1"
    );
    // Same viewer recorded again does not double-count.
    TeamSighting::record(&mut sightings, 10, 1);
    assert!(!sightings[&10].seen_by_other_teammate(1));
    // Once a second teammate also sees the enemy, both teammates see them.
    TeamSighting::record(&mut sightings, 10, 2);
    assert!(sightings[&10].seen_by_other_teammate(1));
    assert!(sightings[&10].seen_by_other_teammate(2));
}

#[test]
fn radar_samples_linked_sectors_only_while_the_owner_has_a_working_dish() {
    use etgold_physics::{CONTENTS_SOLID, CollisionWorld, ENTITYNUM_NONE, LinkedEntity};

    use super::{PlayerLosEntry, RadarSweep};
    use crate::objectives::MapObjectives;
    use crate::territory::{CS_TERRITORY_LINKS_BASE, CS_TERRITORY_REGIONS_BASE};

    let mut objectives = MapObjectives::from_entity_string(
        r#"{ "classname" "egw_objective" "objective_id" "dish" "origin" "0 0 0"
        "kind" "destructible" "team" "owner" "region_id" "hill" "effect" "radar_intel"
        "build_time_ms" "1000" }"#,
    );
    objectives.refresh_regions(|slot| match slot {
        CS_TERRITORY_REGIONS_BASE => concat!(
            "0,hill,Hill,2,0,0,0,0,0,0,200,200|",
            "1,yard,Yard,1,0,0,0,500,0,0,200,200|",
            "2,farm,Farm,1,0,0,0,1000,0,0,200,200"
        )
        .into(),
        CS_TERRITORY_LINKS_BASE => "1-0,1-2".into(),
        _ => String::new(),
    });
    let player = |cid, x: f32| PlayerLosEntry {
        cid,
        origin: Vec3::X * x,
        head: Vec3::ZERO,
        feet: Vec3::ZERO,
        yaw: 0,
        eye: Vec3::ZERO,
        angles: Vec3::ZERO,
        is_sole_human: false,
    };
    let mut world = etgold_physics::egw_collision::EgwCollisionWorld::empty();
    let mut radar = RadarSweep::default();
    let mut enemies = [player(3, 500.), player(4, 1000.)];
    radar.update(0, EntityTeam::Axis, &objectives, &enemies, &world);
    assert!(radar.contacts.is_empty());
    radar.update(0, EntityTeam::Allies, &objectives, &enemies, &world);
    assert_eq!(radar.contacts.len(), 1);
    assert_eq!(radar.contacts[0].kind, ME_RADAR_CONTACT);
    assert_eq!(radar.contacts[0].data, 3);
    enemies[0].origin.x = 650.;
    radar.update(1000, EntityTeam::Allies, &objectives, &enemies, &world);
    assert_eq!(radar.contacts[0].org.x, 500.);
    radar.update(2000, EntityTeam::Allies, &objectives, &enemies, &world);
    assert_eq!(radar.contacts[0].org.x, 650.);
    assert!(objectives.destroy(0, EntityTeam::Axis));
    radar.update(2100, EntityTeam::Allies, &objectives, &enemies, &world);
    assert!(radar.contacts.is_empty());
    objectives
        .contribute_build(0, EntityTeam::Allies, 1000, 3100)
        .unwrap();
    radar.update(3100, EntityTeam::Allies, &objectives, &enemies, &world);
    assert_eq!(radar.contacts.len(), 1);
    world.link_entity(LinkedEntity::with_world_bounds(
        200,
        Vec3::X * 250.,
        Vec3::ZERO,
        Vec3::splat(-64.),
        Vec3::splat(64.),
        CONTENTS_SOLID,
        None,
        ENTITYNUM_NONE,
    ));
    radar.update(5100, EntityTeam::Allies, &objectives, &enemies, &world);
    assert!(radar.contacts.is_empty());
}

#[test]
fn bridge_construction_icon_follows_team_and_repair_state() {
    use crate::objectives::{BuildOutcome, MapObjectives};

    let mut objectives = MapObjectives::from_entity_string(
        r#"{
"classname" "egw_objective"
"objective_id" "depot"
"origin" "0 0 0"
"team" "allies"
"kind" "constructible"
}
{
"classname" "egw_objective"
"objective_id" "west"
"origin" "0 100 32"
"team" "allies"
"kind" "constructible"
"effect" "bridge"
"build_time_ms" "1000"
"rebuildable" "1"
}"#,
    );
    let markers = |objectives: &MapObjectives, active| {
        let mut lists = [Vec::new(), Vec::new()];
        super::append_bridge_markers(objectives, active, &mut lists);
        lists
    };
    assert!(markers(&objectives, [true, false])[1].is_empty());
    let initial = markers(&objectives, [true, true]);
    assert!(initial[0].is_empty());
    assert_eq!(initial[1].len(), 1);
    assert_eq!(initial[1][0].kind, ME_CONSTRUCT);
    assert_eq!(initial[1][0].data, 1);
    assert_eq!(initial[1][0].org, Vec3::new(0.0, 100.0, 32.0));
    assert!(matches!(
        objectives.contribute_build(1, EntityTeam::Allies, 1000, 1000),
        Some(BuildOutcome::Completed)
    ));
    assert!(markers(&objectives, [true, true])[1].is_empty());
    assert!(objectives.destroy(1, EntityTeam::Axis));
    assert_eq!(markers(&objectives, [true, true]), initial);
}
