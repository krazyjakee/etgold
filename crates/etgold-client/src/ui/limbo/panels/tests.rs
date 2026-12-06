use etgold_cgame::{CapturePointView, TerritoryMapOverlay, TerritoryPreset, TerritoryRegionView};
use glam::Vec3;

use super::*;

#[test]
fn limbo_dossier_formats_territory_sitrep_multipoint_split_and_cutoff() {
    let overlay = TerritoryMapOverlay {
        mode: TerritoryPreset::Territory,
        regions: vec![
            TerritoryRegionView {
                index: 0,
                id: "hq_axis".to_owned(),
                name: "Axis HQ".to_owned(),
                owner: CgTeam::Axis,
                capturing_team: CgTeam::Axis,
                progress_pct: 100,
                is_hq_team: Some(CgTeam::Axis),
                cut_off: false,
                contested: false,
                has_forward_spawn: false,
                has_rally_point: false,
                attackable_by_axis: false,
                attackable_by_allies: false,
                center: Vec3::new(-3000.0, 0.0, 0.0),
                half_extents_xy: [500.0, 500.0],
                points_axis: 1,
                points_allies: 0,
                points_total: 1,
                inactive: false,
            },
            TerritoryRegionView {
                index: 1,
                id: "depot".to_owned(),
                name: "Supply Depot".to_owned(),
                owner: CgTeam::Axis,
                capturing_team: CgTeam::Axis,
                progress_pct: 100,
                is_hq_team: None,
                cut_off: true,
                contested: false,
                has_forward_spawn: false,
                has_rally_point: false,
                attackable_by_axis: false,
                attackable_by_allies: true,
                center: Vec3::new(-1000.0, 0.0, 0.0),
                half_extents_xy: [500.0, 500.0],
                points_axis: 1,
                points_allies: 0,
                points_total: 1,
                inactive: false,
            },
            TerritoryRegionView {
                index: 2,
                id: "millford".to_owned(),
                name: "Millford Crossing".to_owned(),
                owner: CgTeam::Free,
                capturing_team: CgTeam::Axis,
                progress_pct: 50,
                is_hq_team: None,
                cut_off: false,
                contested: true,
                has_forward_spawn: false,
                has_rally_point: false,
                attackable_by_axis: true,
                attackable_by_allies: true,
                center: Vec3::new(0.0, 0.0, 0.0),
                half_extents_xy: [700.0, 700.0],
                points_axis: 1,
                points_allies: 1,
                points_total: 2,
                inactive: false,
            },
        ],
        capture_points: vec![
            CapturePointView {
                region_index: 2,
                point_index: 0,
                name: "A".to_owned(),
                owner: CgTeam::Axis,
                capturing_team: CgTeam::Axis,
                base_progress_pct: 100.0,
                rate_pct_per_sec: 0.0,
                stamp_ms: 0,
                origin: Vec3::new(-200.0, 0.0, 0.0),
                radius: 256.0,
            },
            CapturePointView {
                region_index: 2,
                point_index: 1,
                name: "B".to_owned(),
                owner: CgTeam::Allies,
                capturing_team: CgTeam::Allies,
                base_progress_pct: 100.0,
                rate_pct_per_sec: 0.0,
                stamp_ms: 0,
                origin: Vec3::new(200.0, 0.0, 0.0),
                radius: 256.0,
            },
        ],
        ..Default::default()
    };

    // Axis sees RECONNECT SUPPLY urgent directive + cut-off warning + Millford A/B split.
    let axis = build_territory_dossier_sitrep(overlay.as_overlay_ref(), CgTeam::Axis, Vec2::ZERO);
    let dir = axis.directive.as_ref().expect("axis directive");
    assert!(dir.urgent);
    assert_eq!(dir.text, "NEXT OBJECTIVE [RECONNECT SUPPLY]: Supply Depot");
    assert_eq!(
        axis.cutoff_warnings,
        vec!["SUPPLY CUT OFF: Supply Depot (spawns & resupply disabled)"]
    );
    assert!(
        axis.sector_lines
            .iter()
            .any(|l| l.text == "Millford Crossing — A: Axis, B: Allies [CONTESTED]")
    );

    // Allies has no friendly cut-off warning and targets unowned Millford Crossing [A].
    let allies =
        build_territory_dossier_sitrep(overlay.as_overlay_ref(), CgTeam::Allies, Vec2::ZERO);
    assert!(allies.cutoff_warnings.is_empty());
    assert_eq!(
        allies.directive.as_ref().unwrap().text,
        "NEXT OBJECTIVE [CAPTURE]: Millford Crossing [A]"
    );

    // Spectator sees contested sector + cut-off warning.
    let spec =
        build_territory_dossier_sitrep(overlay.as_overlay_ref(), CgTeam::Spectator, Vec2::ZERO);
    assert_eq!(spec.cutoff_warnings.len(), 1);
    assert!(spec.directive.as_ref().unwrap().urgent);
}

#[test]
fn weapon_grid_wraps_soldier_into_two_rows() {
    let soldier = PlayerClass::Soldier.primary_weapons(Team::Axis);
    assert_eq!(soldier.len(), 5);
    assert_eq!(weapon_grid_columns(soldier.len()), 3);
    let rows: Vec<usize> = soldier.chunks(MAX_WEAPON_COLS).map(<[_]>::len).collect();
    assert_eq!(rows, vec![3, 2]);

    assert_eq!(weapon_grid_columns(1), 3);
    assert_eq!(weapon_grid_columns(2), 2);
    assert_eq!(weapon_grid_columns(3), 3);
}

#[test]
fn resolve_territory_spawn_label_covers_hq_region_forward_and_rally() {
    let regions = vec![
        TerritoryRegionView {
            index: 0,
            id: "axis_hq".to_owned(),
            name: "Axis Headquarters".to_owned(),
            owner: CgTeam::Axis,
            capturing_team: CgTeam::Axis,
            progress_pct: 100,
            is_hq_team: Some(CgTeam::Axis),
            cut_off: false,
            contested: false,
            has_forward_spawn: false,
            has_rally_point: false,
            attackable_by_axis: false,
            attackable_by_allies: false,
            center: Vec3::ZERO,
            half_extents_xy: [500.0, 500.0],
            points_axis: 1,
            points_allies: 0,
            points_total: 1,
            inactive: false,
        },
        TerritoryRegionView {
            index: 1,
            id: "westbrook".to_owned(),
            name: "Westbrook Village".to_owned(),
            owner: CgTeam::Axis,
            capturing_team: CgTeam::Axis,
            progress_pct: 100,
            is_hq_team: None,
            cut_off: false,
            contested: false,
            has_forward_spawn: true,
            has_rally_point: true,
            attackable_by_axis: false,
            attackable_by_allies: true,
            center: Vec3::ZERO,
            half_extents_xy: [500.0, 500.0],
            points_axis: 1,
            points_allies: 0,
            points_total: 1,
            inactive: false,
        },
    ];

    assert_eq!(resolve_territory_spawn_label(&regions, 0), None);
    assert_eq!(
        resolve_territory_spawn_label(&regions, 1).as_deref(),
        Some("#1 Axis Headquarters [HQ]")
    );
    assert_eq!(
        resolve_territory_spawn_label(&regions, 2).as_deref(),
        Some("#2 Westbrook Village")
    );
    assert_eq!(
        resolve_territory_spawn_label(&regions, u32::from(TERRITORY_FORWARD_SPAWN_ID_BASE) + 1)
            .as_deref(),
        Some("Westbrook Village [FWD]")
    );
    assert_eq!(
        resolve_territory_spawn_label(&regions, u32::from(TERRITORY_RALLY_SPAWN_ID_BASE) + 1)
            .as_deref(),
        Some("Westbrook Village [RALLY]")
    );
}
