use glam::Vec2;

use super::super::{IRON_VALLEY_MAX_Z, IRON_VALLEY_MIN_Z};
use super::grid::{
    Crossing, FLOODPLAIN_Z, GRID_N, Grid, HQ_PLATEAU_Z, Obb, Pad, apply_pad, build_crossings,
    grid_coord, mean_height_in, natural_height, rim_wall_mask, river_shape, watermill_site,
};
use super::roads::{Bridge, Road, rasterize_roads, synthesize_roads_and_bridges};
use super::settlements::{
    Crater, Field, Plot, STRONGPOINT_HALF, SiteKind, Strongpoint, apply_micro_terrain,
    place_all_plots, place_fields, place_strongpoints, sites,
};

/// Fully synthesised Iron Valley terrain and layout.
pub(in crate::showcase) struct Terrain {
    /// Minor fortified positions splitting the long hops (see `STRONGPOINT_SPECS`).
    pub(in crate::showcase) strongpoints: Vec<Strongpoint>,
    /// Every non-bridge river crossing / bank exit.
    pub(in crate::showcase) crossings: Vec<Crossing>,
    pub(in crate::showcase) height: Grid,
    /// Road surface influence (`1` on the carriageway, fading over the shoulder).
    pub(in crate::showcase) road: Grid,
    /// Gravel carriageway weight.
    pub(in crate::showcase) road_core: Grid,
    /// Clearance from the nearest road edge (distance to centre line minus half width).
    pub(in crate::showcase) road_clear: Grid,
    /// Flattened pad weight (HQ, squares, plots).
    pub(in crate::showcase) pad: Grid,
    pub(in crate::showcase) roads: Vec<Road>,
    pub(in crate::showcase) bridges: Vec<Bridge>,
    pub(in crate::showcase) plots: Vec<Plot>,
    pub(in crate::showcase) obstacles: Vec<Obb>,
    pub(in crate::showcase) fields: Vec<Field>,
    pub(in crate::showcase) craters: Vec<Crater>,
    /// Capture-site compounds (walls, cover pieces, slots; see `showcase/compounds.rs`).
    pub(in crate::showcase) compounds: Vec<super::super::compounds::Compound>,
}

/// Build the complete terrain, roads, bridges, and building plots.
pub(in crate::showcase) fn build_terrain() -> Terrain {
    let n2 = GRID_N * GRID_N;
    let mut height = Grid {
        data: (0..n2)
            .map(|i| natural_height(grid_coord(i % GRID_N), grid_coord(i / GRID_N)))
            .collect(),
    };
    let mut pad_w = Grid {
        data: vec![0.0; n2],
    };

    // Flatten major HQ plateaus and site pads before road profiling.
    let big_pads: Vec<Pad> = sites()
        .iter()
        .map(|s| {
            let target = match s.kind {
                SiteKind::AxisHq | SiteKind::AlliesHq => HQ_PLATEAU_Z,
                // Radar Hill's summit plateau is already flat; keep its natural crest height.
                SiteKind::Hill => height.sample(s.center.x, s.center.y),
                _ => mean_height_in(&height, s.center, s.half, 0.0).max(FLOODPLAIN_Z + 4.0),
            };
            Pad {
                center: s.center,
                half: s.half,
                yaw: 0.0,
                corner: s.half.min_element() * 0.35,
                falloff: s.falloff,
                target,
            }
        })
        .collect();
    for pad in &big_pads {
        apply_pad(&mut height, &mut pad_w, pad, None);
    }

    let (roads, bridges, shoulders) = synthesize_roads_and_bridges(&height);
    let (road_w, road_core, road_clear) = rasterize_roads(&roads, &shoulders, &mut height);

    // Re-assert HQ / objective pads over road ends (roads were graded from them).
    for pad in &big_pads {
        apply_pad(&mut height, &mut pad_w, pad, Some(&road_core));
    }

    // Restore the mountain wall's cliff band where pad falloffs (HQ plateaus) softened it.
    for (i, h) in height.data.iter_mut().enumerate() {
        let (x, y) = (grid_coord(i % GRID_N), grid_coord(i / GRID_N));
        let m = rim_wall_mask(x, y);
        if m > 0.0 {
            *h += (natural_height(x, y).max(*h) - *h) * m;
        }
    }

    // Minor strongpoints on the longest hops, each on its own flat pad.
    let strongpoints = place_strongpoints(&height, &road_clear);
    for sp in &strongpoints {
        let target = mean_height_in(&height, sp.center, STRONGPOINT_HALF, sp.yaw);
        tracing::debug!(
            id = sp.id,
            name = sp.name,
            region = sp.region_id,
            x = sp.center.x,
            y = sp.center.y,
            z = target,
            "iron_valley strongpoint pad"
        );
        let pad = Pad {
            center: sp.center,
            half: STRONGPOINT_HALF,
            yaw: sp.yaw,
            corner: 80.0,
            falloff: 380.0,
            target,
        };
        apply_pad(&mut height, &mut pad_w, &pad, Some(&road_core));
    }

    // Flat pad for the Millford watermill body behind its quay.
    {
        let (c, yaw) = watermill_site();
        let half = Vec2::new(300.0, 300.0);
        let body = c - Vec2::new(yaw.cos(), yaw.sin()) * 60.0;
        let target = mean_height_in(&height, body, half, yaw).max(FLOODPLAIN_Z + 8.0);
        let pad = Pad {
            center: body,
            half,
            yaw,
            corner: 60.0,
            falloff: 320.0,
            target,
        };
        apply_pad(&mut height, &mut pad_w, &pad, Some(&road_core));
    }

    // River channel carved down to the bed (raised under fords, shelved under bridges and at
    // footbridge landings; left open under bridges for the water volume).
    for (i, h) in height.data.iter_mut().enumerate() {
        let (t, target) = river_shape(grid_coord(i % GRID_N), grid_coord(i / GRID_N));
        if t > 0.0 {
            *h += (target - *h) * t;
        }
    }

    let mut terrain = Terrain {
        strongpoints,
        crossings: build_crossings(),
        height,
        road: road_w,
        road_core,
        road_clear,
        pad: pad_w,
        roads,
        bridges,
        plots: Vec::new(),
        obstacles: Vec::new(),
        fields: Vec::new(),
        craters: Vec::new(),
        compounds: Vec::new(),
    };

    // Place roadside plots and flatten in two passes so neighboring plots never tilt each other.
    place_all_plots(&mut terrain);
    let plots = terrain.plots.clone();
    for plot in &plots {
        let half = plot.kind.half_footprint() + Vec2::splat(48.0);
        let yaw = plot.yaw_deg.to_radians();
        let target = mean_height_in(&terrain.height, plot.center, half, yaw);
        let pad = Pad {
            center: plot.center,
            half,
            yaw,
            corner: 24.0,
            falloff: 320.0,
            target,
        };
        apply_pad(
            &mut terrain.height,
            &mut terrain.pad,
            &pad,
            Some(&terrain.road_core),
        );
    }
    for plot in &plots {
        let half = plot.kind.half_footprint() + Vec2::splat(24.0);
        let yaw = plot.yaw_deg.to_radians();
        let target = mean_height_in(
            &terrain.height,
            plot.center,
            plot.kind.half_footprint(),
            yaw,
        );
        let pad = Pad {
            center: plot.center,
            half,
            yaw,
            corner: 16.0,
            falloff: 64.0,
            target,
        };
        apply_pad(
            &mut terrain.height,
            &mut terrain.pad,
            &pad,
            Some(&terrain.road_core),
        );
    }
    terrain.fields = place_fields(&terrain);
    apply_micro_terrain(&mut terrain);

    // Quantize to 16-bit EHF1 levels so every query matches the compiled collision heightfield.
    let span = IRON_VALLEY_MAX_Z - IRON_VALLEY_MIN_Z;
    for h in &mut terrain.height.data {
        let z = h.clamp(IRON_VALLEY_MIN_Z + 8.0, IRON_VALLEY_MAX_Z - 8.0);
        let q = ((z - IRON_VALLEY_MIN_Z) / span * f32::from(u16::MAX)).round();
        *h = IRON_VALLEY_MIN_Z + q / f32::from(u16::MAX) * span;
    }

    // Ground every building plot against the quantized heightfield via a 5x5 sample grid.
    for plot in &mut terrain.plots {
        let obb = plot.obb();
        let v = obb.u.perp();
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for iy in -2..=2 {
            let fy = iy as f32 * 0.5;
            for ix in -2..=2 {
                let fx = ix as f32 * 0.5;
                let p = obb.c + obb.u * (obb.half.x * fx) + v * (obb.half.y * fy);
                let h = terrain.height.sample(p.x, p.y);
                lo = lo.min(h);
                hi = hi.max(h);
            }
        }
        plot.z = if plot.kind.is_building() {
            hi.min(lo + 12.0)
        } else {
            lo - 1.0
        };
    }
    terrain
}

impl Terrain {
    /// Smallest terrain normal `z` sampled along every road centre line (vehicle drivability;
    /// bridge spans excluded, their decks are flat brushes).
    pub(in crate::showcase) fn min_road_normal_z(&self) -> f32 {
        let mut worst = 1.0f32;
        for road in &self.roads {
            for p in &road.points {
                let on_bridge = self.bridges.iter().any(|b| {
                    let mid = (b.a + b.b) * 0.5;
                    (*p - mid).length() <= (b.b - b.a).length() * 0.5 + 64.0
                });
                if !on_bridge {
                    let nz = self.height.normal(p.x, p.y).z;
                    if nz < worst {
                        worst = nz;
                        tracing::debug!(road = road.name, x = p.x, y = p.y, nz, "steepest road");
                    }
                }
            }
        }
        worst
    }

    pub(in crate::showcase) fn road(&self, name: &str) -> &Road {
        self.roads
            .iter()
            .find(|r| r.name == name)
            .unwrap_or(&self.roads[0])
    }
}
