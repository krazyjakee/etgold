use std::fmt::Write as _;

use glam::{Vec2, Vec3};

use super::map_brushes::{
    BRIDGE_DECK, BRIDGE_STONE, FIELD_WALL, PLATFORM, REVETMENT, push_ground_wall, push_obb_brush,
    push_river_end_barriers, push_river_water_brushes,
};
use super::terrain::{
    HQ_X, Obb, RIVER_CLEARANCE, RIVER_WATER_Z, Terrain, depot_platform, hq_revetments,
    river_carve_weight, river_x, site,
};
use super::{IRON_VALLEY_HALF_EXTENT, iron_valley_terrain, stock};

#[derive(Default)]
pub(super) struct Layout {
    pub(super) map_source: String,
    /// Scatter keep-out circles (spawns, vehicle pads, capture points, cover walls).
    pub(super) keep_out: Vec<(Vec2, f32)>,
}

/// Territory region: `(id, display name, mins_xy, maxs_xy, hq team)`.
type TerritoryDef = (
    &'static str,
    &'static str,
    [f32; 2],
    [f32; 2],
    Option<&'static str>,
);

const TERRITORIES: [TerritoryDef; 9] = [
    (
        "axis_hq",
        "Axis Headquarters",
        [-24_576.0, -6_000.0],
        [-15_500.0, 6_000.0],
        Some("axis"),
    ),
    (
        "westbrook",
        "Westbrook Village",
        [-15_500.0, 4_200.0],
        [-5_200.0, 15_000.0],
        None,
    ),
    (
        "kesselfeld",
        "Kesselfeld Farm",
        [-15_500.0, -15_000.0],
        [-5_800.0, -4_200.0],
        None,
    ),
    (
        "radar_hill",
        "Radar Hill",
        [-3_500.0, 10_500.0],
        [7_500.0, 22_000.0],
        None,
    ),
    (
        "millford",
        "Millford Crossing",
        [-5_200.0, -4_200.0],
        [5_200.0, 4_200.0],
        None,
    ),
    (
        "rail_depot",
        "Rail Depot",
        [-7_500.0, -22_000.0],
        [3_500.0, -10_500.0],
        None,
    ),
    (
        "hollow_farm",
        "Hollow Farm",
        [5_200.0, 4_200.0],
        [15_500.0, 15_000.0],
        None,
    ),
    (
        "eastvale",
        "Eastvale Village",
        [5_200.0, -15_000.0],
        [15_500.0, -4_200.0],
        None,
    ),
    (
        "allies_hq",
        "Allied Headquarters",
        [15_500.0, -6_000.0],
        [24_576.0, 6_000.0],
        Some("allies"),
    ),
];

const TERRITORY_LINKS: [(&str, &str); 16] = [
    ("axis_hq", "westbrook"),
    ("axis_hq", "kesselfeld"),
    ("axis_hq", "millford"),
    ("westbrook", "radar_hill"),
    ("westbrook", "millford"),
    ("kesselfeld", "rail_depot"),
    ("kesselfeld", "millford"),
    ("radar_hill", "millford"),
    ("rail_depot", "millford"),
    ("radar_hill", "hollow_farm"),
    ("rail_depot", "eastvale"),
    ("millford", "hollow_farm"),
    ("millford", "eastvale"),
    ("hollow_farm", "allies_hq"),
    ("eastvale", "allies_hq"),
    ("millford", "allies_hq"),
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

fn push_entity(out: &mut String, props: &[(&str, String)]) {
    out.push_str("{\n");
    for (k, v) in props {
        let _ = writeln!(out, "\"{k}\" \"{v}\"");
    }
    out.push_str("}\n");
}

fn origin_str(p: Vec3) -> String {
    format!("{} {} {}", p.x.round(), p.y.round(), p.z.round())
}

fn push_spawn(out: &mut String, classname: &str, p: Vec2, z_off: f32, angle: f32) {
    let z = iron_valley_terrain().height.sample(p.x, p.y) + z_off;
    push_entity(
        out,
        &[
            ("classname", classname.to_owned()),
            ("origin", origin_str(p.extend(z))),
            ("angle", format!("{}", angle.round())),
        ],
    );
}

fn territory_bounds(region_id: &str) -> ([f32; 2], [f32; 2]) {
    TERRITORIES
        .iter()
        .find(|(id, ..)| *id == region_id)
        .map(|(_, _, lo, hi, _)| (*lo, *hi))
        .unwrap_or(([-IRON_VALLEY_HALF_EXTENT; 2], [IRON_VALLEY_HALF_EXTENT; 2]))
}

fn place_sector_spawns(
    t: &Terrain,
    out: &mut String,
    keep_out: &mut Vec<(Vec2, f32)>,
    region_id: &str,
    site_id: &str,
    road_name: &str,
) {
    let c = site(site_id).center;
    let (lo, hi) = territory_bounds(region_id);
    let in_region = |p: Vec2| {
        p.x > lo[0] + 120.0 && p.x < hi[0] - 120.0 && p.y > lo[1] + 120.0 && p.y < hi[1] - 120.0
    };
    let valid_spot = |p: Vec2, placed: &[Vec2], min_road_clear: f32| -> bool {
        if !in_region(p) {
            return false;
        }
        if t.road_clear.sample(p.x, p.y) < min_road_clear {
            return false;
        }
        if river_carve_weight(p.x, p.y) > 0.01 || (p.x - river_x(p.y)).abs() < RIVER_CLEARANCE {
            return false;
        }
        if t.height.sample(p.x, p.y) < RIVER_WATER_Z + 40.0 || t.height.normal(p.x, p.y).z < 0.88 {
            return false;
        }
        if t.plots.iter().any(|pl| pl.obb().contains(p, 56.0))
            || t.obstacles.iter().any(|o| o.contains(p, 56.0))
        {
            return false;
        }
        !placed.iter().any(|q| (*q - p).length() < 96.0)
    };

    let mut candidates: Vec<(Vec2, f32)> = Vec::new();
    match site_id {
        "radar_hill" => {
            for &(dx, dy) in &[
                (-380.0f32, 340.0),
                (-240.0, 380.0),
                (-100.0, 480.0),
                (120.0, 480.0),
                (260.0, 380.0),
                (400.0, 340.0),
                (-540.0, 60.0),
                (-540.0, -80.0),
                (540.0, 60.0),
                (540.0, -80.0),
                (-300.0, -520.0),
                (300.0, -520.0),
                (-480.0, 440.0),
                (480.0, 440.0),
                (-340.0, 560.0),
                (340.0, 560.0),
                (-160.0, -500.0),
                (160.0, -500.0),
                (-560.0, 360.0),
                (560.0, 360.0),
            ] {
                let p = c + Vec2::new(dx, dy);
                let face = (c - p).try_normalize().unwrap_or(Vec2::NEG_Y);
                candidates.push((p, face.y.atan2(face.x).to_degrees()));
            }
        }
        "rail_depot" => {
            for &(dx, dy) in &[
                (-480.0f32, -520.0),
                (-480.0, -380.0),
                (-480.0, -240.0),
                (-480.0, 260.0),
                (-480.0, 400.0),
                (-480.0, 540.0),
                (-140.0, 460.0),
                (40.0, 460.0),
                (200.0, 460.0),
                (-160.0, -680.0),
                (20.0, -680.0),
                (-340.0, -680.0),
                (-920.0, 240.0),
                (-920.0, -220.0),
                (-300.0, -820.0),
                (-120.0, -820.0),
                (60.0, -820.0),
                (-1_180.0, 360.0),
                (-1_180.0, -360.0),
                (-660.0, 880.0),
            ] {
                let p = c + Vec2::new(dx, dy);
                let face = (c - p).try_normalize().unwrap_or(Vec2::X);
                candidates.push((p, face.y.atan2(face.x).to_degrees()));
            }
        }
        _ => {
            let road = t.road(road_name);
            let k0 = road.closest(c);
            let tangent = road.tangent(k0);
            let across = tangent.perp();
            let base = road.points[k0];
            for dist in [
                road.half_width + 140.0,
                road.half_width + 260.0,
                road.half_width + 420.0,
                road.half_width + 580.0,
                road.half_width + 740.0,
            ] {
                for side in [-1.0f32, 1.0] {
                    for along in [
                        -420.0f32, 420.0, -580.0, 580.0, -740.0, 740.0, -240.0, 240.0, -920.0,
                        920.0, -1_100.0, 1_100.0,
                    ] {
                        let p = base + tangent * along + across * (side * dist);
                        let to_obj = (c - p).try_normalize().unwrap_or(tangent);
                        candidates.push((p, to_obj.y.atan2(to_obj.x).to_degrees()));
                    }
                }
            }
        }
    }

    let mut placed: Vec<Vec2> = Vec::new();
    const TARGET_PER_SITE: usize = 12;
    for &(p, angle) in &candidates {
        if placed.len() >= TARGET_PER_SITE {
            break;
        }
        if valid_spot(p, &placed, 72.0) {
            push_spawn(out, "info_player_deathmatch", p, 32.0, angle);
            keep_out.push((p, 84.0));
            placed.push(p);
        }
    }
    if placed.len() < 8 {
        for &(p, angle) in &candidates {
            if placed.len() >= 8 {
                break;
            }
            if valid_spot(p, &placed, 16.0) {
                push_spawn(out, "info_player_deathmatch", p, 32.0, angle);
                keep_out.push((p, 84.0));
                placed.push(p);
            }
        }
    }
}

pub(super) fn build_map_source(t: &Terrain, layout: &mut Layout) {
    let out = &mut layout.map_source;
    out.push_str("// Original ETGold Iron Valley 128p showcase geometry\n{\n");
    out.push_str(
        "\"classname\" \"worldspawn\"\n\"message\" \"Iron Valley\"\n\"egw_no_fog\" \"1\"\n",
    );
    let _ = writeln!(out, "\"sky\" \"{}\"", stock::SKY_SHADER);

    for b in &t.bridges {
        let dir = (b.b - b.a).normalize_or_zero();
        let yaw = dir.y.atan2(dir.x);
        let len = (b.b - b.a).length();
        let mid = (b.a + b.b) * 0.5;
        let across = dir.perp();
        push_obb_brush(
            out,
            mid.extend(b.deck_top - 20.0),
            Vec3::new(len * 0.5, b.half_width, 20.0),
            yaw,
            BRIDGE_DECK,
        );
        for side in [-1.0f32, 1.0] {
            push_obb_brush(
                out,
                (mid + across * side * (b.half_width + 12.0)).extend(b.deck_top + 4.0),
                Vec3::new(len * 0.5, 12.0, 44.0),
                yaw,
                BRIDGE_STONE,
            );
        }
        let pier_top = b.deck_top - 40.0;
        let pier_bottom = b.bed_z - 48.0;
        if pier_top > pier_bottom + 16.0 {
            let along = (b.pier - b.a).dot(dir);
            let c = b.a + dir * along;
            push_obb_brush(
                out,
                c.extend((pier_top + pier_bottom) * 0.5),
                Vec3::new(40.0, b.half_width - 32.0, (pier_top - pier_bottom) * 0.5),
                yaw,
                BRIDGE_STONE,
            );
        }
    }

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

    for (_, site_id, road_name, _, _) in CAPTURE_SITES {
        let s = site(site_id);
        let road = t.road(road_name);
        let k0 = road.closest(s.center);
        let tangent = road.tangent(k0);
        let yaw = tangent.y.atan2(tangent.x);
        for (along, side) in [
            (-420.0f32, 1.0f32),
            (380.0, -1.0),
            (520.0, 1.0),
            (-560.0, -1.0),
        ] {
            let p = road.points[k0]
                + tangent * along
                + tangent.perp() * side * (road.half_width + 150.0);
            let obb = Obb::new(p, Vec2::new(128.0, 14.0), yaw);
            let blocked = t.plots.iter().any(|pl| pl.obb().overlaps(&obb, 48.0))
                || t.obstacles.iter().any(|o| o.overlaps(&obb, 48.0))
                || t.road_clear.sample(p.x, p.y) < 60.0
                || river_carve_weight(p.x, p.y) > 0.01;
            if !blocked {
                push_ground_wall(t, out, &obb, 56.0, FIELD_WALL);
                layout.keep_out.push((p, 160.0));
            }
        }
    }
    out.push_str("}\n");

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
        push_entity(out, &props);
    }
    for (a, b) in TERRITORY_LINKS {
        push_entity(
            out,
            &[
                ("classname", "territory_link".to_owned()),
                ("from_region", a.to_owned()),
                ("to_region", b.to_owned()),
            ],
        );
    }
    for (region, site_id, road_name, point, radius) in CAPTURE_SITES {
        let c = site(site_id).center;
        let z = t.height.sample(c.x, c.y);
        push_entity(
            out,
            &[
                ("classname", "territory_capture_point".to_owned()),
                ("region_id", region.to_owned()),
                ("point_name", point.to_owned()),
                ("origin", origin_str(c.extend(z))),
                ("radius", format!("{}", radius.round())),
            ],
        );
        layout.keep_out.push((c, radius + 80.0));
        place_sector_spawns(t, out, &mut layout.keep_out, region, site_id, road_name);
    }

    for (team, class, sign) in [
        ("axis", "team_CTF_redspawn", -1.0f32),
        ("allies", "team_CTF_bluespawn", 1.0),
    ] {
        let cx = sign * HQ_X;
        let face = -sign;
        let angle = if face > 0.0 { 0.0 } else { 180.0 };
        for row in 0..8 {
            for col in 0..8 {
                let p = Vec2::new(
                    cx + face * (-1_240.0 + col as f32 * 120.0),
                    -420.0 + row as f32 * 120.0,
                );
                push_spawn(out, class, p, 32.0, angle);
                layout.keep_out.push((p, 80.0));
            }
        }
        for (vtype, ys) in [
            ("tank", [-1_350.0f32, -1_750.0, -2_150.0]),
            ("transport_truck", [1_350.0, 1_750.0, 2_150.0]),
        ] {
            for y in ys {
                let p = Vec2::new(cx + face * 300.0, y);
                let z = t.height.sample(p.x, p.y) + 8.0;
                push_entity(
                    out,
                    &[
                        ("classname", "vehicle_spawn".to_owned()),
                        ("vehicle_type", vtype.to_owned()),
                        ("team", team.to_owned()),
                        ("respawn_time", "30".to_owned()),
                        ("origin", origin_str(p.extend(z))),
                        ("angle", format!("{angle}")),
                    ],
                );
                layout.keep_out.push((p, 300.0));
            }
        }
    }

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
