use std::fmt::Write as _;

use glam::{Vec2, Vec3};

use super::map_brushes::{
    PLATFORM, REVETMENT, push_ground_wall, push_river_end_barriers, push_river_water_brushes,
};
use super::terrain::{Obb, Terrain, depot_platform, hq_revetments, river_x};
use super::{IRON_VALLEY_HALF_EXTENT, compounds, fieldcraft, objectives, river, stock};

#[derive(Default)]
pub(super) struct Layout {
    pub(super) map_source: String,
    /// Scatter keep-out circles (spawns, vehicle pads, capture points, cover walls).
    pub(super) keep_out: Vec<(Vec2, f32)>,
    /// Gameplay entities (spawns, objectives, MG42s, cabinets, vehicle pads) and the cover
    /// dressing that belongs to them.
    pub(super) gameplay: objectives::GameplayPlan,
}

/// Territory region: `(id, display name, mins_xy, maxs_xy, hq team)`.
type TerritoryDef = (
    &'static str,
    &'static str,
    [f32; 2],
    [f32; 2],
    Option<&'static str>,
);

pub(super) const TERRITORIES: [TerritoryDef; 9] = [
    (
        "axis_hq",
        "Axis Headquarters",
        [-24_576.0, -5_200.0],
        [-15_600.0, 5_200.0],
        Some("axis"),
    ),
    (
        "westbrook",
        "Westbrook Village",
        [-15_600.0, 2_200.0],
        [-4_400.0, 14_000.0],
        None,
    ),
    (
        "kesselfeld",
        "Kesselfeld Farm",
        [-15_600.0, -13_000.0],
        [-5_000.0, -2_200.0],
        None,
    ),
    (
        "radar_hill",
        "Radar Hill",
        [-2_400.0, 12_800.0],
        [8_600.0, 21_200.0],
        None,
    ),
    (
        "millford",
        "Millford Crossing",
        [-4_400.0, -3_200.0],
        [4_800.0, 3_200.0],
        None,
    ),
    (
        "rail_depot",
        "Rail Depot",
        [-9_400.0, -21_200.0],
        [2_800.0, -13_000.0],
        None,
    ),
    (
        "hollow_farm",
        "Hollow Farm",
        [4_800.0, 2_200.0],
        [15_600.0, 12_800.0],
        None,
    ),
    (
        "eastvale",
        "Eastvale Village",
        [4_400.0, -14_000.0],
        [15_600.0, -2_200.0],
        None,
    ),
    (
        "allies_hq",
        "Allied Headquarters",
        [15_600.0, -5_200.0],
        [24_576.0, 5_200.0],
        Some("allies"),
    ),
];

/// Territory lattice: Millford is reached only through the villages and farms, while Radar Hill
/// and the Rail Depot form optional outer flank chains.
const TERRITORY_LINKS: [(&str, &str); 12] = [
    ("axis_hq", "westbrook"),
    ("axis_hq", "kesselfeld"),
    ("westbrook", "radar_hill"),
    ("westbrook", "millford"),
    ("kesselfeld", "rail_depot"),
    ("kesselfeld", "millford"),
    ("radar_hill", "hollow_farm"),
    ("rail_depot", "eastvale"),
    ("millford", "hollow_farm"),
    ("millford", "eastvale"),
    ("hollow_farm", "allies_hq"),
    ("eastvale", "allies_hq"),
];

/// Contested capture site: `(territory, site, road, point name, capture radius)`.
pub(super) type CaptureSite = (&'static str, &'static str, &'static str, &'static str, f32);

pub(super) const CAPTURE_SITES: [CaptureSite; 8] = [
    ("westbrook", "westbrook", "north_road", "A", 440.0),
    ("kesselfeld", "kesselfeld", "south_road", "A", 420.0),
    ("radar_hill", "radar_hill", "radar_track", "A", 460.0),
    ("millford", "millford_w", "highway", "A", 420.0),
    ("millford", "millford_e", "highway", "B", 420.0),
    ("rail_depot", "rail_depot", "depot_track", "A", 480.0),
    ("hollow_farm", "hollow_farm", "north_road", "A", 420.0),
    ("eastvale", "eastvale", "south_road", "A", 440.0),
];

pub(super) fn push_entity(out: &mut String, props: &[(&str, String)]) {
    out.push_str("{\n");
    for (k, v) in props {
        let _ = writeln!(out, "\"{k}\" \"{v}\"");
    }
    out.push_str("}\n");
}

pub(super) fn origin_str(p: Vec3) -> String {
    format!("{} {} {}", p.x.round(), p.y.round(), p.z.round())
}

pub(super) fn territory_bounds(region_id: &str) -> ([f32; 2], [f32; 2]) {
    TERRITORIES
        .iter()
        .find(|(id, ..)| *id == region_id)
        .map(|(_, _, lo, hi, _)| (*lo, *hi))
        .unwrap_or(([-IRON_VALLEY_HALF_EXTENT; 2], [IRON_VALLEY_HALF_EXTENT; 2]))
}

pub(super) fn build_map_source(t: &Terrain, layout: &mut Layout) {
    let out = &mut layout.map_source;
    out.push_str("// Original ETGold Iron Valley 128p showcase geometry\n{\n");
    // No `egw_no_fog`: the client's aerial haze turns distant ridges blue-grey so the valley's
    // scale reads (`egw_bounds_*` keys are added after compilation, see `apply_world_bounds`).
    out.push_str("\"classname\" \"worldspawn\"\n\"message\" \"Iron Valley\"\n");
    let _ = writeln!(out, "\"sky\" \"{}\"", stock::SKY_SHADER);

    // Road bridges (the Millford span's middle is the `egw_objective`), towpath ledges, and
    // footbridges / weir / wrecked rail bridge at the river crossings.
    river::push_road_bridges(t, out);
    river::push_river_structures(t, out);

    for obb in hq_revetments() {
        push_ground_wall(t, out, &obb, 96.0, REVETMENT);
    }
    let plat = depot_platform();
    push_ground_wall(t, out, &plat, 44.0, PLATFORM);
    for sign in [-1.0f32, 1.0] {
        let ramp = Obb::new(
            plat.c + Vec2::new(0.0, sign * (plat.half.y + 56.0)),
            Vec2::new(plat.half.x - 8.0, 56.0),
            0.0,
        );
        push_ground_wall(t, out, &ramp, 20.0, PLATFORM);
    }

    push_river_water_brushes(out);
    push_river_end_barriers(out);

    // Capture-site compounds: churchyard / estate / yard walls, garden walls and gate pillars.
    compounds::emit_brushes(t, out, &mut layout.keep_out);
    // Fieldcraft: dry-stone field walls breaking the valley into rooms.
    fieldcraft::push_field_walls(t, out);
    out.push_str("}\n");
    river::push_bridge_objective(t, out);
    river::push_assault_bridges(t, out);

    // Territories, links and capture points.
    for (id, name, lo, hi, hq) in TERRITORIES {
        let mut props = vec![
            ("classname", "territory_region".to_owned()),
            ("region_id", id.to_owned()),
            ("region_name", name.to_owned()),
            ("mins", format!("{} {} -1024", lo[0], lo[1])),
            ("maxs", format!("{} {} 4096", hi[0], hi[1])),
        ];
        if let Some(team) = hq {
            props.push(("is_hq_team", team.to_owned()));
        }
        // Small-population layout: the outer flank sectors only join big matches.
        if objectives::is_flank_region(id) {
            props.push(("min_players", objectives::FLANK_MIN_PLAYERS.to_owned()));
        }
        push_entity(out, &props);
    }
    for (a, b) in TERRITORY_LINKS {
        let mut props = vec![
            ("classname", "territory_link".to_owned()),
            ("from_region", a.to_owned()),
            ("to_region", b.to_owned()),
        ];
        if objectives::is_flank_region(a) || objectives::is_flank_region(b) {
            props.push(("min_players", objectives::FLANK_MIN_PLAYERS.to_owned()));
        }
        push_entity(out, &props);
    }
    for (region, site_id, _, point, radius) in CAPTURE_SITES {
        // Capture zones sit in their compound's inner ring (churchyard, courtyard, yard).
        let c = compounds::capture_point(t, site_id);
        let z = t.height.sample(c.x, c.y);
        let mut props = vec![
            ("classname", "territory_capture_point".to_owned()),
            ("region_id", region.to_owned()),
            ("point_name", point.to_owned()),
            ("origin", origin_str(c.extend(z))),
            ("radius", format!("{}", radius.round())),
        ];
        if objectives::is_flank_region(region) {
            props.push(("min_players", objectives::FLANK_MIN_PLAYERS.to_owned()));
        }
        push_entity(out, &props);
        layout.keep_out.push((c, radius + 80.0));
    }

    // Gameplay entities: HQ and forward spawn groups, objectives, MG42s, cabinets, vehicle pads.
    layout.gameplay = objectives::plan(t, &layout.keep_out);
    objectives::emit_entities(t, &layout.gameplay, out);
    layout
        .keep_out
        .extend(layout.gameplay.keep_out.iter().copied());

    // Intermission camera overlooking Millford Crossing, the river water, church and bridge.
    let cam = Vec2::new(river_x(-2_200.0) - 2_000.0, -2_200.0);
    let cam_z = t.height.sample(cam.x, cam.y) + 860.0;
    push_entity(
        out,
        &[
            ("classname", "info_player_intermission".to_owned()),
            ("origin", origin_str(cam.extend(cam_z))),
            ("angle", "45".to_owned()),
        ],
    );
}
