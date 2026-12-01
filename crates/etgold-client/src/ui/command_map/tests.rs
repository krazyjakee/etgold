use super::*;
use etgold_cgame::Team as CgTeam;
use bevy_egui::egui;
use etgold_cgame::{MapEntityInfo, map_entity_type};
use super::paint::{CIRCLE_SEGMENTS, map_textures_signature, objective_pulse_ring};
use super::objectives::primary_objective_oids;
use super::icons::classify_map_entity;
use super::projection::{clip_to_unit_uv_into, hit_spawn};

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
    assert_eq!(
        table.describe(Vec3::ZERO, LOC_FTEAM | LOC_KEEPUNKNOWN, 0),
        "Unknown"
    );
    assert_eq!(table.describe(Vec3::new(-4000.0, 4000.0, 0.0), 0, 0), "A,0");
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
    use etgold_cgame::{
        CS_MAIN_ALLIES_OBJECTIVE, CS_MULTI_INFO, CS_MULTI_OBJECTIVE, CS_OID_DATA,
    };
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
