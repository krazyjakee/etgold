use super::guidance::{local_capture, local_prompt};
use super::icons::classify_map_entity;
use super::objectives::primary_objective_oids;
use super::paint::{
    CIRCLE_SEGMENTS, TerritoryLinkStyle, TerritoryOverlayPaintStats, classify_territory_link,
    map_textures_signature, objective_pulse_ring, paint_active_capture_zone_bar,
    paint_territory_overlay, territory_link_stroke, territory_owner_color,
};
use super::projection::{clip_to_unit_uv_into, hit_spawn};
use super::*;
use bevy_egui::egui;
use etgold_cgame::Team as CgTeam;
use etgold_cgame::{
    ActiveCaptureZoneHud, MapEntityInfo, TerritoryLinkView, TerritoryMapOverlay, TerritoryPreset,
    TerritoryRegionView, map_entity_type,
};

fn collect_map_icons(
    state: &CGameState,
    live: &LiveMapView,
    fireteam: &[i32],
    include_spawns: bool,
    include_objectives: bool,
) -> Vec<MapIcon> {
    let mut icons = Vec::new();
    collect_map_icons_into(
        &mut icons,
        state,
        live,
        fireteam,
        include_spawns,
        include_objectives,
    );
    icons
}

fn clip_to_unit_uv(poly: &[(Vec2, Vec2)]) -> Vec<(Vec2, Vec2)> {
    let mut out = Vec::new();
    clip_to_unit_uv_into(poly, &mut out, &mut Vec::new());
    out
}

fn oasis() -> MapCoords {
    MapCoords::from_worldspawn(Some("-4096 4096"), Some("4096 -4096")).unwrap()
}

#[test]
fn mapcoords_project_world_to_map() {
    let c = oasis();
    assert_eq!(c.world_to_norm(Vec2::new(-4096.0, 4096.0)), Vec2::ZERO);
    assert_eq!(c.world_to_norm(Vec2::new(4096.0, -4096.0)), Vec2::ONE);
    assert_eq!(c.world_to_norm(Vec2::new(0.0, 0.0)), Vec2::splat(0.5));
    // North (+Y) is up (smaller v).
    assert!(c.world_to_norm(Vec2::new(0.0, 1000.0)).y < 0.5);
}

#[test]
fn mapcoords_require_both_keys_and_area() {
    assert!(MapCoords::from_worldspawn(Some("0 0"), None).is_none());
    assert!(MapCoords::from_worldspawn(Some("0 0"), Some("0 5")).is_none());
    assert_eq!(parse_vec2("12.5 -3"), Some(Vec2::new(12.5, -3.0)));
    assert_eq!(parse_vec2("12.5"), None);
}

#[test]
fn full_map_projection_matches_cc_pixels() {
    // 352x352 command map: a teammate's world position lands on the image pixel the _cc
    // texture shows for that position (within one map pixel).
    let c = oasis();
    let proj = MapProjection::full_map(&c, Vec2::new(64.0, 23.0), Vec2::splat(352.0));
    let world = Vec2::new(1500.0, -2200.0);
    let screen = proj.world_to_screen(world);
    let uv = c.world_to_norm(world);
    let expected = Vec2::new(64.0, 23.0) + uv * 352.0;
    assert!((screen - expected).length() < 1.0);
    assert!((proj.screen_to_world(screen) - world).length() < 1e-2);
}

#[test]
fn automap_centres_player_and_points_view_up() {
    let c = oasis();
    let player = Vec2::new(100.0, 200.0);
    let centre = Vec2::new(570.0, 66.0);
    // Facing east (yaw 0): a point east of the player is straight up on the compass.
    let proj = MapProjection::automap(&c, centre, Vec2::splat(100.0), player, 5.0, 0.0, false);
    assert!((proj.world_to_screen(player) - centre).length() < 1e-3);
    let east = proj.world_to_screen(player + Vec2::new(500.0, 0.0)) - centre;
    assert!(east.x.abs() < 1e-3 && east.y < 0.0);
    // Facing north (yaw 90): no rotation, north is up and east is right.
    let proj = MapProjection::automap(&c, centre, Vec2::splat(100.0), player, 5.0, 90.0, false);
    let north = proj.world_to_screen(player + Vec2::new(0.0, 500.0)) - centre;
    assert!(north.x.abs() < 1e-3 && north.y < 0.0);
    let east = proj.world_to_screen(player + Vec2::new(500.0, 0.0)) - centre;
    assert!(east.x > 0.0 && east.y.abs() < 1e-3);
    // Round trip under rotation.
    let proj = MapProjection::automap(&c, centre, Vec2::splat(100.0), player, 5.0, 37.0, false);
    let w = Vec2::new(-300.0, 450.0);
    assert!((proj.screen_to_world(proj.world_to_screen(w)) - w).length() < 1e-2);
}

#[test]
fn expanded_view_anchors_zoom_and_keeps_the_map_in_bounds() {
    let coords = oasis();
    let size = Vec2::splat(500.0);
    let mut view = ExpandedView::default();
    let anchor = Vec2::new(0.25, -0.125);
    let pointer = (Vec2::splat(0.5) + anchor) * size;
    let point = view
        .projection(&coords, Vec2::ZERO, size)
        .screen_to_world(pointer);
    view.navigate(3.0, anchor, Vec2::ZERO);
    let project = |v: ExpandedView| {
        v.projection(&coords, Vec2::ZERO, size)
            .world_to_screen(point)
    };
    assert!(project(view).distance(pointer) < 0.001);
    view.navigate(0.0, Vec2::ZERO, Vec2::X * 0.1);
    assert!(project(view).distance(pointer + Vec2::X * 50.0) < 0.001);
    view.navigate(100.0, anchor, Vec2::splat(100.0));
    assert_eq!(view.zoom, 16.0);
    let proj = view.projection(&coords, Vec2::ZERO, size);
    assert!(proj.world_to_screen(coords.mins).length() < 0.001);
    view.navigate(-100.0, anchor, Vec2::ZERO);
    assert_eq!(view, ExpandedView::default());
}

#[test]
fn map_release_resets_only_the_expanded_view() {
    let mut app = App::new();
    app.init_resource::<AutomapState>()
        .init_resource::<CvarStore>()
        .add_message::<LocalCommandEvent>()
        .add_systems(Startup, register_automap_system)
        .add_systems(Update, handle_automap_commands_system);
    let command = |app: &mut App, command: &str| {
        app.world_mut()
            .write_message(LocalCommandEvent(etgold_cvar::CmdArgs::tokenize(command)));
        app.update();
    };
    command(&mut app, "+mapexpand");
    let zoom = app
        .world()
        .resource::<CvarStore>()
        .0
        .get_f32("cg_automapZoom");
    command(&mut app, "MapZoomIn");
    {
        let mut map = app.world_mut().resource_mut::<AutomapState>();
        assert!(map.view.zoom > 1.0);
        map.view.dragging = true;
        map.view.navigate(0.0, Vec2::ZERO, Vec2::X);
    }
    command(&mut app, "-mapexpand");
    assert_eq!(
        *app.world().resource::<AutomapState>(),
        AutomapState::default()
    );
    assert_eq!(
        app.world()
            .resource::<CvarStore>()
            .0
            .get_f32("cg_automapZoom"),
        zoom
    );
}

#[test]
fn zoom_steps_are_clamped() {
    assert!((adjust_automap_zoom(5.0, true) - 6.0).abs() < 1e-4);
    assert!((adjust_automap_zoom(6.0, false) - 5.0).abs() < 1e-4);
    assert_eq!(adjust_automap_zoom(7.4, true), AUTOMAP_ZOOM_MAX);
    assert_eq!(adjust_automap_zoom(0.71, false), AUTOMAP_ZOOM_MIN);
}

#[test]
fn clipping_keeps_inside_polygon_and_trims_outside() {
    let inside = [
        (Vec2::new(0.0, 0.0), Vec2::new(0.2, 0.2)),
        (Vec2::new(10.0, 0.0), Vec2::new(0.8, 0.2)),
        (Vec2::new(10.0, 10.0), Vec2::new(0.8, 0.8)),
    ];
    assert_eq!(clip_to_unit_uv(&inside), inside.to_vec());
    let half_out = [
        (Vec2::new(0.0, 0.0), Vec2::new(-1.0, 0.5)),
        (Vec2::new(10.0, 0.0), Vec2::new(1.0, 0.5)),
        (Vec2::new(10.0, 10.0), Vec2::new(1.0, 0.6)),
        (Vec2::new(0.0, 10.0), Vec2::new(-1.0, 0.6)),
    ];
    let clipped = clip_to_unit_uv(&half_out);
    assert!(
        clipped
            .iter()
            .all(|(_, uv)| uv.x >= -1e-5 && uv.x <= 1.0 + 1e-5)
    );
    assert!(clipped.iter().any(|(p, _)| (p.x - 5.0).abs() < 1e-4));
    let all_out = [
        (Vec2::ZERO, Vec2::new(2.0, 2.0)),
        (Vec2::X, Vec2::new(3.0, 2.0)),
        (Vec2::Y, Vec2::new(3.0, 3.0)),
    ];
    assert!(clip_to_unit_uv(&all_out).is_empty());
}

#[test]
fn spawn_click_hits_flag_box() {
    let flags = [(1u8, Vec2::new(100.0, 100.0)), (2, Vec2::new(200.0, 100.0))];
    assert_eq!(hit_spawn(&flags, Vec2::new(110.0, 92.0), 16.0), Some(1));
    assert_eq!(hit_spawn(&flags, Vec2::new(205.0, 100.0), 16.0), Some(2));
    assert_eq!(hit_spawn(&flags, Vec2::new(150.0, 100.0), 16.0), None);
}

fn ent(kind: i32, team: CgTeam, data: i32) -> MapEntityInfo {
    MapEntityInfo {
        kind,
        team,
        origin: Vec3::ZERO,
        yaw: None,
        data,
    }
}

#[test]
fn icon_selection_follows_cg_drawmap_filters() {
    use map_entity_type as me;
    let a = CgTeam::Allies;
    assert_eq!(
        classify_map_entity(&ent(me::PLAYER, a, 3), a, 0),
        Some(MapIconKind::Teammate)
    );
    assert_eq!(
        classify_map_entity(&ent(me::PLAYER, a, 0), a, 0),
        None,
        "local player drawn separately"
    );
    assert_eq!(
        classify_map_entity(&ent(me::PLAYER, CgTeam::Axis, 3), a, 0),
        None,
        "enemy hidden"
    );
    assert_eq!(
        classify_map_entity(&ent(me::PLAYER, CgTeam::Axis, 3), CgTeam::Spectator, 0),
        Some(MapIconKind::Teammate)
    );
    assert_eq!(
        classify_map_entity(&ent(me::PLAYER_REVIVE, a, 4), a, 0),
        Some(MapIconKind::Revive)
    );
    assert_eq!(
        classify_map_entity(&ent(me::LANDMINE, a, 0), a, 9),
        Some(MapIconKind::Landmine)
    );
    assert_eq!(
        classify_map_entity(&ent(me::DESTRUCT_2, a, 0), a, 9),
        Some(MapIconKind::Destruct)
    );
    assert_eq!(
        classify_map_entity(&ent(me::TANK_DEAD, a, 0), a, 9),
        Some(MapIconKind::Tank)
    );
    assert_eq!(
        classify_map_entity(&ent(me::NATIVE_RADAR_CONTACT, CgTeam::Axis, 7), a, 0),
        Some(MapIconKind::SpottedEnemy)
    );
    assert_eq!(
        classify_map_entity(&ent(me::NATIVE_SPOTTED_ENEMY, CgTeam::Axis, 7), a, 0),
        Some(MapIconKind::SpottedEnemy)
    );
    assert_eq!(
        classify_map_entity(&ent(me::NATIVE_ENEMY_VEHICLE, CgTeam::Axis, 600), a, 0),
        Some(MapIconKind::EnemyVehicle)
    );
    assert_eq!(
        classify_map_entity(&ent(me::NATIVE_SPOTTED_VEHICLE, CgTeam::Axis, 600), a, 0),
        Some(MapIconKind::EnemyVehicle)
    );
    assert_eq!(
        MapIconKind::SpawnFlag.art_path(CgTeam::Axis),
        Some("gfx/limbo/cm_flagaxis")
    );
    assert_eq!(
        MapIconKind::Landmine.art_path(a),
        Some("sprites/landmine_allied")
    );
    assert!(MapIconKind::Construct.clamps_to_edge() && !MapIconKind::Teammate.clamps_to_edge());
}

#[test]
fn location_file_parses_comments_and_repeats() {
    let text = "// header\n/* block\nstill */\n100 200 30 \"Old City\"\n150 250 30 @\n0 0 0 Nowhere\n-50 60 7 Axis Depot\n";
    let locs = parse_location_file(text);
    assert_eq!(locs.len(), 3);
    assert_eq!(locs[0].name, "Old City");
    assert_eq!(locs[1].name, "Old City");
    assert_eq!(locs[1].origin, Vec3::new(150.0, 250.0, 30.0));
    assert_eq!(locs[2].name, "Axis Depot");
}

#[test]
fn location_describe_uses_names_then_grid() {
    let c = oasis();
    let mut table = LocationTable {
        locations: vec![
            MapLocation {
                origin: Vec3::new(0.0, 0.0, 0.0),
                name: "Pump Station".into(),
            },
            MapLocation {
                origin: Vec3::new(3000.0, 3000.0, 0.0),
                name: "Old City".into(),
            },
        ],
        grid: Some(c.location_grid()),
    };
    assert_eq!(
        table.describe(Vec3::new(2900.0, 2800.0, 0.0), 3, 0),
        "Old City"
    );
    assert_eq!(table.describe(Vec3::new(10.0, 10.0, 0.0), 3, 4), "Pump");
    assert!(
        table
            .describe(Vec3::new(10.0, 10.0, 0.0), LOC_FTEAM | LOC_SHOWCOORDS, 0)
            .starts_with("Pump Station (")
    );
    table.locations.clear();
    let grid = table.describe(Vec3::new(-4000.0, 4000.0, 0.0), 3, 0);
    assert_eq!(grid, "(A,0)");
    assert_eq!(table.describe(Vec3::new(-4000.0, 4000.0, 0.0), 0, 0), "A,0");
    assert_eq!(
        table.describe(Vec3::ZERO, LOC_FTEAM | LOC_KEEPUNKNOWN, 0),
        ""
    );
    table.grid = None;
    assert_eq!(table.describe(Vec3::ZERO, 3, 0), "");
}

#[test]
fn clip_into_reuses_buffers_with_identical_output() {
    let half_out = [
        (Vec2::new(0.0, 0.0), Vec2::new(-1.0, 0.5)),
        (Vec2::new(10.0, 0.0), Vec2::new(1.0, 0.5)),
        (Vec2::new(10.0, 10.0), Vec2::new(1.0, 0.6)),
        (Vec2::new(0.0, 10.0), Vec2::new(-1.0, 0.6)),
    ];
    let (mut out, mut tmp) = (Vec::new(), Vec::new());
    for _ in 0..3 {
        clip_to_unit_uv_into(&half_out, &mut out, &mut tmp);
        assert_eq!(out, clip_to_unit_uv(&half_out));
    }
    let all_out = [
        (Vec2::ZERO, Vec2::new(2.0, 2.0)),
        (Vec2::X, Vec2::new(3.0, 2.0)),
        (Vec2::Y, Vec2::new(3.0, 3.0)),
    ];
    clip_to_unit_uv_into(&all_out, &mut out, &mut tmp);
    assert!(out.is_empty());
}

#[test]
fn circle_outline_lut_matches_direct_trig() {
    let shape = MapShape::Circle {
        center: egui::pos2(10.0, 20.0),
        radius: 30.0,
    };
    let poly = shape.polygon();
    assert_eq!(poly.len(), CIRCLE_SEGMENTS);
    for (i, p) in poly.iter().enumerate() {
        let a = i as f32 / CIRCLE_SEGMENTS as f32 * std::f32::consts::TAU;
        assert_eq!(
            *p,
            egui::pos2(10.0, 20.0) + egui::vec2(a.cos(), a.sin()) * 30.0
        );
    }
}

#[test]
fn medic_marker_tracks_active_class_and_preserves_special_icons() {
    use map_entity_type as me;
    let mut state = CGameState::new();
    let live = LiveMapView {
        team: CgTeam::Allies,
        ..default()
    };
    state.apply_configstring(etgold_cgame::CS_PLAYERS + 3, r"n\Doc\t\2\c\1");
    state.map_entities.push(ent(me::PLAYER, live.team, 3));
    let mut icons = collect_map_icons(&state, &live, &[], false, false);
    assert!(icons[0].medic);
    collect_map_icons_into(&mut icons, &state, &live, &[3], false, true);
    assert!(icons[0].medic);
    assert_eq!(icons[0].kind, MapIconKind::FireteamMate);
    for kind in [
        me::PLAYER_REVIVE,
        me::PLAYER_OBJECTIVE,
        me::NATIVE_RADAR_CONTACT,
    ] {
        state.map_entities[0].kind = kind;
        collect_map_icons_into(&mut icons, &state, &live, &[3], false, true);
        assert!(!icons[0].medic);
    }
    state.map_entities[0].kind = me::PLAYER;
    state.apply_configstring(etgold_cgame::CS_PLAYERS + 3, r"n\Doc\t\2\c\2\lc\1");
    collect_map_icons_into(&mut icons, &state, &live, &[], false, false);
    assert!(!icons[0].medic);
}

#[test]
fn friendly_tint_is_relative_to_the_viewer_and_resets_on_reuse() {
    let mut icons = Vec::new();
    for team in [CgTeam::Axis, CgTeam::Allies] {
        let mut state = CGameState::new();
        state
            .map_entities
            .push(ent(map_entity_type::PLAYER, team, 3));
        let mut live = LiveMapView { team, ..default() };
        collect_map_icons_into(&mut icons, &state, &live, &[], false, false);
        assert!(icons[0].friendly);
        live.team = CgTeam::Spectator;
        collect_map_icons_into(&mut icons, &state, &live, &[], false, false);
        assert!(!icons[0].friendly);
    }
}

#[test]
fn collect_into_reuses_icons_and_matches_fresh_list() {
    use map_entity_type as me;
    let mut state = CGameState::new();
    state.map_entities.push(ent(me::PLAYER, CgTeam::Allies, 3));
    state
        .map_entities
        .push(ent(me::LANDMINE, CgTeam::Allies, 0));
    let mut live = LiveMapView {
        team: CgTeam::Allies,
        ..default()
    };
    live.players
        .insert(3, (Vec3::new(5.0, 6.0, 0.0), Some(90.0)));
    let mut buf = Vec::new();
    collect_map_icons_into(&mut buf, &state, &live, &[3], true, true);
    assert_eq!(buf, collect_map_icons(&state, &live, &[3], true, true));
    assert_eq!(buf[0].kind, MapIconKind::FireteamMate);
    // Fewer icons next frame: stale slots are dropped, kinds / positions refreshed.
    state.map_entities.pop();
    collect_map_icons_into(&mut buf, &state, &live, &[], true, true);
    assert_eq!(buf, collect_map_icons(&state, &live, &[], true, true));
    assert_eq!(buf.len(), 2);
    assert_eq!(buf[0].kind, MapIconKind::Teammate);
}

#[test]
fn map_textures_sync_early_outs_until_art_changes() {
    let mut assets = Assets::<Image>::default();
    let mut data = CommandMapData::default();
    let compass = UiVfsImage::shared(assets.add(Image::default()), UVec2::ONE);
    data.icons.insert("gfx/2d/compass", compass);
    let mut textures = MapTextures::default();
    assert!(textures.needs_sync(&data), "never synced");
    textures.synced = Some(map_textures_signature(&data));
    assert!(
        !textures.needs_sync(&data),
        "unchanged data skips egui lookups"
    );

    // A levelshot without mapcoords is not drawn: no resync.
    let shot = UiVfsImage::shared(assets.add(Image::default()), UVec2::ONE);
    data.levelshot = Some(shot);
    assert!(!textures.needs_sync(&data));
    data.coords = Some(oasis());
    assert!(textures.needs_sync(&data));
    textures.synced = Some(map_textures_signature(&data));

    // New icon art (VFS remount / reload) resyncs.
    let ft = UiVfsImage::shared(assets.add(Image::default()), UVec2::ONE);
    data.icons.insert("sprites/fireteam", ft);
    assert!(textures.needs_sync(&data));
}

#[test]
fn primary_objective_resolution_and_icon_enrichment() {
    use etgold_cgame::{CS_MAIN_ALLIES_OBJECTIVE, CS_MULTI_INFO, CS_MULTI_OBJECTIVE, CS_OID_DATA};
    use map_entity_type as me;

    let mut state = CGameState::new();
    state.apply_configstring(CS_MULTI_INFO, r"\d\0\numobjectives\3");
    // Slot 0: primary wall (`objflags` bit 0 = objective 1), slot 1: health cabinet,
    // slot 2: tank (`objflags` bit 1 = objective 2, `OID_TANK | OID_IS_OBJECTIVE`).
    state.apply_configstring(
        CS_OID_DATA,
        r"\e\100\o\1\s\17\n\Old City Wall\x\512\y\256\z\0",
    );
    state.apply_configstring(
        CS_OID_DATA + 1,
        r"\e\101\o\1\s\32\n\Health Cabinet\x\100\y\100\z\0",
    );
    state.apply_configstring(
        CS_OID_DATA + 2,
        r"\e\102\o\2\s\26\n\the Tank\x\900\y\-300\z\0",
    );
    state.apply_configstring(CS_MAIN_ALLIES_OBJECTIVE, "1");

    // Explicit main objective selects slot 0 and excludes the health cabinet.
    assert_eq!(primary_objective_oids(&state, CgTeam::Allies), 1_u32 << 0);

    // Once objective 1 is completed and main_allies_objective clears, falls back to the first
    // unresolved `CS_MULTI_OBJECTIVE` entry (slot 2 -> objective 2).
    state.apply_configstring(CS_MAIN_ALLIES_OBJECTIVE, "0");
    state.apply_configstring(CS_MULTI_OBJECTIVE, r"\a1\1\a2\0\a3\0");
    assert_eq!(primary_objective_oids(&state, CgTeam::Allies), 1_u32 << 2);

    // `entnfo` tank entity gets its OID name, primary priority, and live indicator position.
    state.map_entities.push(MapEntityInfo {
        kind: me::TANK,
        team: CgTeam::Allies,
        origin: Vec3::new(896.0, -256.0, 0.0),
        yaw: None,
        data: 2,
    });
    let mut live = LiveMapView {
        team: CgTeam::Allies,
        origin: Vec3::new(0.0, 0.0, 0.0),
        ..default()
    };
    live.indicators
        .push((ET_TANK_INDICATOR, Vec3::new(912.0, -272.0, 10.0)));

    let icons = collect_map_icons(&state, &live, &[], false, false);
    let tank = icons
        .iter()
        .find(|i| i.kind == MapIconKind::Tank)
        .expect("tank icon present");
    assert_eq!(tank.label, "the Tank");
    assert_eq!(tank.priority, MapIconPriority::Primary);
    assert_eq!(tank.world, Vec2::new(912.0, -272.0));
    // Deduplicated: no duplicate `MapIconKind::Objective` at slot 2.
    assert!(!icons.iter().any(|i| i.kind == MapIconKind::Objective));

    let summary = primary_objective_summary(&icons, Vec2::ZERO).expect("primary summary");
    assert_eq!(summary.name, "the Tank");
    assert_eq!(summary.tag, "ESCORT");
    assert_eq!(summary.priority, MapIconPriority::Primary);

    // Armed dynamite promotes priority to `Urgent` and wins the summary.
    live.armed_dynamite
        .push((CgTeam::Allies, Vec3::new(500.0, 250.0, 0.0)));
    let icons = collect_map_icons(&state, &live, &[], false, false);
    let summary = primary_objective_summary(&icons, Vec2::ZERO).expect("urgent summary");
    assert_eq!(summary.tag, "DYNAMITE");
    assert_eq!(summary.priority, MapIconPriority::Urgent);
}

#[test]
fn objective_pulse_and_distance_helpers_are_bounded() {
    for t in [-1.0, 0.0, 0.37, 1.5, 42.9, f64::NAN] {
        for urgent in [false, true] {
            let (r, a) = objective_pulse_ring(t, urgent);
            assert!(r.is_finite() && (0.5..=1.7).contains(&r));
            assert!(a.is_finite() && (0.0..=1.0).contains(&a));
            let b = objective_breathe_alpha(t, urgent);
            assert!(b.is_finite() && (0.0..=1.0).contains(&b));
        }
    }
    assert_eq!(format_map_distance(1000.0, 0), "25m");
    assert_eq!(format_map_distance(1000.0, 1), "25m");
    assert_eq!(format_map_distance(120.0, 2), "10ft");
}

fn sample_region(
    index: usize,
    name: &str,
    owner: CgTeam,
    center: Vec3,
    is_hq_team: Option<CgTeam>,
) -> TerritoryRegionView {
    TerritoryRegionView {
        index,
        id: format!("r{index}"),
        name: name.to_owned(),
        owner,
        capturing_team: owner,
        progress_pct: if matches!(owner, CgTeam::Axis | CgTeam::Allies) {
            100
        } else {
            0
        },
        is_hq_team,
        cut_off: false,
        contested: false,
        has_forward_spawn: false,
        has_rally_point: false,
        attackable_by_axis: false,
        attackable_by_allies: false,
        center,
        half_extents_xy: [400.0, 400.0],
        points_axis: u8::from(owner == CgTeam::Axis),
        points_allies: u8::from(owner == CgTeam::Allies),
        points_total: 1,
        inactive: false,
    }
}

#[test]
fn territory_link_classification_and_owner_colors_distinguish_states() {
    let axis_col = territory_owner_color(CgTeam::Axis);
    let allies_col = territory_owner_color(CgTeam::Allies);
    let neutral_col = territory_owner_color(CgTeam::Free);
    assert_ne!(axis_col, allies_col);
    assert_ne!(axis_col, neutral_col);
    assert_ne!(allies_col, neutral_col);

    let axis_a = sample_region(
        0,
        "Axis HQ",
        CgTeam::Axis,
        Vec3::new(-2000.0, 0.0, 0.0),
        Some(CgTeam::Axis),
    );
    let axis_b = sample_region(1, "Depot", CgTeam::Axis, Vec3::new(-800.0, 0.0, 0.0), None);
    let mut axis_cutoff = axis_b.clone();
    axis_cutoff.cut_off = true;
    let mut mid_contested = sample_region(2, "Bridge", CgTeam::Free, Vec3::ZERO, None);
    mid_contested.contested = true;
    let neutral_a = sample_region(
        3,
        "Outpost A",
        CgTeam::Free,
        Vec3::new(400.0, 0.0, 0.0),
        None,
    );
    let neutral_b = sample_region(
        4,
        "Outpost B",
        CgTeam::Free,
        Vec3::new(900.0, 0.0, 0.0),
        None,
    );
    let allies_a = sample_region(
        5,
        "Allies HQ",
        CgTeam::Allies,
        Vec3::new(2000.0, 0.0, 0.0),
        Some(CgTeam::Allies),
    );

    assert_eq!(
        classify_territory_link(&axis_a, &axis_b),
        TerritoryLinkStyle::Supplied(CgTeam::Axis)
    );
    assert_eq!(
        classify_territory_link(&axis_a, &axis_cutoff),
        TerritoryLinkStyle::CutOff
    );
    assert_eq!(
        classify_territory_link(&axis_b, &mid_contested),
        TerritoryLinkStyle::Frontline
    );
    assert_eq!(
        classify_territory_link(&axis_b, &allies_a),
        TerritoryLinkStyle::Frontline
    );
    assert_eq!(
        classify_territory_link(&neutral_a, &neutral_b),
        TerritoryLinkStyle::Neutral
    );

    let s_axis = territory_link_stroke(TerritoryLinkStyle::Supplied(CgTeam::Axis));
    let s_front = territory_link_stroke(TerritoryLinkStyle::Frontline);
    let s_cutoff = territory_link_stroke(TerritoryLinkStyle::CutOff);
    let s_neutral = territory_link_stroke(TerritoryLinkStyle::Neutral);
    assert!(s_axis.width > 0.0 && s_front.width > 0.0 && s_cutoff.width > 0.0);
    assert_ne!(s_axis.color, s_front.color);
    assert_ne!(s_front.color, s_neutral.color);
}

#[test]
fn territory_overlay_paints_links_team_nodes_cutoff_contested_and_capture_bar() {
    let mut r0 = sample_region(
        0,
        "Axis Base",
        CgTeam::Axis,
        Vec3::new(-2200.0, 1200.0, 0.0),
        Some(CgTeam::Axis),
    );
    r0.has_forward_spawn = true;

    let mut r1 = sample_region(
        1,
        "Flank Outpost",
        CgTeam::Axis,
        Vec3::new(-900.0, 400.0, 0.0),
        None,
    );
    r1.cut_off = true;

    let mut r2 = sample_region(2, "River Bridge", CgTeam::Free, Vec3::ZERO, None);
    r2.capturing_team = CgTeam::Axis;
    r2.progress_pct = 55;
    r2.contested = true;
    r2.points_total = 2;

    let mut r3 = sample_region(
        3,
        "East Ridge",
        CgTeam::Allies,
        Vec3::new(1100.0, -500.0, 0.0),
        None,
    );
    r3.has_rally_point = true;

    let r4 = sample_region(
        4,
        "Allies Base",
        CgTeam::Allies,
        Vec3::new(2200.0, -1200.0, 0.0),
        Some(CgTeam::Allies),
    );

    // Include a NaN region and a dangling link to confirm untrusted inputs never panic.
    let bad_region = sample_region(5, "Bad", CgTeam::Free, Vec3::splat(f32::NAN), None);

    let overlay = TerritoryMapOverlay {
        mode: TerritoryPreset::Frontline,
        regions: vec![r0, r1, r2, r3, r4, bad_region],
        links: vec![
            TerritoryLinkView { from: 0, to: 1 },
            TerritoryLinkView { from: 1, to: 2 },
            TerritoryLinkView { from: 2, to: 3 },
            TerritoryLinkView { from: 3, to: 4 },
            TerritoryLinkView { from: 0, to: 99 },
        ],
        capture_points: Vec::new(),
        active_front_index: Some(2),
        axis_tickets: 0,
        allies_tickets: 0,
        axis_score: 20,
        allies_score: 10,
        winner: None,
        hold_team: None,
        hold_progress_pct: 0,
    };

    let active_zone = ActiveCaptureZoneHud {
        region_index: 2,
        region_name: "River Bridge".to_owned(),
        point_index: 0,
        point_name: "A".to_owned(),
        owner: CgTeam::Free,
        capturing_team: CgTeam::Axis,
        progress: 0.55,
        progress_pct: 55,
        contested: true,
        cut_off: false,
        rate_pct_per_sec: 12.0,
    };

    let ctx = egui::Context::default();
    let coords = oasis();
    let mut stats = TerritoryOverlayPaintStats::default();
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(352.0, 352.0), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        let proj = MapProjection::full_map(
            &coords,
            Vec2::new(rect.left(), rect.top()),
            Vec2::new(rect.width(), rect.height()),
        );
        stats =
            paint_territory_overlay(&painter, MapShape::Rect(rect), &proj, &overlay, 1.25, true);
        let bar_rect = egui::Rect::from_min_max(
            egui::pos2(rect.left() + 8.0, rect.bottom() - 32.0),
            egui::pos2(rect.right() - 8.0, rect.bottom() - 6.0),
        );
        paint_active_capture_zone_bar(&painter, bar_rect, &active_zone, 1.25);
        // Tiny degenerate rect must no-op without panicking.
        paint_active_capture_zone_bar(
            &painter,
            egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(2.0, 2.0)),
            &active_zone,
            f64::NAN,
        );
    });
    output.textures_delta.clear();

    assert_eq!(stats.regions_painted, 5);
    assert_eq!(stats.links_painted, 4);
    assert_eq!(stats.cut_off_badges, 1);
    assert_eq!(stats.contested_pulses, 1);
    assert_eq!(stats.progress_bars, 1);

    let mut circle_fills = Vec::new();
    let mut line_count = 0usize;
    let mut rect_count = 0usize;
    fn walk(
        shape: &egui::Shape,
        circles: &mut Vec<egui::Color32>,
        lines: &mut usize,
        rects: &mut usize,
    ) {
        match shape {
            egui::Shape::Circle(c) => {
                if c.fill != egui::Color32::TRANSPARENT {
                    circles.push(c.fill);
                }
            }
            egui::Shape::LineSegment { .. } => *lines += 1,
            egui::Shape::Rect(_) => *rects += 1,
            egui::Shape::Vec(v) => {
                for s in v {
                    walk(s, circles, lines, rects);
                }
            }
            _ => {}
        }
    }
    for clipped in &output.shapes {
        walk(
            &clipped.shape,
            &mut circle_fills,
            &mut line_count,
            &mut rect_count,
        );
    }

    assert!(circle_fills.contains(&territory_owner_color(CgTeam::Axis)));
    assert!(circle_fills.contains(&territory_owner_color(CgTeam::Allies)));
    assert!(circle_fills.contains(&territory_owner_color(CgTeam::Free)));
    assert!(line_count >= 4, "expected painted adjacency link segments");
    assert!(
        rect_count >= 3,
        "expected progress bar and capture zone rects"
    );
}

#[test]
fn territory_objective_priority_resolves_axis_allies_spectator_and_multipoint() {
    use etgold_cgame::territory::{
        CS_TERRITORY_CAPPOINTS_BASE, CS_TERRITORY_META, CS_TERRITORY_REGIONS_BASE,
        REGION_FLAG_ATTACKABLE_ALLIES, REGION_FLAG_ATTACKABLE_AXIS, REGION_FLAG_CONTESTED,
        REGION_FLAG_CUT_OFF, REGION_FLAG_HQ_ALLIES, REGION_FLAG_HQ_AXIS,
    };

    let mut state = CGameState::new();
    let meta = "v=1;m=0;rc=4;lc=0;at=0;lt=0;as=20;ls=10;af=-1;w=0;wh=0:0";
    let f_hq_a = REGION_FLAG_HQ_AXIS;
    let f_depot = REGION_FLAG_CUT_OFF | REGION_FLAG_ATTACKABLE_ALLIES;
    let f_mill = REGION_FLAG_ATTACKABLE_AXIS | REGION_FLAG_ATTACKABLE_ALLIES;
    let f_bridge = REGION_FLAG_CONTESTED | REGION_FLAG_ATTACKABLE_AXIS;
    let f_hq_l = REGION_FLAG_HQ_ALLIES;
    let regions = format!(
        "0,hq_a,Axis HQ,1,1,100,{f_hq_a},-3000,0,0,400,400,1,0,1|\
         1,depot,Supply Depot,1,1,100,{f_depot},-1200,0,0,400,400,1,0,1|\
         2,millford,Millford Crossing,0,0,0,{f_mill},0,0,0,600,600,1,1,2|\
         3,bridge,River Bridge,2,1,45,{f_bridge},1600,0,0,500,500,0,1,1|\
         4,hq_l,Allies HQ,2,2,100,{f_hq_l},3000,0,0,400,400,0,1,1"
    );
    // Multi-point Millford Crossing: A owned by Axis (-200,0), B owned by Allies (400,0).
    let caps = "2,0,A,1,1,100,0,1000,-200,0,0,256|2,1,B,2,2,100,0,1000,400,0,0,256";
    let ter = &mut state.territory;
    assert!(ter.apply_configstring(CS_TERRITORY_META, meta, 1000));
    assert!(ter.apply_configstring(CS_TERRITORY_REGIONS_BASE, &regions, 1000));
    assert!(ter.apply_configstring(CS_TERRITORY_CAPPOINTS_BASE, caps, 1000));

    // Axis has Supply Depot cut off -> Urgent CUT OFF takes precedence over attackable Millford.
    let mut live = LiveMapView {
        team: CgTeam::Axis,
        origin: Vec3::new(-500.0, 0.0, 0.0),
        ..Default::default()
    };
    let icons = collect_map_icons(&state, &live, &[], false, false);
    let axis_summary = primary_objective_summary(&icons, live.origin.truncate()).unwrap();
    assert_eq!(axis_summary.priority, MapIconPriority::Urgent);
    assert_eq!(axis_summary.tag, "CUT OFF");
    assert_eq!(axis_summary.name, "Supply Depot");

    // Allies has River Bridge contested -> Urgent DEFEND takes precedence over attackable sectors.
    live.team = CgTeam::Allies;
    let icons = collect_map_icons(&state, &live, &[], false, false);
    let allies_summary = primary_objective_summary(&icons, live.origin.truncate()).unwrap();
    assert_eq!(allies_summary.priority, MapIconPriority::Urgent);
    assert_eq!(allies_summary.tag, "DEFEND");
    assert_eq!(allies_summary.name, "River Bridge");

    // Spectator sees contested River Bridge as Urgent.
    live.team = CgTeam::Spectator;
    let icons = collect_map_icons(&state, &live, &[], false, false);
    let spec_summary = primary_objective_summary(&icons, live.origin.truncate()).unwrap();
    assert_eq!(spec_summary.priority, MapIconPriority::Urgent);
    assert_eq!(spec_summary.name, "River Bridge");

    // Once Depot is reconnected, Axis targets unowned point [B] inside multi-point Millford.
    let reconn = format!(
        "0,hq_a,Axis HQ,1,1,100,{f_hq_a},-3000,0,0,400,400,1,0,1|\
         1,depot,Supply Depot,1,1,100,{REGION_FLAG_ATTACKABLE_ALLIES},-1200,0,0,400,400,1,0,1|\
         2,millford,Millford Crossing,0,0,0,{f_mill},0,0,0,600,600,1,1,2|\
         3,bridge,River Bridge,2,2,100,{REGION_FLAG_ATTACKABLE_AXIS},1600,0,0,500,500,0,1,1|\
         4,hq_l,Allies HQ,2,2,100,{f_hq_l},3000,0,0,400,400,0,1,1"
    );
    let ter = &mut state.territory;
    assert!(ter.apply_configstring(CS_TERRITORY_REGIONS_BASE, &reconn, 2000));
    live.team = CgTeam::Axis;
    live.origin = Vec3::new(-300.0, 0.0, 0.0);
    let icons = collect_map_icons(&state, &live, &[], false, false);
    let cap_summary = primary_objective_summary(&icons, live.origin.truncate()).unwrap();
    assert_eq!(cap_summary.priority, MapIconPriority::Primary);
    assert_eq!(cap_summary.tag, "CAPTURE");
    assert_eq!(cap_summary.name, "Millford Crossing [B]");
    assert_eq!(cap_summary.world, Vec2::new(400.0, 0.0));

    // Emitted territory objective icon clamps to the compass rim when off-disc.
    let obj_icon = icons
        .iter()
        .find(|i| i.kind == MapIconKind::Objective)
        .expect("territory objective icon emitted");
    assert!(obj_icon.kind.clamps_to_edge());

    // Frontline mode prefers active_front_index even when another sector is closer.
    let fl_meta = "v=1;m=1;rc=5;lc=0;at=0;lt=0;as=20;ls=10;af=3;w=0;wh=0:0";
    let ter = &mut state.territory;
    assert!(ter.apply_configstring(CS_TERRITORY_META, fl_meta, 3000));
    let fl_target = resolve_territory_objective(
        state.territory.map_overlay_ref(),
        CgTeam::Axis,
        Vec2::new(-100.0, 0.0),
    )
    .expect("frontline target");
    assert_eq!(fl_target.region_index, 3);
    assert_eq!(fl_target.directive, TerritoryDirective::Capture);
    assert_eq!(fl_target.label, "River Bridge");
    // The other attackable front stays on the full map. Axis already holds A.
    let expanded = collect_map_icons(&state, &live, &[], false, true);
    assert!(
        expanded
            .iter()
            .any(|i| i.world == Vec2::new(400., 0.) && i.tag_override == Some("CAPTURE"))
    );
    assert!(!expanded.iter().any(|i| i.world == Vec2::new(-200., 0.)));
    assert!(!expanded.iter().any(|i| i.world == Vec2::new(-1200., 0.)));
}

#[test]
fn native_objectives_share_labels_directions_and_capture_state() {
    use etgold_cgame::CS_OID_DATA;

    let mut state = CGameState::new();
    let live = LiveMapView {
        team: CgTeam::Allies,
        origin: Vec3::new(100., 64., 20.),
        ..default()
    };
    let flag = r"\eg_hud\flag\eg_radius\112\eg_label\Ridge\n\Ridge courtyard\x\100\y\64\z\20";
    state.apply_configstring(CS_OID_DATA, &format!(r"{flag}\s\17"));
    state.apply_configstring(
        CS_OID_DATA + 1,
        r"\eg_hud\inactive\n\Locked\x\101\y\64\z\20",
    );
    let icons = collect_map_icons(&state, &live, &[], false, true);
    assert_eq!(icons.len(), 2);
    let target = primary_objective_summary(&icons, live.origin.truncate()).unwrap();
    assert_eq!((target.name.as_str(), target.tag), ("Ridge", "CAPTURE"));
    let mut count = 0;
    guidance::world_targets(&state, live.team, live.origin, 0, |t| {
        count += 1;
        assert_eq!(t.label, target.name);
        assert_eq!(t.origin.truncate(), target.world);
    });
    assert_eq!(count, 1);
    assert!(local_capture(&state, live.team, live.origin + Vec3::Z * 113.).is_none());
    state.apply_configstring(CS_OID_DATA, &format!(r"{flag}\s\18\eg_marker\0"));
    let zone = local_capture(&state, live.team, live.origin).unwrap();
    assert_eq!(zone.progress_pct, 100);
    assert_eq!(zone.point_name, "DEFEND");
    guidance::world_targets(&state, live.team, live.origin, 0, |_| {
        panic!("hidden badge")
    });
    state.apply_configstring(CS_OID_DATA, &format!(r"{flag}\s\22"));
    assert!(local_capture(&state, live.team, live.origin).is_none());
    assert_eq!(collect_map_icons(&state, &live, &[], false, true).len(), 1);
}

#[test]
fn remote_armed_sites_override_normal_guidance_until_cleared() {
    use etgold_cgame::CS_OID_DATA;
    let mut state = CGameState::new();
    state.server_time_ms = 5100;
    let gate = r"\eg_hud\destroy\s\1\n\Harbor gate\x\21000\y\-6000\z\32";
    state.apply_configstring(CS_OID_DATA, gate);
    state.apply_configstring(
        CS_OID_DATA + 1,
        r"\eg_hud\destroy\s\1\n\Oil manifold\x\200\y\100\z\32",
    );
    let mut live = LiveMapView {
        team: CgTeam::Axis,
        ..default()
    };
    let initial = collect_map_icons(&state, &live, &[], false, true);
    assert_eq!(initial.len(), 3);
    assert_eq!(initial[0].tag_override, Some("DEFEND"));
    assert_ne!(initial[0].art_path(), action_art(Some("DYNAMITE")));
    assert_ne!(initial[0].art_path(), action_art(Some("CAPTURE")));

    // Outside snapshot range there is no local missile or map entity.
    let armed = format!(r"{gate}\eg_armed\2 30000 21030 -6032 49");
    state.apply_configstring(CS_OID_DATA, &armed);
    let pos = Vec3::new(21030., -6032., 49.);
    for (team, action) in [(CgTeam::Axis, "DEFUSE"), (CgTeam::Allies, "GUARD")] {
        live.team = team;
        for expanded in [false, true] {
            let icons = collect_map_icons(&state, &live, &[], false, expanded);
            let primary = primary_objective_summary(&icons, Vec2::ZERO).unwrap();
            assert_eq!(primary.world, pos.truncate());
            assert_eq!(primary.tag, action);
            assert_eq!(primary.name, "Harbor gate 25s");
            assert_eq!(primary.priority, MapIconPriority::Urgent);
        }
        let prompt = local_prompt(&state, team, Vec3::ZERO).unwrap();
        assert!(prompt.text.contains("Harbor gate"));
        assert_eq!(prompt.seconds, Some(25));
        let mut seen = false;
        guidance::world_targets(&state, team, Vec3::ZERO, 5100, |t| {
            if t.origin == pos {
                assert_eq!(t.tag, Some(action));
                seen = true;
            }
        });
        assert!(seen);
    }
    live.armed_dynamite.push((CgTeam::Allies, pos));
    assert_eq!(collect_map_icons(&state, &live, &[], false, true).len(), 3);
    state.apply_configstring(CS_OID_DATA, gate);
    // A stale nearby missile must not resurrect a cleared alert.
    let icons = collect_map_icons(&state, &live, &[], false, true);
    assert!(!icons.iter().any(MapIcon::is_armed_site));
    live.armed_dynamite.clear();
    assert!(local_prompt(&state, live.team, Vec3::ZERO).is_none());
    state.apply_configstring(CS_OID_DATA, &armed);
    state.server_time_ms = 30000;
    assert!(local_prompt(&state, live.team, Vec3::ZERO).is_none());
    state.apply_configstring(CS_OID_DATA, &format!(r"{gate}\eg_armed\1 40000 NaN 0 0"));
    assert!(local_prompt(&state, live.team, Vec3::ZERO).is_none());
}

#[test]
fn native_tasks_filter_builders_couriers_and_fallback_landmarks() {
    use etgold_cgame::CS_OID_DATA;
    let mut state = CGameState::new();
    for (slot, data) in [
        r"\eg_hud\build\s\2\n\Crossing\x\100",
        r"\eg_hud\built\s\2\n\Bridge\x\200",
        r"\eg_hud\pickup\s\1\n\Book\x\300",
        r"\eg_hud\deliver\eg_couriers\7 9\s\2\n\Pier\x\400",
        r"\eg_hud\inactive\s\1\n\Locked\x\500",
        r"\s\16\n\Landmark\x\600",
    ]
    .iter()
    .enumerate()
    {
        state.apply_configstring(CS_OID_DATA + slot as u16, data);
    }
    let tags = |state: &CGameState, team| {
        let live = LiveMapView { team, ..default() };
        let mut tags: Vec<_> = collect_map_icons(state, &live, &[], false, true)
            .into_iter()
            .filter_map(|icon| icon.tag_override)
            .collect();
        tags.sort_unstable();
        tags
    };
    state.local_client_num = 1;
    assert_eq!(tags(&state, CgTeam::Axis), ["DEFEND", "DEFEND", "DYNAMITE"]);
    assert_eq!(tags(&state, CgTeam::Allies), ["BUILD", "COLLECT", "SECURE"]);
    state.local_client_num = 9;
    assert_eq!(tags(&state, CgTeam::Allies), ["BUILD", "DELIVER"]);
}

#[test]
fn norddal_compass_shows_reverse_opportunities_and_destination() {
    let mut state = CGameState::new();
    state.match_info.map_name = "norddal".into();
    crate::bridge::mission::fixture(&mut state);
    let mut live = LiveMapView {
        team: CgTeam::Allies,
        ..default()
    };
    for (motion, label) in [
        ("0 0", "Guard train"),
        ("0 0 board", "Board to reverse"),
        ("1 0 station", "Back to station"),
        ("1 0 siding", "Back to siding"),
        ("1 0 bridgehead", "Back to bridgehead"),
    ] {
        let scene = format!("norddal 0 0 0 0 hud 15 0 20000 -9472 waiting {motion}");
        state.apply_configstring(922, &scene);
        let icons = collect_map_icons(&state, &live, &[], false, false);
        assert_eq!(icons[0].label, label);
    }
    live.team = CgTeam::Axis;
    let icons = collect_map_icons(&state, &live, &[], false, false);
    assert_eq!(icons[0].label, "Retake train");
    assert_eq!(icons[0].world, Vec2::new(20000., -9472.));
    live.movers.insert(2, Vec3::new(19993.5, -9472., 1792.));
    let icons = collect_map_icons(&state, &live, &[], false, false);
    assert_eq!(icons[0].world, Vec2::new(19993.5, -9472.));
}

#[test]
fn norddal_after_crossing_only_the_train_remains_for_allies() {
    let mut state = CGameState::new();
    state.match_info.map_name = "norddal".into();
    crate::bridge::mission::fixture(&mut state);
    let digest = state.scenario.as_ref().unwrap().digest;
    let scene = etgold_net::scenario::Scene::encode(
        digest,
        &[],
        "0 0 0 0 hud 15 0 -3648 0 waiting 1 0 relay-closed cp=2",
    )
    .unwrap();
    state.apply_configstring(922, &scene);
    let live = LiveMapView {
        team: CgTeam::Allies,
        origin: Vec3::new(0., 32., 1434.),
        ..default()
    };
    let icons = collect_map_icons(&state, &live, &[], false, false);
    assert_eq!(icons.len(), 2); // Train and local player.
    assert_eq!(icons[0].tag_override, Some("STOP"));
    assert_eq!(icons[0].label, "Stop train");
    assert_eq!(
        local_prompt(&state, live.team, live.origin).unwrap().text,
        "Stop train"
    );
    let mission = guidance::mission(&state).unwrap();
    assert_eq!(mission.briefing(live.team, 0), Some("escort_local"));
    assert_eq!(mission.approach(live.origin, live.team), None);
}

#[test]
fn norddal_relay_prompts_work_in_either_order_and_identify_the_courier() {
    let mut state = CGameState::new();
    state.match_info.map_name = "norddal".into();
    crate::bridge::mission::fixture(&mut state);
    state.local_client_num = 2;
    state.server_time_ms = 1000;
    let hut = Vec3::new(2048., 6656., 542.);
    let office = Vec3::new(0., 32., 1432.);
    let hall = Vec3::new(21632., -9920., 1824.);
    state.apply_configstring(
        922,
        "norddal 0 0 0 0 hud 6 0 22016 -9472 waiting 0 0 hall-speed=3 relay",
    );
    assert_eq!(
        local_capture(&state, CgTeam::Axis, hall)
            .unwrap()
            .point_name,
        "3s"
    );
    assert!(local_capture(&state, CgTeam::Allies, hut).is_none());
    assert_eq!(
        local_prompt(&state, CgTeam::Allies, hut).unwrap().text,
        "Use to send orders"
    );
    assert_eq!(
        local_prompt(&state, CgTeam::Allies, office).unwrap().text,
        "Use to connect receiver"
    );
    state.apply_configstring(
        922,
        "norddal 0 0 0 0 hud 15 0 22016 -9472 waiting 0 0 relay connected",
    );
    assert_eq!(
        guidance::mission(&state)
            .unwrap()
            .briefing(CgTeam::Allies, state.server_time_ms),
        Some("transmit")
    );
    assert_eq!(
        local_prompt(&state, CgTeam::Axis, office).unwrap().text,
        "Use to disconnect receiver"
    );
    state.apply_configstring(
        922,
        "norddal 0 0 0 0 hud 15 90 22016 -9472 carried 0 0 relay connected signal=91000 courier=2",
    );
    assert_eq!(
        guidance::mission(&state)
            .unwrap()
            .briefing(CgTeam::Allies, state.server_time_ms),
        Some("carry")
    );
    state.local_client_num = 3;
    state.apply_configstring(
        922,
        "norddal 0 0 0 0 hud 15 90 22016 -9472 carried 0 0 relay connected signal=91000 courier=2",
    );
    assert_eq!(
        guidance::mission(&state)
            .unwrap()
            .briefing(CgTeam::Allies, state.server_time_ms),
        Some("linked")
    );
    assert_eq!(
        local_prompt(&state, CgTeam::Allies, office)
            .unwrap()
            .seconds,
        Some(90)
    );
    state.apply_configstring(
        922,
        "norddal 0 0 0 36000 hud 15 90 22016 -9472 delivered 0 0 relay connected",
    );
    assert_eq!(
        local_prompt(&state, CgTeam::Axis, office).unwrap().text,
        "Use to cancel"
    );
    let deck = local_prompt(&state, CgTeam::Axis, office + Vec3::Z * 384.).unwrap();
    assert!(deck.text.contains("Stairs"));
    assert_eq!(deck.seconds, Some(35));
}

#[test]
fn norddal_local_objectives_show_progress_actions_and_warnings() {
    let mut state = CGameState::new();
    state.match_info.map_name = "maps/Norddal.egw".into();
    crate::bridge::mission::fixture(&mut state);
    let hall = Vec3::new(21632., -9920., 1824.);
    let hut = Vec3::new(2048., 6656., 540.);
    let lookout = Vec3::new(6656., 7424., 2466.);
    state.apply_configstring(
        922,
        "norddal 0 0 0 0 hud 6 45 22016 -9472 signalling 0 0 hut-contested",
    );
    assert_eq!(
        guidance::mission(&state)
            .unwrap()
            .briefing(CgTeam::Axis, state.server_time_ms),
        Some("hall")
    );
    assert_eq!(
        guidance::mission(&state)
            .unwrap()
            .briefing(CgTeam::Allies, state.server_time_ms),
        Some("hut")
    );
    assert_eq!(
        guidance::mission(&state)
            .unwrap()
            .briefing(CgTeam::Spectator, state.server_time_ms),
        None
    );
    let capture = local_capture(&state, CgTeam::Axis, hall).unwrap();
    assert_eq!(capture.point_name, "9s");
    assert_eq!(capture.progress, 0.4);
    let contest = local_capture(&state, CgTeam::Allies, hut).unwrap();
    assert!(contest.contested);
    assert_eq!(contest.progress, 0.5);
    assert!(local_capture(&state, CgTeam::Axis, hall - Vec3::Z * 200.).is_none());
    assert!(local_capture(&state, CgTeam::Spectator, hall).is_none());
    state.apply_configstring(922, "norddal 0 0 0 0 hud 15 45 22016 -9472 waiting 0 0");
    assert!(local_capture(&state, CgTeam::Axis, hall).is_none());
    assert_eq!(
        local_prompt(&state, CgTeam::Axis, lookout).unwrap().text,
        "Use to trigger avalanche"
    );
    assert!(local_prompt(&state, CgTeam::Allies, lookout).is_none());
    state.apply_configstring(922, "norddal 0 0 6000 0 hud 15 45 22016 -9472 waiting 0 0");
    state.server_time_ms = 1200;
    assert!(local_capture(&state, CgTeam::Allies, hut).is_none());
    for team in [CgTeam::Axis, CgTeam::Allies] {
        assert_eq!(
            guidance::mission(&state)
                .unwrap()
                .briefing(team, state.server_time_ms),
            Some("slide")
        );
    }
    let warning = local_prompt(&state, CgTeam::Allies, hut).unwrap();
    assert!(warning.urgent);
    assert_eq!(warning.seconds, Some(5));
    state.server_time_ms = 6000;
    assert!(local_prompt(&state, CgTeam::Axis, lookout).is_none());

    let camp = Vec3::new(8448., -10496., 674.);
    let office = Vec3::new(0., 32., 1434.);
    state.apply_configstring(922, "norddal 306000 0 -1 0 hud 15 90 1000 0 delivered 1 0");
    assert_eq!(
        local_prompt(&state, CgTeam::Allies, camp).unwrap().text,
        "Use to light the bonfire"
    );
    assert_eq!(
        local_prompt(&state, CgTeam::Allies, office).unwrap().text,
        "Use to start bridge countdown"
    );
    state.apply_configstring(
        922,
        "norddal 306000 1 -1 41000 hud 15 90 1000 0 delivered 1 0",
    );
    let cancel = local_prompt(&state, CgTeam::Axis, office).unwrap();
    assert_eq!(cancel.text, "Use to cancel");
    assert_eq!(cancel.seconds, Some(35));
}

#[test]
fn norddal_compass_replaces_landmarks_with_live_tasks_and_alerts() {
    let mut state = CGameState::new();
    state.match_info.map_name = "norddal".into();
    crate::bridge::mission::fixture(&mut state);
    let live = LiveMapView {
        team: CgTeam::Axis,
        origin: Vec3::new(0., 32., 1434.),
        ..default()
    };
    state
        .map_entities
        .push(ent(map_entity_type::COMMANDMAP_MARKER, live.team, 0));
    state.apply_configstring(922, "norddal 0 0 0 0 hud 15 0 20000 -9472 waiting 1");
    let icons = collect_map_icons(&state, &live, &[], false, false);
    assert_eq!(icons.len(), 3); // Train, avalanche lookout and local player.
    assert_eq!(icons[1].label, "Avalanche lookout");
    assert_eq!(icons[0].world, Vec2::new(20000., -9472.));
    assert_eq!(icons[0].label, "Escort train");
    let expanded = collect_map_icons(&state, &live, &[], false, true);
    assert!(!expanded.iter().any(|i| i.kind == MapIconKind::Marker));

    state.apply_configstring(
        922,
        "norddal 0 0 0 0 48 64 540 hud 15 90 1000 0 dropped 1 20000",
    );
    let icons = collect_map_icons(&state, &live, &[], false, false);
    let task = primary_objective_summary(&icons, Vec2::ZERO).unwrap();
    assert_eq!(task.world, Vec2::new(48., 64.));
    assert_eq!(task.name, "Guard orders 20s");
    assert_eq!(task.priority, MapIconPriority::Urgent);

    state.server_time_ms = 1000;
    state.apply_configstring(922, "norddal 0 0 0 35000 hud 15 90 1000 0 delivered 1");
    let icons = collect_map_icons(&state, &live, &[], false, false);
    assert_eq!(icons.len(), 2);
    assert_eq!(icons[0].label, "Use to cancel 34s");
    assert_eq!(icons[0].tag_override, Some("CANCEL"));
    assert!(icons[0].art_path().is_some());

    // Old servers and malformed scenes retain the stock map.
    for scene in [
        "norddal 0 0 0 0",
        "norddal 0 0 0 0 hud 15 0 NaN 0 waiting 1",
    ] {
        state.apply_configstring(922, scene);
        let icons = collect_map_icons(&state, &live, &[], false, false);
        assert!(icons.iter().any(|i| i.kind == MapIconKind::Marker));
    }
}

#[test]
fn renamed_hold_only_map_needs_matching_public_progress() {
    use etgold_net::scenario::{Progress, SLOT, Scene};
    let mut state = CGameState::new();
    state.match_info.map_name = "community_town".into();
    let def = etgold_bsp::scenario::Definition::parse(include_str!(
        "../../../../../docs/modding/examples/hold.toml"
    ))
    .unwrap();
    let digest = def.digest;
    let square = def.zones["courtyard"].centre;
    let tower = def.zones["platform"].centre;
    state.scenario = Some(def.into());
    let holds = [
        Progress {
            elapsed: 6000,
            rate: 3,
            contested: false,
        },
        Progress::default(),
    ];
    state.apply_configstring(SLOT, &Scene::encode(digest, &holds, "").unwrap());
    let bar = local_capture(&state, CgTeam::Allies, square).unwrap();
    assert_eq!(bar.point_name, "3s");
    assert_eq!(bar.progress_pct, 40);
    assert!(local_capture(&state, CgTeam::Allies, tower).is_none());
    state.apply_configstring(SLOT, &Scene::encode(digest ^ 1, &holds, "").unwrap());
    assert!(local_capture(&state, CgTeam::Allies, square).is_none());
    state.apply_configstring(SLOT, "norddal 0 0 0 0 hud 15 0 0 0 waiting 0 0");
    assert!(state.scenario_view().is_none());
}
