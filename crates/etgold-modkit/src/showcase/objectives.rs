//! Iron Valley gameplay entities: HQ and forward spawn groups, map objectives (`egw_objective`),
//! MG42 nests, health / supply cabinets, vehicle pads and strongpoint cover.
//!
//! [`plan`] lays everything out once from the synthesised [`Terrain`] (and the compound slots of
//! `compounds.rs`), [`emit_entities`] writes the entities into the map source, and
//! `dressing.rs` places the visual stock models that belong to them (supply stands at cabinets,
//! sandbag cover in front of spawn groups and around strongpoints).
//!
//! Rules (see `maps/iron_valley/README.md`):
//! - Forward spawns sit in 2–3 groups 800–1,200u from their capture point, never inside the
//!   capture radius, inside the owning region, behind cover (terrain, a building or sandbags
//!   between the group and the capture point).
//! - Each HQ spreads its 64 team spawns over its motor-pool garages, the rear of its front
//!   bunkers and two sandbagged spawn lines, with two MG42s on the highway gate and health /
//!   supply cabinets beside the spawn lines.
//! - Objectives: the Radar Hill dish (destructible, `radar_intel`), the Rail Depot fuel pumps
//!   (destructible, `vehicle_depot`, gating the depot's tank and light car) and a constructible
//!   `command_post` in every village, farm and Millford compound.

use std::fmt::Write as _;

use glam::{Vec2, Vec3};

use super::compounds::{capture_point, compound_slots};
use super::dressing::cabinet_stand_pose;
use super::props::{MODEL_DIR, PropKind};
use super::terrain::{
    Obb, RIVER_CLEARANCE, RIVER_WATER_Z, SiteKind, Terrain, playable_bounds, river_carve_weight,
    river_x, site,
};
use super::{CAPTURE_SITES, TERRITORIES, origin_str, push_entity, territory_bounds};

/// Forward spawn distance window from the capture point.
const FWD_MIN: f32 = 800.0;
const FWD_MAX: f32 = 1_200.0;
/// Spawns per forward group and groups per capture site.
const FWD_GROUP_SPAWNS: usize = 4;
const FWD_GROUPS: usize = 3;
/// Eye height used for the "behind cover" sight test.
const EYE: f32 = 56.0;
/// Collision of the built `command_post.glb` (its `col_*` hulls, Z-up; entrance at local +X):
/// sandbag ring, tent walls, crates and the map table.
const COMMAND_POST_BOXES: [([f32; 3], [f32; 3]); 12] = [
    ([-136.0, -120.0, -4.0], [-108.0, 120.0, 38.0]),
    ([-108.0, 92.0, -4.0], [120.0, 120.0, 38.0]),
    ([-108.0, -120.0, -4.0], [120.0, -92.0, 38.0]),
    ([92.0, 38.0, -4.0], [120.0, 92.0, 38.0]),
    ([92.0, -92.0, -4.0], [120.0, -38.0, 38.0]),
    ([-102.0, -74.0, 0.0], [-98.0, 74.0, 62.0]),
    ([70.0, 30.0, 0.0], [74.0, 74.0, 62.0]),
    ([70.0, -74.0, 0.0], [74.0, -30.0, 62.0]),
    ([-100.0, 72.0, 0.0], [72.0, 76.0, 62.0]),
    ([-100.0, -76.0, 0.0], [72.0, -72.0, 62.0]),
    ([82.0, 64.0, 0.0], [114.0, 88.0, 48.0]),
    ([-60.0, -52.0, 0.0], [-20.0, 32.0, 32.0]),
];
/// Collision of the unbuilt `command_post_unbuilt.glb` construction site (its `col_*` hulls):
/// the supply crate stack, the sandbag pile and the plank stack. Solid like the marker crates of a
/// stock W:ET construction site; the origin (where engineers work) stays outside every box.
const COMMAND_POST_UNBUILT_BOXES: [([f32; 3], [f32; 3]); 3] = [
    ([-62.0, -56.0, 0.0], [-20.0, 12.0, 54.0]),
    ([-6.0, 24.0, -4.0], [90.0, 90.0, 26.0]),
    ([-122.0, 46.0, 0.0], [-6.0, 100.0, 28.0]),
];
/// Smallest angle (radians) between two forward groups of one capture site.
const GROUP_SEPARATION: f32 = 1.2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CabinetKind {
    Health,
    Supply,
}

#[derive(Debug, Clone)]
pub(super) struct Cabinet {
    pub kind: CabinetKind,
    pub pos: Vec2,
    pub yaw_deg: f32,
    /// `axis` / `allies` / `owner`.
    pub team: &'static str,
    pub region: Option<&'static str>,
}

#[derive(Debug, Clone)]
pub(super) struct Mg42 {
    pub pos: Vec2,
    pub yaw_deg: f32,
    pub team: Option<&'static str>,
}

#[derive(Debug, Clone)]
pub(super) struct SpawnPoint {
    pub class: &'static str,
    pub origin: Vec3,
    pub yaw_deg: f32,
}

#[derive(Debug, Clone)]
pub(super) struct VehiclePad {
    pub vtype: &'static str,
    /// `axis` / `allies` / `owner`.
    pub team: &'static str,
    pub region: Option<&'static str>,
    pub objective: Option<&'static str>,
    pub pos: Vec2,
    pub yaw_deg: f32,
}

#[derive(Debug, Clone)]
pub(super) struct Objective {
    pub id: String,
    pub name: String,
    pub origin: Vec3,
    pub yaw_deg: f32,
    /// `destructible` / `constructible`.
    pub kind: &'static str,
    pub region: &'static str,
    pub effect: &'static str,
    pub radius: f32,
    pub build_time_ms: u32,
    pub model_built: String,
    pub model_unbuilt: String,
    pub model_destroyed: String,
    /// Local-space boxes `(mins, maxs)` rotated by the yaw (built / intact state).
    pub solid_boxes: Vec<([f32; 3], [f32; 3])>,
    /// Local-space boxes of the unbuilt construction site (`model_unbuilt`).
    pub solid_boxes_unbuilt: Vec<([f32; 3], [f32; 3])>,
}

/// A stock sandbag pile (`sandbag1_45.md3`, ~112u long along its local X).
#[derive(Debug, Clone, Copy)]
pub(super) struct SandbagPiece {
    pub pos: Vec2,
    pub yaw_deg: f32,
    /// Second course stacked on top (stand-up cover instead of crouch cover).
    pub stacked: bool,
}

/// Everything the gameplay pass places.
#[derive(Debug, Clone, Default)]
pub(super) struct GameplayPlan {
    pub spawns: Vec<SpawnPoint>,
    pub objectives: Vec<Objective>,
    pub mg42s: Vec<Mg42>,
    pub cabinets: Vec<Cabinet>,
    pub pads: Vec<VehiclePad>,
    pub sandbags: Vec<SandbagPiece>,
    /// Scatter / dressing keep-out circles for everything above.
    pub keep_out: Vec<(Vec2, f32)>,
}

fn model(stem: &str) -> String {
    format!("{MODEL_DIR}/{stem}.glb")
}

fn yaw_deg_of(dir: Vec2) -> f32 {
    dir.y.atan2(dir.x).to_degrees()
}

fn round_angle(deg: f32) -> f32 {
    deg.rem_euclid(360.0).round()
}

/// Placement state of [`plan`].
struct Placer<'a> {
    t: &'a Terrain,
    /// Keep-out circles of earlier map features (cover walls, capture points, compounds).
    outside: &'a [(Vec2, f32)],
    /// Additional static wall obstacles emitted outside `Terrain::obstacles` (field walls).
    extra_obstacles: &'a [Obb],
    plan: GameplayPlan,
    play_lo: Vec2,
    play_hi: Vec2,
}

impl Placer<'_> {
    /// Ground clear for a footprint of radius `r`: dry, flat, off roads, not in buildings,
    /// obstacles, bridges or other gameplay features, inside the playable area.
    fn ground_ok(&self, p: Vec2, r: f32, road_margin: f32, min_nz: f32) -> bool {
        let t = self.t;
        if p.x < self.play_lo.x + r
            || p.y < self.play_lo.y + r
            || p.x > self.play_hi.x - r
            || p.y > self.play_hi.y - r
        {
            return false;
        }
        if t.road_clear.sample(p.x, p.y) < road_margin + r * 0.5 {
            return false;
        }
        if river_carve_weight(p.x, p.y) > 0.01
            || (p.x - river_x(p.y)).abs() < RIVER_CLEARANCE
            || t.height.sample(p.x, p.y) < RIVER_WATER_Z + 40.0
        {
            return false;
        }
        if t.height.normal(p.x, p.y).z < min_nz {
            return false;
        }
        // Flat enough across the footprint, not just at the centre.
        let h0 = t.height.sample(p.x, p.y);
        for k in 0..6 {
            let q = p + Vec2::from_angle(k as f32 * std::f32::consts::TAU / 6.0) * r;
            if (t.height.sample(q.x, q.y) - h0).abs() > r.max(32.0) * 0.45 {
                return false;
            }
        }
        if t.plots.iter().any(|pl| pl.obb().contains(p, r + 24.0))
            || t.obstacles.iter().any(|o| o.contains(p, r + 24.0))
            || self
                .extra_obstacles
                .iter()
                .any(|o| o.contains(p, r + 24.0))
        {
            return false;
        }
        if t.bridges.iter().any(|b| {
            let mid = (b.a + b.b) * 0.5;
            (p - mid).length() < (b.b - b.a).length() * 0.5 + 300.0
        }) {
            return false;
        }
        !self
            .outside
            .iter()
            .chain(self.plan.keep_out.iter())
            .any(|&(c, rad)| (p - c).length() < rad.min(400.0) + r)
    }

    fn reserve(&mut self, p: Vec2, r: f32) {
        self.plan.keep_out.push((p, r));
    }

    fn spawn(&mut self, class: &'static str, p: Vec2, z: f32, yaw_deg: f32) {
        self.plan.spawns.push(SpawnPoint {
            class,
            origin: p.extend(z),
            yaw_deg: round_angle(yaw_deg),
        });
        self.reserve(p, 72.0);
    }

    fn cabinet_pair(
        &mut self,
        p: Vec2,
        face: Vec2,
        team: &'static str,
        region: Option<&'static str>,
    ) {
        let side = face.perp();
        let yaw = yaw_deg_of(face);
        for (kind, off) in [(CabinetKind::Health, -40.0f32), (CabinetKind::Supply, 40.0)] {
            self.plan.cabinets.push(Cabinet {
                kind,
                pos: p + side * off,
                yaw_deg: round_angle(yaw),
                team,
                region,
            });
        }
        self.reserve(p, 96.0);
    }

    /// Sandbag wall of `n` piles centred on `p`, running across `face` (the threat direction).
    fn sandbag_wall(&mut self, p: Vec2, face: Vec2, n: usize, stacked: bool) {
        let along = face.perp();
        let yaw = yaw_deg_of(along);
        for i in 0..n {
            let off = (i as f32 - (n as f32 - 1.0) * 0.5) * 108.0;
            self.plan.sandbags.push(SandbagPiece {
                pos: p + along * off,
                yaw_deg: round_angle(yaw),
                stacked,
            });
        }
        self.reserve(p, n as f32 * 56.0);
    }

    /// Whether terrain or a structure blocks the sight line between a standing player at `from`
    /// and one at `to` (eye height [`EYE`]).
    fn sheltered(&self, from: Vec2, to: Vec2) -> bool {
        let t = self.t;
        let z0 = t.height.sample(from.x, from.y) + EYE;
        let z1 = t.height.sample(to.x, to.y) + EYE;
        let d = (to - from).length();
        let n = (d / 48.0).ceil().max(2.0) as usize;
        for k in 1..n {
            let f = k as f32 / n as f32;
            let p = from.lerp(to, f);
            let line = z0 + (z1 - z0) * f;
            if t.height.sample(p.x, p.y) > line - 8.0 {
                return true;
            }
            let dist = d * f;
            // Structures only count as cover near the group (a house beside the capture point
            // does not shelter a spawn 1,000u away).
            if dist > 24.0
                && dist < 600.0
                && t.plots
                    .iter()
                    .any(|pl| pl.kind.is_building() && pl.obb().contains(p, 0.0))
            {
                return true;
            }
            if dist < 600.0 && t.obstacles.iter().any(|o| o.contains(p, 0.0)) {
                return true;
            }
        }
        false
    }

    /// Spawn positions of a forward group at `g` facing the capture point `c`: a front row of
    /// four and a back row of three, keeping those that are valid.
    fn group_spots(
        &self,
        g: Vec2,
        c: Vec2,
        region: ([f32; 2], [f32; 2]),
        radius: f32,
    ) -> Vec<Vec2> {
        let face = (c - g).try_normalize().unwrap_or(Vec2::X);
        let side = face.perp();
        let (lo, hi) = region;
        let mut out: Vec<Vec2> = Vec::new();
        for (fa, sa) in [
            (0.0f32, -48.0f32),
            (0.0, 48.0),
            (0.0, -144.0),
            (0.0, 144.0),
            (-96.0, 0.0),
            (-96.0, -96.0),
            (-96.0, 96.0),
            (-192.0, -48.0),
            (-192.0, 48.0),
        ] {
            let p = g + face * fa + side * sa;
            let d = (p - c).length();
            let in_region = p.x > lo[0] + 96.0
                && p.x < hi[0] - 96.0
                && p.y > lo[1] + 96.0
                && p.y < hi[1] - 96.0;
            if d < FWD_MIN.max(radius + 160.0)
                || d > FWD_MAX
                || !in_region
                || out.iter().any(|q| (*q - p).length() < 80.0)
                || !self.ground_ok(p, 24.0, 40.0, 0.9)
            {
                continue;
            }
            out.push(p);
        }
        out
    }

    /// Forward spawn groups for one capture site.
    fn forward_spawns(&mut self, region_id: &'static str, site_id: &'static str, radius: f32) {
        let c = capture_point(self.t, site_id);
        let region = territory_bounds(region_id);
        // Candidate group centres: the compound's sheltered spots first, then a ring search.
        let mut candidates: Vec<(Vec2, f32)> = Vec::new();
        for (g, _) in compound_slots(self.t, site_id).spawn_groups {
            let d = (g - c).length();
            if (FWD_MIN..=FWD_MAX).contains(&d) {
                candidates.push((g, 1_000.0));
            }
        }
        for ring in [940.0f32, 1_020.0, 1_100.0, 880.0] {
            for k in 0..48 {
                let a = k as f32 * std::f32::consts::TAU / 48.0;
                candidates.push((c + Vec2::from_angle(a) * ring, 0.0));
            }
        }
        let mut scored: Vec<(Vec2, f32, Vec<Vec2>, bool)> = candidates
            .into_iter()
            .filter_map(|(g, bonus)| {
                let spots = self.group_spots(g, c, region, radius);
                if spots.len() < FWD_GROUP_SPAWNS {
                    return None;
                }
                let sheltered = spots
                    .iter()
                    .take(FWD_GROUP_SPAWNS)
                    .filter(|p| self.sheltered(**p, c))
                    .count();
                let road = self.t.road_clear.sample(g.x, g.y).min(600.0) / 600.0;
                let score = bonus + sheltered as f32 * 40.0 + road * 30.0 + spots.len() as f32;
                Some((g, score, spots, sheltered * 2 >= FWD_GROUP_SPAWNS))
            })
            .collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));

        // Pick up to three well-separated groups (each ~1,100u+ from the others, so they never
        // crowd each other), then share ~12 spawns between them. A group whose spawns are not
        // all sheltered by terrain or a building needs room for a sandbag wall in front of it;
        // groups without either are only used when nothing better fits.
        let wall_spot = |g: Vec2| -> Option<Vec2> {
            let face = (c - g).try_normalize().unwrap_or(Vec2::X);
            let side = face.perp();
            [120.0f32, 160.0, 200.0, 260.0, 320.0]
                .into_iter()
                .flat_map(|ahead| {
                    [0.0f32, 70.0, -70.0, 140.0, -140.0].map(|lat| g + face * ahead + side * lat)
                })
                .find(|w| self.ground_ok(*w, 28.0, -12.0, 0.75))
        };
        let separated = |chosen: &[(Vec2, Vec<Vec2>, bool, Option<Vec2>)], g: Vec2| {
            let a = (g - c).to_angle();
            chosen.iter().all(|(q, ..)| {
                let b = (*q - c).to_angle();
                let mut d = (a - b).abs() % std::f32::consts::TAU;
                if d > std::f32::consts::PI {
                    d = std::f32::consts::TAU - d;
                }
                d >= GROUP_SEPARATION
            })
        };
        let mut chosen: Vec<(Vec2, Vec<Vec2>, bool, Option<Vec2>)> = Vec::new();
        for pass in 0..2 {
            for (g, _, spots, _) in &scored {
                if chosen.len() >= FWD_GROUPS {
                    break;
                }
                if !separated(&chosen, *g) {
                    continue;
                }
                let sheltered = spots.iter().take(6).all(|p| self.sheltered(*p, c));
                let wall = if sheltered { None } else { wall_spot(*g) };
                if pass == 0 && !sheltered && wall.is_none() {
                    continue;
                }
                chosen.push((*g, spots.clone(), sheltered, wall));
            }
            if chosen.len() >= 2 {
                break;
            }
        }
        let per_group = if chosen.len() >= 3 {
            FWD_GROUP_SPAWNS
        } else {
            6
        };
        for (g, spots, sheltered, wall) in &chosen {
            let face = (c - *g).try_normalize().unwrap_or(Vec2::X);
            for p in spots.iter().take(per_group) {
                let z = self.t.height.sample(p.x, p.y) + 32.0;
                self.spawn("info_player_deathmatch", *p, z, yaw_deg_of(c - *p));
            }
            match wall {
                Some(w) => self.sandbag_wall(*w, face, 3, true),
                None if !*sheltered => {
                    tracing::warn!(site = site_id, ?g, "iron_valley: spawn group without cover");
                }
                None => {}
            }
        }
        if chosen.len() < 2 {
            tracing::warn!(
                site = site_id,
                groups = chosen.len(),
                "iron_valley: fewer than two forward spawn groups fit"
            );
        }
    }

    /// Light car pad on the verge of `road_name` 500–1,100u from `c` (falls back to any flat
    /// spot around `c`).
    fn verge_pad(&self, road_name: &str, c: Vec2, near: f32, far: f32) -> Option<(Vec2, f32)> {
        let road = self.t.road(road_name);
        for (i, p) in road.points.iter().enumerate() {
            let d = (*p - c).length();
            if d < near || d > far {
                continue;
            }
            let tan = road.tangent(i);
            for side in [1.0f32, -1.0] {
                let q = *p + tan.perp() * side * (road.half_width + 150.0);
                if self.ground_ok(q, 150.0, 40.0, 0.95) {
                    return Some((q, yaw_deg_of(tan)));
                }
            }
        }
        for k in 0..36 {
            let a = k as f32 * std::f32::consts::TAU / 36.0;
            for r in [near + 100.0, (near + far) * 0.5, far] {
                let q = c + Vec2::from_angle(a) * r;
                if self.ground_ok(q, 150.0, 40.0, 0.95) {
                    return Some((q, yaw_deg_of(c - q)));
                }
            }
        }
        None
    }

    fn pad(
        &mut self,
        vtype: &'static str,
        team: &'static str,
        region: Option<&'static str>,
        objective: Option<&'static str>,
        p: Vec2,
        yaw_deg: f32,
    ) {
        self.plan.pads.push(VehiclePad {
            vtype,
            team,
            region,
            objective,
            pos: p,
            yaw_deg: round_angle(yaw_deg),
        });
        self.reserve(p, 300.0);
    }

    /// First spot of `cands` (then a ring search around `c`) clear for radius `r`.
    fn find_spot(&self, cands: &[Vec2], c: Vec2, r: f32, rings: &[f32]) -> Option<Vec2> {
        // Strict pass first, then a relaxed one (smaller footprint, gentler slope limit) for
        // crowded town squares.
        [
            (r, 32.0, 0.93),
            (r * 0.85, 16.0, 0.88),
            (r * 0.7, 0.0, 0.85),
        ]
        .into_iter()
        .find_map(|(r, road, nz)| {
            cands
                .iter()
                .copied()
                .find(|p| self.ground_ok(*p, r, road, nz))
                .or_else(|| {
                    rings.iter().find_map(|&ring| {
                        (0..48)
                            .map(|k| {
                                c + Vec2::from_angle(k as f32 * std::f32::consts::TAU / 48.0) * ring
                            })
                            .find(|p| self.ground_ok(*p, r, road, nz))
                    })
                })
        })
    }
}

/// HQ layout in HQ-local coordinates: `x` towards the front (map centre), `y` world Y.
fn hq_local(cx: f32, face: f32, x: f32, y: f32) -> Vec2 {
    Vec2::new(cx + face * x, y)
}

/// Plot-local point (`+X` along the plot yaw, `+Y` its left).
fn plot_local(center: Vec2, yaw_deg: f32, lx: f32, ly: f32) -> Vec2 {
    let u = Vec2::from_angle(yaw_deg.to_radians());
    center + u * lx + u.perp() * ly
}

fn place_hq(pl: &mut Placer<'_>, team: &'static str, class: &'static str, sign: f32) {
    let t = pl.t;
    let hq = site(if sign < 0.0 { "axis_hq" } else { "allies_hq" });
    let cx = hq.center.x;
    let face = -sign;
    let front = Vec2::new(face, 0.0);
    let front_yaw = yaw_deg_of(front);
    let in_hq = |p: Vec2| {
        (p - hq.center)
            .abs()
            .cmple(hq.half + Vec2::splat(400.0))
            .all()
    };
    let before = pl.plan.spawns.len();

    // 1. Motor-pool garages: two rows of three spawns inside the bays (floor top +4).
    for g in t
        .plots
        .iter()
        .filter(|p| p.kind == PropKind::HqGarage && in_hq(p.center))
    {
        for ly in [-20.0f32, 70.0] {
            for lx in [-163.0f32, 0.0, 163.0] {
                let p = plot_local(g.center, g.yaw_deg, lx, ly);
                pl.spawn(class, p, g.z + 4.0 + 28.0, g.yaw_deg - 90.0);
            }
        }
    }

    // 2. Behind the front bunkers (local +Y is the rear, past the blast shield), up to eight each.
    for b in t.plots.iter().filter(|p| {
        p.kind == PropKind::Bunker && in_hq(p.center) && (p.center.x - cx) * face > 600.0
    }) {
        let mut n = 0;
        for ly in [350.0f32, 440.0, 530.0] {
            for lx in [-150.0f32, -50.0, 50.0, 150.0] {
                let p = plot_local(b.center, b.yaw_deg, lx, ly);
                if n < 8 && pl.ground_ok(p, 20.0, 24.0, 0.85) {
                    let z = t.height.sample(p.x, p.y) + 32.0;
                    pl.spawn(class, p, z, front_yaw);
                    n += 1;
                }
            }
        }
    }

    // 3. Two sandbagged spawn lines either side of the highway behind the garages' apron (filling
    //    the HQ up to 64 spawns), each with a health + supply cabinet pair on its highway side.
    let want_per_line = (64 - (pl.plan.spawns.len() - before)).div_ceil(2);
    for s in [-1.0f32, 1.0] {
        let mut n = 0;
        for lx in [-480.0f32, -600.0, -720.0, -840.0] {
            for ly in [480.0f32, 590.0, 700.0, 810.0] {
                let p = hq_local(cx, face, lx, s * ly);
                if n < want_per_line && pl.ground_ok(p, 20.0, 24.0, 0.85) {
                    let z = t.height.sample(p.x, p.y) + 32.0;
                    pl.spawn(class, p, z, front_yaw);
                    n += 1;
                }
            }
        }
        pl.sandbag_wall(hq_local(cx, face, -340.0, s * 645.0), front, 4, true);
        pl.sandbag_wall(
            hq_local(cx, face, -540.0, s * 930.0),
            Vec2::new(0.0, s),
            3,
            false,
        );
        let cab = hq_local(cx, face, -600.0, s * 380.0);
        pl.cabinet_pair(cab, Vec2::new(0.0, s), team, None);
    }
    let placed = pl.plan.spawns.len() - before;
    if placed < 64 {
        tracing::warn!(team, placed, "iron_valley: HQ has fewer than 64 spawns");
    }

    // 4. Two MG42s on the highway gate, behind the front sandbag nests.
    let mut nests: Vec<Vec2> = t
        .plots
        .iter()
        .filter(|p| p.kind == PropKind::Sandbags && in_hq(p.center))
        .filter(|p| (p.center.x - cx) * face > 1_200.0)
        .map(|p| p.center)
        .collect();
    nests.sort_by(|a, b| a.y.total_cmp(&b.y));
    if nests.len() < 2 {
        nests = vec![
            hq_local(cx, face, 1_650.0, -380.0),
            hq_local(cx, face, 1_650.0, 380.0),
        ];
    }
    for n in nests.iter().take(2) {
        pl.plan.mg42s.push(Mg42 {
            pos: *n - front * 56.0,
            yaw_deg: round_angle(front_yaw),
            team: Some(team),
        });
    }

    // 5. Vehicle pads: 3 tanks, 3 trucks (vehicle lanes) and 3 light cars.
    for (vtype, ys) in [
        ("tank", [-1_350.0f32, -1_750.0, -2_150.0]),
        ("transport_truck", [1_350.0, 1_750.0, 2_150.0]),
    ] {
        for y in ys {
            pl.pad(
                vtype,
                team,
                None,
                None,
                hq_local(cx, face, 300.0, y),
                front_yaw,
            );
        }
    }
    for (x, y) in [(300.0f32, -900.0f32), (300.0, 900.0), (-150.0, 1_180.0)] {
        pl.pad(
            "light_car",
            team,
            None,
            None,
            hq_local(cx, face, x, y),
            front_yaw,
        );
    }
}

/// Strongpoint: sandbag arc facing the threat, an MG42 behind it and a cabinet pair at the rear.
fn place_strongpoints(pl: &mut Placer<'_>) {
    let sps: Vec<_> =
        pl.t.strongpoints
            .iter()
            .map(|s| (s.center, s.yaw, s.region_id))
            .collect();
    for (c, yaw, region) in sps {
        let f = Vec2::from_angle(yaw);
        let side = f.perp();
        pl.sandbag_wall(c + f * 130.0, f, 3, false);
        for s in [-1.0f32, 1.0] {
            let wing = (f + side * s * 1.2).normalize();
            pl.sandbag_wall(c + f * 70.0 + side * s * 210.0, wing, 1, false);
        }
        // ~90u behind the wall line: the sandbag hulls (about ±35u deep) must not swallow the
        // tripod or the muzzle, and the gunner (36u further back) stands on the pad centre.
        pl.plan.mg42s.push(Mg42 {
            pos: c + f * 40.0,
            yaw_deg: round_angle(yaw_deg_of(f)),
            team: None,
        });
        pl.cabinet_pair(c - f * 200.0, f, "owner", Some(region));
        pl.reserve(c, 260.0);
    }
}

/// Build the gameplay plan. `outside` holds keep-out circles of earlier map features, and
/// `extra_obstacles` holds field-wall OBBs that spawns and pads must stay clear of.
pub(super) fn plan(t: &Terrain, outside: &[(Vec2, f32)], extra_obstacles: &[Obb]) -> GameplayPlan {
    let (play_lo, play_hi) = play_area();
    let mut pl = Placer {
        t,
        outside,
        extra_obstacles,
        plan: GameplayPlan::default(),
        play_lo,
        play_hi,
    };

    // HQs first (fixed layouts), then the objectives that anchor compounds, then forward
    // spawns, then the remaining pads / nests around them.
    place_hq(&mut pl, "axis", "team_CTF_redspawn", -1.0);
    place_hq(&mut pl, "allies", "team_CTF_bluespawn", 1.0);

    // Radar Hill dish: a destructible objective at the centre of the hill compound (kept clear
    // by `compounds.rs`; an older static `radar_dish_large` plot is reused if present).
    let dish = t
        .plots
        .iter()
        .find(|p| p.kind == PropKind::RadarDishLarge)
        .map(|p| (p.center, p.yaw_deg))
        .unwrap_or((site("radar_hill").center, 245.0));
    {
        let (dish_p, dish_yaw) = dish;
        let dish_z = (0..8)
            .map(|k| dish_p + Vec2::from_angle(k as f32 * std::f32::consts::FRAC_PI_4) * 80.0)
            .chain([dish_p])
            .map(|q| t.height.sample(q.x, q.y))
            .fold(f32::INFINITY, f32::min);
        pl.plan.objectives.push(Objective {
            id: "radar_dish".to_owned(),
            name: "the Radar Hill dish".to_owned(),
            origin: dish_p.extend(dish_z - 2.0),
            yaw_deg: round_angle(dish_yaw),
            kind: "destructible",
            region: "radar_hill",
            effect: "radar_intel",
            radius: 240.0,
            build_time_ms: 30_000,
            model_built: PropKind::RadarDishLarge.path(),
            model_unbuilt: String::new(),
            model_destroyed: model("radar_dish_large_destroyed"),
            solid_boxes_unbuilt: Vec::new(),
            // From the `col_*` hulls of `radar_dish_large.glb` (Z-up). The 28u concrete plinth
            // is left out so the origin (where bots go to plant / repair) is never inside a box.
            solid_boxes: vec![
                ([-49.0, -49.0, 28.0], [49.0, 49.0, 200.0]),
                ([-33.0, -38.0, 200.0], [35.0, 38.0, 272.0]),
                ([-96.0, -28.0, 232.0], [-38.0, 28.0, 294.0]),
                ([-23.0, -106.0, 208.0], [105.0, 106.0, 418.0]),
            ],
        });
        pl.reserve(dish_p, 200.0);
    }

    // Rail Depot fuel pumps in the yard, gating the depot's tank and light car.
    let depot = site("rail_depot").center;
    let pumps = pl.find_spot(
        &[
            depot + Vec2::new(-380.0, -260.0),
            depot + Vec2::new(-380.0, 120.0),
            depot + Vec2::new(-120.0, -560.0),
            depot + Vec2::new(-560.0, -200.0),
        ],
        depot,
        150.0,
        &[420.0, 620.0, 820.0],
    );
    if let Some(p) = pumps {
        let face = (depot - p).try_normalize().unwrap_or(Vec2::X);
        pl.plan.objectives.push(Objective {
            id: "depot_fuel".to_owned(),
            name: "the Rail Depot fuel pumps".to_owned(),
            origin: p.extend(pl.t.height.sample(p.x, p.y)),
            yaw_deg: round_angle(yaw_deg_of(face.perp())),
            kind: "destructible",
            region: "rail_depot",
            effect: "vehicle_depot",
            radius: 200.0,
            build_time_ms: 25_000,
            model_built: model("depot_fuel_pumps"),
            model_unbuilt: String::new(),
            model_destroyed: model("depot_fuel_pumps_destroyed"),
            solid_boxes_unbuilt: Vec::new(),
            // `col_*` hulls of `depot_fuel_pumps.glb` (pumps face local -Y, towards the yard);
            // the 12u plinth stays walkable so the origin is never inside a box.
            solid_boxes: vec![
                ([-65.0, -66.0, 12.0], [-39.0, -46.0, 116.0]),
                ([39.0, -66.0, 12.0], [65.0, -46.0, 116.0]),
                ([-100.0, -10.0, 34.0], [100.0, 70.0, 114.0]),
                ([-78.0, 0.0, 12.0], [78.0, 60.0, 54.0]),
            ],
        });
        pl.reserve(p, 220.0);
        pl.cabinet_pair(p - face * 260.0, face, "owner", Some("rail_depot"));
    } else {
        tracing::warn!("iron_valley: no room for the Rail Depot fuel pumps");
    }

    // Compound slots: command posts, MG nests, cabinets.
    for (region, site_id, _road, _point, _radius) in CAPTURE_SITES {
        let s = site(site_id);
        let slots = compound_slots(t, site_id);
        let wants_cp = matches!(s.kind, SiteKind::Village | SiteKind::Farm | SiteKind::Town);
        if wants_cp {
            let mut cands: Vec<Vec2> = slots.command_post.iter().map(|(p, _)| *p).collect();
            cands.extend([
                s.center + Vec2::new(-260.0, 220.0),
                s.center + Vec2::new(260.0, -220.0),
                s.center + Vec2::new(260.0, 220.0),
                s.center + Vec2::new(-260.0, -220.0),
            ]);
            match pl.find_spot(
                &cands,
                s.center,
                140.0,
                &[240.0, 320.0, 440.0, 560.0, 680.0, 800.0],
            ) {
                Some(p) => {
                    let yaw = slots
                        .command_post
                        .filter(|(q, _)| (*q - p).length() < 1.0)
                        .map_or_else(|| yaw_deg_of(s.center - p), |(_, y)| y.to_degrees());
                    pl.plan.objectives.push(Objective {
                        id: format!("cp_{site_id}"),
                        name: format!("the {} command post", region_display(region, site_id)),
                        origin: p.extend(t.height.sample(p.x, p.y)),
                        yaw_deg: round_angle(yaw),
                        kind: "constructible",
                        region,
                        effect: "command_post",
                        radius: 160.0,
                        build_time_ms: 15_000,
                        model_built: model("command_post"),
                        model_unbuilt: model("command_post_unbuilt"),
                        model_destroyed: String::new(),
                        solid_boxes: COMMAND_POST_BOXES.to_vec(),
                        solid_boxes_unbuilt: COMMAND_POST_UNBUILT_BOXES.to_vec(),
                    });
                    pl.reserve(p, 180.0);
                }
                None => tracing::warn!(site = site_id, "iron_valley: no room for a command post"),
            }
        }
        // 1–2 MG42 nests per compound.
        let mut mgs = 0;
        for (p, yaw) in &slots.mg_nests {
            if mgs >= 2 {
                break;
            }
            // Gunners mount from behind: keep 64u of standing room there.
            let behind = *p - Vec2::from_angle(*yaw) * 64.0;
            if pl.ground_ok(*p, 32.0, 0.0, 0.85) && pl.ground_ok(behind, 24.0, 0.0, 0.8) {
                pl.plan.mg42s.push(Mg42 {
                    pos: *p,
                    yaw_deg: round_angle(yaw.to_degrees()),
                    team: None,
                });
                pl.reserve(*p, 96.0);
                mgs += 1;
            }
        }
        if mgs == 0 {
            // Fallback: a sandbagged nest on the square facing the main road out of town.
            let road = t.road(_road);
            let k = road.closest(s.center);
            let tan = road.tangent(k);
            let spots = [520.0f32, -520.0, 640.0, -640.0, 760.0, -760.0]
                .into_iter()
                .flat_map(|along| [1.0f32, -1.0].map(|side| (along, side)));
            for (along, side) in spots {
                let p =
                    road.points[k] + tan * along + tan.perp() * side * (road.half_width + 110.0);
                let f = tan * along.signum();
                if pl.ground_ok(p, 48.0, 8.0, 0.88) && pl.ground_ok(p + f * 64.0, 40.0, 0.0, 0.85) {
                    pl.sandbag_wall(p + f * 64.0, f, 2, false);
                    pl.plan.mg42s.push(Mg42 {
                        pos: p,
                        yaw_deg: round_angle(yaw_deg_of(f)),
                        team: None,
                    });
                    pl.reserve(p, 96.0);
                    break;
                }
            }
        }
        // Cabinets at Millford (both banks) and the depot.
        if region == "millford" {
            let mut placed = false;
            for (p, yaw) in &slots.cabinets {
                if pl.ground_ok(*p, 40.0, 16.0, 0.9) {
                    pl.cabinet_pair(*p, Vec2::from_angle(*yaw), "owner", Some(region));
                    placed = true;
                    break;
                }
            }
            if !placed && let Some(p) = pl.find_spot(&[], s.center, 48.0, &[300.0, 420.0, 540.0]) {
                pl.cabinet_pair(p, (s.center - p).normalize_or_zero(), "owner", Some(region));
            }
        }
        if region == "rail_depot"
            && pumps.is_none()
            && let Some(p) = pl.find_spot(&[], s.center, 48.0, &[300.0, 420.0])
        {
            pl.cabinet_pair(p, (s.center - p).normalize_or_zero(), "owner", Some(region));
        }
    }

    place_strongpoints(&mut pl);

    // Forward spawn groups.
    for (region, site_id, _, _, radius) in CAPTURE_SITES {
        pl.forward_spawns(region, site_id, radius);
    }

    // Region-owned vehicles: the depot's tank + light car (gated by the fuel pumps), one light
    // car per other sector (one per Millford bank).
    if pumps.is_some() {
        let depot_pads = [
            depot + Vec2::new(-200.0, -760.0),
            depot + Vec2::new(-560.0, -760.0),
            depot + Vec2::new(200.0, -560.0),
        ];
        let mut free: Vec<Vec2> = depot_pads
            .iter()
            .copied()
            .filter(|p| pl.ground_ok(*p, 150.0, 0.0, 0.95))
            .collect();
        for vtype in ["tank", "light_car"] {
            let spot = if free.is_empty() {
                pl.verge_pad("depot_track", depot, 400.0, 1_400.0)
                    .map(|(p, _)| p)
            } else {
                Some(free.remove(0))
            };
            if let Some(p) = spot {
                pl.pad(
                    vtype,
                    "owner",
                    Some("rail_depot"),
                    Some("depot_fuel"),
                    p,
                    90.0,
                );
            }
        }
    }
    for (region, site_id, road, _, _) in CAPTURE_SITES {
        if region == "rail_depot" && pumps.is_some() {
            continue;
        }
        let c = capture_point(t, site_id);
        if let Some((p, yaw)) = pl.verge_pad(road, c, 600.0, 1_300.0) {
            pl.pad("light_car", "owner", Some(region), None, p, yaw);
        } else {
            tracing::warn!(site = site_id, "iron_valley: no room for a light car pad");
        }
    }

    pl.plan
}

fn region_display(region: &str, site_id: &str) -> &'static str {
    match site_id {
        "millford_w" => "Millford west bank",
        "millford_e" => "Millford east bank",
        _ => TERRITORIES
            .iter()
            .find(|(id, ..)| *id == region)
            .map_or("sector", |(_, name, ..)| *name),
    }
}

/// Soft play area (`egw_bounds_*`): M1's playable rectangle, widened to keep both HQ plateaus
/// (and their rear spawns) inside.
pub(super) fn play_area() -> (Vec2, Vec2) {
    let (mut lo, mut hi) = playable_bounds();
    for id in ["axis_hq", "allies_hq"] {
        let s = site(id);
        lo = lo.min(s.center - s.half - Vec2::splat(500.0));
        hi = hi.max(s.center + s.half + Vec2::splat(500.0));
    }
    let lim = Vec2::splat(super::IRON_VALLEY_HALF_EXTENT - 256.0);
    (lo.max(-lim), hi.min(lim))
}

fn fmt_box(b: &([f32; 3], [f32; 3])) -> String {
    let mut s = String::new();
    for v in b.0.iter().chain(b.1.iter()) {
        if !s.is_empty() {
            s.push(' ');
        }
        let _ = write!(s, "{}", v.round());
    }
    s
}

/// Write every planned entity into the map source.
pub(super) fn emit_entities(t: &Terrain, plan: &GameplayPlan, out: &mut String) {
    for s in &plan.spawns {
        push_entity(
            out,
            &[
                ("classname", s.class.to_owned()),
                ("origin", origin_str(s.origin)),
                ("angle", format!("{}", s.yaw_deg)),
            ],
        );
    }
    for o in &plan.objectives {
        let props = vec![
            ("classname", "egw_objective".to_owned()),
            ("objective_id", o.id.clone()),
            ("objective_name", o.name.clone()),
            ("origin", origin_str(o.origin)),
            ("angle", format!("{}", o.yaw_deg)),
            ("kind", o.kind.to_owned()),
            ("team", "owner".to_owned()),
            ("region_id", o.region.to_owned()),
            ("rebuildable", "1".to_owned()),
            ("radius", format!("{}", o.radius.round())),
            ("build_time_ms", o.build_time_ms.to_string()),
            ("model_built", o.model_built.clone()),
            ("model_unbuilt", o.model_unbuilt.clone()),
            ("model_destroyed", o.model_destroyed.clone()),
            (
                "solid_boxes",
                o.solid_boxes
                    .iter()
                    .map(fmt_box)
                    .collect::<Vec<_>>()
                    .join(";"),
            ),
            (
                "solid_boxes_unbuilt",
                o.solid_boxes_unbuilt
                    .iter()
                    .map(fmt_box)
                    .collect::<Vec<_>>()
                    .join(";"),
            ),
            ("effect", o.effect.to_owned()),
        ];
        push_entity(out, &props);
    }
    for m in &plan.mg42s {
        let z = t.height.sample(m.pos.x, m.pos.y);
        let mut props = vec![
            ("classname", "misc_mg42".to_owned()),
            ("origin", origin_str(m.pos.extend(z + 24.0))),
            ("angle", format!("{}", m.yaw_deg)),
            ("harc", "57.5".to_owned()),
            ("varc", "45".to_owned()),
        ];
        if let Some(team) = m.team {
            props.push(("team", team.to_owned()));
        }
        push_entity(out, &props);
    }
    for c in &plan.cabinets {
        let class = match c.kind {
            CabinetKind::Health => "misc_cabinet_health",
            CabinetKind::Supply => "misc_cabinet_supply",
        };
        // The entity sits exactly on its baked stock stand (`dressing.rs`) so the native host's
        // networked supply packs land on the stand's tags; the stand itself is static world.
        let (origin, yaw) = cabinet_stand_pose(t, c);
        let mut props = vec![
            ("classname", class.to_owned()),
            ("origin", format!("{} {} {}", origin.x, origin.y, origin.z)),
            ("angle", format!("{yaw}")),
            ("radius", "96".to_owned()),
            ("team", c.team.to_owned()),
            ("static_stand", "1".to_owned()),
        ];
        match c.kind {
            CabinetKind::Health => {
                props.push(("healtotal", "400".to_owned()));
                props.push(("healrate", "20".to_owned()));
            }
            CabinetKind::Supply => {
                props.push(("ammototal", "20".to_owned()));
                props.push(("ammorate", "1".to_owned()));
            }
        }
        if let Some(region) = c.region {
            props.push(("region_id", region.to_owned()));
        }
        push_entity(out, &props);
    }
    for p in &plan.pads {
        let z = t.height.sample(p.pos.x, p.pos.y) + 8.0;
        // Tanks and trucks are roles: each team spawns its own stock vehicle (Allied Churchill /
        // flatbed Blitz vs Axis Jagdpanther / Opel Blitz, #172); other pads name a definition.
        let vehicle_key = if matches!(p.vtype, "tank" | "transport_truck") {
            "vehicle_role"
        } else {
            "vehicle_type"
        };
        let mut props = vec![
            ("classname", "vehicle_spawn".to_owned()),
            (vehicle_key, p.vtype.to_owned()),
            ("team", p.team.to_owned()),
            ("respawn_time", "30".to_owned()),
            ("origin", origin_str(p.pos.extend(z))),
            ("angle", format!("{}", p.yaw_deg)),
        ];
        if let Some(region) = p.region {
            props.push(("region_id", region.to_owned()));
        }
        if let Some(obj) = p.objective {
            props.push(("objective_id", obj.to_owned()));
        }
        push_entity(out, &props);
    }
}
