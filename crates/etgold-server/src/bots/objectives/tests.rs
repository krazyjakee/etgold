use etgold_physics::bg_classes::WP_SATCHEL;
use glam::Vec3;

use super::*;
use crate::bots::lifecycle::BotClass;
use crate::bots::path::BotTeam;
use crate::interest::EntityTeam;
use crate::territory::{
    CapturePointDef, RegionSpawnPoint, SpawnOptionKind, TerritoryConfig, TerritoryEngine,
    TerritoryMode, TerritoryRegionDef,
};

fn mk_region(
    id: &str,
    name: &str,
    center: Vec3,
    hq: Option<EntityTeam>,
    owner: EntityTeam,
) -> TerritoryRegionDef {
    let half = Vec3::new(400.0, 400.0, 200.0);
    TerritoryRegionDef {
        id: id.to_owned(),
        name: name.to_owned(),
        mins: center - half,
        maxs: center + half,
        hq_team: hq,
        initial_owner: owner,
        capture_points: vec![CapturePointDef::spherical("A", center, 256.0)],
        spawns: vec![RegionSpawnPoint {
            origin: center + Vec3::new(0.0, 0.0, 24.0),
            yaw_deg: 0.0,
            preferred_team: EntityTeam::Neutral,
        }],
    }
}

/// 5-sector linear Territory graph:
/// Axis HQ (0) -- Bridge Choke (1) -- Forward Outpost (2) -- Crossroads (3) -- Allies HQ (4)
fn five_sector_territory(mode: TerritoryMode) -> TerritoryEngine {
    let regions = vec![
        mk_region(
            "axis_hq",
            "Axis HQ",
            Vec3::new(-4000.0, 0.0, 0.0),
            Some(EntityTeam::Axis),
            EntityTeam::Axis,
        ),
        mk_region(
            "bridge",
            "River Bridge",
            Vec3::new(-2000.0, 0.0, 0.0),
            None,
            EntityTeam::Axis,
        ),
        mk_region(
            "outpost",
            "Forward Outpost",
            Vec3::new(0.0, 0.0, 0.0),
            None,
            EntityTeam::Axis,
        ),
        mk_region(
            "crossroads",
            "Crossroads",
            Vec3::new(2000.0, 0.0, 0.0),
            None,
            EntityTeam::Allies,
        ),
        mk_region(
            "allies_hq",
            "Allies HQ",
            Vec3::new(4000.0, 0.0, 0.0),
            Some(EntityTeam::Allies),
            EntityTeam::Allies,
        ),
    ];
    let links = vec![
        ("axis_hq".to_owned(), "bridge".to_owned()),
        ("bridge".to_owned(), "outpost".to_owned()),
        ("outpost".to_owned(), "crossroads".to_owned()),
        ("crossroads".to_owned(), "allies_hq".to_owned()),
    ];
    TerritoryEngine::new(mode, TerritoryConfig::default(), regions, links)
        .expect("valid 5-sector graph")
}

#[test]
fn detects_supply_choke_sector_and_prioritizes_reconnection_on_cutoff() {
    let mut engine = five_sector_territory(TerritoryMode::Territory);

    let chokes = detect_supply_choke_sectors(&engine, EntityTeam::Axis);
    assert_eq!(chokes.len(), 1);
    assert_eq!(chokes[0].region_index, 1);
    assert_eq!(chokes[0].dependent_regions, 1);

    engine
        .set_region_owner(1, EntityTeam::Allies)
        .expect("flip bridge");
    assert!(!engine.region(2).unwrap().supplied);
    let reconnect = detect_supply_reconnection_targets(&engine, EntityTeam::Axis);
    assert!(reconnect.contains(&1));

    let (attack, _) = score_team_sectors(&engine, EntityTeam::Axis);
    assert_eq!(attack[0].region_index, 1);
    assert!(attack[0].reconnects_supply);
}

#[test]
fn spawn_selector_prefers_forward_spawn_and_falls_back_to_hq_when_cut_off() {
    let mut engine = five_sector_territory(TerritoryMode::Territory);
    let fs_id = engine
        .start_forward_spawn(EntityTeam::Axis, 2, Vec3::new(80.0, 0.0, 24.0), 0.0, true)
        .expect("start forward spawn");
    assert!(
        engine
            .contribute_forward_spawn_build(fs_id, EntityTeam::Axis, true, 100.0)
            .unwrap()
    );

    let goal = Vec3::new(2000.0, 0.0, 0.0);
    let pick1 = select_optimal_spawn(&engine, 0, EntityTeam::Axis, 1000, goal)
        .expect("valid forward spawn");
    assert!(matches!(
        pick1.option.kind,
        SpawnOptionKind::ForwardSpawn { region_idx: 2, .. }
    ));
    assert_eq!(pick1.command, "setspawnpt forward");

    engine
        .set_region_owner(1, EntityTeam::Allies)
        .expect("cut off outpost");
    let pick2 =
        select_optimal_spawn(&engine, 0, EntityTeam::Axis, 2000, goal).expect("fallback HQ spawn");
    assert!(matches!(
        pick2.option.kind,
        SpawnOptionKind::RegionSpawn { region_idx: 0 }
    ));
    assert_eq!(pick2.command, "setspawnpt axis_hq");
}

#[test]
fn strategic_director_splits_roles_builds_and_sabotages_spawns_and_spreads_capturers() {
    let mut engine = five_sector_territory(TerritoryMode::Territory);
    let enemy_fs = engine
        .start_forward_spawn(
            EntityTeam::Allies,
            3,
            Vec3::new(1900.0, 40.0, 24.0),
            180.0,
            true,
        )
        .unwrap();
    let _ = engine
        .contribute_forward_spawn_build(enemy_fs, EntityTeam::Allies, true, 100.0)
        .unwrap();

    let bots = vec![
        BotStrategicProfile {
            client_num: 0,
            team: BotTeam::Axis,
            class: BotClass::CovertOps,
            origin: Vec3::new(1000.0, 0.0, 24.0),
            fireteam_id: None,
            is_fireteam_leader: false,
            has_mortar: false,
        },
        BotStrategicProfile {
            client_num: 1,
            team: BotTeam::Axis,
            class: BotClass::Engineer,
            origin: Vec3::new(-100.0, 0.0, 24.0),
            fireteam_id: None,
            is_fireteam_leader: false,
            has_mortar: false,
        },
        BotStrategicProfile {
            client_num: 2,
            team: BotTeam::Axis,
            class: BotClass::Soldier,
            origin: Vec3::new(100.0, 50.0, 24.0),
            fireteam_id: None,
            is_fireteam_leader: false,
            has_mortar: false,
        },
        BotStrategicProfile {
            client_num: 3,
            team: BotTeam::Axis,
            class: BotClass::Medic,
            origin: Vec3::new(120.0, -50.0, 24.0),
            fireteam_id: None,
            is_fireteam_leader: false,
            has_mortar: false,
        },
        BotStrategicProfile {
            client_num: 4,
            team: BotTeam::Axis,
            class: BotClass::Soldier,
            origin: Vec3::new(-200.0, 20.0, 24.0),
            fireteam_id: None,
            is_fireteam_leader: false,
            has_mortar: false,
        },
        BotStrategicProfile {
            client_num: 5,
            team: BotTeam::Axis,
            class: BotClass::FieldOps,
            origin: Vec3::new(300.0, 0.0, 24.0),
            fireteam_id: None,
            is_fireteam_leader: false,
            has_mortar: false,
        },
    ];
    let assets = vec![SectorDefenseAsset {
        region_index: 2,
        kind: DefenseAssetKind::FixedMg42,
        origin: Vec3::new(220.0, 120.0, 40.0),
        yaw_deg: 0.0,
        intact: true,
        occupied_by: None,
    }];
    let clusters = vec![EnemyClusterHint {
        region_index: 3,
        center: Vec3::new(2000.0, 0.0, 24.0),
        enemy_count: 3,
    }];

    let director = TerritoryStrategicDirector;
    let plan = director.plan_team(&engine, BotTeam::Axis, 5000, &bots, &assets, &clusters);
    assert_eq!(plan.len(), bots.len());

    let cov = plan.iter().find(|a| a.client_num == 0).unwrap();
    assert_eq!(cov.role, TacticalRole::Sabotage);
    assert!(matches!(
        cov.directive,
        ObjectiveDirectiveKind::DestroyHostileSpawn {
            target_kind: HostileSpawnKind::ForwardSpawn,
            preferred_weapon: WP_SATCHEL,
            ..
        }
    ));

    let eng = plan.iter().find(|a| a.client_num == 1).unwrap();
    assert_eq!(eng.role, TacticalRole::EngineerSupport);
    assert!(matches!(
        eng.directive,
        ObjectiveDirectiveKind::BuildOrRepairForwardSpawn { .. }
    ));

    let fops = plan.iter().find(|a| a.client_num == 5).unwrap();
    assert_eq!(fops.role, TacticalRole::FireSupport);

    let atk_positions: Vec<Vec3> = plan
        .iter()
        .filter_map(|a| match a.directive {
            ObjectiveDirectiveKind::CapturePoint { stand_pos, .. } => Some(stand_pos),
            _ => None,
        })
        .collect();
    assert!(!atk_positions.is_empty());
    if atk_positions.len() >= 2 {
        assert!(
            atk_positions[0].distance(atk_positions[1]) > 40.0,
            "capturing bots must spread out instead of clumping on center"
        );
    }
    assert!(plan.iter().any(|a| matches!(
        a.directive,
        ObjectiveDirectiveKind::DefendSector {
            asset: Some(DefenseAssetKind::FixedMg42),
            ..
        }
    )));
}

#[test]
fn frontline_and_conquest_modes_produce_mode_accurate_attack_priorities() {
    let fl = five_sector_territory(TerritoryMode::Frontline);
    let active = fl.active_front_index().expect("frontline active front");
    let (fl_atk, _) = score_team_sectors(&fl, EntityTeam::Axis);
    assert!(!fl_atk.is_empty());
    if fl.can_team_capture_region(EntityTeam::Axis, active) {
        assert_eq!(fl_atk[0].region_index, active);
    }

    let conq = five_sector_territory(TerritoryMode::Conquest);
    assert!(detect_supply_choke_sectors(&conq, EntityTeam::Axis).is_empty());
    let (conq_atk, _) = score_team_sectors(&conq, EntityTeam::Axis);
    assert!(conq_atk.iter().any(|s| s.region_index == 3));
}
