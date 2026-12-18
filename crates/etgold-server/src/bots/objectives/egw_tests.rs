mod runtime;

use glam::Vec3;

use super::*;
use crate::bots::classic_modes::ArmedDynamite;
use crate::bots::lifecycle::BotClass;
use crate::bots::path::BotTeam;
use crate::interest::EntityTeam;
use crate::objectives::{BotCaptureFlag, BotMapObjective, MapObjectives};

fn mk_profile(
    client_num: i32,
    team: BotTeam,
    class: BotClass,
    origin: Vec3,
) -> BotStrategicProfile {
    BotStrategicProfile {
        client_num,
        team,
        class,
        origin,
        fireteam_id: None,
        is_fireteam_leader: false,
        has_mortar: false,
    }
}

fn assault_map_entities(win_pos: Vec3, satchel: bool) -> String {
    let satchel_flag = if satchel { "1" } else { "0" };
    format!(
        r#"
{{
"classname" "worldspawn"
"egw_defending_team" "axis"
"egw_win_objectives" "primary_target"
}}
{{
"classname" "egw_objective"
"objective_id" "primary_target"
"objective_name" "Primary Target"
"origin" "{x} {y} {z}"
"kind" "destructible"
"team" "axis"
"radius" "160"
"rebuildable" "1"
"satchel" "{satchel_flag}"
}}
{{
"classname" "egw_objective"
"objective_id" "forward_cp"
"objective_name" "Forward Command Post"
"origin" "2000 400 0"
"kind" "constructible"
"team" "allies"
"radius" "140"
"effect" "command_post"
}}
"#,
        x = win_pos.x,
        y = win_pos.y,
        z = win_pos.z
    )
}

#[test]
fn flags_choose_nearest_unassigned_clients_with_stable_ties() {
    let team = BotTeam::Allies;
    let bots = [(4, 1.), (3, 0.), (2, 1.), (1, 1.)]
        .map(|(id, x)| mk_profile(id, team, BotClass::Soldier, Vec3::X * x));
    let flags = ["first", "second"].map(|id| BotCaptureFlag {
        id: id.into(),
        pos: Vec3::ZERO,
        radius: 64.,
        owner: EntityTeam::Axis,
    });
    let plan = EgwObjectiveDirector.plan_team_with_world(
        &EgwObjectiveMap::default(),
        team,
        &bots,
        &[],
        &[],
        &[],
        &flags,
        &[],
    );
    let targets: Vec<_> = plan
        .iter()
        .map(|a| (a.client_num, a.directive.target_label()))
        .collect();
    assert_eq!(targets, [(1, "first"), (2, "second"), (3, "first")]);
}

#[test]
fn posture_derived_from_defending_team_win_objectives_and_symmetric_fallback() {
    // 1. Explicit `egw_defending_team`.
    let explicit_map = EgwObjectiveMap::from_entity_string(&assault_map_entities(
        Vec3::new(4000.0, 0.0, 0.0),
        false,
    ));
    assert_eq!(
        explicit_map.team_posture(BotTeam::Axis),
        ObjectiveTeamPosture::Defender
    );
    assert_eq!(
        explicit_map.team_posture(BotTeam::Allies),
        ObjectiveTeamPosture::Attacker
    );

    // 2. No `egw_defending_team`, inferred from destructible `egw_win_objectives`.
    let inferred_destructible = EgwObjectiveMap::from_entity_string(
        r#"
{
"classname" "worldspawn"
"egw_win_objectives" "obj_radar"
}
{
"classname" "egw_objective"
"objective_id" "obj_radar"
"origin" "3000 0 0"
"kind" "destructible"
"team" "allies"
}
"#,
    );
    assert_eq!(
        inferred_destructible.team_posture(BotTeam::Axis),
        ObjectiveTeamPosture::Attacker
    );
    assert_eq!(
        inferred_destructible.team_posture(BotTeam::Allies),
        ObjectiveTeamPosture::Defender
    );

    // 3. No `egw_defending_team`, inferred from constructible `egw_win_objectives`.
    let inferred_constructible = EgwObjectiveMap::from_entity_string(
        r#"
{
"classname" "worldspawn"
"egw_win_objectives" "obj_bridge"
}
{
"classname" "egw_objective"
"objective_id" "obj_bridge"
"origin" "3000 0 0"
"kind" "constructible"
"team" "allies"
}
"#,
    );
    assert_eq!(
        inferred_constructible.team_posture(BotTeam::Allies),
        ObjectiveTeamPosture::Attacker
    );
    assert_eq!(
        inferred_constructible.team_posture(BotTeam::Axis),
        ObjectiveTeamPosture::Defender
    );

    // 4. Symmetric map (both teams have opposing destructibles, no defending team).
    let symmetric_map = EgwObjectiveMap::from_entity_string(
        r#"
{
"classname" "worldspawn"
}
{
"classname" "egw_objective"
"objective_id" "obj_north"
"origin" "0 2000 0"
"kind" "destructible"
"team" "axis"
}
{
"classname" "egw_objective"
"objective_id" "obj_south"
"origin" "0 -2000 0"
"kind" "destructible"
"team" "allies"
}
"#,
    );
    assert_eq!(
        symmetric_map.team_posture(BotTeam::Axis),
        ObjectiveTeamPosture::Balanced
    );
    assert_eq!(
        symmetric_map.team_posture(BotTeam::Allies),
        ObjectiveTeamPosture::Balanced
    );
}

#[test]
fn all_classes_receive_coherent_attacker_and_defender_roles() {
    let win_pos = Vec3::new(5_000.0, 0.0, 0.0);
    let ent_str = assault_map_entities(win_pos, false);
    let obj_map = EgwObjectiveMap::from_entity_string(&ent_str);
    let live_objs = MapObjectives::from_entity_string(&ent_str).bot_targets();
    let director = EgwObjectiveDirector;

    let bots = [
        (1, BotTeam::Allies, BotClass::Engineer, 0.0, 0.0),
        (2, BotTeam::Allies, BotClass::Medic, 100.0, 0.0),
        (3, BotTeam::Allies, BotClass::Soldier, 150.0, 0.0),
        (4, BotTeam::Allies, BotClass::FieldOps, 200.0, 0.0),
        (5, BotTeam::Allies, BotClass::CovertOps, 250.0, 0.0),
        (6, BotTeam::Axis, BotClass::Engineer, 4900.0, 0.0),
        (7, BotTeam::Axis, BotClass::Medic, 4950.0, 50.0),
        (8, BotTeam::Axis, BotClass::Soldier, 5050.0, -50.0),
        (9, BotTeam::Axis, BotClass::FieldOps, 5100.0, 80.0),
        (10, BotTeam::Axis, BotClass::CovertOps, 5150.0, -80.0),
    ]
    .map(|(id, team, class, x, y)| mk_profile(id, team, class, Vec3::new(x, y, 0.0)));

    let axis_cluster = [
        Vec3::new(4980.0, 40.0, 0.0),
        Vec3::new(5020.0, -40.0, 0.0),
        Vec3::new(5000.0, 100.0, 0.0),
    ];

    let allies_plan = director.plan_team(
        &obj_map,
        BotTeam::Allies,
        &bots,
        &live_objs,
        &[],
        &axis_cluster,
    );
    assert_eq!(allies_plan.len(), 5);
    assert!(
        allies_plan
            .iter()
            .all(|a| a.posture == ObjectiveTeamPosture::Attacker)
    );

    let eng_assign = allies_plan.iter().find(|a| a.client_num == 1).unwrap();
    assert!(matches!(
        &eng_assign.directive,
        EgwObjectiveDirective::DestroyObjective {
            objective_id,
            is_win_objective: true,
            ..
        } if objective_id == "primary_target"
    ));

    let med_assign = allies_plan.iter().find(|a| a.client_num == 2).unwrap();
    assert!(matches!(
        &med_assign.directive,
        EgwObjectiveDirective::EscortEngineer {
            engineer_client_num: 1,
            objective_id,
            is_win_objective: true,
            ..
        } if objective_id == "primary_target"
    ));

    let fops_assign = allies_plan.iter().find(|a| a.client_num == 4).unwrap();
    assert!(matches!(
        &fops_assign.directive,
        EgwObjectiveDirective::FireSupportObjective { objective_id, .. }
            if objective_id == "primary_target"
    ));

    for slot in [3, 5] {
        let a = allies_plan.iter().find(|a| a.client_num == slot).unwrap();
        assert!(matches!(
            &a.directive,
            EgwObjectiveDirective::AssaultObjective {
                objective_id,
                is_win_objective: true,
                ..
            } if objective_id == "primary_target"
        ));
    }

    // Defenders hold spread perimeter slots around `primary_target`.
    let axis_plan = director.plan_team(&obj_map, BotTeam::Axis, &bots, &live_objs, &[], &[]);
    assert_eq!(axis_plan.len(), 5);
    assert!(
        axis_plan
            .iter()
            .all(|a| a.posture == ObjectiveTeamPosture::Defender)
    );
    let mut def_positions = Vec::new();
    for a in &axis_plan {
        match &a.directive {
            EgwObjectiveDirective::DefendObjective {
                objective_id,
                position,
                is_win_objective,
                ..
            } => {
                assert_eq!(objective_id, "primary_target");
                assert!(*is_win_objective);
                assert!(position.distance(win_pos) >= 150.0);
                def_positions.push(*position);
            }
            other => panic!("expected DefendObjective for Axis defender, got {other:?}"),
        }
    }
    // Verify anti-clump perimeter spreading across defenders.
    for i in 0..def_positions.len() {
        for j in (i + 1)..def_positions.len() {
            assert!(
                def_positions[i].distance(def_positions[j]) > 32.0,
                "defenders should spread around perimeter"
            );
        }
    }

    // When Allies plant dynamite on `primary_target`, Axis Engineer gets `DefuseDynamite`.
    let armed = [ArmedDynamite {
        goal_id: 1,
        planter_team: BotTeam::Allies,
        pos: win_pos + Vec3::new(20.0, 0.0, 0.0),
        fuse_remaining_ms: 25_000,
    }];
    let axis_defuse_plan =
        director.plan_team(&obj_map, BotTeam::Axis, &bots, &live_objs, &armed, &[]);
    let axis_eng = axis_defuse_plan.iter().find(|a| a.client_num == 6).unwrap();
    assert!(matches!(
        axis_eng.directive,
        EgwObjectiveDirective::DefuseDynamite { .. }
    ));

    // When the rebuildable win objective is destroyed, Axis Engineer gets `BuildObjective`.
    let destroyed_live = [BotMapObjective {
        pos: win_pos,
        radius: 160.0,
        yaw_deg: 0.0,
        solid_boxes: Vec::new(),
        buildable_by: EntityTeam::Axis,
        destroyable_by: [false, false],
    }];
    let rebuild_plan =
        director.plan_team(&obj_map, BotTeam::Axis, &bots, &destroyed_live, &[], &[]);
    let axis_eng_rebuild = rebuild_plan.iter().find(|a| a.client_num == 6).unwrap();
    assert!(matches!(
        &axis_eng_rebuild.directive,
        EgwObjectiveDirective::BuildObjective {
            objective_id,
            is_win_objective: true,
            ..
        } if objective_id == "primary_target"
    ));
}

#[test]
fn completed_win_objective_shifts_team_to_remaining_active_objective() {
    let ent_str = r#"
{
"classname" "worldspawn"
"egw_defending_team" "axis"
"egw_win_objectives" "alpha;beta"
}
{
"classname" "egw_objective"
"objective_id" "alpha"
"origin" "3000 0 0"
"kind" "destructible"
"team" "axis"
"rebuildable" "0"
}
{
"classname" "egw_objective"
"objective_id" "beta"
"origin" "11000 0 0"
"kind" "destructible"
"team" "axis"
"rebuildable" "0"
}
"#;
    let obj_map = EgwObjectiveMap::from_entity_string(ent_str);
    let all_live = MapObjectives::from_entity_string(ent_str).bot_targets();
    let bots = vec![
        mk_profile(1, BotTeam::Allies, BotClass::Engineer, Vec3::ZERO),
        mk_profile(
            2,
            BotTeam::Allies,
            BotClass::Soldier,
            Vec3::new(100.0, 0.0, 0.0),
        ),
        mk_profile(
            3,
            BotTeam::Axis,
            BotClass::Soldier,
            Vec3::new(4000.0, 0.0, 0.0),
        ),
    ];

    // Stage 1: both live -> focus earliest win objective (`alpha`).
    let stage1_allies =
        EgwObjectiveDirector.plan_team(&obj_map, BotTeam::Allies, &bots, &all_live, &[], &[]);
    assert!(matches!(
        &stage1_allies[0].directive,
        EgwObjectiveDirective::DestroyObjective { objective_id, .. } if objective_id == "alpha"
    ));

    // Stage 2: `alpha` completed (removed from `live_objectives`) -> shift to `beta` (11,000u!).
    let only_beta: Vec<BotMapObjective> =
        all_live.into_iter().filter(|o| o.pos.x > 5000.0).collect();
    let stage2_allies =
        EgwObjectiveDirector.plan_team(&obj_map, BotTeam::Allies, &bots, &only_beta, &[], &[]);
    let eng2 = stage2_allies.iter().find(|a| a.client_num == 1).unwrap();
    assert!(matches!(
        &eng2.directive,
        EgwObjectiveDirective::DestroyObjective {
            objective_id,
            is_win_objective: true,
            ..
        } if objective_id == "beta"
    ));

    let stage2_axis =
        EgwObjectiveDirector.plan_team(&obj_map, BotTeam::Axis, &bots, &only_beta, &[], &[]);
    let sol2 = stage2_axis.iter().find(|a| a.client_num == 3).unwrap();
    assert!(matches!(
        &sol2.directive,
        EgwObjectiveDirective::DefendObjective {
            objective_id,
            is_win_objective: true,
            ..
        } if objective_id == "beta"
    ));
}
