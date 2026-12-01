//! Map spot finding (water, ladders, movers, walls) and teleporting the session there.

use super::*;

impl LiveSession {
    /// Convert a world yaw into a `usercmd` yaw using the spawn `delta_angles`.
    fn cmd_yaw_for(&self, world_yaw: f32) -> f32 {
        let delta = self
            .latest
            .as_ref()
            .map_or(0.0, |s| short2angle(s.player_state.delta_angles[1] as i16));
        world_yaw - delta
    }

    pub(super) fn face_nearest_wall(&mut self) -> bool {
        let Some(origin) = self.latest.as_ref().map(|s| s.player_state.origin) else {
            return false;
        };
        let mut best: Option<(f32, f32)> = None;
        for i in 0..16 {
            let yaw = i as f32 * 22.5;
            let dir = Vec3::new(yaw.to_radians().cos(), yaw.to_radians().sin(), 0.0);
            let tr = self.engine.clipmap.box_trace(
                origin,
                origin + dir * 512.0,
                STAND_MINS,
                STAND_MAXS,
                0,
                MASK_PLAYERSOLID,
            );
            if tr.fraction < 1.0 && best.is_none_or(|(f, _)| tr.fraction < f) {
                best = Some((tr.fraction, yaw));
            }
        }
        let yaw = best.map_or(0.0, |(_, y)| y);
        self.input.yaw = self.cmd_yaw_for(yaw);
        self.run_for(200);
        true
    }

    /// [`Setup::Mover`]: bring a mover into the PVS, then `setviewpos` onto its current top.
    pub(super) fn board_mover(&mut self) -> bool {
        let Some((model, near)) = find_mover(self.bsp.as_ref(), &self.engine.clipmap) else {
            return false;
        };
        let top = |s: &Self| {
            let (bsp, snap) = (s.bsp.as_ref()?, s.latest.as_ref()?);
            mover_top(
                bsp,
                snap,
                model,
                &s.engine.clipmap,
                &s.runtime.prediction.splines,
            )
        };
        if top(self).is_none() {
            // Not in the PVS yet: get close to its spawn pose (landing anywhere is fine).
            self.command(&format!(
                "setviewpos {:.1} {:.1} {:.1} 0",
                near.x, near.y, near.z
            ));
            self.settle(1500);
            self.input = Input::default();
            self.run_for(1000);
        }
        let Some(pos) = top(self) else {
            eprintln!(
                "[{}] mover *{model} never entered the snapshot near {near:?}",
                self.opts.name
            );
            return false;
        };
        eprintln!(
            "[{}] boarding mover *{model} on {} at {pos:?}",
            self.opts.name, self.map
        );
        if !self.teleport_to(Some((pos, 0.0))) {
            return false;
        }
        let ground = self
            .latest
            .as_ref()
            .map_or(ENTITYNUM_NONE, |s| s.player_state.ground_entity_num);
        eprintln!(
            "[{}] standing on entity {ground} after boarding mover *{model}",
            self.opts.name
        );
        true
    }

    pub(super) fn teleport_to(&mut self, spot: Option<(Vec3, f32)>) -> bool {
        let Some((pos, yaw)) = spot else {
            return false;
        };
        if !self.prints.is_empty() {
            self.prints.clear();
        }
        self.command(&format!(
            "setviewpos {:.1} {:.1} {:.1} {:.1}",
            pos.x, pos.y, pos.z, yaw
        ));
        self.settle(1500);
        self.input = Input::default();
        self.run_for(1000);
        if self
            .prints
            .iter()
            .any(|p| p.contains("setviewpos") || p.contains("Cheats"))
        {
            eprintln!("[{}] setviewpos refused: {:?}", self.opts.name, self.prints);
            return false;
        }
        let arrived = self
            .latest
            .as_ref()
            .is_some_and(|s| s.player_state.origin.distance(pos) < 96.0);
        if !arrived {
            eprintln!(
                "[{}] setviewpos to {pos:?} did not move the player",
                self.opts.name
            );
        }
        arrived
    }
}

/// Alive, on a team, normal movement (not limbo / following / spectating).
pub fn is_spawned(ps: &PlayerState) -> bool {
    let flags = PmFlags::from_bits_truncate(ps.pm_flags as u32);
    ps.pm_type == 0
        && ps.stats[STAT_HEALTH] > 0
        && !flags.intersects(PmFlags::LIMBO | PmFlags::FOLLOW)
        && matches!(ps.persistant[PERS_TEAM], 1 | 2)
}

/// Axis-aligned bounds of a brush from its axial sides.
fn brush_bounds(bsp: &BspMap, brush: &etgold_bsp::BspBrush) -> Option<(Vec3, Vec3)> {
    let mut mins = Vec3::splat(f32::MIN);
    let mut maxs = Vec3::splat(f32::MAX);
    for side in 0..brush.num_sides {
        let s = bsp
            .brush_sides
            .get(usize::try_from(brush.first_side + side).ok()?)?;
        let p = bsp.planes.get(usize::try_from(s.plane_num).ok()?)?;
        for axis in 0..3 {
            if (p.normal[axis] - 1.0).abs() < 1e-4 {
                maxs[axis] = maxs[axis].min(p.dist);
            } else if (p.normal[axis] + 1.0).abs() < 1e-4 {
                mins[axis] = mins[axis].max(-p.dist);
            }
        }
    }
    (mins.cmplt(maxs).all() && mins.x > f32::MIN && maxs.x < f32::MAX).then_some((mins, maxs))
}

fn world_brushes(bsp: &BspMap) -> impl Iterator<Item = &etgold_bsp::BspBrush> {
    let (first, count) = bsp.models.first().map_or((0, 0), |m| {
        (m.first_brush.max(0) as usize, m.num_brushes.max(0) as usize)
    });
    bsp.brushes.iter().skip(first).take(count)
}

fn free_at(clipmap: &ClipMap, pos: Vec3) -> bool {
    let tr = clipmap.box_trace(pos, pos, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID);
    !tr.start_solid && !tr.all_solid
}

/// A free player position inside a water brush of the world model: `(origin, yaw)`.
pub fn find_water_spot(bsp: Option<&BspMap>, clipmap: &ClipMap) -> Option<(Vec3, f32)> {
    let bsp = bsp?;
    let mut candidates: Vec<(f32, Vec3)> = world_brushes(bsp)
        .filter(|b| {
            usize::try_from(b.shader_num)
                .ok()
                .and_then(|i| bsp.shaders.get(i))
                .is_some_and(|s| (s.content_flags as u32) & CONTENTS_WATER != 0)
        })
        .filter_map(|b| brush_bounds(bsp, b))
        .filter(|(mn, mx)| {
            let size = *mx - *mn;
            size.x >= 64.0 && size.y >= 64.0 && size.z >= 48.0
        })
        .map(|(mn, mx)| {
            let size = mx - mn;
            let center = (mn + mx) * 0.5;
            // Feet ~70 units under the surface (fully submerged) or at mid-depth if shallow.
            let z = (mx.z - 70.0).max(mn.z + 26.0);
            (size.x * size.y, Vec3::new(center.x, center.y, z))
        })
        .collect();
    candidates.sort_by(|a, b| b.0.total_cmp(&a.0));
    candidates
        .into_iter()
        .map(|(_, p)| p)
        .find(|p| free_at(clipmap, *p))
        .map(|p| (p, 0.0))
}

/// A free position facing a vertical `SURF_LADDER` brush side: `(origin, yaw)`.
pub fn find_ladder_spot(bsp: Option<&BspMap>, clipmap: &ClipMap) -> Option<(Vec3, f32)> {
    let bsp = bsp?;
    for brush in world_brushes(bsp) {
        let Some((mn, mx)) = brush_bounds(bsp, brush) else {
            continue;
        };
        if mx.z - mn.z < 96.0 {
            continue;
        }
        for side in 0..brush.num_sides {
            let Some(s) = usize::try_from(brush.first_side + side)
                .ok()
                .and_then(|i| bsp.brush_sides.get(i))
            else {
                continue;
            };
            let ladder = usize::try_from(s.shader_num)
                .ok()
                .and_then(|i| bsp.shaders.get(i))
                .is_some_and(|sh| (sh.surface_flags as u32) & SURF_LADDER != 0);
            let Some(plane) = usize::try_from(s.plane_num)
                .ok()
                .and_then(|i| bsp.planes.get(i))
            else {
                continue;
            };
            if !ladder || plane.normal.z.abs() > 0.1 {
                continue;
            }
            let n = Vec3::new(plane.normal.x, plane.normal.y, 0.0).normalize_or_zero();
            let center = (mn + mx) * 0.5;
            let half = (mx - mn) * 0.5;
            let reach = n.x.abs() * half.x + n.y.abs() * half.y;
            let pos = Vec3::new(center.x, center.y, mn.z + 26.0) + n * (reach + 20.0);
            if free_at(clipmap, pos) {
                let yaw = (-n.y).atan2(-n.x).to_degrees();
                return Some((pos, yaw));
            }
        }
    }
    None
}

/// A brush mover to ride: the goldrush tank when present, else the largest standable
/// `script_mover` / `func_door` / `func_plat` / lift brush model. `(inline model, a free spot
/// above its spawn pose)`; the spawn pose only brings the mover into the PVS, scripts usually
/// move it at map start (the tank sits on its spline).
pub fn find_mover(bsp: Option<&BspMap>, clipmap: &ClipMap) -> Option<(i32, Vec3)> {
    let bsp = bsp?;
    let mut candidates: Vec<(i32, f32, i32, Vec3)> = Vec::new();
    for e in &bsp.entities {
        let class = e.classname().unwrap_or_default();
        if !matches!(
            class,
            "script_mover" | "func_door" | "func_plat" | "func_elevator" | "func_train"
        ) {
            continue;
        }
        let Some(model) = e
            .get("model")
            .and_then(|m| m.strip_prefix('*'))
            .and_then(|n| n.parse::<i32>().ok())
        else {
            continue;
        };
        let Some(bmodel) = usize::try_from(model).ok().and_then(|m| bsp.models.get(m)) else {
            continue;
        };
        // Inline model bounds are relative to the origin brush (`0 0 0` without one).
        let origin = e.origin().unwrap_or(Vec3::ZERO);
        let (mins, maxs) = (bmodel.mins + origin, bmodel.maxs + origin);
        let size = maxs - mins;
        if size.x < 48.0 || size.y < 48.0 {
            continue;
        }
        let name = e.get("scriptname").unwrap_or_default();
        let priority = i32::from(name.eq_ignore_ascii_case("tank"));
        let center = (mins + maxs) * 0.5;
        let spot = (0..8)
            .map(|k| Vec3::new(center.x, center.y, maxs.z + 40.0 + 64.0 * k as f32))
            .find(|p| free_at(clipmap, *p));
        if env_flag("ETGOLD_LIVE_MOVER_DEBUG") {
            eprintln!(
                "[live] mover candidate {class} scriptname={name:?} *{model} {mins:?}..{maxs:?} \
                 spot={spot:?}"
            );
        }
        if let Some(spot) = spot {
            candidates.push((priority, size.x * size.y, model, spot));
        }
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.total_cmp(&a.1)));
    candidates.first().map(|&(_, _, model, spot)| (model, spot))
}

/// A free `setviewpos` target just above inline model `model` at its current snapshot pose.
fn mover_top(
    bsp: &BspMap,
    snap: &Snapshot,
    model: i32,
    clipmap: &ClipMap,
    splines: &etgold_cgame::SplinePaths,
) -> Option<Vec3> {
    let ent = snap
        .entities
        .iter()
        .find(|s| s.modelindex == model && s.solid == SOLID_BMODEL)?;
    let bmodel = bsp.models.get(usize::try_from(model).ok()?)?;
    let origin = etgold_cgame::interp::entity_origin_at(ent, snap.server_time, splines);
    let (mins, maxs) = (bmodel.mins + origin, bmodel.maxs + origin);
    let center = (mins + maxs) * 0.5;
    (0..4)
        .map(|k| Vec3::new(center.x, center.y, maxs.z + 30.0 + 16.0 * k as f32))
        .find(|p| free_at(clipmap, *p))
}
