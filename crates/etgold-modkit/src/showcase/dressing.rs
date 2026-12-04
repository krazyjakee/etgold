//! Set dressing for Iron Valley:
//! - Authored Blender `.glb` props: Rail Depot twin tracks, buffer stops, freight rolling stock,
//!   loading platform freight, perimeter timber palisades, roadside directional signposts,
//!   farm/depot wooden fences, stacked timber log piles, and camp supply clusters under camo nets.
//! - Stock W:ET `.md3` / `.mdc` dressing referenced from `pak0.pk3` with compile-time hull
//!   collision.

mod rail_depot;
mod sites;
mod stock;

use etgold_bsp::EgwInstance;
use glam::{Vec2, Vec3};

use super::objectives::{Cabinet, CabinetKind, GameplayPlan};
use super::props::PropKind;
use super::stock::{self as stock_models, StockModel};
use super::terrain::{Plot, RIVER_WATER_Z, Terrain, channel_depth, river_carve_weight};
use super::{prop_lods, round1};
use crate::noise::SplitMix64;

struct Dresser<'a> {
    t: &'a Terrain,
    keep_out: &'a [(Vec2, f32)],
    out: Vec<EgwInstance>,
    /// Footprints `(centre, radius)` already dressed, so props never overlap.
    taken: Vec<(Vec2, f32)>,
}

fn default_lod_near(kind: PropKind) -> f32 {
    match kind {
        PropKind::RailBoxcar
        | PropKind::RailFlatcar
        | PropKind::RailGondola
        | PropKind::CamoNetCanopy
        | PropKind::TimberPalisade
        | PropKind::RadarDishLarge
        | PropKind::RadioMast => 3_000.0,
        _ => 1_800.0,
    }
}

impl Dresser<'_> {
    /// Footprint `(centre, radius)` of `m` placed at `p` with `yaw_deg` / `scale` (XY bounds).
    fn footprint(m: &StockModel, p: Vec2, yaw_deg: f32, scale: f32) -> (Vec2, f32) {
        let (lo, hi) = m.bounds;
        let (lo, hi) = (Vec2::new(lo[0], lo[1]), Vec2::new(hi[0], hi[1]));
        let local = (lo + hi) * 0.5 * scale;
        let rot = Vec2::from_angle(yaw_deg.to_radians());
        (p + rot.rotate(local), (hi - lo).length() * 0.5 * scale)
    }

    /// Whether a prop of radius `r` fits at `p`: off roads, pads, the river, plots, obstacles,
    /// spawns / capture points and other dressing.
    fn free(&self, p: Vec2, r: f32, road_margin: f32) -> bool {
        let t = self.t;
        let lim = super::IRON_VALLEY_HALF_EXTENT - 400.0;
        if p.x.abs() > lim || p.y.abs() > lim {
            return false;
        }
        if t.road_clear.sample(p.x, p.y) < road_margin + r
            || channel_depth(p.x, p.y) > 1.0
            || river_carve_weight(p.x, p.y) > 0.01
            || t.height.sample(p.x, p.y) < RIVER_WATER_Z + 28.0
        {
            return false;
        }
        if t.height.normal(p.x, p.y).z < 0.85 {
            return false;
        }
        if t.plots.iter().any(|pl| pl.obb().contains(p, r + 8.0))
            || t.obstacles.iter().any(|o| o.contains(p, r + 16.0))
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
            .keep_out
            .iter()
            .chain(self.taken.iter())
            .any(|&(c, rad)| (p - c).length() < rad + r)
    }

    /// Lowest ground height sampled under a footprint of radius `r` around `c`.
    fn ground_min(&self, c: Vec2, r: f32) -> f32 {
        terrain_ground_min(self.t, c, r)
    }

    /// Push an authored `.glb` prop with explicit `[pitch, yaw, roll]` angles and world `(x, y, z)`.
    #[allow(clippy::too_many_arguments)]
    fn push_authored_oriented(
        &mut self,
        kind: PropKind,
        p: Vec2,
        z: f32,
        angles_deg: [f32; 3],
        scale: f32,
        hlod_cluster: Option<u32>,
        occluder: bool,
        reserve_radius: Option<f32>,
    ) {
        self.out.push(EgwInstance {
            model_path: kind.path(),
            origin: [round1(p.x), round1(p.y), round1(z)],
            angles_deg: [
                round1(angles_deg[0]),
                round1(angles_deg[1].rem_euclid(360.0)),
                round1(angles_deg[2]),
            ],
            scale,
            hlod_cluster,
            gameplay_occluder: occluder,
            portal_area: -1,
            lod_models: prop_lods(kind, default_lod_near(kind)),
        });
        if let Some(r) = reserve_radius {
            self.taken.push((p, r));
        }
    }

    /// Push a linear modular segment (`WoodenFence` or `TimberPalisade`, length `2 * half_len`
    /// along local `+X`) pitched smoothly to follow the terrain between its two endpoints so
    /// neither end post floats on gentle slopes.
    fn push_segment_grounded(
        &mut self,
        kind: PropKind,
        p: Vec2,
        yaw_deg: f32,
        hlod_cluster: Option<u32>,
        reserve_radius: Option<f32>,
    ) -> bool {
        let half_len = kind.half_footprint().x;
        let dir = Vec2::from_angle(yaw_deg.to_radians());
        let p0 = p - dir * half_len;
        let p1 = p + dir * half_len;
        let h0 = self.t.height.sample(p0.x, p0.y);
        let hm = self.t.height.sample(p.x, p.y);
        let h1 = self.t.height.sample(p1.x, p1.y);
        if (h1 - h0).abs() > 42.0 {
            return false;
        }
        // Negative pitch in id Tech 3 tilts local `+X` upward (`forward.z = -sin(pitch)`).
        let pitch_deg = -(h1 - h0).atan2(2.0 * half_len).to_degrees();
        let z = (0.5 * (h0 + h1)).min(hm) - 3.5;
        self.push_authored_oriented(
            kind,
            p,
            z,
            [pitch_deg, yaw_deg, 0.0],
            1.0,
            hlod_cluster,
            false,
            reserve_radius,
        );
        true
    }

    /// Push an authored `.glb` prop at an exact world `(x, y, z)`.
    #[allow(clippy::too_many_arguments)]
    fn push_authored_exact(
        &mut self,
        kind: PropKind,
        p: Vec2,
        z: f32,
        yaw_deg: f32,
        scale: f32,
        hlod_cluster: Option<u32>,
        occluder: bool,
        reserve_radius: Option<f32>,
    ) {
        self.push_authored_oriented(
            kind,
            p,
            z,
            [0.0, yaw_deg, 0.0],
            scale,
            hlod_cluster,
            occluder,
            reserve_radius,
        );
    }

    /// Place an authored `.glb` prop grounded on terrain when `free()` passes.
    fn place_authored(
        &mut self,
        kind: PropKind,
        p: Vec2,
        yaw_deg: f32,
        scale: f32,
        road_margin: f32,
    ) -> bool {
        let r = kind.half_footprint().length() * scale;
        if !self.free(p, r, road_margin) {
            return false;
        }
        let z = self.ground_min(p, r);
        self.push_authored_exact(kind, p, z, yaw_deg, scale, None, false, Some(r));
        true
    }

    /// Place `m` at `p` (yaw degrees, uniform scale) when it fits; returns whether it was placed.
    fn place(
        &mut self,
        m: StockModel,
        p: Vec2,
        yaw_deg: f32,
        scale: f32,
        road_margin: f32,
    ) -> bool {
        let (c, r) = Self::footprint(&m, p, yaw_deg, scale);
        if !self.free(c, r, road_margin) {
            return false;
        }
        let z = self.ground_min(c, r);
        self.out.push(EgwInstance {
            model_path: m.path.to_owned(),
            origin: [
                round1(p.x),
                round1(p.y),
                round1(z + m.ground_offset * scale),
            ],
            angles_deg: [0.0, round1(yaw_deg.rem_euclid(360.0)), 0.0],
            scale,
            hlod_cluster: None,
            gameplay_occluder: false,
            portal_area: -1,
            lod_models: Vec::new(),
        });
        self.taken.push((c, r));
        true
    }

    /// Place `m` at the first candidate that fits.
    fn place_any(
        &mut self,
        m: StockModel,
        candidates: &[Vec2],
        yaw_deg: f32,
        scale: f32,
        road_margin: f32,
    ) -> bool {
        candidates
            .iter()
            .any(|&p| self.place(m, p, yaw_deg, scale, road_margin))
    }
}

/// Plot-local point `(lx, ly)` in world XY (`+X` along the plot's yaw, `+Y` its left).
fn local(plot: &Plot, lx: f32, ly: f32) -> Vec2 {
    let yaw = plot.yaw_deg.to_radians();
    let u = Vec2::new(yaw.cos(), yaw.sin());
    plot.center + u * lx + u.perp() * ly
}

/// Lowest ground height sampled under a footprint of radius `r` around `c`.
fn terrain_ground_min(t: &Terrain, c: Vec2, r: f32) -> f32 {
    let mut z = t.height.sample(c.x, c.y);
    for k in 0..6 {
        let a = k as f32 * std::f32::consts::TAU / 6.0;
        let q = c + Vec2::new(a.cos(), a.sin()) * r * 0.7;
        z = z.min(t.height.sample(q.x, q.y));
    }
    z
}

/// Stock supply stand of a cabinet kind.
const fn cabinet_stand_model(kind: CabinetKind) -> StockModel {
    match kind {
        CabinetKind::Health => stock_models::STAND_HEALTH,
        CabinetKind::Supply => stock_models::STAND_AMMO,
    }
}

/// World origin and yaw (degrees) of a cabinet's baked stock supply stand, rounded exactly like
/// the placed instance. The `misc_cabinet_*` entity carries the same pose (`static_stand "1"`) so
/// the packs the native host networks land on the stand's tags.
pub(super) fn cabinet_stand_pose(t: &Terrain, c: &Cabinet) -> (Vec3, f32) {
    let m = cabinet_stand_model(c.kind);
    let z = terrain_ground_min(t, c.pos, 20.0) + m.ground_offset;
    // The stands' shelves face local +X; turn them to face the players.
    let yaw = round1((c.yaw_deg + 180.0).rem_euclid(360.0));
    (Vec3::new(round1(c.pos.x), round1(c.pos.y), round1(z)), yaw)
}

/// Every dressing instance (authored `.glb` site dressing + stock `pak0.pk3` models), deterministic.
pub(super) fn stock_dressing(
    t: &Terrain,
    keep_out: &[(Vec2, f32)],
    gameplay: &GameplayPlan,
) -> Vec<EgwInstance> {
    let mut d = Dresser {
        t,
        keep_out,
        out: Vec::new(),
        taken: Vec::new(),
    };
    let mut rng = SplitMix64::new(0x0d7e_55ed);

    // Gameplay set pieces first: supply stands at every cabinet, sandbag cover in front of spawn
    // groups, at HQ spawn lines and around strongpoints.
    dress_gameplay(&mut d, gameplay);

    rail_depot::dress_rail_depot(&mut d);
    sites::dress_authored_sites(&mut d, &mut rng);
    stock::dress_stock_props(&mut d, &mut rng);
    stock::dress_river_end_barriers(&mut d);
    d.out
}

/// Stock model instance at an exact spot (no free-space test), lifted by its ground offset.
fn push_stock_exact(d: &mut Dresser<'_>, m: StockModel, p: Vec2, z: f32, yaw_deg: f32) {
    d.out.push(EgwInstance {
        model_path: m.path.to_owned(),
        origin: [round1(p.x), round1(p.y), round1(z + m.ground_offset)],
        angles_deg: [0.0, round1(yaw_deg.rem_euclid(360.0)), 0.0],
        scale: 1.0,
        hlod_cluster: None,
        gameplay_occluder: false,
        portal_area: -1,
        lod_models: Vec::new(),
    });
}

/// Visual models of the gameplay plan: stock `stand_health` / `stand_ammo` supply stands at
/// every cabinet and stock sandbag piles (one or two courses) for planned cover.
fn dress_gameplay(d: &mut Dresser<'_>, plan: &GameplayPlan) {
    for c in &plan.cabinets {
        let (origin, yaw) = cabinet_stand_pose(d.t, c);
        d.out.push(EgwInstance {
            model_path: cabinet_stand_model(c.kind).path.to_owned(),
            origin: origin.to_array(),
            angles_deg: [0.0, yaw, 0.0],
            scale: 1.0,
            hlod_cluster: None,
            gameplay_occluder: false,
            portal_area: -1,
            lod_models: Vec::new(),
        });
        d.taken.push((c.pos, 40.0));
    }
    for s in &plan.sandbags {
        let z = d.ground_min(s.pos, 48.0);
        push_stock_exact(d, stock_models::SANDBAGS, s.pos, z, s.yaw_deg);
        if s.stacked {
            // Second course offset half a bag so the joints interlock.
            let along = Vec2::from_angle(s.yaw_deg.to_radians());
            push_stock_exact(
                d,
                stock_models::SANDBAGS,
                s.pos + along * 6.0,
                z + 28.0,
                s.yaw_deg + 180.0,
            );
        }
        d.taken.push((s.pos, 64.0));
    }
}
