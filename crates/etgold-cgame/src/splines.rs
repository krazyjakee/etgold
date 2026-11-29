//! W:ET / ET:Legacy spline paths (`splinePath_t`, `bg_misc.c`) for `TR_SPLINE` and
//! `TR_LINEAR_PATH` scripted movers (`followspline` tanks, trucks, trains).
//!
//! Like `CG_ParseEntitiesFromString` the paths come from the BSP entity lump
//! (`path_corner_2` / `info_train_spline_control` control points and `info_train_spline_main`
//! spline nodes, `BG_AddPathCorner` / `BG_AddSplinePath`), are linked by `BG_BuildSplinePaths`
//! and are addressed by `entityState_t.effect2Time` (`BG_GetSplineData`: 1-based index, negative
//! for backwards travel). `CS_SPLINES` is never written by the server, so it is not needed.

use etgold_net::{EntityState, MAX_GENTITIES, Trajectory, TrajectoryType};
use etgold_physics::bg_move::vectoangles;
use glam::Vec3;

use crate::interp::EF_PATH_LINK;
use crate::objectives::c_atof;

/// `MAX_SPLINE_PATHS`.
pub const MAX_SPLINE_PATHS: usize = 512;
/// `MAX_PATH_CORNERS`.
pub const MAX_PATH_CORNERS: usize = 512;
/// `MAX_SPLINE_CONTROLS`.
pub const MAX_SPLINE_CONTROLS: usize = 4;
/// `MAX_SPLINE_SEGMENTS`.
pub const MAX_SPLINE_SEGMENTS: usize = 16;

/// Upper bound on spline hops while walking a path, so circular tracks or broken maps can never
/// hang the client (the reference loops forever on them).
const MAX_SPLINE_HOPS: usize = 4 * MAX_SPLINE_PATHS;

/// One straight piece of a spline (`splineSegment_t`), used by `TR_LINEAR_PATH`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SplineSegment {
    /// `start`.
    pub start: Vec3,
    /// `v_norm`: unit direction.
    pub v_norm: Vec3,
    /// `length`.
    pub length: f32,
}

/// One spline node (`splinePath_t`): a Bezier curve from `origin` through `controls` to the
/// next node's origin.
#[derive(Debug, Clone, PartialEq)]
pub struct SplinePath {
    /// `point.name` (`targetname`).
    pub name: String,
    /// `point.origin`.
    pub origin: Vec3,
    /// `strTarget`: name of the next spline node.
    pub target: String,
    /// Control point names (`control`, `control2`, ...).
    pub control_names: Vec<String>,
    /// Resolved control point origins (unresolved controls stay at the origin of the world,
    /// like the reference's zeroed `pathCorner_t`).
    pub controls: Vec<Vec3>,
    /// Index of the next node (`next`).
    pub next: Option<usize>,
    /// Index of the previous node (`prev`).
    pub prev: Option<usize>,
    /// `segments[MAX_SPLINE_SEGMENTS]`.
    pub segments: [SplineSegment; MAX_SPLINE_SEGMENTS],
    /// `length` (`BG_SplineLength`), `0` without a resolved target.
    pub length: f32,
    /// `isStart` (`start` key).
    pub is_start: bool,
    /// `isEnd` (`end` key).
    pub is_end: bool,
}

/// All spline nodes of the current map (`splinePaths[]`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SplinePaths {
    paths: Vec<SplinePath>,
}

impl SplinePaths {
    /// Reads the BSP entity lump (one key / value iterator per entity, lump order) like
    /// `CG_ParseEntitiesFromString` + `BG_BuildSplinePaths`.
    pub fn from_map_entities<'a, E, P>(entities: E) -> Self
    where
        E: IntoIterator<Item = P>,
        P: IntoIterator<Item = (&'a str, &'a str)>,
    {
        let mut corners: Vec<(String, Vec3)> = Vec::new();
        let mut paths: Vec<SplinePath> = Vec::new();
        for entity in entities {
            let pairs: Vec<(&str, &str)> = entity.into_iter().collect();
            // `CG_SpawnString`: case-insensitive key lookup.
            let get = |key: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(key))
                    .map(|&(_, v)| v)
            };
            let origin = get("origin").map_or(Vec3::ZERO, parse_vec3);
            let class = get("classname").unwrap_or("");
            if class.eq_ignore_ascii_case("path_corner_2")
                || class.eq_ignore_ascii_case("info_train_spline_control")
            {
                // `SP_path_corner_2`.
                let name = get("targetname").unwrap_or("");
                if !name.is_empty() && corners.len() < MAX_PATH_CORNERS {
                    corners.push((name.to_owned(), origin));
                }
            } else if class.eq_ignore_ascii_case("info_train_spline_main") {
                // `SP_info_train_spline_main`: keep every node so `effect2Time` indices match
                // the server's `splinePaths[]`.
                if paths.len() >= MAX_SPLINE_PATHS {
                    continue;
                }
                let mut control_names = Vec::new();
                for i in 1..=MAX_SPLINE_CONTROLS {
                    let key = if i == 1 {
                        "control".to_owned()
                    } else {
                        format!("control{i}")
                    };
                    match get(&key) {
                        Some(control) => control_names.push(control.to_owned()),
                        None => break,
                    }
                }
                let is_end = get("end").is_some();
                paths.push(SplinePath {
                    name: get("targetname").unwrap_or("").to_owned(),
                    origin,
                    target: get("target").unwrap_or("").to_owned(),
                    controls: vec![Vec3::ZERO; control_names.len()],
                    control_names,
                    next: None,
                    prev: None,
                    segments: [SplineSegment::default(); MAX_SPLINE_SEGMENTS],
                    length: 0.0,
                    is_start: !is_end && get("start").is_some(),
                    is_end,
                });
            }
        }
        let mut splines = Self { paths };
        splines.build(&corners);
        splines
    }

    /// `BG_BuildSplinePaths`: resolve control points and targets, then measure and segment.
    fn build(&mut self, corners: &[(String, Vec3)]) {
        for i in 0..self.paths.len() {
            if self.paths[i].target.is_empty() {
                continue;
            }
            for j in 0..self.paths[i].control_names.len() {
                // `BG_Find_PathCorner`: unknown controls are skipped (left zeroed).
                let name = &self.paths[i].control_names[j];
                let found = corners.iter().find(|(n, _)| n.eq_ignore_ascii_case(name));
                if let Some(&(_, origin)) = found {
                    self.paths[i].controls[j] = origin;
                }
            }
            let target = &self.paths[i].target;
            let Some(next) = self
                .paths
                .iter()
                .position(|p| p.name.eq_ignore_ascii_case(target))
            else {
                continue;
            };
            self.paths[i].next = Some(next);
            self.paths[i].length = self.spline_length(i);
            self.compute_segments(i);
        }
        for i in 0..self.paths.len() {
            if let Some(next) = self.paths[i].next {
                self.paths[next].prev = Some(i);
            }
        }
    }

    /// Number of spline nodes (`numSplinePaths`).
    #[must_use]
    pub fn len(&self) -> usize {
        self.paths.len()
    }

    /// Whether the map has no spline nodes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    /// Borrow node `index` (0-based).
    #[must_use]
    pub fn path(&self, index: usize) -> Option<&SplinePath> {
        self.paths.get(index)
    }

    /// `BG_GetSplineData`: `(0-based index, backwards)` for an `effect2Time` value.
    #[must_use]
    pub fn get(&self, number: i32) -> Option<(usize, bool)> {
        let backwards = number < 0;
        let index = usize::try_from(number.unsigned_abs())
            .ok()?
            .checked_sub(1)?;
        (index < self.paths.len()).then_some((index, backwards))
    }

    /// `BG_CalculateSpline_r`: de Casteljau reduction down to the two points bracketing the
    /// curve point at `tension`; `None` without a next node.
    #[must_use]
    pub fn calculate(&self, index: usize, tension: f32) -> Option<(Vec3, Vec3)> {
        let spline = self.paths.get(index)?;
        let next = self.paths.get(spline.next?)?;
        let mut points = [Vec3::ZERO; MAX_SPLINE_CONTROLS + 2];
        points[0] = spline.origin;
        let n = spline.controls.len().min(MAX_SPLINE_CONTROLS);
        points[1..=n].copy_from_slice(&spline.controls[..n]);
        points[n + 1] = next.origin;
        let mut count = n + 2;
        while count > 2 {
            for i in 0..count - 1 {
                let dist = points[i + 1] - points[i];
                points[i] += dist * tension;
            }
            count -= 1;
        }
        Some((points[0], points[1]))
    }

    /// Curve point at `t` (`VectorMA(vec[0], t, vec[1] - vec[0])`).
    fn point(&self, index: usize, t: f32) -> Option<Vec3> {
        self.calculate(index, t).map(|(a, b)| a + (b - a) * t)
    }

    /// `BG_SplineLength`: 100-step polyline length (float accumulation like the reference).
    fn spline_length(&self, index: usize) -> f32 {
        let granularity = 0.01_f32;
        let mut dist = 0.0_f32;
        let mut last = Vec3::ZERO;
        let mut i = 0.0_f32;
        while i <= 1.0 {
            let Some(result) = self.point(index, i) else {
                return 0.0;
            };
            if i != 0.0 {
                dist += (result - last).length();
            }
            last = result;
            i += granularity;
        }
        dist
    }

    /// `BG_ComputeSegments`.
    fn compute_segments(&mut self, index: usize) {
        let granularity = 1.0 / MAX_SPLINE_SEGMENTS as f32;
        for i in 0..MAX_SPLINE_SEGMENTS {
            let (Some(start), Some(end)) = (
                self.point(index, i as f32 * granularity),
                self.point(index, (i + 1) as f32 * granularity),
            ) else {
                return;
            };
            let dir = end - start;
            let length = dir.length();
            self.paths[index].segments[i] = SplineSegment {
                start,
                v_norm: dir.normalize_or_zero(),
                length,
            };
        }
    }

    /// `BG_TraverseSpline`: walk `delta` (in node lengths) onto the neighbouring nodes.
    fn traverse(&self, delta: &mut f32, index: &mut usize) -> bool {
        let mut hops = 0;
        while *delta > 1.0 {
            *delta -= 1.0;
            let dist = self.paths[*index].length * *delta;
            let Some(next) = self.paths[*index].next else {
                return false;
            };
            if self.paths[next].length == 0.0 || hops > MAX_SPLINE_HOPS {
                return false;
            }
            *index = next;
            *delta = dist / self.paths[*index].length;
            hops += 1;
        }
        while *delta < 0.0 {
            let dist = -(self.paths[*index].length * *delta);
            let Some(prev) = self.paths[*index].prev else {
                return false;
            };
            if self.paths[prev].length == 0.0 || hops > MAX_SPLINE_HOPS {
                return false;
            }
            *index = prev;
            *delta = 1.0 - dist / self.paths[*index].length;
            hops += 1;
        }
        true
    }

    /// `BG_LinearPathOrigin2`: walk the segments from `result` to the point `radius` units away
    /// (backwards for a negative radius), updating `index`, `delta` and `result`.
    fn linear_path_origin2(
        &self,
        radius: f32,
        index: &mut usize,
        delta: &mut f32,
        result: &mut Vec3,
    ) {
        let mut first = true;
        let scaled = *delta * MAX_SPLINE_SEGMENTS as f32;
        let mut i = scaled.floor() as i32;
        let frac = if i >= MAX_SPLINE_SEGMENTS as i32 {
            i = MAX_SPLINE_SEGMENTS as i32 - 1;
            1.0
        } else {
            scaled - i as f32
        };
        let i_max = MAX_SPLINE_SEGMENTS as i32;
        for _ in 0..MAX_SPLINE_HOPS {
            loop {
                let seg = self.paths[*index].segments[i.clamp(0, i_max - 1) as usize];
                if let Some((t0, t1)) = ray_sphere_intersection(radius, *result, &seg) {
                    let t0 = t0 / seg.length;
                    let t1 = t1 / seg.length;
                    let in_unit = (0.0..=1.0).contains(&t0);
                    let found = if first {
                        if radius < 0.0 {
                            if t0 < frac && in_unit {
                                Some(t0)
                            } else {
                                (t1 < frac).then_some(t1)
                            }
                        } else if t0 > frac && in_unit {
                            Some(t0)
                        } else {
                            (t1 > frac).then_some(t1)
                        }
                    } else {
                        let nearer = if radius < 0.0 { t0 < t1 } else { t0 > t1 };
                        Some(if nearer && in_unit { t0 } else { t1 })
                    };
                    if let Some(t) = found.filter(|t| (0.0..=1.0).contains(t)) {
                        *delta =
                            i as f32 / MAX_SPLINE_SEGMENTS as f32 + t / MAX_SPLINE_SEGMENTS as f32;
                        *result = seg.start + seg.v_norm * (t * seg.length);
                        return;
                    }
                }
                first = false;
                if radius < 0.0 {
                    i -= 1;
                    if i < 0 {
                        i = i_max - 1;
                        break;
                    }
                } else {
                    i += 1;
                    if i >= i_max {
                        i = 0;
                        break;
                    }
                }
            }
            let step = if radius < 0.0 {
                self.paths[*index].prev
            } else {
                self.paths[*index].next
            };
            match step {
                Some(s) => *index = s,
                None => return,
            }
        }
    }

    /// `BG_EvaluateTrajectory` for `TR_SPLINE` / `TR_LINEAR_PATH` (`splinePath` =
    /// `effect2Time`). Returns `None` for other trajectory types or when the map has no such
    /// (linked) spline, so callers can fall back.
    #[must_use]
    pub fn evaluate(
        &self,
        tr: &Trajectory,
        at_time_ms: i32,
        is_angle: bool,
        spline_path: i32,
    ) -> Option<Vec3> {
        self.evaluate_sub_ms(tr, at_time_ms, 0.0, is_angle, spline_path)
    }

    /// [`Self::evaluate`] at `at_time_ms + sub_ms` (`sub_ms` in `[0.0, 1.0)`), keeping integer
    /// millisecond subtraction before adding `sub_ms` so high-uptime servers keep full precision.
    #[must_use]
    pub fn evaluate_sub_ms(
        &self,
        tr: &Trajectory,
        at_time_ms: i32,
        sub_ms: f32,
        is_angle: bool,
        spline_path: i32,
    ) -> Option<Vec3> {
        if !matches!(
            tr.tr_type,
            TrajectoryType::Spline | TrajectoryType::LinearPath
        ) {
            return None;
        }
        let (mut index, backwards) = self.get(spline_path)?;
        self.paths[index].next?;

        let sub = if sub_ms.is_finite() { sub_ms } else { 0.0 };
        let mut delta = if tr.tr_duration != 0 {
            ((i64::from(at_time_ms) - i64::from(tr.tr_time)) as f32 + sub) / tr.tr_duration as f32
        } else {
            0.0
        };
        delta = delta.clamp(0.0, 1.0);
        if backwards {
            delta = 1.0 - delta;
        }

        if tr.tr_type == TrajectoryType::Spline {
            let (v0, v1) = self.calculate(index, delta)?;
            if !is_angle {
                return Some(v0 + (v1 - v0) * delta);
            }
            let dir = if tr.tr_base.x != 0.0 {
                let mut delta2 = delta + tr.tr_base.x / self.paths[index].length;
                let mut index2 = index;
                if self.traverse(&mut delta2, &mut index2) {
                    let here = v0 + (v1 - v0) * delta;
                    // The reference keeps the previous points when the second node has no next.
                    let (w0, w1) = self.calculate(index2, delta2).unwrap_or((v0, v1));
                    let there = w0 + (w1 - w0) * delta2;
                    if tr.tr_base.x < 0.0 {
                        here - there
                    } else {
                        there - here
                    }
                } else {
                    v1 - v0
                }
            } else {
                v1 - v0
            };
            let mut angles = vectoangles(dir);
            angles.z = spline_roll(tr, delta);
            return Some(angles);
        }

        // `TR_LINEAR_PATH`.
        let scaled = delta * MAX_SPLINE_SEGMENTS as f32;
        let mut pos = scaled.floor() as i32;
        let frac = if pos >= MAX_SPLINE_SEGMENTS as i32 {
            pos = MAX_SPLINE_SEGMENTS as i32 - 1;
            self.paths[index].segments[pos as usize].length
        } else {
            pos = pos.max(0);
            (scaled - pos as f32) * self.paths[index].segments[pos as usize].length
        };
        let seg = self.paths[index].segments[pos as usize];
        let at = seg.start + seg.v_norm * frac;
        if !is_angle {
            return Some(at);
        }
        if tr.tr_base.x == 0.0 {
            return Some(vectoangles(seg.v_norm));
        }
        let mut other = at;
        self.linear_path_origin2(tr.tr_base.x, &mut index, &mut delta, &mut other);
        let dir = if tr.tr_base.x < 0.0 {
            other - at
        } else {
            at - other
        };
        Some(vectoangles(dir))
    }
}

/// Where a moving car of a linked train ends (`cent->backspline`, `backdelta`, `origin2`), the
/// start point of the next car.
#[derive(Debug, Clone, Copy)]
struct LinkBack {
    index: usize,
    delta: f32,
    point: Vec3,
}

impl SplinePaths {
    /// `CG_AddLinkedEntity` at `at_time_ms` for an `EF_PATH_LINK` car: `(origin, angles)`.
    ///
    /// The car's parent is `torsoAnim` (resolved by `lookup`, the entities of the snapshot).
    /// The train head (the first ancestor without `EF_PATH_LINK`) moves along its
    /// `TR_LINEAR_PATH` spline (`effect2Time`); its car starts `apos.trBase[0]` units from the
    /// head's spline point, every car spans `angles2[0]` units (negative = backwards) and faces
    /// along that span, and the next car starts where the previous one ends. Cars of a stopped
    /// train (head not on `TR_LINEAR_PATH`) sit at their own `pos.trBase` / `apos.trBase`.
    ///
    /// `None` when `ent` is not path-linked, an ancestor is missing from the snapshot or the
    /// head's spline is unknown (the reference then does not draw the car), or the chain loops.
    #[must_use]
    pub fn linked_entity_transform<'a>(
        &self,
        ent: &'a EntityState,
        at_time_ms: i32,
        lookup: impl Fn(i32) -> Option<&'a EntityState>,
    ) -> Option<(Vec3, Vec3)> {
        self.linked_entity_transform_sub_ms(ent, at_time_ms, 0.0, lookup)
    }

    /// [`Self::linked_entity_transform`] evaluated at `at_time_ms + sub_ms`.
    #[must_use]
    pub fn linked_entity_transform_sub_ms<'a>(
        &self,
        ent: &'a EntityState,
        at_time_ms: i32,
        sub_ms: f32,
        lookup: impl Fn(i32) -> Option<&'a EntityState>,
    ) -> Option<(Vec3, Vec3)> {
        if ent.e_flags & EF_PATH_LINK == 0 {
            return None;
        }
        // `ent`, its linked parent, ..., the car directly behind the head.
        let mut chain = vec![ent];
        let head = loop {
            let parent = lookup(chain.last()?.torso_anim)?;
            if parent.e_flags & EF_PATH_LINK == 0 {
                break parent;
            }
            if chain.len() >= MAX_GENTITIES {
                return None;
            }
            chain.push(parent);
        };

        let mut back = None;
        let mut transform = (Vec3::ZERO, Vec3::ZERO);
        for (step, car) in chain.iter().rev().enumerate() {
            let front = if step == 0 {
                self.train_head_point(head, at_time_ms, sub_ms)?
            } else {
                back
            };
            (transform, back) = match front {
                Some(front) => {
                    let (origin, angles, end) = self.linked_car(car, front);
                    ((origin, angles), Some(end))
                }
                None => ((car.pos.tr_base, car.apos.tr_base), None),
            };
        }
        Some(transform)
    }

    /// The point a train head hands to its first car: `Some(None)` when the head is not on
    /// `TR_LINEAR_PATH` (stopped train), `None` for an unknown spline.
    fn train_head_point(
        &self,
        head: &EntityState,
        at_time_ms: i32,
        sub_ms: f32,
    ) -> Option<Option<LinkBack>> {
        if head.pos.tr_type != TrajectoryType::LinearPath {
            return Some(None);
        }
        let (mut index, backwards) = self.get(head.effect2_time)?;
        let tr = &head.pos;
        let sub = if sub_ms.is_finite() { sub_ms } else { 0.0 };
        let mut delta = if tr.tr_duration != 0 {
            ((i64::from(at_time_ms) - i64::from(tr.tr_time)) as f32 + sub) / tr.tr_duration as f32
        } else {
            0.0
        };
        delta = delta.clamp(0.0, 1.0);
        if backwards {
            delta = 1.0 - delta;
        }
        let scaled = delta * MAX_SPLINE_SEGMENTS as f32;
        let mut pos = scaled.floor() as usize;
        let segments = &self.paths[index].segments;
        let frac = if pos >= MAX_SPLINE_SEGMENTS {
            pos = MAX_SPLINE_SEGMENTS - 1;
            segments[pos].length
        } else {
            (scaled - pos as f32) * segments[pos].length
        };
        let mut point = segments[pos].start + segments[pos].v_norm * frac;
        if head.apos.tr_base.x != 0.0 {
            self.linear_path_origin2(head.apos.tr_base.x, &mut index, &mut delta, &mut point);
        }
        Some(Some(LinkBack {
            index,
            delta,
            point,
        }))
    }

    /// One moving car starting at `front`: `(origin, angles, end of the car)`.
    fn linked_car(&self, car: &EntityState, front: LinkBack) -> (Vec3, Vec3, LinkBack) {
        let LinkBack {
            mut index,
            mut delta,
            point: origin,
        } = front;
        let span = car.angles2.x;
        let mut end = origin;
        if span != 0.0 {
            self.linear_path_origin2(span, &mut index, &mut delta, &mut end);
        }
        let angles = if span < 0.0 {
            vectoangles(end - origin)
        } else if span > 0.0 {
            vectoangles(origin - end)
        } else {
            Vec3::ZERO
        };
        (
            origin,
            angles,
            LinkBack {
                index,
                delta,
                point: end,
            },
        )
    }
}

/// `TR_SPLINE` roll from `trBase[1]` (base roll with `10000` damp-in / `1000` damp-out
/// markers) and `trBase[2]` (roll change over the node).
fn spline_roll(tr: &Trajectory, delta: f32) -> f32 {
    let mut base1 = tr.tr_base.y;
    let (mut dampin, mut dampout) = (false, false);
    if !(-10000.0..10000.0).contains(&base1) {
        dampin = true;
        base1 += if base1 < 0.0 { 10000.0 } else { -10000.0 };
    }
    if !(-1000.0..1000.0).contains(&base1) {
        dampout = true;
        base1 += if base1 < 0.0 { 1000.0 } else { -1000.0 };
    }
    if !dampin && !dampout {
        return base1 + delta * tr.tr_base.z;
    }
    let pi = std::f64::consts::PI;
    let d = f64::from(delta);
    let range = f64::from(tr.tr_base.z);
    let ramp = if dampin && dampout {
        (((d * 2.0 - 1.0) * pi * 0.5).sin() + 1.0) * 0.5
    } else if dampin {
        (d * pi * 0.5).sin()
    } else {
        1.0 - ((1.0 - d) * pi * 0.5).sin()
    };
    (f64::from(base1) + ramp * range) as f32
}

/// `BG_RaySphereIntersection` along `segment` from its start.
fn ray_sphere_intersection(
    radius: f32,
    origin: Vec3,
    segment: &SplineSegment,
) -> Option<(f32, f32)> {
    let v = segment.start - origin;
    let b = 2.0 * v.dot(segment.v_norm);
    let c = v.dot(v) - radius * radius;
    let d = b * b - 4.0 * c;
    if d < 0.0 {
        return None;
    }
    let d = d.sqrt();
    Some(((-b + d) * 0.5, (-b - d) * 0.5))
}

/// `sscanf("%f %f %f")` for entity origins.
fn parse_vec3(raw: &str) -> Vec3 {
    let mut v = raw.split_whitespace().map(c_atof);
    let mut c = || v.next().unwrap_or(0.0);
    Vec3::new(c(), c(), c())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two-node curved spline `a -> b` through control `c1`, plus a straight tail `b -> c`.
    fn curved() -> SplinePaths {
        let entities: [&[(&str, &str)]; 5] = [
            &[("classname", "worldspawn")],
            &[
                ("classname", "info_train_spline_main"),
                ("targetname", "a"),
                ("target", "b"),
                ("origin", "0 0 0"),
                ("control", "c1"),
            ],
            &[
                ("classname", "path_corner_2"),
                ("targetname", "c1"),
                ("origin", "100 100 0"),
            ],
            &[
                ("classname", "info_train_spline_main"),
                ("targetname", "b"),
                ("target", "c"),
                ("origin", "200 0 0"),
            ],
            &[
                ("ClassName", "info_train_spline_main"),
                ("targetname", "c"),
                ("origin", "400 0 0"),
                ("end", "1"),
            ],
        ];
        SplinePaths::from_map_entities(entities.iter().map(|e| e.iter().copied()))
    }

    fn spline_tr(tr_type: TrajectoryType, base: Vec3) -> Trajectory {
        Trajectory {
            tr_type,
            tr_type_raw: tr_type.as_i32(),
            tr_time: 1000,
            tr_duration: 1000,
            tr_base: base,
            tr_delta: Vec3::ZERO,
        }
    }

    #[test]
    fn builds_linked_paths_like_bg_build_spline_paths() {
        let s = curved();
        assert_eq!(s.len(), 3);
        let a = s.path(0).unwrap();
        assert_eq!(a.controls, vec![Vec3::new(100.0, 100.0, 0.0)]);
        assert_eq!(a.next, Some(1));
        assert_eq!(s.path(1).unwrap().prev, Some(0));
        assert_eq!(s.path(2).unwrap().next, None);
        assert!(s.path(2).unwrap().is_end);
        // Quadratic Bezier (0,0)-(100,100)-(200,0) is longer than its 200-unit chord.
        assert!(a.length > 220.0 && a.length < 240.0, "{}", a.length);
        // `BG_SplineLength` accumulates `i += 0.01f` in single precision: the 101st sample lands
        // at 0.99999934 (still `<= 1.0`), so a straight 200-unit node measures just under 200.
        let straight = s.path(1).unwrap().length;
        assert!((straight - 200.0).abs() < 0.05, "{straight}");
        // effect2Time: 1-based, negative = backwards, out of range = none.
        assert_eq!(s.get(1), Some((0, false)));
        assert_eq!(s.get(-2), Some((1, true)));
        assert_eq!(s.get(0), None);
        assert_eq!(s.get(4), None);
    }

    #[test]
    fn tr_spline_follows_the_curve_and_its_tangent() {
        let s = curved();
        let tr = spline_tr(TrajectoryType::Spline, Vec3::ZERO);
        // Midpoint of the quadratic Bezier is (100, 50, 0), not the linear chord (100, 0, 0).
        let mid = s.evaluate(&tr, 1500, false, 1).unwrap();
        assert!((mid - Vec3::new(100.0, 50.0, 0.0)).length() < 1e-3, "{mid}");
        // Start and end hit the node origins.
        assert!(s.evaluate(&tr, 0, false, 1).unwrap().length() < 1e-4);
        let end = s.evaluate(&tr, 9000, false, 1).unwrap();
        assert!((end - Vec3::new(200.0, 0.0, 0.0)).length() < 1e-3);
        // Tangent yaw: +45 degrees at the start, 0 at the apex, -45 (315) at the end.
        let yaw = |t| s.evaluate(&tr, t, true, 1).unwrap().y;
        assert!((yaw(1000) - 45.0).abs() < 1e-3, "{}", yaw(1000));
        assert!(yaw(1500).abs() < 1e-3 || (yaw(1500) - 360.0).abs() < 1e-3);
        assert!((yaw(2000) - 315.0).abs() < 1e-3, "{}", yaw(2000));
    }

    #[test]
    fn tr_spline_reverse_traversal_and_roll() {
        let s = curved();
        let tr = spline_tr(TrajectoryType::Spline, Vec3::ZERO);
        // Backwards (`effect2Time < 0`) starts at the far end of the node.
        let start = s.evaluate(&tr, 1000, false, -1).unwrap();
        assert!((start - Vec3::new(200.0, 0.0, 0.0)).length() < 1e-3);
        let quarter_fwd = s.evaluate(&tr, 1250, false, 1).unwrap();
        let quarter_back = s.evaluate(&tr, 1750, false, -1).unwrap();
        assert!((quarter_fwd - quarter_back).length() < 1e-3);

        // Roll: base 10 degrees plus 20 degrees over the node (linear, no damping).
        let rolled = spline_tr(TrajectoryType::Spline, Vec3::new(0.0, 10.0, 20.0));
        let roll = s.evaluate(&rolled, 1500, true, 1).unwrap().z;
        assert!((roll - 20.0).abs() < 1e-4, "{roll}");
        // Damp-in (+10000): sin(0.5 * pi/2) * 20 + 10.
        let damped = spline_tr(TrajectoryType::Spline, Vec3::new(0.0, 10010.0, 20.0));
        let roll = s.evaluate(&damped, 1500, true, 1).unwrap().z;
        let expected = 10.0 + (std::f64::consts::FRAC_PI_4.sin() * 20.0) as f32;
        assert!((roll - expected).abs() < 1e-3, "{roll} vs {expected}");
    }

    #[test]
    fn tr_spline_look_ahead_spans_nodes() {
        let s = curved();
        // `trBase[0]`: look 50 units ahead along the path; near the end of node `a` that point
        // lies on the straight node `b`, so the heading points along +X-ish, not the tangent.
        let tr = spline_tr(TrajectoryType::Spline, Vec3::new(50.0, 0.0, 0.0));
        let angles = s.evaluate(&tr, 2000, true, 1).unwrap();
        assert!(
            angles.y.abs() < 1e-3 || (angles.y - 360.0).abs() < 1e-3,
            "{angles}"
        );
    }

    #[test]
    fn tr_linear_path_walks_segments() {
        let s = curved();
        let tr = spline_tr(TrajectoryType::LinearPath, Vec3::ZERO);
        // Straight node `b`: 16 equal segments from (200,0,0) to (400,0,0).
        let p = s.evaluate(&tr, 1500, false, 2).unwrap();
        assert!((p - Vec3::new(300.0, 0.0, 0.0)).length() < 1e-3, "{p}");
        let a = s.evaluate(&tr, 1500, true, 2).unwrap();
        assert!(a.y.abs() < 1e-3 && a.x.abs() < 1e-3, "{a}");
        // Curved node: the point lies on the polyline, close to the curve.
        let p = s.evaluate(&tr, 1500, false, 1).unwrap();
        assert!((p - Vec3::new(100.0, 50.0, 0.0)).length() < 1.0, "{p}");
        // Look-ahead heading (`trBase[0]`) on the straight node: the reference subtracts
        // `v - result` / `result - v`, which points back along -X for either sign.
        for radius in [-32.0, 32.0] {
            let ahead = spline_tr(TrajectoryType::LinearPath, Vec3::new(radius, 0.0, 0.0));
            let a = s.evaluate(&ahead, 1500, true, 2).unwrap();
            assert!((a.y - 180.0).abs() < 1e-2, "{radius}: {a}");
        }
    }

    /// A train head on straight node `b` (`effect2Time = 2`) plus two linked cars, each spanning
    /// 50 units backwards (`attachtotrain <parent> -50`).
    fn train() -> [EntityState; 3] {
        let head = EntityState {
            number: 100,
            e_type: 4,
            pos: spline_tr(TrajectoryType::LinearPath, Vec3::ZERO),
            effect2_time: 2,
            ..EntityState::default()
        };
        let car = |number, parent| EntityState {
            number,
            e_type: 4,
            e_flags: EF_PATH_LINK,
            torso_anim: parent,
            angles2: Vec3::new(-50.0, 0.0, 0.0),
            ..EntityState::default()
        };
        [head, car(101, 100), car(102, 101)]
    }

    #[test]
    fn path_linked_cars_trail_the_train_head() {
        // #142 `EF_PATH_LINK` (`CG_AddLinkedEntity`).
        let s = curved();
        let ents = train();
        let lookup = |n: i32| ents.iter().find(|e| e.number == n);
        let close = |a: Vec3, b: Vec3| (a - b).length() < 1e-3;

        // Head halfway along node `b` at (300, 0, 0): the first car starts there and faces
        // back along its 50-unit span (yaw 180), the second car starts where the first ends.
        let (o1, a1) = s.linked_entity_transform(&ents[1], 1500, lookup).unwrap();
        assert!(close(o1, Vec3::new(300.0, 0.0, 0.0)), "{o1}");
        assert!((a1.y - 180.0).abs() < 1e-3, "{a1}");
        let (o2, a2) = s.linked_entity_transform(&ents[2], 1500, lookup).unwrap();
        assert!(close(o2, Vec3::new(250.0, 0.0, 0.0)), "{o2}");
        assert!((a2.y - 180.0).abs() < 1e-3, "{a2}");

        // The cars move with the head.
        let (o2, _) = s.linked_entity_transform(&ents[2], 1750, lookup).unwrap();
        assert!(close(o2, Vec3::new(300.0, 0.0, 0.0)), "{o2}");

        // Near the start of node `b` the last car's span reaches back onto the curved node `a`.
        let (o2, _) = s.linked_entity_transform(&ents[2], 1250, lookup).unwrap();
        assert!(close(o2, Vec3::new(200.0, 0.0, 0.0)), "{o2}");

        // `apos.trBase[0]` of the head offsets where the first car starts.
        let mut offset = ents;
        offset[0].apos.tr_base.x = -25.0;
        let lookup2 = |n: i32| offset.iter().find(|e| e.number == n);
        let (o1, _) = s
            .linked_entity_transform(&offset[1], 1500, lookup2)
            .unwrap();
        assert!(close(o1, Vec3::new(275.0, 0.0, 0.0)), "{o1}");
    }

    #[test]
    fn path_linked_cars_of_a_stopped_or_broken_train() {
        let s = curved();
        let mut ents = train();
        // Head not on `TR_LINEAR_PATH`: cars sit at their own `trBase`.
        ents[0].pos.tr_type = TrajectoryType::Stationary;
        ents[2].pos.tr_base = Vec3::new(1.0, 2.0, 3.0);
        ents[2].apos.tr_base = Vec3::new(0.0, 90.0, 0.0);
        let lookup = |n: i32| ents.iter().find(|e| e.number == n);
        assert_eq!(
            s.linked_entity_transform(&ents[2], 1500, lookup),
            Some((Vec3::new(1.0, 2.0, 3.0), Vec3::new(0.0, 90.0, 0.0)))
        );
        // Not linked, missing parent, unknown spline, cycle: no linked transform.
        assert_eq!(s.linked_entity_transform(&ents[0], 1500, lookup), None);
        let none = |_: i32| None;
        assert_eq!(s.linked_entity_transform(&ents[1], 1500, none), None);
        let mut lost = train();
        lost[0].effect2_time = 42;
        let lookup = |n: i32| lost.iter().find(|e| e.number == n);
        assert_eq!(s.linked_entity_transform(&lost[1], 1500, lookup), None);
        let mut cycle = train();
        cycle[1].torso_anim = 102;
        let lookup = |n: i32| cycle.iter().find(|e| e.number == n);
        assert_eq!(s.linked_entity_transform(&cycle[2], 1500, lookup), None);
    }

    #[test]
    fn unknown_or_unlinked_splines_fall_back() {
        let s = curved();
        let tr = spline_tr(TrajectoryType::Spline, Vec3::ZERO);
        // The end node has no next node.
        assert_eq!(s.evaluate(&tr, 1500, false, 3), None);
        assert_eq!(s.evaluate(&tr, 1500, false, 9), None);
        let linear = spline_tr(TrajectoryType::Linear, Vec3::ZERO);
        assert_eq!(s.evaluate(&linear, 1500, false, 1), None);
        let empty = SplinePaths::default();
        assert!(empty.evaluate(&tr, 1500, false, 1).is_none());
    }
}
