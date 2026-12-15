//! `CM_GeneratePatchCollide` (`cm_patch.c`): adaptive grid subdivision and facet / bevel
//! plane generation.

use glam::Vec3;

use super::winding::{base_winding_for_plane, chop_winding_in_place, winding_bounds};
use super::{
    BuildFacet, CHOP_EPSILON, DIST_EPSILON, EN_BOTTOM, EN_LEFT, EN_RIGHT, EN_TOP,
    MAX_FACET_BORDERS, MAX_FACETS, MAX_GRID_SIZE, MAX_MAP_BOUNDS, MAX_PATCH_PLANES, NORMAL_EPSILON,
    PLANE_TRI_EPSILON, POINT_EPSILON, PatchCollide, PatchFacet, PatchPlane, SIDE_BACK, SIDE_FRONT,
    SIDE_ON, SUBDIVIDE_DISTANCE, V3, WRAP_POINT_EPSILON, WindingBuf, cross_dp, dot, dot_dp,
    normalize_dp, vec3_length,
};

impl PatchCollide {
    /// Full `CM_GeneratePatchCollide` over a `width x height` control-point grid packed as
    /// concatenated rows (`CMod_LoadPatches`).
    ///
    /// Returns `None` where the engine would raise `ERR_DROP` (bad dimensions, too few points,
    /// `MAX_PATCH_PLANES` / `MAX_FACETS` / grid overflow).
    ///
    /// `vanilla_patch_planes` selects `CM_UseVanillaOptimization()` (`cm_optimizePatchPlanes 1`,
    /// or a client connected to a vanilla 2.60b server) for the axial-bevel dedupe.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn generate(
        points: &[Vec3],
        width: usize,
        height: usize,
        add_bevels: bool,
        vanilla_patch_planes: bool,
        contents: u32,
        surface_flags: u32,
    ) -> Option<Self> {
        if width <= 2 || height <= 2 {
            return None;
        }
        if width.is_multiple_of(2) || height.is_multiple_of(2) {
            return None;
        }
        if width > MAX_GRID_SIZE || height > MAX_GRID_SIZE {
            return None;
        }
        let count = width.checked_mul(height)?;
        if points.len() < count {
            return None;
        }

        // Column-major flat storage: `points[col * height + row]`.
        let mut flat = Vec::with_capacity(count);
        for i in 0..width {
            for j in 0..height {
                let p = points[j * width + i];
                flat.push([p.x, p.y, p.z]);
            }
        }
        let mut grid = Grid {
            wrap_width: false,
            wrap_height: false,
            width,
            height,
            points: flat,
        };

        grid.set_wrap_width();
        grid.subdivide_columns().ok()?;
        grid.remove_degenerate_columns();

        grid.transpose();

        grid.set_wrap_width();
        grid.subdivide_columns().ok()?;
        grid.remove_degenerate_columns();

        let mut mins: V3 = [99999.0; 3];
        let mut maxs: V3 = [-99999.0; 3];
        for p in &grid.points {
            for k in 0..3 {
                if p[k] < mins[k] {
                    mins[k] = p[k];
                }
                if p[k] > maxs[k] {
                    maxs[k] = p[k];
                }
            }
        }

        // Expand by one unit for epsilon margin.
        let patch_mins: V3 = [mins[0] - 1.0, mins[1] - 1.0, mins[2] - 1.0];
        let patch_maxs: V3 = [maxs[0] + 1.0, maxs[1] + 1.0, maxs[2] + 1.0];
        let patch_center = [
            0.5 * (f64::from(mins[0]) + f64::from(maxs[0])),
            0.5 * (f64::from(mins[1]) + f64::from(maxs[1])),
            0.5 * (f64::from(mins[2]) + f64::from(maxs[2])),
        ];

        let mut builder = Builder::new(vanilla_patch_planes, patch_center, patch_mins, patch_maxs);
        builder.patch_collide_from_grid(&grid, add_bevels).ok()?;

        Some(Self {
            mins: Vec3::from_array(patch_mins),
            maxs: Vec3::from_array(patch_maxs),
            contents,
            surface_flags,
            planes: builder.planes,
            facets: builder.facets,
            facet_bounds: builder.facet_bounds,
        })
    }
}

// Grid subdivision (`cGrid_t`).

/// `MAX_PATCH_PLANES` / `MAX_FACETS` / `MAX_GRID_SIZE` overflow (`Com_Error(ERR_DROP)`).
#[derive(Debug, Clone, Copy)]
struct Overflow;

/// `cGrid_t` with column-major flat storage: `points[col * height + row]`.
struct Grid {
    wrap_width: bool,
    wrap_height: bool,
    width: usize,
    height: usize,
    points: Vec<V3>,
}

impl Grid {
    #[inline]
    fn width(&self) -> usize {
        self.width
    }

    #[inline]
    fn get(&self, col: usize, row: usize) -> V3 {
        self.points[col * self.height + row]
    }

    /// `CM_SetGridWrapWidth`: wrap if the left and right columns are (nearly) equal.
    fn set_wrap_width(&mut self) {
        let w = self.width;
        let h = self.height;
        let last_base = (w - 1) * h;
        let mut wrap = true;
        'rows: for i in 0..h {
            for j in 0..3 {
                let d = self.points[i][j] - self.points[last_base + i][j];
                if d < -WRAP_POINT_EPSILON || d > WRAP_POINT_EPSILON {
                    wrap = false;
                    break 'rows;
                }
            }
        }
        self.wrap_width = wrap;
    }

    /// `CM_SubdivideGridColumns`.
    fn subdivide_columns(&mut self) -> Result<(), Overflow> {
        let h = self.height;
        let mut i = 0;
        while i + 2 < self.width {
            // points[i] interpolating, points[i + 1] approximating, points[i + 2] interpolating
            let c0 = i * h;
            let c1 = (i + 1) * h;
            let c2 = (i + 2) * h;

            // first see if we can collapse the approximating column away
            let needs = (0..h).any(|j| {
                needs_subdivision(
                    &self.points[c0 + j],
                    &self.points[c1 + j],
                    &self.points[c2 + j],
                )
            });
            if !needs {
                self.points.drain(c1..c2);
                self.width -= 1;
                i += 1;
                continue;
            }

            // the C grid is a fixed MAX_GRID_SIZE array; refuse to grow past it
            if self.width + 2 > MAX_GRID_SIZE {
                return Err(Overflow);
            }

            // Shift columns `(i + 2)..width` right by 2 columns so old `i + 2` lands at `i + 4`,
            // then write the three subdivided columns directly in place with zero temp Vecs.
            let old_len = self.points.len();
            self.points.resize(old_len + 2 * h, [0.0; 3]);
            self.points.copy_within(c2..old_len, c2 + 2 * h);
            let c3 = (i + 3) * h;
            let c4 = (i + 4) * h;
            for j in 0..h {
                let (o1, o2, o3) = subdivide(
                    &self.points[c0 + j],
                    &self.points[c1 + j],
                    &self.points[c4 + j],
                );
                self.points[c1 + j] = o1;
                self.points[c2 + j] = o2;
                self.points[c3 + j] = o3;
            }
            self.width += 2;

            // the new approximating point at i + 1 may need to be removed
            // or subdivided farther, so don't advance i
        }
        Ok(())
    }

    /// `CM_RemoveDegenerateColumns`: remove any column identical to its predecessor.
    fn remove_degenerate_columns(&mut self) {
        let h = self.height;
        let mut i = 0;
        while i + 1 < self.width {
            let c0 = i * h;
            let c1 = (i + 1) * h;
            let degenerate =
                (0..h).all(|j| compare_points(&self.points[c0 + j], &self.points[c1 + j]));
            if degenerate {
                self.points.drain(c1..c1 + h);
                self.width -= 1;
                // check against the next column (same i)
            } else {
                i += 1;
            }
        }
    }

    /// `CM_TransposeGrid`.
    fn transpose(&mut self) {
        let w = self.width;
        let h = self.height;
        let mut transposed = vec![[0.0; 3]; w * h];
        for j in 0..h {
            let dst_base = j * w;
            for i in 0..w {
                transposed[dst_base + i] = self.points[i * h + j];
            }
        }
        self.points = transposed;
        self.width = h;
        self.height = w;
        std::mem::swap(&mut self.wrap_width, &mut self.wrap_height);
    }
}

/// `CM_NeedsSubdivision`.
fn needs_subdivision(a: &V3, b: &V3, c: &V3) -> bool {
    let mut cmid = [0.0_f32; 3];
    let mut lmid = [0.0_f32; 3];
    for i in 0..3 {
        lmid[i] = 0.5 * (a[i] + c[i]);
    }
    for i in 0..3 {
        cmid[i] = 0.5 * (0.5 * (a[i] + b[i]) + 0.5 * (b[i] + c[i]));
    }
    let delta = [cmid[0] - lmid[0], cmid[1] - lmid[1], cmid[2] - lmid[2]];
    let dist = vec3_length(&delta);
    dist >= SUBDIVIDE_DISTANCE
}

/// `CM_Subdivide`.
fn subdivide(a: &V3, b: &V3, c: &V3) -> (V3, V3, V3) {
    let mut out1 = [0.0_f32; 3];
    let mut out2 = [0.0_f32; 3];
    let mut out3 = [0.0_f32; 3];
    for i in 0..3 {
        out1[i] = 0.5 * (a[i] + b[i]);
        out3[i] = 0.5 * (b[i] + c[i]);
        out2[i] = 0.5 * (out1[i] + out3[i]);
    }
    (out1, out2, out3)
}

/// `CM_ComparePoints`.
fn compare_points(a: &V3, b: &V3) -> bool {
    for k in 0..3 {
        let d = a[k] - b[k];
        if d < -POINT_EPSILON || d > POINT_EPSILON {
            return false;
        }
    }
    true
}

// Patch collide generation (`CM_PatchCollideFromGrid` and friends).

/// Hash table bucket count for O(1) plane deduplication (power of 2).
const PLANE_HASH_BUCKETS: usize = 1024;
const PLANE_HASH_MASK: usize = PLANE_HASH_BUCKETS - 1;
const EMPTY_BUCKET: u16 = u16::MAX;
const _: () = assert!(MAX_PATCH_PLANES < EMPTY_BUCKET as usize);

/// Quantization inverse cell widths for exact `CM_FindPlane2` (`NORMAL_EPSILON = 1e-4`,
/// `DIST_EPSILON = 0.02`), offset by `+0.5` so axial normals (`0, ±1`) and integer distances sit
/// at bucket centers and almost always probe a single bucket.
const EXACT_INV_N: f64 = 100.0;
const EXACT_INV_D: f64 = 1.0;
const EXACT_PROBE_EPS_N: f64 = NORMAL_EPSILON * 1.05 + 1e-6;
const EXACT_PROBE_EPS_D: f64 = DIST_EPSILON * 1.05 + 1e-4;

/// Quantization inverse cell widths for triangle `CM_FindPlane` (`PLANE_TRI_EPSILON = 0.1`)
/// using distances shifted relative to the patch center.
const TRI_CELL_N: f64 = 0.125;
const TRI_INV_N: f64 = 1.0 / TRI_CELL_N;
const TRI_CELL_D: f64 = 16.0;
const TRI_INV_D: f64 = 1.0 / TRI_CELL_D;
const MAX_QUANTIZED_DIST: f64 = 1e7;

#[inline]
fn hash_plane_key(key: [i32; 4]) -> usize {
    let mut h = (key[0] as u32).wrapping_mul(0x9E37_79B1);
    h ^= (key[1] as u32).wrapping_mul(0x85EB_CA77);
    h = h.rotate_left(13).wrapping_mul(0xC2B2_AE3D);
    h ^= (key[2] as u32).wrapping_mul(0x27D4_EB2F);
    h = h.rotate_left(15).wrapping_mul(0x1656_67B1);
    h ^= (key[3] as u32).wrapping_mul(0x9E37_79B1);
    h ^= h >> 16;
    (h as usize) & PLANE_HASH_MASK
}

#[inline]
fn quantize_coord(v: f64, inv: f64) -> i32 {
    (v * inv + 0.5).floor() as i32
}

#[inline]
fn quantize_range(v: f64, eps: f64, inv: f64) -> (i32, i32) {
    (
        ((v - eps) * inv + 0.5).floor() as i32,
        ((v + eps) * inv + 0.5).floor() as i32,
    )
}

#[inline]
fn exact_plane_key(plane: &[f32; 4]) -> Option<[i32; 4]> {
    let n0 = f64::from(plane[0]);
    let n1 = f64::from(plane[1]);
    let n2 = f64::from(plane[2]);
    let d = f64::from(plane[3]);
    if !(n0.is_finite()
        && n1.is_finite()
        && n2.is_finite()
        && d.is_finite()
        && n0.abs() <= 2.0
        && n1.abs() <= 2.0
        && n2.abs() <= 2.0
        && d.abs() <= MAX_QUANTIZED_DIST)
    {
        return None;
    }
    Some([
        quantize_coord(n0, EXACT_INV_N),
        quantize_coord(n1, EXACT_INV_N),
        quantize_coord(n2, EXACT_INV_N),
        quantize_coord(d, EXACT_INV_D),
    ])
}

#[inline]
fn exact_probe_ranges(plane: &[f32; 4]) -> Option<[(i32, i32); 4]> {
    let n0 = f64::from(plane[0]);
    let n1 = f64::from(plane[1]);
    let n2 = f64::from(plane[2]);
    let d = f64::from(plane[3]);
    if !(n0.is_finite()
        && n1.is_finite()
        && n2.is_finite()
        && d.is_finite()
        && n0.abs() <= 2.0
        && n1.abs() <= 2.0
        && n2.abs() <= 2.0
        && d.abs() <= MAX_QUANTIZED_DIST)
    {
        return None;
    }
    Some([
        quantize_range(n0, EXACT_PROBE_EPS_N, EXACT_INV_N),
        quantize_range(n1, EXACT_PROBE_EPS_N, EXACT_INV_N),
        quantize_range(n2, EXACT_PROBE_EPS_N, EXACT_INV_N),
        quantize_range(d, EXACT_PROBE_EPS_D, EXACT_INV_D),
    ])
}

#[inline]
fn plane_rel_dist(plane: &[f32; 4], center: [f64; 3]) -> f64 {
    f64::from(plane[3])
        - (f64::from(plane[0]) * center[0]
            + f64::from(plane[1]) * center[1]
            + f64::from(plane[2]) * center[2])
}

#[inline]
fn tri_plane_key(plane: &[f32; 4], center: [f64; 3]) -> Option<[i32; 4]> {
    let n0 = f64::from(plane[0]);
    let n1 = f64::from(plane[1]);
    let n2 = f64::from(plane[2]);
    let d_rel = plane_rel_dist(plane, center);
    if !(n0.is_finite()
        && n1.is_finite()
        && n2.is_finite()
        && d_rel.is_finite()
        && n0.abs() <= 2.0
        && n1.abs() <= 2.0
        && n2.abs() <= 2.0
        && d_rel.abs() <= MAX_QUANTIZED_DIST)
    {
        return None;
    }
    Some([
        quantize_coord(n0, TRI_INV_N),
        quantize_coord(n1, TRI_INV_N),
        quantize_coord(n2, TRI_INV_N),
        quantize_coord(d_rel, TRI_INV_D),
    ])
}

#[inline]
fn tri_plane_matches(ep: &[f32; 4], plane: &[f32; 4], p1: &V3, p2: &V3, p3: &V3) -> bool {
    if dot(plane, ep) < 0.0 {
        return false; // allow backwards planes?
    }
    let d = dot(p1, ep) - ep[3];
    if d < -PLANE_TRI_EPSILON || d > PLANE_TRI_EPSILON {
        return false;
    }
    let d = dot(p2, ep) - ep[3];
    if d < -PLANE_TRI_EPSILON || d > PLANE_TRI_EPSILON {
        return false;
    }
    let d = dot(p3, ep) - ep[3];
    if d < -PLANE_TRI_EPSILON || d > PLANE_TRI_EPSILON {
        return false;
    }
    true
}

/// Intrusive flat-chained quantized spatial hash table over plane indices (`0..MAX_PATCH_PLANES`).
struct PlaneBucketTable {
    heads: [u16; PLANE_HASH_BUCKETS],
    next: Vec<u16>,
    keys: Vec<[i32; 4]>,
    overflow: Vec<u16>,
}

impl PlaneBucketTable {
    fn new() -> Self {
        Self {
            heads: [EMPTY_BUCKET; PLANE_HASH_BUCKETS],
            next: Vec::new(),
            keys: Vec::new(),
            overflow: Vec::new(),
        }
    }

    fn clear(&mut self) {
        self.heads.fill(EMPTY_BUCKET);
        self.next.clear();
        self.keys.clear();
        self.overflow.clear();
    }

    #[inline]
    fn insert(&mut self, plane_idx: u16, key: Option<[i32; 4]>) {
        debug_assert_eq!(usize::from(plane_idx), self.next.len());
        if let Some(k) = key {
            let slot = hash_plane_key(k);
            self.next.push(self.heads[slot]);
            self.keys.push(k);
            self.heads[slot] = plane_idx;
        } else {
            self.next.push(EMPTY_BUCKET);
            self.keys.push([0; 4]);
            self.overflow.push(plane_idx);
        }
    }
}

/// Flat column-major triangle-plane index grid (`data[col * rows + row]`).
struct GridPlanes {
    rows: usize,
    data: Vec<[i32; 2]>,
}

impl GridPlanes {
    fn new(cols: usize, rows: usize) -> Self {
        Self {
            rows,
            data: vec![[-1, -1]; cols * rows],
        }
    }

    #[inline]
    fn get(&self, i: usize, j: usize) -> [i32; 2] {
        self.data[i * self.rows + j]
    }

    #[inline]
    fn get_mut(&mut self, i: usize, j: usize) -> &mut [i32; 2] {
        &mut self.data[i * self.rows + j]
    }
}

/// Replacement for the file-static `planes` / `facets` arrays used during generation.
struct Builder {
    planes: Vec<PatchPlane>,
    facets: Vec<PatchFacet>,
    facet_bounds: Vec<(Vec3, Vec3)>,
    exact_table: PlaneBucketTable,
    tri_table: PlaneBucketTable,
    patch_center: [f64; 3],
    patch_mins: V3,
    patch_maxs: V3,
    /// `CM_UseVanillaOptimization()`.
    vanilla: bool,
}

impl Builder {
    fn new(vanilla: bool, patch_center: [f64; 3], patch_mins: V3, patch_maxs: V3) -> Self {
        Self {
            planes: Vec::new(),
            facets: Vec::new(),
            facet_bounds: Vec::new(),
            exact_table: PlaneBucketTable::new(),
            tri_table: PlaneBucketTable::new(),
            patch_center,
            patch_mins,
            patch_maxs,
            vanilla,
        }
    }

    #[inline]
    fn push_plane(&mut self, plane: [f32; 4]) -> Result<i32, Overflow> {
        if self.planes.len() == MAX_PATCH_PLANES {
            return Err(Overflow);
        }
        let idx = self.planes.len() as u16;
        self.planes.push(PatchPlane::new(plane));
        self.exact_table.insert(idx, exact_plane_key(&plane));
        self.tri_table
            .insert(idx, tri_plane_key(&plane, self.patch_center));
        Ok(i32::from(idx))
    }

    /// `CM_FindPlane2`: returns `(plane index, flipped)` with the exact minimum matching plane
    /// index as linear scan.
    fn find_plane2(&mut self, plane: &[f32; 4]) -> Result<(i32, bool), Overflow> {
        if self.planes.len() < 16 {
            for (i, existing) in self.planes.iter().enumerate() {
                if let Some(flipped) = plane_equal(existing, plane) {
                    return Ok((i as i32, flipped));
                }
            }
            let idx = self.push_plane(*plane)?;
            return Ok((idx, false));
        }

        let inv = negate4(*plane);
        if let (Some(pos_ranges), Some(neg_ranges)) =
            (exact_probe_ranges(plane), exact_probe_ranges(&inv))
        {
            let mut best: Option<(usize, bool)> = None;

            for &raw_idx in &self.exact_table.overflow {
                let idx = usize::from(raw_idx);
                if best.is_none_or(|(best_idx, _)| idx < best_idx)
                    && let Some(flipped) = plane_equal(&self.planes[idx], plane)
                {
                    best = Some((idx, flipped));
                }
            }

            for ranges in [pos_ranges, neg_ranges] {
                for q0 in ranges[0].0..=ranges[0].1 {
                    for q1 in ranges[1].0..=ranges[1].1 {
                        for q2 in ranges[2].0..=ranges[2].1 {
                            for q3 in ranges[3].0..=ranges[3].1 {
                                let key = [q0, q1, q2, q3];
                                let slot = hash_plane_key(key);
                                let mut cur = self.exact_table.heads[slot];
                                while cur != EMPTY_BUCKET {
                                    let idx = usize::from(cur);
                                    if best.is_none_or(|(best_idx, _)| idx < best_idx)
                                        && self.exact_table.keys[idx] == key
                                        && let Some(flipped) = plane_equal(&self.planes[idx], plane)
                                    {
                                        best = Some((idx, flipped));
                                    }
                                    cur = self.exact_table.next[idx];
                                }
                            }
                        }
                    }
                }
            }

            if let Some((idx, flipped)) = best {
                return Ok((idx as i32, flipped));
            }
            let idx = self.push_plane(*plane)?;
            return Ok((idx, false));
        }

        for (i, existing) in self.planes.iter().enumerate() {
            if let Some(flipped) = plane_equal(existing, plane) {
                return Ok((i as i32, flipped));
            }
        }
        let idx = self.push_plane(*plane)?;
        Ok((idx, false))
    }

    /// `CM_FindPlane`: returns `-1` for degenerate triangles, or the exact minimum matching plane
    /// index as linear scan.
    fn find_plane(&mut self, p1: &V3, p2: &V3, p3: &V3) -> Result<i32, Overflow> {
        let Some(plane) = plane_from_points(p1, p2, p3) else {
            return Ok(-1);
        };

        if self.planes.len() >= 16 {
            let e1 = [
                f64::from(p2[0]) - f64::from(p1[0]),
                f64::from(p2[1]) - f64::from(p1[1]),
                f64::from(p2[2]) - f64::from(p1[2]),
            ];
            let e2 = [
                f64::from(p3[0]) - f64::from(p1[0]),
                f64::from(p3[1]) - f64::from(p1[1]),
                f64::from(p3[2]) - f64::from(p1[2]),
            ];
            let cx = e1[1] * e2[2] - e1[2] * e2[1];
            let cy = e1[2] * e2[0] - e1[0] * e2[2];
            let cz = e1[0] * e2[1] - e1[1] * e2[0];
            let area2 = (cx * cx + cy * cy + cz * cz).sqrt();
            let len1 = (e1[0] * e1[0] + e1[1] * e1[1] + e1[2] * e1[2]).sqrt();
            let len2 = (e2[0] * e2[0] + e2[1] * e2[1] + e2[2] * e2[2]).sqrt();

            // Conservative error margin covering `PLANE_TRI_EPSILON = 0.1` + f32 dot rounding.
            const EPS_EFF: f64 = 0.125;
            let s = if area2 > 1e-9 {
                2.0 * EPS_EFF * (len1 + len2) / area2 + 1e-5
            } else {
                f64::INFINITY
            };
            let delta_n = 1.15 * s + 0.005;
            let dp1 = [
                f64::from(p1[0]) - self.patch_center[0],
                f64::from(p1[1]) - self.patch_center[1],
                f64::from(p1[2]) - self.patch_center[2],
            ];
            let dist_p1 = (dp1[0] * dp1[0] + dp1[1] * dp1[1] + dp1[2] * dp1[2]).sqrt();
            let delta_d = EPS_EFF + 0.02 + delta_n * dist_p1;
            let d0_rel = plane_rel_dist(&plane, self.patch_center);

            if s < 0.5
                && delta_n < TRI_CELL_N - 1e-3
                && delta_d < TRI_CELL_D - 0.1
                && d0_rel.is_finite()
                && d0_rel.abs() <= MAX_QUANTIZED_DIST
            {
                let r0 = quantize_range(f64::from(plane[0]), delta_n, TRI_INV_N);
                let r1 = quantize_range(f64::from(plane[1]), delta_n, TRI_INV_N);
                let r2 = quantize_range(f64::from(plane[2]), delta_n, TRI_INV_N);
                let r3 = quantize_range(d0_rel, delta_d, TRI_INV_D);

                let mut best: Option<usize> = None;
                for &raw_idx in &self.tri_table.overflow {
                    let idx = usize::from(raw_idx);
                    if best.is_none_or(|b| idx < b)
                        && tri_plane_matches(&self.planes[idx].plane, &plane, p1, p2, p3)
                    {
                        best = Some(idx);
                    }
                }

                for q0 in r0.0..=r0.1 {
                    for q1 in r1.0..=r1.1 {
                        for q2 in r2.0..=r2.1 {
                            for q3 in r3.0..=r3.1 {
                                let key = [q0, q1, q2, q3];
                                let slot = hash_plane_key(key);
                                let mut cur = self.tri_table.heads[slot];
                                while cur != EMPTY_BUCKET {
                                    let idx = usize::from(cur);
                                    if best.is_none_or(|b| idx < b)
                                        && self.tri_table.keys[idx] == key
                                        && tri_plane_matches(
                                            &self.planes[idx].plane,
                                            &plane,
                                            p1,
                                            p2,
                                            p3,
                                        )
                                    {
                                        best = Some(idx);
                                    }
                                    cur = self.tri_table.next[idx];
                                }
                            }
                        }
                    }
                }

                if let Some(idx) = best {
                    return Ok(idx as i32);
                }
                return self.push_plane(plane);
            }
        }

        for (i, existing) in self.planes.iter().enumerate() {
            if tri_plane_matches(&existing.plane, &plane, p1, p2, p3) {
                return Ok(i as i32);
            }
        }

        self.push_plane(plane)
    }

    /// `CM_PointOnPlaneSide`.
    fn point_on_plane_side(&self, p: &V3, plane_num: i32) -> u8 {
        if plane_num == -1 {
            return SIDE_ON;
        }
        let plane = &self.planes[plane_num as usize].plane;

        let d = (dot_dp(p, plane) - f64::from(plane[3])) as f32;

        if d > PLANE_TRI_EPSILON {
            return SIDE_FRONT;
        }
        if d < -PLANE_TRI_EPSILON {
            return SIDE_BACK;
        }
        SIDE_ON
    }

    /// `CM_EdgePlaneNum`.
    fn edge_plane_num(
        &mut self,
        grid: &Grid,
        grid_planes: &GridPlanes,
        i: usize,
        j: usize,
        k: u8,
    ) -> Result<i32, Overflow> {
        // (p1, p2, triangle used for the up vector, pass p2 first to CM_FindPlane)
        let (p1, p2, tri, swapped) = match k {
            0 => (grid.get(i, j), grid.get(i + 1, j), 0, false), // top border
            2 => (grid.get(i, j + 1), grid.get(i + 1, j + 1), 1, true), // bottom border
            3 => (grid.get(i, j), grid.get(i, j + 1), 1, true),  // left border
            1 => (grid.get(i + 1, j), grid.get(i + 1, j + 1), 0, false), // right border
            4 => (grid.get(i + 1, j + 1), grid.get(i, j), 0, false), // diagonal out of triangle 0
            5 => (grid.get(i, j), grid.get(i + 1, j + 1), 1, false), // diagonal out of triangle 1
            _ => return Ok(-1),
        };

        let p = grid_plane(grid_planes, i, j, tri);
        if p == -1 {
            return Ok(-1);
        }
        let n = self.planes[p as usize].plane;
        // VectorMA(p1, 4, planes[p].plane, up)
        let up: V3 = [p1[0] + n[0] * 4.0, p1[1] + n[1] * 4.0, p1[2] + n[2] * 4.0];
        if swapped {
            self.find_plane(&p2, &p1, &up)
        } else {
            self.find_plane(&p1, &p2, &up)
        }
    }

    /// `CM_SetBorderInward`.
    fn set_border_inward(
        &self,
        facet: &mut BuildFacet,
        grid: &Grid,
        i: usize,
        j: usize,
        which: i32,
    ) {
        let (points, num_points): ([V3; 4], usize) = match which {
            -1 => (
                [
                    grid.get(i, j),
                    grid.get(i + 1, j),
                    grid.get(i + 1, j + 1),
                    grid.get(i, j + 1),
                ],
                4,
            ),
            0 => (
                [
                    grid.get(i, j),
                    grid.get(i + 1, j),
                    grid.get(i + 1, j + 1),
                    [0.0; 3],
                ],
                3,
            ),
            _ => (
                [
                    grid.get(i + 1, j + 1),
                    grid.get(i, j + 1),
                    grid.get(i, j),
                    [0.0; 3],
                ],
                3,
            ),
        };

        for k in 0..facet.num_borders {
            let mut front = 0;
            let mut back = 0;

            for p in &points[..num_points] {
                match self.point_on_plane_side(p, facet.border_planes[k]) {
                    SIDE_FRONT => front += 1,
                    SIDE_BACK => back += 1,
                    _ => {}
                }
            }

            if front > 0 && back == 0 {
                facet.border_inward[k] = true;
            } else if back > 0 && front == 0 {
                facet.border_inward[k] = false;
            } else if front == 0 && back == 0 {
                // flat side border
                facet.border_planes[k] = -1;
            } else {
                // bisecting side border
                facet.border_inward[k] = false;
            }
        }
    }

    /// `CM_ValidateFacet`: if the facet isn't bounded by its borders, we screwed up.
    /// Returns the clipped facet winding and its exact `(mins, maxs)` on success so
    /// [`Self::add_facet_bevels`] can reuse both directly without rebuilding them.
    fn validate_facet(&self, facet: &BuildFacet) -> Option<(WindingBuf, V3, V3)> {
        if facet.surface_plane == -1 {
            return None;
        }

        let plane = self.planes[facet.surface_plane as usize].plane;
        let mut w = base_winding_for_plane(&plane, plane[3]);
        let mut j = 0;
        while j < facet.num_borders && w.is_some() {
            if facet.border_planes[j] == -1 {
                return None;
            }
            let mut plane = self.planes[facet.border_planes[j] as usize].plane;
            if !facet.border_inward[j] {
                plane = origin_minus(plane);
            }
            chop_winding_in_place(&mut w, &plane, plane[3], CHOP_EPSILON);
            j += 1;
        }

        let w = w?;

        let (bmins, bmaxs) = winding_bounds(&w);
        for j in 0..3 {
            if bmaxs[j] - bmins[j] > MAX_MAP_BOUNDS {
                return None; // missing plane
            }
            if bmins[j] >= MAX_MAP_BOUNDS {
                return None;
            }
            if bmaxs[j] <= -MAX_MAP_BOUNDS {
                return None;
            }
        }
        Some((w, bmins, bmaxs))
    }

    /// `CM_AddFacetBevels`. Returns the conservative world-space AABB `(mins, maxs)` guaranteed to
    /// enclose every mover position that can clip or start inside this facet.
    fn add_facet_bevels(
        &mut self,
        facet: &mut BuildFacet,
        w: &WindingBuf,
        mins: V3,
        maxs: V3,
    ) -> Result<(Vec3, Vec3), Overflow> {
        let surface = facet.surface_plane as usize;

        let mut fmins = [mins[0] - 1.0, mins[1] - 1.0, mins[2] - 1.0];
        let mut fmaxs = [maxs[0] + 1.0, maxs[1] + 1.0, maxs[2] + 1.0];

        // add the axial planes
        for axis in 0..3 {
            for dir in [-1_i32, 1] {
                let mut plane = [0.0_f32; 4];
                plane[axis] = dir as f32;
                plane[3] = if dir == 1 { maxs[axis] } else { -mins[axis] };

                if plane_equal(&self.planes[surface], &plane).is_some() {
                    continue;
                }

                let mut present = false;
                let mut exact_axial = false;
                for i in 0..facet.num_borders {
                    let bp = &self.planes[facet.border_planes[i] as usize];
                    if !self.vanilla {
                        if plane_equal(bp, &plane).is_some() {
                            present = true;
                            exact_axial = true;
                            break;
                        }
                    } else if dir > 0 {
                        // Vanilla ET behaviour, able to walk inside patch bevels on certain angles
                        if bp.plane[axis] >= 0.9999 {
                            present = true;
                            exact_axial = plane_equal(bp, &plane).is_some();
                            break;
                        }
                    } else if bp.plane[axis] <= -0.9999 {
                        present = true;
                        exact_axial = plane_equal(bp, &plane).is_some();
                        break;
                    }
                }

                if !present {
                    if facet.num_borders >= MAX_FACET_BORDERS {
                        // "CM_AddFacetBevels: ERROR - too many bevels"
                        if dir > 0 {
                            fmaxs[axis] = self.patch_maxs[axis];
                        } else {
                            fmins[axis] = self.patch_mins[axis];
                        }
                        continue;
                    }
                    let (num, flipped) = self.find_plane2(&plane)?;
                    let nb = facet.num_borders;
                    facet.border_planes[nb] = num;
                    facet.border_inward[nb] = flipped;
                    facet.num_borders += 1;
                } else if !exact_axial {
                    // Vanilla mode skipped a near-axial bevel; widen that side to the patch bound
                    // so large movers cannot be falsely culled by the per-facet AABB.
                    if dir > 0 {
                        fmaxs[axis] = self.patch_maxs[axis];
                    } else {
                        fmins[axis] = self.patch_mins[axis];
                    }
                }
            }
        }

        // add the edge bevels; test the non-axial plane edges
        let pts = w.as_slice();
        let num_points = pts.len();
        for j in 0..num_points {
            let k = (j + 1) % num_points;
            // VectorSubtractDP on double copies of the winding points, stored as float
            let mut vec: V3 = [
                (f64::from(pts[j][0]) - f64::from(pts[k][0])) as f32,
                (f64::from(pts[j][1]) - f64::from(pts[k][1])) as f32,
                (f64::from(pts[j][2]) - f64::from(pts[k][2])) as f32,
            ];
            // if it's a degenerate edge
            if normalize_dp(&mut vec) < 0.5 {
                continue;
            }
            snap_vector(&mut vec);
            if vec.iter().any(|&c| c == -1.0 || c == 1.0) {
                continue; // only test non-axial edges
            }

            // try the six possible slanted axials from this edge
            for axis in 0..3 {
                for dir in [-1_i32, 1] {
                    let mut vec2 = [0.0_f32; 3];
                    vec2[axis] = dir as f32;
                    let cross = cross_dp(&vec, &vec2);
                    let mut plane = [cross[0], cross[1], cross[2], 0.0];
                    if normalize_dp(&mut plane) < 0.5 {
                        continue;
                    }
                    plane[3] = dot_dp(&pts[j], &plane) as f32;

                    // if all the points of the facet winding are
                    // behind this plane, it is a proper edge bevel
                    let mut min_back = 0.0_f32;
                    let mut point_in_front = false;
                    for p in pts {
                        let d = dot_dp(p, &plane) - f64::from(plane[3]);
                        if d > f64::from(0.1_f32) {
                            point_in_front = true;
                            break;
                        }
                        if d < f64::from(min_back) {
                            min_back = d as f32;
                        }
                    }
                    if point_in_front {
                        continue;
                    }

                    // if no points at the back then the winding is on the bevel plane
                    if min_back > -0.1 {
                        break;
                    }

                    if plane_equal(&self.planes[surface], &plane).is_some() {
                        continue;
                    }
                    let present = (0..facet.num_borders).any(|i| {
                        plane_equal(&self.planes[facet.border_planes[i] as usize], &plane).is_some()
                    });
                    if present {
                        continue;
                    }

                    if facet.num_borders >= MAX_FACET_BORDERS {
                        // "CM_AddFacetBevels: ERROR - too many bevels"
                        continue;
                    }
                    let (num, flipped) = self.find_plane2(&plane)?;
                    let nb = facet.num_borders;
                    facet.border_planes[nb] = num;
                    facet.border_inward[nb] = flipped;

                    let mut newplane = self.planes[num as usize].plane;
                    if !flipped {
                        newplane = negate4(newplane);
                    }
                    let mut w2 = Some(*w);
                    chop_winding_in_place(&mut w2, &newplane, newplane[3], CHOP_EPSILON);
                    if w2.is_none() {
                        // invalid bevel (the plane stays in the plane list, like the engine)
                        continue;
                    }

                    facet.num_borders += 1;
                }
            }
        }

        // add opposite plane
        if facet.num_borders >= MAX_FACET_BORDERS {
            // "CM_AddFacetBevels: ERROR - too many bevels at end"
            return Ok((Vec3::from_array(fmins), Vec3::from_array(fmaxs)));
        }

        let nb = facet.num_borders;
        facet.border_planes[nb] = facet.surface_plane;
        facet.border_inward[nb] = true;
        facet.num_borders += 1;
        Ok((Vec3::from_array(fmins), Vec3::from_array(fmaxs)))
    }

    fn finish_facet(
        &mut self,
        mut facet: BuildFacet,
        w: &WindingBuf,
        bmins: V3,
        bmaxs: V3,
        add_bevels: bool,
    ) -> Result<(), Overflow> {
        let bounds = if add_bevels {
            self.add_facet_bevels(&mut facet, w, bmins, bmaxs)?
        } else {
            (
                Vec3::from_array(self.patch_mins),
                Vec3::from_array(self.patch_maxs),
            )
        };
        self.facets.push(facet.into_patch_facet());
        self.facet_bounds.push(bounds);
        Ok(())
    }

    /// `CM_PatchCollideFromGrid`.
    fn patch_collide_from_grid(&mut self, grid: &Grid, add_bevels: bool) -> Result<(), Overflow> {
        self.planes.clear();
        self.facets.clear();
        self.facet_bounds.clear();
        self.exact_table.clear();
        self.tri_table.clear();

        let gw = grid.width();
        let gh = grid.height;
        if gw < 2 || gh < 2 {
            return Ok(());
        }

        // find the planes for each triangle of the grid
        let mut gp = GridPlanes::new(gw - 1, gh - 1);
        for i in 0..gw - 1 {
            for j in 0..gh - 1 {
                let p00 = grid.get(i, j);
                let p10 = grid.get(i + 1, j);
                let p11 = grid.get(i + 1, j + 1);
                let p01 = grid.get(i, j + 1);
                let t0 = self.find_plane(&p00, &p10, &p11)?;
                let t1 = self.find_plane(&p11, &p01, &p00)?;
                *gp.get_mut(i, j) = [t0, t1];
            }
        }

        // create the borders for each facet
        for i in 0..gw - 1 {
            for j in 0..gh - 1 {
                let cur_gp = gp.get(i, j);
                let mut borders = [-1_i32; 4];
                if j > 0 {
                    borders[EN_TOP] = gp.get(i, j - 1)[1];
                } else if grid.wrap_height {
                    borders[EN_TOP] = gp.get(i, gh - 2)[1];
                }
                if borders[EN_TOP] == -1 || borders[EN_TOP] == cur_gp[0] {
                    borders[EN_TOP] = self.edge_plane_num(grid, &gp, i, j, 0)?;
                }

                if j < gh - 2 {
                    borders[EN_BOTTOM] = gp.get(i, j + 1)[0];
                } else if grid.wrap_height {
                    borders[EN_BOTTOM] = gp.get(i, 0)[0];
                }
                if borders[EN_BOTTOM] == -1 || borders[EN_BOTTOM] == cur_gp[1] {
                    borders[EN_BOTTOM] = self.edge_plane_num(grid, &gp, i, j, 2)?;
                }

                if i > 0 {
                    borders[EN_LEFT] = gp.get(i - 1, j)[0];
                } else if grid.wrap_width {
                    borders[EN_LEFT] = gp.get(gw - 2, j)[0];
                }
                if borders[EN_LEFT] == -1 || borders[EN_LEFT] == cur_gp[1] {
                    borders[EN_LEFT] = self.edge_plane_num(grid, &gp, i, j, 3)?;
                }

                if i < gw - 2 {
                    borders[EN_RIGHT] = gp.get(i + 1, j)[1];
                } else if grid.wrap_width {
                    borders[EN_RIGHT] = gp.get(0, j)[1];
                }
                if borders[EN_RIGHT] == -1 || borders[EN_RIGHT] == cur_gp[0] {
                    borders[EN_RIGHT] = self.edge_plane_num(grid, &gp, i, j, 1)?;
                }

                if self.facets.len() == MAX_FACETS {
                    return Err(Overflow);
                }

                if cur_gp[0] == cur_gp[1] {
                    if cur_gp[0] == -1 {
                        continue; // degenerate
                    }
                    let mut facet = BuildFacet::zeroed();
                    facet.surface_plane = cur_gp[0];
                    facet.num_borders = 4;
                    facet.border_planes[0] = borders[EN_TOP];
                    facet.border_planes[1] = borders[EN_RIGHT];
                    facet.border_planes[2] = borders[EN_BOTTOM];
                    facet.border_planes[3] = borders[EN_LEFT];
                    self.set_border_inward(&mut facet, grid, i, j, -1);
                    if let Some((w, bmins, bmaxs)) = self.validate_facet(&facet) {
                        self.finish_facet(facet, &w, bmins, bmaxs, add_bevels)?;
                    }
                } else {
                    // two separate triangles
                    let mut facet = BuildFacet::zeroed();
                    facet.surface_plane = cur_gp[0];
                    facet.num_borders = 3;
                    facet.border_planes[0] = borders[EN_TOP];
                    facet.border_planes[1] = borders[EN_RIGHT];
                    facet.border_planes[2] = cur_gp[1];
                    if facet.border_planes[2] == -1 {
                        facet.border_planes[2] = borders[EN_BOTTOM];
                        if facet.border_planes[2] == -1 {
                            facet.border_planes[2] = self.edge_plane_num(grid, &gp, i, j, 4)?;
                        }
                    }
                    self.set_border_inward(&mut facet, grid, i, j, 0);
                    if let Some((w, bmins, bmaxs)) = self.validate_facet(&facet) {
                        self.finish_facet(facet, &w, bmins, bmaxs, add_bevels)?;
                    }

                    if self.facets.len() == MAX_FACETS {
                        return Err(Overflow);
                    }
                    let mut facet = BuildFacet::zeroed();
                    facet.surface_plane = cur_gp[1];
                    facet.num_borders = 3;
                    facet.border_planes[0] = borders[EN_BOTTOM];
                    facet.border_planes[1] = borders[EN_LEFT];
                    facet.border_planes[2] = cur_gp[0];
                    if facet.border_planes[2] == -1 {
                        facet.border_planes[2] = borders[EN_TOP];
                        if facet.border_planes[2] == -1 {
                            facet.border_planes[2] = self.edge_plane_num(grid, &gp, i, j, 5)?;
                        }
                    }
                    self.set_border_inward(&mut facet, grid, i, j, 1);
                    if let Some((w, bmins, bmaxs)) = self.validate_facet(&facet) {
                        self.finish_facet(facet, &w, bmins, bmaxs, add_bevels)?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// `CM_GridPlane`.
fn grid_plane(grid_planes: &GridPlanes, i: usize, j: usize, tri: usize) -> i32 {
    let pair = grid_planes.get(i, j);
    let p = pair[tri];
    if p != -1 {
        return p;
    }
    // "should never happen" (WARNING: CM_GridPlane unresolvable) -> may still be -1
    pair[tri ^ 1]
}

/// `CM_PlaneFromPoints`.
fn plane_from_points(a: &V3, b: &V3, c: &V3) -> Option<[f32; 4]> {
    let d1: V3 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let d2: V3 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    let n = cross_dp(&d2, &d1);
    let mut plane = [n[0], n[1], n[2], 0.0_f32];
    if normalize_dp(&mut plane) == 0.0 {
        return None;
    }
    plane[3] = dot_dp(a, &plane) as f32;
    Some(plane)
}

/// `CM_PlaneEqual`: `Some(flipped)` when `plane` matches `p` (directly or inverted).
fn plane_equal(p: &PatchPlane, plane: &[f32; 4]) -> Option<bool> {
    #[inline]
    fn close(a: f32, b: f32, eps: f64) -> bool {
        f64::from((a - b).abs()) < eps
    }

    let a = &p.plane;
    if close(a[0], plane[0], NORMAL_EPSILON)
        && close(a[1], plane[1], NORMAL_EPSILON)
        && close(a[2], plane[2], NORMAL_EPSILON)
        && close(a[3], plane[3], DIST_EPSILON)
    {
        return Some(false);
    }

    let inv = negate4(*plane);
    if close(a[0], inv[0], NORMAL_EPSILON)
        && close(a[1], inv[1], NORMAL_EPSILON)
        && close(a[2], inv[2], NORMAL_EPSILON)
        && close(a[3], inv[3], DIST_EPSILON)
    {
        return Some(true);
    }

    None
}

/// `CM_SnapVector`.
fn snap_vector(normal: &mut V3) {
    for i in 0..3 {
        if f64::from((normal[i] - 1.0).abs()) < NORMAL_EPSILON {
            *normal = [0.0; 3];
            normal[i] = 1.0;
            break;
        }
        if f64::from((normal[i] - -1.0).abs()) < NORMAL_EPSILON {
            *normal = [0.0; 3];
            normal[i] = -1.0;
            break;
        }
    }
}

/// `VectorSubtract(vec3_origin, plane, plane); plane[3] = -plane[3];`
#[inline]
fn origin_minus(p: [f32; 4]) -> [f32; 4] {
    [0.0 - p[0], 0.0 - p[1], 0.0 - p[2], -p[3]]
}

/// `VectorNegate(plane, plane); plane[3] = -plane[3];`
#[inline]
fn negate4(p: [f32; 4]) -> [f32; 4] {
    [-p[0], -p[1], -p[2], -p[3]]
}
