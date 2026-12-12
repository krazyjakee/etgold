use etgold_cgame::TeamRestrictions;
use selection::{ensure_valid_weapon, select_class, select_team};

use super::selection::{grid_col_label, grid_row_label, map_norm_to_screen};
use super::*;

fn state_with(players: &[(i32, &str)], local: i32, restrictions: &str) -> CGameState {
    let mut state = CGameState::default();
    for &(num, info) in players {
        let p = etgold_cgame::PlayerInfo::parse_configstring(num, info).expect("player");
        state.players.insert(num, p);
    }
    state.local_client_num = local;
    state.team_restrictions = TeamRestrictions::parse(restrictions);
    state
}

#[test]
fn opening_limbo_starts_from_the_servers_loadout() {
    // Local: Axis engineer (latched), K43 rifle (wire 23), spawn 3.
    let mut state = state_with(&[(2, "\\n\\me\\t\\1\\c\\0\\lc\\2\\w\\3\\lw\\23")], 2, "");
    state.limbo.selected_spawn_point = 3;
    let mut limbo = LimboViewModel::default();
    assert_eq!(limbo.selected_team, Team::Allies, "stale default");
    limbo.selected_secondary = WeaponId::Colt;
    limbo.secondary_manually_set = true;
    sync_limbo_from_server(&mut limbo, &state);
    assert_eq!(limbo.selected_team, Team::Axis);
    assert_eq!(limbo.selected_class, PlayerClass::Engineer);
    assert_eq!(limbo.selected_weapon, "K43 Rifle Grenade");
    assert_eq!(limbo.selected_spawn_id, 3);
    assert!(
        !limbo.secondary_manually_set,
        "another team's pistol is dropped"
    );

    // A cancelled edit is discarded on the next open.
    assert!(select_class(&mut limbo, PlayerClass::Medic));
    sync_limbo_from_server(&mut limbo, &state);
    assert_eq!(limbo.selected_class, PlayerClass::Engineer);

    // Vanilla wire numbers: the etmain Mortar is 35.
    let state = state_with(&[(0, "\\n\\me\\t\\2\\c\\0\\w\\35")], 0, "");
    sync_limbo_from_server(&mut limbo, &state);
    assert_eq!(
        (limbo.selected_team, limbo.selected_weapon.as_str()),
        (Team::Allies, "Mortar")
    );
}

#[test]
fn limbo_counts_teams_and_applies_cs_teamrestrictions() {
    // Local spectator 0; Axis: 1 soldier w/ panzer (5), 2 latched soldier; 3 Allies medic.
    let state = state_with(
        &[
            (0, "\\n\\me\\t\\3"),
            (1, "\\n\\a\\t\\1\\c\\0\\w\\5"),
            (2, "\\n\\b\\t\\1\\c\\1\\lc\\0\\w\\3"),
            (3, "\\n\\c\\t\\2\\c\\1\\w\\8"),
        ],
        0,
        "\\c0\\2\\c1\\-1\\c2\\-1\\c3\\-1\\c4\\-1\\w0\\-1\\w1\\-1\\w2\\-1\\w3\\1\\w4\\-1\\w5\\-1\\m\\2",
    );
    let limbo = LimboViewModel {
        selected_team: Team::Axis,
        selected_class: PlayerClass::Soldier,
        selected_weapon: "MP40".to_owned(),
        ..LimboViewModel::default()
    };
    let a = LimboAvailability::compute(&state, &limbo);
    assert_eq!(a.team_counts, [2, 1, 1]);
    assert_eq!(
        a.team_full,
        [true, false],
        "m 2: Axis is full for a spectator"
    );
    let soldier = a.classes[0];
    assert_eq!(
        (soldier.count, soldier.max, soldier.disabled),
        (2, Some(2), true)
    );
    assert_eq!(a.classes[1].max, None, "unlimited medics");
    assert_eq!(limit_badge(&soldier), "2/2");

    let panzer = weapon_limit(&state, &limbo, "Panzerfaust").expect("restricted");
    assert_eq!(
        (panzer.count, panzer.max, panzer.disabled),
        (1, Some(1), true)
    );
    assert!(
        weapon_limit(&state, &limbo, "MP40").is_none(),
        "never restricted"
    );
    let allies = LimboViewModel {
        selected_team: Team::Allies,
        ..limbo
    };
    assert!(
        !weapon_limit(&state, &allies, "Panzerfaust")
            .expect("w3")
            .disabled
    );
}

#[test]
fn native_limbo_counts_enemy_pickups_and_keeps_soldier_open_above_64() {
    let mut state = state_with(
        &[(127, r"\n\me\t\3"), (64, r"\n\axis\t\1\c\0\w\53\lw\5")],
        127,
        r"\c0\-1\w3\1",
    );
    for cid in 0..64 {
        let player =
            etgold_cgame::PlayerInfo::parse_configstring(cid, r"\n\bot\t\1\c\0").expect("player");
        state.players.insert(cid, player);
    }
    let limbo = LimboViewModel {
        selected_team: Team::Axis,
        server_game: ServerGame::Legacy,
        ..LimboViewModel::default()
    };
    let soldier = LimboAvailability::compute(&state, &limbo).classes[0];
    assert_eq!(soldier.count, 65);
    assert!(!soldier.disabled);
    let rockets = weapon_limit(&state, &limbo, "Panzerfaust").expect("rockets");
    assert_eq!(rockets.count, 1);
    assert!(rockets.disabled);
    state.players.get_mut(&64).expect("axis").latched_weapon = WeaponId::Mp40;
    assert!(
        weapon_limit(&state, &limbo, "Panzerfaust")
            .expect("rockets")
            .disabled
    );
}

#[test]
fn ensure_valid_weapon_resets_incompatible_weapon() {
    let mut limbo = LimboViewModel {
        selected_team: Team::Allies,
        selected_class: PlayerClass::Soldier,
        selected_weapon: "Thompson".to_owned(),
        ..Default::default()
    };
    // Valid weapon is preserved.
    ensure_valid_weapon(&mut limbo);
    assert_eq!(limbo.selected_weapon, "Thompson");

    // Switching to Axis makes Thompson invalid -> resets to MP40.
    limbo.selected_team = Team::Axis;
    ensure_valid_weapon(&mut limbo);
    assert_eq!(limbo.selected_weapon, "MP40");

    // Switching to Covert Ops makes MP40 invalid -> resets to Sten.
    limbo.selected_class = PlayerClass::CovertOps;
    ensure_valid_weapon(&mut limbo);
    assert_eq!(limbo.selected_weapon, "Sten");
}

#[test]
fn legacy_server_offers_its_class_weapons_and_keeps_the_selected_slot() {
    use crate::ui::state::ServerGame;

    let mut limbo = LimboViewModel {
        selected_team: Team::Allies,
        selected_class: PlayerClass::Soldier,
        selected_weapon: "Panzerfaust".to_owned(),
        ..Default::default()
    };
    limbo.set_server_game(ServerGame::Legacy);
    assert_eq!(limbo.selected_weapon, "Bazooka");
    assert!(limbo.primary_weapons().contains(&"Mobile Browning"));
    assert!(!limbo.primary_weapons().contains(&"Mobile MG42"));

    // Team switches re-validate against the legacy tables.
    assert!(select_team(&mut limbo, Team::Axis));
    assert_eq!(limbo.selected_weapon, "MP40");
    assert!(limbo.primary_weapons().contains(&"Granatwerfer"));
    assert!(select_class(&mut limbo, PlayerClass::CovertOps));
    assert_eq!(limbo.selected_weapon, "MP 34");

    // Back on a vanilla server the same slot maps back.
    limbo.set_server_game(ServerGame::Etmain);
    assert_eq!(limbo.selected_weapon, "Sten");
}

#[test]
fn map_norm_to_screen_projects_and_clamps() {
    let rect = egui::Rect::from_min_size(egui::pos2(100.0, 50.0), egui::vec2(200.0, 200.0));

    let center = map_norm_to_screen(rect, [0.5, 0.5]);
    assert!((center.x - 200.0).abs() < 1e-4);
    assert!((center.y - 150.0).abs() < 1e-4);

    let clamped_min = map_norm_to_screen(rect, [-0.5, 0.0]);
    assert!((clamped_min.x - 110.0).abs() < 1e-4);
    assert!((clamped_min.y - 60.0).abs() < 1e-4);

    let clamped_max = map_norm_to_screen(rect, [1.5, 1.0]);
    assert!((clamped_max.x - 290.0).abs() < 1e-4);
    assert!((clamped_max.y - 240.0).abs() < 1e-4);
}

#[test]
fn grid_label_helpers_cover_a_to_h_and_1_to_8() {
    let cols: Vec<&str> = (0..8).filter_map(grid_col_label).collect();
    assert_eq!(cols, vec!["A", "B", "C", "D", "E", "F", "G", "H"]);
    assert_eq!(grid_col_label(8), None);

    let rows: Vec<&str> = (0..8).filter_map(grid_row_label).collect();
    assert_eq!(rows, vec!["1", "2", "3", "4", "5", "6", "7", "8"]);
    assert_eq!(grid_row_label(8), None);
}

#[test]
fn team_and_class_selection_state_transitions() {
    let mut limbo = LimboViewModel::default();
    assert_eq!(limbo.selected_team, Team::Allies);
    assert_eq!(limbo.selected_class, PlayerClass::Soldier);

    // Selecting the already-active team/class is a no-op.
    assert!(!select_team(&mut limbo, Team::Allies));
    assert!(!select_class(&mut limbo, PlayerClass::Soldier));

    // Switching to Axis updates team and primary weapon.
    assert!(select_team(&mut limbo, Team::Axis));
    assert_eq!(limbo.selected_team, Team::Axis);
    assert_eq!(limbo.selected_weapon, "MP40");

    // Switching to Engineer keeps MP40 (valid for Axis Engineer).
    assert!(select_class(&mut limbo, PlayerClass::Engineer));
    assert_eq!(limbo.selected_class, PlayerClass::Engineer);
    assert_eq!(limbo.selected_weapon, "MP40");

    // Switching to Covert Ops switches to Sten.
    assert!(select_class(&mut limbo, PlayerClass::CovertOps));
    assert_eq!(limbo.selected_weapon, "Sten");

    // Single-letter class fallback emblems match expected codes.
    let badges: Vec<&str> = PlayerClass::ALL
        .into_iter()
        .map(class_fallback_badge)
        .collect();
    assert_eq!(badges, vec!["[S]", "[M]", "[E]", "[F]", "[C]"]);
}
