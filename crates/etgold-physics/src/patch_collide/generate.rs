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

        // build a grid: points[i][j] = column i (width), row j (height)
        let mut grid = Grid {
            wrap_width: false,
            wrap_height: false,
            height,
            points: (0..width)
                .map(|i| {
                    (0..height)
                        .map(|j| {
                            let p = points[j * width + i];
                            [p.x, p.y, p.z]
                        })
                        .collect::<Vec<V3>>()
                })
                .collect::<Vec<Vec<V3>>>(),
        };

        // subdivide the grid
        grid.set_wrap_width();
        grid.subdivide_columns().ok()?;
        grid.remove_degenerate_columns();

        grid.transpose();

        grid.set_wrap_width();
        grid.subdivide_columns().ok()?;
        grid.remove_degenerate_columns();

        // ClearBounds / AddPointToBounds
        let mut mins: V3 = [99999.0; 3];
        let mut maxs: V3 = [-99999.0; 3];
        for column in &grid.points {
            for p in column {
                for k in 0..3 {
                    if p[k] < mins[k] {
                        mins[k] = p[k];
                    }
                    if p[k] > maxs[k] {
                        maxs[k] = p[k];
                    }
                }
            }
        }

        // generate a bsp tree for the surface
        let mut builder = Builder {
            planes: Vec::new(),
            facets: Vec::new(),
            vanilla: vanilla_patch_planes,
        };
        builder.patch_collide_from_grid(&grid, add_bevels).ok()?;

        // expand by one unit for epsilon purposes
        Some(Self {
            mins: Vec3::new(mins[0] - 1.0, mins[1] - 1.0, mins[2] - 1.0),
            maxs: Vec3::new(maxs[0] + 1.0, maxs[1] + 1.0, maxs[2] + 1.0),
            contents,
            surface_flags,
            planes: builder.planes,
            facets: builder.facets,
        })
    }
}

// Grid subdivision (`cGrid_t`).

/// `MAX_PATCH_PLANES` / `MAX_FACETS` / `MAX_GRID_SIZE` overflow (`Com_Error(ERR_DROP)`).
#[derive(Debug, Clone, Copy)]
struct Overflow;

/// `cGrid_t` with `points[i][j]` = column `i` (width), row `j` (height).
struct Grid {
    wrap_width: bool,
    wrap_height: bool,
    height: usize,
    points: Vec<Vec<V3>>,
}

impl Grid {
    #[inline]
    fn width(&self) -> usize {
        self.points.len()
    }

    /// `CM_SetGridWrapWidth`: wrap if the left and right columns are (nearly) equal.
    fn set_wrap_width(&mut self) {
        let w = self.width();
        let mut wrap = true;
        'rows: for i in 0..self.height {
            for j in 0..3 {
                let d = self.points[0][i][j] - self.points[w - 1][i][j];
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
        while i + 2 < self.width() {
            // points[i] interpolating, points[i + 1] approximating, points[i + 2] interpolating

            // first see if we can collapse the approximating column away
            let needs = (0..h).any(|j| {
                needs_subdivision(
                    &self.points[i][j],
                    &self.points[i + 1][j],
                    &self.points[i + 2][j],
                )
            });
            if !needs {
                // remove the column
                self.points.remove(i + 1);
                // go to the next curve segment
                i += 1;
                continue;
            }

            // the C grid is a fixed MAX_GRID_SIZE array; refuse to grow past it
            if self.width() + 2 > MAX_GRID_SIZE {
                return Err(Overflow);
            }

            // we need to subdivide the curve
            let mut c1 = Vec::with_capacity(h);
            let mut c2 = Vec::with_capacity(h);
            let mut c3 = Vec::with_capacity(h);
            for j in 0..h {
                let (o1, o2, o3) = subdivide(
                    &self.points[i][j],
                    &self.points[i + 1][j],
                    &self.points[i + 2][j],
                );
                c1.push(o1);
                c2.push(o2);
                c3.push(o3);
            }
            // column i + 1 is replaced, old column i + 2 becomes i + 4
            self.points[i + 1] = c1;
            self.points.insert(i + 2, c2);
            self.points.insert(i + 3, c3);

            // the new approximating point at i + 1 may need to be removed
            // or subdivided farther, so don't advance i
        }
        Ok(())
    }

    /// `CM_RemoveDegenerateColumns`: remove any column identical to its predecessor.
    fn remove_degenerate_columns(&mut self) {
        let h = self.height;
        let mut i = 0;
        while i + 1 < self.width() {
            let degenerate =
                (0..h).all(|j| compare_points(&self.points[i][j], &self.points[i + 1][j]));
            if degenerate {
                self.points.remove(i + 1);
                // check against the next column (same i)
            } else {
                i += 1;
            }
        }
    }

    /// `CM_TransposeGrid`.
    fn transpose(&mut self) {
        let w = self.width();
        let h = self.height;
        let mut transposed: Vec<Vec<V3>> = Vec::with_capacity(h);
        for j in 0..h {
            let mut column = Vec::with_capacity(w);
            for i in 0..w {
                column.push(self.points[i][j]);
            }
            transposed.push(column);
        }
        self.points = transposed;
        self.height = w;
        std::mem::swap(&mut self.wrap_width, &mut self.wrap_height);
    }
}

/// `CM_NeedsSubdivision`.
fn needs_subdivision(a: &V3, b: &V3, c: &V3) -> bool {
    let mut cmid = [0.0_f32; 3];
    let mut lmid = [0.0_f32; 3];
    for i in 0..3 {
        // calculate the linear midpoint
        lmid[i] = 0.5 * (a[i] + c[i]);
    }
    for i in 0..3 {
        // calculate the exact curve midpoint
        cmid[i] = 0.5 * (0.5 * (a[i] + b[i]) + 0.5 * (b[i] + c[i]));
    }
    // see if the curve is far enough away from the linear mid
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

/// Replacement for the file-static `planes` / `facets` arrays used during generation.
struct Builder {
    planes: Vec<PatchPlane>,
    facets: Vec<PatchFacet>,
    /// `CM_UseVanillaOptimization()`.
    vanilla: bool,
}

type GridPlanes = Vec<Vec<[i32; 2]>>;

impl Builder {
    /// `CM_FindPlane2`: returns `(plane index, flipped)`.
    fn find_plane2(&mut self, plane: &[f32; 4]) -> Result<(i32, bool), Overflow> {
        // see if the points are close enough to an existing plane
        for (i, existing) in self.planes.iter().enumerate() {
            if let Some(flipped) = plane_equal(existing, plane) {
                return Ok((i as i32, flipped));
            }
        }

        // add a new plane
        if self.planes.len() == MAX_PATCH_PLANES {
            return Err(Overflow);
        }
        self.planes.push(PatchPlane::new(*plane));
        Ok(((self.planes.len() - 1) as i32, false))
    }

    /// `CM_FindPlane`: returns `-1` for degenerate triangles.
    fn find_plane(&mut self, p1: &V3, p2: &V3, p3: &V3) -> Result<i32, Overflow> {
        let Some(plane) = plane_from_points(p1, p2, p3) else {
            return Ok(-1);
        };

        // see if the points are close enough to an existing plane
        for (i, existing) in self.planes.iter().enumerate() {
            let ep = &existing.plane;
            if dot(&plane, ep) < 0.0 {
                continue; // allow backwards planes?
            }

            let d = dot(p1, ep) - ep[3];
            if d < -PLANE_TRI_EPSILON || d > PLANE_TRI_EPSILON {
                continue;
            }

            let d = dot(p2, ep) - ep[3];
            if d < -PLANE_TRI_EPSILON || d > PLANE_TRI_EPSILON {
                continue;
            }

            let d = dot(p3, ep) - ep[3];
            if d < -PLANE_TRI_EPSILON || d > PLANE_TRI_EPSILON {
                continue;
            }

            // found it
            return Ok(i as i32);
        }

        // add a new plane
        if self.planes.len() == MAX_PATCH_PLANES {
            return Err(Overflow);
        }
        self.planes.push(PatchPlane::new(plane));
        Ok((self.planes.len() - 1) as i32)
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
        let g = &grid.points;
        // (p1, p2, triangle used for the up vector, pass p2 first to CM_FindPlane)
        let (p1, p2, tri, swapped) = match k {
            0 => (g[i][j], g[i + 1][j], 0, false),         // top border
            2 => (g[i][j + 1], g[i + 1][j + 1], 1, true),  // bottom border
            3 => (g[i][j], g[i][j + 1], 1, true),          // left border
            1 => (g[i + 1][j], g[i + 1][j + 1], 0, false), // right border
            4 => (g[i + 1][j + 1], g[i][j], 0, false),     // diagonal out of triangle 0
            5 => (g[i][j], g[i + 1][j + 1], 1, false),     // diagonal out of triangle 1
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
        let g = &grid.points;
        let (points, num_points): ([V3; 4], usize) = match which {
            -1 => ([g[i][j], g[i + 1][j], g[i + 1][j + 1], g[i][j + 1]], 4),
            0 => ([g[i][j], g[i + 1][j], g[i + 1][j + 1], [0.0; 3]], 3),
            _ => ([g[i + 1][j + 1], g[i][j + 1], g[i][j], [0.0; 3]], 3),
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
    /// Returns the clipped facet winding on success so [`Self::add_facet_bevels`] can reuse it
    /// directly without rebuilding it from scratch.
    fn validate_facet(&self, facet: &BuildFacet) -> Option<WindingBuf> {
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

        let w = w?; // winding was completely chopped away

        // see if the facet is unreasonably large
        let (bmins, bmaxs) = winding_bounds(&w);
        for j in 0..3 {
            if bmaxs[j] - bmins[j] > MAX_MAP_BOUNDS {
                return None; // we must be missing a plane
            }
            if bmins[j] >= MAX_MAP_BOUNDS {
                return None;
            }
            if bmaxs[j] <= -MAX_MAP_BOUNDS {
                return None;
            }
        }
        Some(w) // winding is fine
    }

    /// `CM_AddFacetBevels`.
    fn add_facet_bevels(&mut self, facet: &mut BuildFacet, w: &WindingBuf) -> Result<(), Overflow> {
        let surface = facet.surface_plane as usize;

        let (mins, maxs) = winding_bounds(w);

        // add the axial planes
        for axis in 0..3 {
            for dir in [-1_i32, 1] {
                let mut plane = [0.0_f32; 4];
                plane[axis] = dir as f32;
                plane[3] = if dir == 1 { maxs[axis] } else { -mins[axis] };

                // if it's the surface plane
                if plane_equal(&self.planes[surface], &plane).is_some() {
                    continue;
                }

                // see if the plane is already present
                let mut present = false;
                for i in 0..facet.num_borders {
                    let bp = &self.planes[facet.border_planes[i] as usize];
                    if !self.vanilla {
                        if plane_equal(bp, &plane).is_some() {
                            present = true;
                            break;
                        }
                    } else if dir > 0 {
                        // Vanilla ET behaviour, able to walk inside patch bevels on certain angles
                        if bp.plane[axis] >= 0.9999 {
                            present = true;
                            break;
                        }
                    } else if bp.plane[axis] <= -0.9999 {
                        present = true;
                        break;
                    }
                }

                if !present {
                    if facet.num_borders >= MAX_FACET_BORDERS {
                        // "CM_AddFacetBevels: ERROR - too many bevels"
                        continue;
                    }
                    let (num, flipped) = self.find_plane2(&plane)?;
                    let nb = facet.num_borders;
                    facet.border_planes[nb] = num;
                    facet.border_inward[nb] = flipped;
                    facet.num_borders += 1;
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
                    // construct a plane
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
                            break; // point in front
                        }
                        if d < f64::from(min_back) {
                            min_back = d as f32;
                        }
                    }
                    // if some point was at the front
                    if point_in_front {
                        continue;
                    }

                    // if no points at the back then the winding is on the bevel plane
                    if min_back > -0.1 {
                        break;
                    }

                    // if it's the surface plane
                    if plane_equal(&self.planes[surface], &plane).is_some() {
                        continue;
                    }
                    // see if the plane is already present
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
            return Ok(());
        }

        let nb = facet.num_borders;
        facet.border_planes[nb] = facet.surface_plane;
        facet.border_inward[nb] = true;
        facet.num_borders += 1;
        Ok(())
    }

    /// `CM_PatchCollideFromGrid`.
    fn patch_collide_from_grid(&mut self, grid: &Grid, add_bevels: bool) -> Result<(), Overflow> {
        self.planes.clear();
        self.facets.clear();

        let gw = grid.width();
        let gh = grid.height;
        if gw < 2 || gh < 2 {
            return Ok(());
        }
        let g = &grid.points;

        // find the planes for each triangle of the grid
        let mut gp: GridPlanes = vec![vec![[-1, -1]; gh - 1]; gw - 1];
        for i in 0..gw - 1 {
            for j in 0..gh - 1 {
                gp[i][j][0] = self.find_plane(&g[i][j], &g[i + 1][j], &g[i + 1][j + 1])?;
                gp[i][j][1] = self.find_plane(&g[i + 1][j + 1], &g[i][j + 1], &g[i][j])?;
            }
        }

        // create the borders for each facet
        for i in 0..gw - 1 {
            for j in 0..gh - 1 {
                let mut borders = [-1_i32; 4];
                if j > 0 {
                    borders[EN_TOP] = gp[i][j - 1][1];
                } else if grid.wrap_height {
                    borders[EN_TOP] = gp[i][gh - 2][1];
                }
                if borders[EN_TOP] == -1 || borders[EN_TOP] == gp[i][j][0] {
                    borders[EN_TOP] = self.edge_plane_num(grid, &gp, i, j, 0)?;
                }

                if j < gh - 2 {
                    borders[EN_BOTTOM] = gp[i][j + 1][0];
                } else if grid.wrap_height {
                    borders[EN_BOTTOM] = gp[i][0][0];
                }
                if borders[EN_BOTTOM] == -1 || borders[EN_BOTTOM] == gp[i][j][1] {
                    borders[EN_BOTTOM] = self.edge_plane_num(grid, &gp, i, j, 2)?;
                }

                if i > 0 {
                    borders[EN_LEFT] = gp[i - 1][j][0];
                } else if grid.wrap_width {
                    borders[EN_LEFT] = gp[gw - 2][j][0];
                }
                if borders[EN_LEFT] == -1 || borders[EN_LEFT] == gp[i][j][1] {
                    borders[EN_LEFT] = self.edge_plane_num(grid, &gp, i, j, 3)?;
                }

                if i < gw - 2 {
                    borders[EN_RIGHT] = gp[i + 1][j][1];
                } else if grid.wrap_width {
                    borders[EN_RIGHT] = gp[0][j][1];
                }
                if borders[EN_RIGHT] == -1 || borders[EN_RIGHT] == gp[i][j][0] {
                    borders[EN_RIGHT] = self.edge_plane_num(grid, &gp, i, j, 1)?;
                }

                if self.facets.len() == MAX_FACETS {
                    return Err(Overflow);
                }

                if gp[i][j][0] == gp[i][j][1] {
                    if gp[i][j][0] == -1 {
                        continue; // degenerate
                    }
                    let mut facet = BuildFacet::zeroed();
                    facet.surface_plane = gp[i][j][0];
                    facet.num_borders = 4;
                    facet.border_planes[0] = borders[EN_TOP];
                    facet.border_planes[1] = borders[EN_RIGHT];
                    facet.border_planes[2] = borders[EN_BOTTOM];
                    facet.border_planes[3] = borders[EN_LEFT];
                    self.set_border_inward(&mut facet, grid, i, j, -1);
                    if let Some(w) = self.validate_facet(&facet) {
                        if add_bevels {
                            self.add_facet_bevels(&mut facet, &w)?;
                        }
                        self.facets.push(facet.into_patch_facet());
                    }
                } else {
                    // two separate triangles
                    let mut facet = BuildFacet::zeroed();
                    facet.surface_plane = gp[i][j][0];
                    facet.num_borders = 3;
                    facet.border_planes[0] = borders[EN_TOP];
                    facet.border_planes[1] = borders[EN_RIGHT];
                    facet.border_planes[2] = gp[i][j][1];
                    if facet.border_planes[2] == -1 {
                        facet.border_planes[2] = borders[EN_BOTTOM];
                        if facet.border_planes[2] == -1 {
                            facet.border_planes[2] = self.edge_plane_num(grid, &gp, i, j, 4)?;
                        }
                    }
                    self.set_border_inward(&mut facet, grid, i, j, 0);
                    if let Some(w) = self.validate_facet(&facet) {
                        if add_bevels {
                            self.add_facet_bevels(&mut facet, &w)?;
                        }
                        self.facets.push(facet.into_patch_facet());
                    }

                    if self.facets.len() == MAX_FACETS {
                        return Err(Overflow);
                    }
                    let mut facet = BuildFacet::zeroed();
                    facet.surface_plane = gp[i][j][1];
                    facet.num_borders = 3;
                    facet.border_planes[0] = borders[EN_BOTTOM];
                    facet.border_planes[1] = borders[EN_LEFT];
                    facet.border_planes[2] = gp[i][j][0];
                    if facet.border_planes[2] == -1 {
                        facet.border_planes[2] = borders[EN_TOP];
                        if facet.border_planes[2] == -1 {
                            facet.border_planes[2] = self.edge_plane_num(grid, &gp, i, j, 5)?;
                        }
                    }
                    self.set_border_inward(&mut facet, grid, i, j, 1);
                    if let Some(w) = self.validate_facet(&facet) {
                        if add_bevels {
                            self.add_facet_bevels(&mut facet, &w)?;
                        }
                        self.facets.push(facet.into_patch_facet());
                    }
                }
            }
        }
        Ok(())
    }
}

/// `CM_GridPlane`.
fn grid_plane(grid_planes: &GridPlanes, i: usize, j: usize, tri: usize) -> i32 {
    let p = grid_planes[i][j][tri];
    if p != -1 {
        return p;
    }
    // "should never happen" (WARNING: CM_GridPlane unresolvable) -> may still be -1
    grid_planes[i][j][tri ^ 1]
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
