//! `cm_polylib.c` windings used to build facet bevels.

use super::{
    MAX_MAP_BOUNDS, MAX_WINDING_POINTS, SIDE_BACK, SIDE_FRONT, SIDE_ON, V3, WindingBuf, cross_dp,
    dot_dp, normalize_dp,
};

/// `BaseWindingForPlane`.
pub(super) fn base_winding_for_plane(normal: &[f32], dist: f32) -> Option<WindingBuf> {
    // find the major axis
    let mut x: i32 = -1;
    let mut max = -MAX_MAP_BOUNDS;
    for i in 0..3 {
        let v = normal[i].abs();
        if v > max {
            x = i as i32;
            max = v;
        }
    }
    if x == -1 {
        // "BaseWindingForPlane: no axis found"
        return None;
    }

    let mut vup = [0.0_f32; 3];
    match x {
        0 | 1 => vup[2] = 1.0,
        _ => vup[0] = 1.0,
    }

    let v = dot_dp(&vup, normal) as f32;
    // VectorMA(vup, -v, normal, vup)
    for i in 0..3 {
        vup[i] += normal[i] * -v;
    }
    normalize_dp(&mut vup);

    let org: V3 = [normal[0] * dist, normal[1] * dist, normal[2] * dist];

    let mut vright = cross_dp(&vup, normal);

    for i in 0..3 {
        vup[i] *= MAX_MAP_BOUNDS;
        vright[i] *= MAX_MAP_BOUNDS;
    }

    // project a really big axis aligned box onto the plane
    let p0 = add3(&sub3(&org, &vright), &vup);
    let p1 = add3(&add3(&org, &vright), &vup);
    let p2 = sub3(&add3(&org, &vright), &vup);
    let p3 = sub3(&sub3(&org, &vright), &vup);

    let mut w = WindingBuf::new();
    w.pts[0] = p0;
    w.pts[1] = p1;
    w.pts[2] = p2;
    w.pts[3] = p3;
    w.len = 4;
    Some(w)
}

#[inline]
fn add3(a: &V3, b: &V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
fn sub3(a: &V3, b: &V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// `WindingBounds`.
pub(super) fn winding_bounds(w: &WindingBuf) -> (V3, V3) {
    let mut mins = [MAX_MAP_BOUNDS; 3];
    let mut maxs = [-MAX_MAP_BOUNDS; 3];
    for p in w.as_slice() {
        for j in 0..3 {
            let v = p[j];
            if v < mins[j] {
                mins[j] = v;
            }
            if v > maxs[j] {
                maxs[j] = v;
            }
        }
    }
    (mins, maxs)
}

/// `ChopWindingInPlace`: keeps the part of the winding in front of the plane; sets `*w` to
/// `None` when nothing remains.
pub(super) fn chop_winding_in_place(
    w: &mut Option<WindingBuf>,
    normal: &[f32],
    dist: f32,
    epsilon: f32,
) {
    let Some(input) = w.as_ref() else {
        return;
    };
    let n = input.len;
    debug_assert!(n < MAX_WINDING_POINTS);
    let n = n.min(MAX_WINDING_POINTS - 1);

    let mut dists = [0.0_f32; MAX_WINDING_POINTS];
    let mut sides = [SIDE_FRONT; MAX_WINDING_POINTS];
    let mut counts = [0_usize; 3];

    // determine sides for each point
    for i in 0..n {
        let dot = dot_dp(&input.pts[i], normal) - f64::from(dist);
        dists[i] = dot as f32;
        sides[i] = if dot > f64::from(epsilon) {
            SIDE_FRONT
        } else if dot < f64::from(-epsilon) {
            SIDE_BACK
        } else {
            SIDE_ON
        };
        counts[usize::from(sides[i])] += 1;
    }
    sides[n] = sides[0];
    dists[n] = dists[0];

    if counts[usize::from(SIDE_FRONT)] == 0 {
        *w = None;
        return;
    }
    if counts[usize::from(SIDE_BACK)] == 0 {
        return; // inout stays the same
    }

    let mut f = WindingBuf::new();

    for i in 0..n {
        let p1 = input.pts[i];

        if sides[i] == SIDE_ON {
            f.push(p1);
            continue;
        }

        if sides[i] == SIDE_FRONT {
            f.push(p1);
        }

        if sides[i + 1] == SIDE_ON || sides[i + 1] == sides[i] {
            continue;
        }

        // generate a split point
        let p2 = input.pts[(i + 1) % n];

        let d1 = f64::from(dists[i]);
        let d2 = f64::from(dists[i + 1]);
        let dot = d1 / (d1 - d2);
        let mut mid = [0.0_f32; 3];
        for j in 0..3 {
            // avoid round off error when possible
            if normal[j] == 1.0 {
                mid[j] = dist;
            } else if normal[j] == -1.0 {
                mid[j] = -dist;
            } else {
                let a = f64::from(p1[j]);
                let b = f64::from(p2[j]);
                mid[j] = (a + dot * (b - a)) as f32;
            }
        }

        f.push(mid);
    }

    *w = Some(f);
}
