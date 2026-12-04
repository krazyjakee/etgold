//! Stock W:ET set dressing for Iron Valley (#138): supply stands and dragon's teeth at the HQs,
//! barbed wire and a PaK 75 at the bunkers, a radar dish on Radar Hill, rubble and bricks around
//! village buildings, barrels, cable spools and wrecked Opel Blitz trucks in the farm and depot
//! yards — all stock `.md3` / `.mdc` models referenced from `pak0.pk3` (see [`super::stock`]).
//! Solid ones get compiled hull collision from [`super::stock::collision_sources`].

use etgold_bsp::EgwInstance;
use glam::Vec2;

use super::props::PropKind;
use super::stock::{self, StockModel};
use super::terrain::{HQ_X, Plot, Terrain, channel_depth, site};
use crate::noise::{SplitMix64, hash_u32};

struct Dresser<'a> {
    t: &'a Terrain,
    keep_out: &'a [(Vec2, f32)],
    out: Vec<EgwInstance>,
    /// Footprints `(centre, radius)` already dressed, so props never overlap.
    taken: Vec<(Vec2, f32)>,
}

fn round1(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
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
        if t.road_clear.sample(p.x, p.y) < road_margin + r || channel_depth(p.x, p.y) > 1.0 {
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
        // Lowest ground under the footprint so nothing floats on slopes.
        let mut z = self.t.height.sample(c.x, c.y);
        for k in 0..6 {
            let a = k as f32 * std::f32::consts::TAU / 6.0;
            let q = c + Vec2::new(a.cos(), a.sin()) * r * 0.7;
            z = z.min(self.t.height.sample(q.x, q.y));
        }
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

/// Every stock dressing instance, deterministic.
pub(super) fn stock_dressing(t: &Terrain, keep_out: &[(Vec2, f32)]) -> Vec<EgwInstance> {
    let mut d = Dresser {
        t,
        keep_out,
        out: Vec::new(),
        taken: Vec::new(),
    };
    let mut rng = SplitMix64::new(0x0d7e_55ed);

    // Sandbag walls: two stock sandbag piles per plot, end to end.
    for plot in t.plots.iter().filter(|p| p.kind == PropKind::Sandbags) {
        for lx in [-58.0f32, 58.0] {
            let p = local(plot, lx, 0.0);
            let z = t.height.sample(p.x, p.y) + stock::SANDBAGS.ground_offset;
            d.out.push(EgwInstance {
                model_path: stock::SANDBAGS.path.to_owned(),
                origin: [round1(p.x), round1(p.y), round1(z)],
                angles_deg: [0.0, round1(plot.yaw_deg), 0.0],
                scale: 1.0,
                hlod_cluster: Some(plot.cluster),
                gameplay_occluder: false,
                portal_area: -1,
                lod_models: Vec::new(),
            });
        }
        d.taken.push((plot.center, 140.0));
    }

    // HQs: supply stands beside the spawn field, dragon's teeth across the approaches.
    for sign in [-1.0f32, 1.0] {
        let cx = sign * HQ_X;
        let face = -sign;
        let facing = if face > 0.0 { 0.0 } else { 180.0 };
        for (i, side) in [-1.0f32, 1.0].into_iter().enumerate() {
            for k in 0..3 {
                let m = if (k + i).is_multiple_of(2) {
                    stock::STAND_AMMO
                } else {
                    stock::STAND_HEALTH
                };
                let p = Vec2::new(cx + face * (-1_060.0 + k as f32 * 140.0), side * 540.0);
                d.place(m, p, facing + 90.0 * side, 1.0, 40.0);
            }
        }
        let mut slot = 0;
        let mut y = -2_700.0f32;
        while y <= 2_700.0 {
            slot += 1;
            // Gaps every fifth slot keep the line passable on foot.
            if slot % 5 != 0 {
                let p = Vec2::new(cx + face * 1_150.0 + rng.range(-20.0, 20.0), y);
                let yaw = facing + rng.range(-12.0, 12.0);
                d.place(stock::DRAGON_TEETH, p, yaw, 1.0, 320.0);
            }
            y += 150.0;
        }
    }

    // Bunkers: barbed wire screens in front, a PaK 75 beside the first ones.
    let mut guns = 0;
    for plot in t.plots.iter().filter(|p| p.kind == PropKind::Bunker) {
        let front = -plot.kind.half_footprint().y - 180.0;
        for lx in [-270.0f32, 10.0] {
            let p = local(plot, lx, front);
            d.place(stock::BARBWIRE, p, plot.yaw_deg, 1.0, 40.0);
        }
        if guns < 4 {
            let hx = plot.kind.half_footprint().x;
            let spots = [
                local(plot, hx + 320.0, -160.0),
                local(plot, -hx - 320.0, -160.0),
                local(plot, hx + 420.0, 120.0),
                local(plot, -hx - 420.0, 120.0),
            ];
            if d.place_any(stock::PAK75, &spots, plot.yaw_deg - 90.0, 1.0, 60.0) {
                guns += 1;
            }
        }
    }

    // Radar Hill: the portable radar beside the summit square.
    let radar = site("radar_hill").center;
    let spots: Vec<Vec2> = (0..16)
        .map(|k| {
            let a = k as f32 * std::f32::consts::TAU / 16.0;
            radar + Vec2::new(a.cos(), a.sin()) * (720.0 + 160.0 * (k % 3) as f32)
        })
        .collect();
    if d.place_any(stock::RADAR_DISH, &spots, 35.0, 1.0, 60.0)
        && let Some(base) = d.out.last().cloned()
    {
        d.out.push(EgwInstance {
            model_path: stock::RADAR_TOP.path.to_owned(),
            ..base
        });
    }

    // Village and farm buildings: rubble and bricks against the walls; barrels at barns and
    // warehouses; cable spools and lorry wrecks in the depot.
    for (i, plot) in t.plots.iter().enumerate() {
        let half = plot.kind.half_footprint();
        let h = hash_u32(i as u32 ^ 0x5eed_d7e5);
        match plot.kind {
            PropKind::House | PropKind::Cottage | PropKind::Farmhouse | PropKind::Church => {
                for k in 0..3u32 {
                    let hk = hash_u32(h ^ k.wrapping_mul(0x9e37_79b9));
                    let along = ((hk % 1000) as f32 / 1000.0 - 0.5) * 1.6 * half.x;
                    let side = if hk & 1 == 0 { -1.0 } else { 1.0 };
                    let p = local(plot, along, side * (half.y + 90.0));
                    let m = match hk % 3 {
                        0 => stock::RUBBLE_LARGE,
                        1 => stock::BRICKS,
                        _ => stock::RUBBLE_MEDIUM,
                    };
                    let scale = 2.0 + (hk >> 12) as f32 % 10.0 / 10.0;
                    d.place(m, p, (hk >> 4) as f32 % 360.0, scale, 24.0);
                }
            }
            PropKind::Barn | PropKind::Warehouse => {
                let corner = local(plot, half.x + 48.0, -half.y + 70.0);
                let along = Vec2::from_angle(plot.yaw_deg.to_radians()).perp();
                for k in 0..4 {
                    let p = corner + along * (k as f32 * 32.0) + Vec2::splat(rng.range(-4.0, 4.0));
                    d.place(stock::BARREL, p, rng.range(0.0, 360.0), 1.0, 24.0);
                }
                if plot.kind == PropKind::Warehouse {
                    for k in 0..2 {
                        let p = local(plot, -half.x - 90.0, -80.0 + k as f32 * 140.0);
                        d.place(stock::SPOOL, p, plot.yaw_deg, 1.0, 40.0);
                    }
                    let spots = [
                        local(plot, -140.0, -half.y - 260.0),
                        local(plot, -140.0, half.y + 260.0),
                        local(plot, half.x + 300.0, 200.0),
                    ];
                    d.place_any(stock::TRUCK_WRECK, &spots, plot.yaw_deg + 8.0, 1.0, 80.0);
                }
            }
            _ => {}
        }
    }

    // A burnt-out lorry on the verge of each farm track.
    for id in ["kesselfeld", "hollow_farm", "millford_w", "eastvale"] {
        let c = site(id).center;
        let spots: Vec<Vec2> = (0..12)
            .map(|k| {
                let a = k as f32 * std::f32::consts::TAU / 12.0 + 0.3;
                c + Vec2::new(a.cos(), a.sin()) * 900.0
            })
            .collect();
        d.place_any(stock::TRUCK_WRECK, &spots, 25.0, 1.0, 100.0);
    }
    d.out
}
