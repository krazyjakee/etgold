use glam::Vec2;

use super::super::IRON_VALLEY_HALF_EXTENT as HALF;
use super::super::props::PropKind;
use super::grid::{
    CELL, GRID_N, Grid, Obb, PLAYABLE_HALF, RADAR_HILL_CENTER, RIVER_WATER_Z, for_each_cell_in,
    grid_coord, gully_weight, river_carve_weight, river_x,
};
use super::synthesis::Terrain;
use crate::noise::{SplitMix64, smoothstep};

/// Kind of named site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::showcase) enum SiteKind {
    AxisHq,
    AlliesHq,
    Village,
    Farm,
    Town,
    Hill,
    Depot,
}

/// Named map location with a flattened pad.
#[derive(Debug, Clone)]
pub(in crate::showcase) struct Site {
    pub(in crate::showcase) id: &'static str,
    pub(in crate::showcase) kind: SiteKind,
    pub(in crate::showcase) center: Vec2,
    pub(in crate::showcase) half: Vec2,
    pub(in crate::showcase) falloff: f32,
}

/// HQ plateau centre X (Axis west, Allies east).
pub(in crate::showcase) const HQ_X: f32 = 19_456.0;

pub(in crate::showcase) fn sites() -> Vec<Site> {
    let site = |id, kind, center: Vec2, half: Vec2, falloff| Site {
        id,
        kind,
        center,
        half,
        falloff,
    };
    vec![
        site(
            "axis_hq",
            SiteKind::AxisHq,
            Vec2::new(-HQ_X, 0.0),
            Vec2::new(1_700.0, 2_900.0),
            850.0,
        ),
        site(
            "allies_hq",
            SiteKind::AlliesHq,
            Vec2::new(HQ_X, 0.0),
            Vec2::new(1_700.0, 2_900.0),
            850.0,
        ),
        site(
            "westbrook",
            SiteKind::Village,
            Vec2::new(-10_400.0, 9_000.0),
            Vec2::new(680.0, 560.0),
            720.0,
        ),
        site(
            "kesselfeld",
            SiteKind::Farm,
            Vec2::new(-13_000.0, -5_400.0),
            Vec2::new(600.0, 500.0),
            700.0,
        ),
        site(
            "millford_w",
            SiteKind::Town,
            Vec2::new(river_x(200.0) - 1_280.0, 200.0),
            Vec2::new(620.0, 500.0),
            620.0,
        ),
        site(
            "millford_e",
            SiteKind::Town,
            Vec2::new(river_x(-200.0) + 1_280.0, -200.0),
            Vec2::new(600.0, 480.0),
            620.0,
        ),
        site(
            "hollow_farm",
            SiteKind::Farm,
            Vec2::new(12_800.0, 8_000.0),
            Vec2::new(600.0, 500.0),
            700.0,
        ),
        site(
            "eastvale",
            SiteKind::Village,
            Vec2::new(10_600.0, -7_000.0),
            Vec2::new(680.0, 560.0),
            720.0,
        ),
        site(
            "radar_hill",
            SiteKind::Hill,
            RADAR_HILL_CENTER,
            Vec2::new(900.0, 860.0),
            200.0,
        ),
        site(
            "rail_depot",
            SiteKind::Depot,
            Vec2::new(-4_000.0, -15_000.0),
            Vec2::new(1_550.0, 1_100.0),
            850.0,
        ),
    ]
}

pub(in crate::showcase) fn site(id: &str) -> Site {
    sites()
        .into_iter()
        .find(|s| s.id == id)
        .unwrap_or_else(|| sites().remove(0))
}

/// Carried with a plot through placement retries so skipped neighbours never
/// change a household's occupation, furnishing programme or exterior fittings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::showcase) enum Household {
    Baker,
    Tailor,
    Evacuees,
    Billet,
    Dairy,
    AidPost,
    Weaver,
    Office,
}

/// Placed building / structure.
#[derive(Debug, Clone)]
pub(in crate::showcase) struct Plot {
    pub(in crate::showcase) household: Option<Household>,
    pub(in crate::showcase) kind: PropKind,
    pub(in crate::showcase) center: Vec2,
    pub(in crate::showcase) yaw_deg: f32,
    pub(in crate::showcase) z: f32,
    pub(in crate::showcase) cluster: u32,
}

impl Plot {
    pub(in crate::showcase) fn obb(&self) -> Obb {
        Obb::new(
            self.center,
            self.kind.half_footprint(),
            self.yaw_deg.to_radians(),
        )
    }
}

/// Decorative farm field (splat only).
#[derive(Debug, Clone)]
pub(in crate::showcase) struct Field {
    pub(in crate::showcase) obb: Obb,
    pub(in crate::showcase) plowed: bool,
}

/// Artillery shell crater carved into contested open ground.
#[derive(Debug, Clone, Copy)]
pub(in crate::showcase) struct Crater {
    pub(in crate::showcase) center: Vec2,
    pub(in crate::showcase) radius: f32,
    pub(in crate::showcase) depth: f32,
}

/// Minor fortified position on a long hop between capture sites.
#[derive(Debug, Clone)]
pub(in crate::showcase) struct Strongpoint {
    pub(in crate::showcase) id: &'static str,
    pub(in crate::showcase) name: &'static str,
    pub(in crate::showcase) center: Vec2,
    /// Facing (radians, world XY) towards the expected threat axis.
    pub(in crate::showcase) yaw: f32,
    pub(in crate::showcase) region_id: &'static str,
}

/// Designed minor strongpoints: `(id, name, owning region, nominal XY, threat site)`.
///
/// The design goal is that no on-foot hop between fighting positions (capture sites, HQ exits and
/// strongpoints) takes more than ~20 s at 320 u/s, so every territory link is split into legs of
/// at most ~6,400u of walking: one strongpoint on the shorter links, two in a chain on the
/// longest ones (Westbrook - Radar Hill, Kesselfeld - Millford, Rail Depot - Eastvale, Millford -
/// Hollow Farm, Radar Hill - Hollow Farm). Nominal points were picked on walkable-grid travel times
/// and are mirrored roughly point-symmetrically between the two halves of the valley. Each is then
/// nudged onto the nearest flat ground strictly inside its region's territory box, clear of roads,
/// the river and capture sites, and faces the threat site (the far end of its link).
const STRONGPOINT_SPECS: [(&str, &str, &str, [f32; 2], &str); 17] = [
    // Axis HQ - Westbrook / Kesselfeld exits.
    (
        "sp_schaeferkopf",
        "Schäferkopf Post",
        "westbrook",
        [-14_500.0, 4_950.0],
        "axis_hq",
    ),
    (
        "sp_ziegelei",
        "Ziegelei Trench",
        "kesselfeld",
        [-15_000.0, -2_750.0],
        "axis_hq",
    ),
    // Westbrook - Radar Hill (two).
    (
        "sp_kraehenwald",
        "Krähenwald Picket",
        "westbrook",
        [-6_500.0, 12_750.0],
        "radar_hill",
    ),
    (
        "sp_north_bridgehead",
        "North Bridgehead",
        "radar_hill",
        [-1_750.0, 13_750.0],
        "westbrook",
    ),
    // Westbrook - Millford.
    (
        "sp_lindenhoehe",
        "Lindenhöhe Outpost",
        "westbrook",
        [-5_500.0, 5_750.0],
        "millford_w",
    ),
    // Kesselfeld - Rail Depot.
    (
        "sp_schotterhang",
        "Schotterhang Nest",
        "kesselfeld",
        [-8_750.0, -10_500.0],
        "rail_depot",
    ),
    // Kesselfeld - Millford (two).
    (
        "sp_feldkreuz",
        "Feldkreuz Strongpoint",
        "kesselfeld",
        [-8_500.0, -4_750.0],
        "millford_w",
    ),
    (
        "sp_muehlgraben",
        "Mühlgraben Post",
        "millford",
        [-3_750.0, -2_500.0],
        "kesselfeld",
    ),
    // Allied HQ - Hollow Farm / Eastvale exits.
    (
        "sp_hasenheide",
        "Hasenheide Redoubt",
        "hollow_farm",
        [15_000.0, 4_000.0],
        "allies_hq",
    ),
    (
        "sp_pappelreihe",
        "Pappelreihe Post",
        "eastvale",
        [14_000.0, -3_500.0],
        "allies_hq",
    ),
    // Rail Depot - Eastvale (two).
    (
        "sp_rail_cutting",
        "Rail Cutting",
        "rail_depot",
        [1_250.0, -13_750.0],
        "eastvale",
    ),
    (
        "sp_rebenhang",
        "Rebenhang Post",
        "eastvale",
        [6_500.0, -11_500.0],
        "rail_depot",
    ),
    // Millford - Eastvale.
    (
        "sp_eastvale_knoll",
        "Eastvale Knoll",
        "eastvale",
        [6_500.0, -3_500.0],
        "millford_e",
    ),
    // Radar Hill - Hollow Farm (two: the climb to the summit makes the uphill leg slow).
    (
        "sp_funkerhoehe",
        "Funkerhöhe Lookout",
        "radar_hill",
        [6_500.0, 14_500.0],
        "hollow_farm",
    ),
    (
        "sp_birkenschlag",
        "Birkenschlag Post",
        "hollow_farm",
        [11_500.0, 12_000.0],
        "radar_hill",
    ),
    // Millford - Hollow Farm (two).
    (
        "sp_schleusenwacht",
        "Schleusenwacht",
        "hollow_farm",
        [5_500.0, 2_750.0],
        "millford_e",
    ),
    (
        "sp_hohlweg",
        "Hohlweg Bunker",
        "hollow_farm",
        [9_250.0, 6_250.0],
        "millford_e",
    ),
];
/// Half extents of a strongpoint's flat pad (local X along its facing).
pub(in crate::showcase) const STRONGPOINT_HALF: Vec2 = Vec2::new(380.0, 300.0);
/// How far a strongpoint may be nudged from its nominal point to find flat, clear ground.
const STRONGPOINT_SEARCH: f32 = 1_200.0;
/// Minimum spacing between two strongpoints.
const STRONGPOINT_SPACING: f32 = 2_000.0;

pub(super) fn place_strongpoints(height: &Grid, road_clear: &Grid) -> Vec<Strongpoint> {
    let all_sites = sites();
    let mut out: Vec<Strongpoint> = Vec::new();
    for (id, name, region_id, nominal, threat_site) in STRONGPOINT_SPECS {
        let nominal = Vec2::from(nominal);
        let threat = site(threat_site).center;
        let facing = |c: Vec2| {
            let d = (threat - c).normalize_or(Vec2::X);
            d.y.atan2(d.x)
        };
        // The whole pad (plus a margin) stays strictly inside the owning territory box, so the
        // strongpoint's cabinets belong to the sector the pad visibly sits in.
        let (lo_box, hi_box) = super::super::territory_bounds(region_id);
        let lim = PLAYABLE_HALF - 1_400.0;
        let inside = |p: Vec2| {
            p.x > lo_box[0].max(-lim)
                && p.x < hi_box[0].min(lim)
                && p.y > lo_box[1].max(-lim)
                && p.y < hi_box[1].min(lim)
        };
        let mut best: Option<(f32, Vec2)> = None;
        let rings = (STRONGPOINT_SEARCH / 150.0) as usize;
        for ring in 0..=rings {
            let count = (ring * 6).max(1);
            for k in 0..count {
                let ang = k as f32 / count as f32 * std::f32::consts::TAU + ring as f32 * 0.37;
                let c = nominal + Vec2::new(ang.cos(), ang.sin()) * (ring as f32 * 150.0);
                let obb = Obb::new(c, STRONGPOINT_HALF + Vec2::splat(90.0), facing(c));
                let samples = obb.samples();
                if samples.iter().any(|p| {
                    !inside(*p)
                        || road_clear.sample(p.x, p.y) < 240.0
                        || (p.x - river_x(p.y)).abs() < 1_500.0
                }) {
                    continue;
                }
                if all_sites
                    .iter()
                    .any(|s| (s.center - c).length() < s.half.length() + s.falloff + 700.0)
                    || out
                        .iter()
                        .any(|o| (o.center - c).length() < STRONGPOINT_SPACING)
                {
                    continue;
                }
                let (lo, hi) = samples.iter().fold((f32::MAX, f32::MIN), |(lo, hi), p| {
                    let h = height.sample(p.x, p.y);
                    (lo.min(h), hi.max(h))
                });
                if hi - lo > 220.0 {
                    continue;
                }
                let score = ring as f32 * 150.0 + (hi - lo) * 5.0;
                if best.is_none_or(|(s, _)| score < s) {
                    best = Some((score, c));
                }
            }
        }
        let Some((_, center)) = best else {
            tracing::warn!(
                strongpoint = id,
                region = region_id,
                "ironvalley: no flat ground for strongpoint"
            );
            continue;
        };
        // Face the far end of the link (the expected threat axis).
        let to = (threat - center).normalize_or(Vec2::X);
        tracing::debug!(
            strongpoint = id,
            x = center.x,
            y = center.y,
            region = region_id,
            "ironvalley strongpoint"
        );
        out.push(Strongpoint {
            id,
            name,
            center,
            yaw: to.y.atan2(to.x),
            region_id,
        });
    }
    out
}

pub(super) fn place_all_plots(t: &mut Terrain) {
    for (team_sign, cluster) in [(-1.0f32, 0u32), (1.0, 8)] {
        let cx = team_sign * HQ_X;
        let face = -team_sign;
        let yaw_front = if face > 0.0 { 90.0 } else { -90.0 };
        let place = |kind, x: f32, y: f32, yaw: f32| Plot {
            household: None,
            kind,
            center: Vec2::new(cx + face * x, y),
            yaw_deg: yaw,
            z: 0.0,
            cluster,
        };
        t.plots
            .push(place(PropKind::Bunker, 1_300.0, 650.0, yaw_front));
        t.plots
            .push(place(PropKind::Bunker, 1_300.0, -650.0, yaw_front));
        for x in [-440.0f32, -1_000.0] {
            t.plots.push(place(PropKind::HqGarage, x, 2_440.0, 0.0));
            t.plots.push(place(PropKind::HqGarage, x, -2_440.0, 180.0));
        }
        t.plots
            .push(place(PropKind::RadioMast, -1_320.0, 760.0 * face, 0.0));
        let canopy_yaw = if face > 0.0 { 180.0 } else { 0.0 };
        t.plots
            .push(place(PropKind::CamoNetCanopy, 820.0, 940.0, canopy_yaw));
        t.plots
            .push(place(PropKind::CamoNetCanopy, 820.0, -940.0, canopy_yaw));
        for (x, y) in [
            (1_480.0, 2_520.0),
            (1_480.0, -2_520.0),
            (-1_420.0, 2_580.0),
            (-1_420.0, -2_580.0),
        ] {
            t.plots.push(place(PropKind::Watchtower, x, y, yaw_front));
        }
        for y in [-380.0f32, 380.0] {
            t.plots
                .push(place(PropKind::Sandbags, 1_650.0, y, yaw_front));
        }
    }
    t.obstacles.extend(hq_revetments());

    t.obstacles.push(depot_platform());
    t.obstacles.extend(depot_rail_tracks());
    t.obstacles.extend(depot_palisades());

    // Capture-site compounds: Radar Hill bunker ring, Rail Depot yard, villages, farms and
    // Millford (buildings, walls and cover; see `showcase/compounds.rs`).
    super::super::compounds::place_compounds(t);
}

/// Concrete revetment walls behind each HQ's tank and truck pads (world brushes).
pub(in crate::showcase) fn hq_revetments() -> Vec<Obb> {
    let mut out = Vec::new();
    for team_sign in [-1.0f32, 1.0] {
        let cx = team_sign * HQ_X;
        let face = -team_sign;
        for sy in [-1.0f32, 1.0] {
            out.push(Obb::new(
                Vec2::new(cx + face * 20.0, sy * 1_750.0),
                Vec2::new(16.0, 600.0),
                0.0,
            ));
        }
    }
    out
}

/// Concrete loading platform on the rail depot yard (parallel to the twin tracks).
pub(in crate::showcase) fn depot_platform() -> Obb {
    Obb::new(
        site("rail_depot").center + Vec2::new(280.0, -80.0),
        Vec2::new(128.0, 520.0),
        0.0,
    )
}

/// Twin parallel railway track beds along the east edge of the Rail Depot yard.
pub(in crate::showcase) fn depot_rail_tracks() -> [Obb; 2] {
    let c = site("rail_depot").center;
    [
        Obb::new(c + Vec2::new(500.0, -80.0), Vec2::new(56.0, 1_120.0), 0.0),
        Obb::new(c + Vec2::new(720.0, -80.0), Vec2::new(56.0, 1_120.0), 0.0),
    ]
}

/// Timber palisade and south wooden fence runs placed by `dressing/rail_depot.rs` so gameplay
/// spawns and pads never overlap their compiled `col_*` collision brushes.
fn depot_palisades() -> [Obb; 4] {
    let c = site("rail_depot").center;
    [
        Obb::new(c + Vec2::new(940.0, 0.0), Vec2::new(20.0, 960.0), 0.0),
        Obb::new(c + Vec2::new(672.0, 1_120.0), Vec2::new(288.0, 20.0), 0.0),
        Obb::new(c + Vec2::new(-1_460.0, -576.0), Vec2::new(20.0, 288.0), 0.0),
        Obb::new(
            c + Vec2::new(-1_028.0, -1_100.0),
            Vec2::new(288.0, 16.0),
            0.0,
        ),
    ]
}

pub(super) fn place_fields(t: &Terrain) -> Vec<Field> {
    let mut rng = SplitMix64::new(0x00f1_e1d5);
    let mut out = Vec::new();

    let try_push =
        |obb: Obb, plowed: bool, out: &mut Vec<Field>| {
            if obb.samples().iter().any(|p| {
                t.road_clear.sample(p.x, p.y) < 70.0 || river_carve_weight(p.x, p.y) > 0.01
            }) {
                return;
            }
            if t.plots.iter().any(|p| p.obb().overlaps(&obb, 110.0))
                || t.obstacles.iter().any(|o| o.overlaps(&obb, 110.0))
                || out.iter().any(|f: &Field| f.obb.overlaps(&obb, 70.0))
                // Field fences / haystacks must not crowd a strongpoint's sandbagged pad.
                || t.strongpoints.iter().any(|s| {
                    Obb::new(s.center, STRONGPOINT_HALF, s.yaw).overlaps(&obb, 160.0)
                })
            {
                return;
            }
            let slope_ok = obb
                .samples()
                .iter()
                .all(|p| t.height.normal(p.x, p.y).z > 0.90);
            if slope_ok {
                out.push(Field { obb, plowed });
            }
        };

    let designed: [(Vec2, Vec2, f32, bool); 18] = [
        (
            Vec2::new(-3_800.0, 3_600.0),
            Vec2::new(920.0, 560.0),
            0.08,
            true,
        ),
        (
            Vec2::new(-2_500.0, 5_600.0),
            Vec2::new(840.0, 500.0),
            0.06,
            true,
        ),
        (
            Vec2::new(3_400.0, 4_200.0),
            Vec2::new(880.0, 540.0),
            -0.05,
            true,
        ),
        (
            Vec2::new(-3_400.0, -3_800.0),
            Vec2::new(900.0, 560.0),
            -0.06,
            true,
        ),
        (
            Vec2::new(3_600.0, -4_200.0),
            Vec2::new(860.0, 520.0),
            0.07,
            false,
        ),
        (
            Vec2::new(7_800.0, 12_600.0),
            Vec2::new(960.0, 560.0),
            0.14,
            true,
        ),
        (
            Vec2::new(9_800.0, 11_400.0),
            Vec2::new(820.0, 500.0),
            0.14,
            false,
        ),
        (
            Vec2::new(11_400.0, 5_800.0),
            Vec2::new(880.0, 520.0),
            -0.10,
            true,
        ),
        (
            Vec2::new(13_600.0, 9_800.0),
            Vec2::new(760.0, 480.0),
            0.12,
            true,
        ),
        (
            Vec2::new(-7_800.0, -12_600.0),
            Vec2::new(960.0, 560.0),
            -0.14,
            true,
        ),
        (
            Vec2::new(-9_800.0, -11_400.0),
            Vec2::new(820.0, 500.0),
            -0.14,
            true,
        ),
        (
            Vec2::new(-11_400.0, -5_800.0),
            Vec2::new(880.0, 520.0),
            0.10,
            false,
        ),
        (
            Vec2::new(-7_600.0, -15_400.0),
            Vec2::new(820.0, 520.0),
            0.04,
            true,
        ),
        (
            Vec2::new(-9_200.0, 11_600.0),
            Vec2::new(840.0, 500.0),
            0.22,
            true,
        ),
        (
            Vec2::new(-12_200.0, 5_800.0),
            Vec2::new(780.0, 480.0),
            -0.18,
            false,
        ),
        (
            Vec2::new(9_200.0, -11_600.0),
            Vec2::new(840.0, 500.0),
            -0.22,
            true,
        ),
        (
            Vec2::new(12_200.0, -5_800.0),
            Vec2::new(780.0, 480.0),
            0.18,
            true,
        ),
        (
            Vec2::new(2_600.0, -7_800.0),
            Vec2::new(860.0, 520.0),
            0.05,
            true,
        ),
    ];
    for (c, half, yaw, plowed) in designed {
        try_push(Obb::new(c, half, yaw), plowed, &mut out);
    }

    for s in sites()
        .iter()
        .filter(|s| matches!(s.kind, SiteKind::Farm | SiteKind::Village))
    {
        for i in 0..6 {
            let ang = i as f32 * 1.05 + rng.range(-0.25, 0.25);
            let dist = rng.range(1_700.0, 3_400.0);
            let c = s.center + Vec2::new(ang.cos(), ang.sin()) * dist;
            let obb = Obb::new(
                c,
                Vec2::new(rng.range(520.0, 860.0), rng.range(340.0, 560.0)),
                rng.range(-0.35, 0.35),
            );
            try_push(obb, i % 3 != 1, &mut out);
        }
    }
    out
}

/// Carve drainage swales, field bocage embankments, and battlefield shell craters strictly clear
/// of roads, pads, bridges, buildings, and the river channel.
pub(super) fn apply_micro_terrain(t: &mut Terrain) {
    // Drainage swales (cross-country infantry defilade trenches).
    for iy in 0..GRID_N {
        let y = grid_coord(iy);
        for ix in 0..GRID_N {
            let x = grid_coord(ix);
            let gw = gully_weight(x, y);
            if gw <= 0.001 {
                continue;
            }
            let i = iy * GRID_N + ix;
            let road_guard = smoothstep(220.0, 540.0, t.road_clear.data[i]);
            let pad_guard = 1.0 - smoothstep(0.02, 0.25, t.pad.data[i]);
            let river_guard = 1.0 - river_carve_weight(x, y);
            let mask = road_guard * pad_guard * river_guard;
            if mask <= 0.001 {
                continue;
            }
            let target_drop = 54.0 * gw * mask;
            let min_floor = RIVER_WATER_Z + 18.0;
            t.height.data[i] = (t.height.data[i] - target_drop).max(min_floor);
        }
    }

    // Low bocage earthen embankments hugging outer edges of select fields.
    for (idx, field) in t.fields.iter().enumerate() {
        if !idx.is_multiple_of(2) {
            continue;
        }
        let reach = field.obb.half.length() + 140.0;
        for_each_cell_in(field.obb.c, reach, |ix, iy, x, y| {
            let p = Vec2::new(x, y);
            let d = p - field.obb.c;
            let lx = d.dot(field.obb.u).abs() - field.obb.half.x;
            let ly = d.dot(field.obb.u.perp()).abs() - field.obb.half.y;
            let edge_d = lx.max(ly);
            if !(-20.0..=110.0).contains(&edge_d) || lx > 110.0 || ly > 110.0 {
                return;
            }
            let i = iy * GRID_N + ix;
            let road_guard = smoothstep(200.0, 420.0, t.road_clear.data[i]);
            let pad_guard = 1.0 - smoothstep(0.05, 0.30, t.pad.data[i]);
            let river_guard = 1.0 - smoothstep(0.0, 0.15, river_carve_weight(x, y));
            let bank = (1.0 - smoothstep(18.0, 95.0, (edge_d - 28.0).abs())) * 34.0;
            t.height.data[i] += bank * road_guard * pad_guard * river_guard;
        });
    }

    // Artillery shell craters in contested mid-valley corridors.
    let mut rng = SplitMix64::new(0x0c4a_7e45);
    let zones = [
        (Vec2::new(-3_800.0, 1_400.0), 2_200.0, 9),
        (Vec2::new(-3_800.0, -1_400.0), 2_200.0, 9),
        (Vec2::new(3_800.0, 1_400.0), 2_200.0, 9),
        (Vec2::new(3_800.0, -1_400.0), 2_200.0, 9),
        (Vec2::new(1_200.0, 12_200.0), 1_600.0, 7),
        (Vec2::new(-5_800.0, -12_800.0), 1_600.0, 7),
        (Vec2::new(-7_600.0, 6_600.0), 1_600.0, 6),
        (Vec2::new(7_600.0, -6_600.0), 1_600.0, 6),
    ];
    let mut craters = Vec::new();
    for (zone_c, zone_r, target_count) in zones {
        let mut placed = 0usize;
        for _ in 0..target_count * 8 {
            if placed >= target_count {
                break;
            }
            let ang = rng.range(0.0, std::f32::consts::TAU);
            let dist = rng.range(180.0, zone_r);
            let c = zone_c + Vec2::new(ang.cos(), ang.sin()) * dist;
            let rad = rng.range(130.0, 225.0);
            let depth = rng.range(30.0, 50.0);
            let ok = c.x.abs() < HALF - 1_200.0
                && c.y.abs() < HALF - 1_200.0
                && t.road_clear.sample(c.x, c.y) >= rad + 180.0
                && t.pad.sample(c.x, c.y) < 0.05
                && river_carve_weight(c.x, c.y) < 0.01
                && (c.x - river_x(c.y)).abs() >= 480.0 + rad
                && t.height.sample(c.x, c.y) >= RIVER_WATER_Z + 80.0
                && t.height.normal(c.x, c.y).z >= 0.86
                && !t.plots.iter().any(|pl| pl.obb().contains(c, rad + 140.0))
                && !t.obstacles.iter().any(|o| o.contains(c, rad + 120.0))
                && !t.fields.iter().any(|f| f.obb.contains(c, rad + 120.0))
                && !t.bridges.iter().any(|b| {
                    let mid = (b.a + b.b) * 0.5;
                    (c - mid).length() < (b.b - b.a).length() * 0.5 + rad + 360.0
                })
                && !craters
                    .iter()
                    .any(|prev: &Crater| (prev.center - c).length() < prev.radius + rad + 80.0);
            if !ok {
                continue;
            }
            craters.push(Crater {
                center: c,
                radius: rad,
                depth,
            });
            placed += 1;
        }
    }

    for cr in &craters {
        for_each_cell_in(cr.center, cr.radius * 1.35 + CELL, |ix, iy, x, y| {
            let d = (Vec2::new(x, y) - cr.center).length() / cr.radius;
            if d >= 1.35 {
                return;
            }
            let i = iy * GRID_N + ix;
            let rim = (-((d - 0.98) / 0.16).powi(2)).exp() * (cr.depth * 0.30);
            let bowl = (1.0 - smoothstep(0.15, 0.92, d)) * cr.depth;
            t.height.data[i] = (t.height.data[i] - bowl + rim).max(RIVER_WATER_Z + 12.0);
        });
    }
    t.craters = craters;
}
