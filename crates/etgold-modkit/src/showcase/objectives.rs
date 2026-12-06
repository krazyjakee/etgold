//! Iron Valley gameplay entities: HQ and forward spawn groups, map objectives (`egw_objective`),
//! MG42 nests, health / supply cabinets, vehicle pads and strongpoint cover.
//!
//! [`plan`] lays everything out once from the synthesised [`Terrain`] (and the compound slots of
//! `compounds.rs`), [`emit_entities`] writes the entities into the map source, and
//! `dressing.rs` places the visual stock models that belong to them (supply stands at cabinets,
//! sandbag cover in front of spawn groups and around strongpoints).
//!
//! Rules (see `maps/ironvalley/README.md`):
//! - Forward spawns sit in 2–3 groups 800–1,200u from their capture point, never inside the
//!   capture radius, inside the owning region, behind cover (terrain, a building or sandbags
//!   between the group and the capture point).
//! - Each HQ spreads its 64 team spawns over its motor-pool garages, the rear of its front
//!   bunkers and two sandbagged spawn lines, with two MG42s on the highway gate and health /
//!   supply cabinets beside the spawn lines.
//! - Objectives: the Radar Hill dish (destructible, `radar_intel`), the Rail Depot fuel pumps
//!   (destructible, `vehicle_depot`, gating the depot's tank and light car) and a constructible
//!   `command_post` in every village, farm and Millford compound.

mod layout;

use std::fmt::Write as _;

use glam::{Vec2, Vec3};

pub(super) use self::layout::{plan, play_area};
use super::compounds::{capture_point, compound_slots};
use super::dressing::cabinet_stand_pose;
use super::props::MODEL_DIR;
use super::terrain::{Obb, RIVER_CLEARANCE, RIVER_WATER_Z, Terrain, river_carve_weight, river_x};
use super::{origin_str, push_entity, territory_bounds};

/// Forward spawn distance window from the capture point.
const FWD_MIN: f32 = 800.0;
const FWD_MAX: f32 = 1_200.0;
/// Spawns per forward group and groups per capture site.
const FWD_GROUP_SPAWNS: usize = 4;
const FWD_GROUPS: usize = 3;
/// Eye height used for the "behind cover" sight test.
const EYE: f32 = 56.0;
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
            || self.extra_obstacles.iter().any(|o| o.contains(p, r + 24.0))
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
                    tracing::warn!(site = site_id, ?g, "ironvalley: spawn group without cover");
                }
                None => {}
            }
        }
        if chosen.len() < 2 {
            tracing::warn!(
                site = site_id,
                groups = chosen.len(),
                "ironvalley: fewer than two forward spawn groups fit"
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
        // flatbed Blitz vs Axis Jagdpanther / Opel Blitz); other pads name a definition.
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
