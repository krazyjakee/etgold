"""Building kit for Dublon Island enterable buildings (Blender).

Every structural piece is declared once and emitted as BOTH a visual box/hull and an identical
convex `col_*` piece, so collision hugs the visible mesh exactly (no see-through air) and players
and bullets behave cleanly. Details (frames, mullions, trims, furniture dressing) are visual
only; pieces flagged `lod="lod0"` (interiors, dressing) are dropped from LOD1.

Coordinates: id Tech 3 Z-up, 32 u = 1 m, origin on the ground at the footprint centre.
Doorways are cut >= 80 x 112 u, stairs use <= 16 u risers.
"""

from __future__ import annotations

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import dublon_kit as K  # noqa: E402,F401
from dublon_kit import Acc, Vector, prop_lib  # noqa: E402

from mathutils import Matrix  # noqa: E402

# Stock W:ET textures (VFS path only)
T_STUCCO = "textures/egypt_walls_sd/stucco01"  # whitewashed plaster
T_STUCCO_CREAM = "textures/egypt_walls_sd/stucco02"
T_CORRUGATED = "textures/miltary_wall/mroof_m01a"
T_TILE = "textures/tobruk_roof_sd/tobruk_roof2"
T_SHINGLE = "textures/town_roof/roof_c03a"
T_FLOOR = "textures/egypt_floor_sd/wood_c13"
T_SIDING = "textures/town_wood/wood_c01"
T_TIMBER = "textures/wood/wood_m13"
T_LOUVER = "textures/tobruk_windows_sd/tobruk_shutterbrown"
T_STEEL_DOOR = "textures/miltary_door/mdoor_m01b"
T_WOOD_DOOR = "textures/egypt_door_sd/siwa_door3"
T_STONE = "textures/town_wall/town_c38a"
T_BOARD = K.TEX_CONCRETE_BOARD
T_CONC = K.TEX_CONCRETE
T_DARK = K.TEX_DARK
T_RUST = K.TEX_RUST
T_STEEL = K.TEX_STEEL

UV_TILE = {T_STUCCO: 128.0, T_STUCCO_CREAM: 128.0, T_CORRUGATED: 96.0, T_TILE: 96.0, T_SHINGLE: 96.0,
           T_FLOOR: 96.0, T_SIDING: 96.0, T_TIMBER: 64.0, T_LOUVER: 48.0, T_STEEL_DOOR: 112.0,
           T_WOOD_DOOR: 112.0, T_STONE: 128.0, T_BOARD: 128.0, T_CONC: 128.0, T_DARK: 64.0,
           T_RUST: 64.0, T_STEEL: 64.0}

# Enterable-building foundation skirt depth (validate_prop.py wants <= -16 u, |min_z| <= 32 u).
SKIRT_Z = -32.0
# Distance a lower-priority face is pushed proud when two differently-textured box faces would
# otherwise share a plane (validate_prop.py flags coplanar overlaps within 0.25 u).
COPLANAR_OFFSET = 2.0


class BB:
    """Declarative building accumulator."""

    def __init__(self, lod1: bool, extra_mats: dict | None = None):
        self.lod1 = lod1
        self.items = []  # (mat, kind, geom, col, clip, lod)
        self.m = K.Mats()
        self.extra = extra_mats or {}
        self.ncol = 0

    # ---------------- primitives ----------------
    def box(self, mat, lo, hi, col: str | None = "", clip=False, lod="both", bevel=0.0):
        lo = [min(a, b) for a, b in zip(lo, hi)]
        hi = [max(a, b) for a, b in zip(lo, hi)]
        if min(h - l for l, h in zip(lo, hi)) < 0.25:
            return
        self.items.append((mat, "box", (tuple(lo), tuple(hi), bevel), col, clip, lod))

    def hull(self, mat, pts, col: str | None = "", clip=False, lod="both"):
        self.items.append((mat, "hull", [tuple(p) for p in pts], col, clip, lod))

    def cyl(self, mat, p0, p1, r0, r1=None, seg=12, col: str | None = None, lod="both"):
        self.items.append((mat, "cyl", (tuple(p0), tuple(p1), r0, r0 if r1 is None else r1, seg), col, False, lod))

    def mbox(self, mat, lo, hi, m: Matrix, col: str | None = "", lod="both"):
        pts = [m @ Vector((x, y, z)) for x in (lo[0], hi[0]) for y in (lo[1], hi[1]) for z in (lo[2], hi[2])]
        self.hull(mat, pts, col=col, lod=lod)

    # ---------------- composites ----------------
    def wall(self, mat, axis, a0, a1, cross, t, z0, z1, openings=(), col="", lod="both",
             frame=None, frame_lod="lod0"):
        """Wall along `axis` ('x' or 'y') from a0..a1 centred on `cross`, thickness t, z0..z1,
        with rectangular openings [(b0, b1, zlo, zhi)] in along-coordinates."""
        cuts = {a0, a1}
        for o in openings:
            cuts.add(max(a0, min(a1, o[0])))
            cuts.add(max(a0, min(a1, o[1])))
        cuts = sorted(cuts)
        for u0, u1 in zip(cuts[:-1], cuts[1:]):
            if u1 - u0 < 0.25:
                continue
            mid = (u0 + u1) / 2
            ranges = [(z0, z1)]
            for (b0, b1, zl, zh) in openings:
                if b0 <= mid <= b1:
                    nr = []
                    for (za, zb) in ranges:
                        if zh <= za or zl >= zb:
                            nr.append((za, zb))
                            continue
                        if zl > za:
                            nr.append((za, zl))
                        if zh < zb:
                            nr.append((zh, zb))
                    ranges = nr
            for (za, zb) in ranges:
                if zb - za < 0.25:
                    continue
                if axis == "x":
                    self.box(mat, (u0, cross - t / 2, za), (u1, cross + t / 2, zb), col=col, lod=lod)
                else:
                    self.box(mat, (cross - t / 2, u0, za), (cross + t / 2, u1, zb), col=col, lod=lod)
        if frame:
            for (b0, b1, zl, zh) in openings:
                self.opening_frame(frame, axis, b0, b1, zl, zh, cross, t, sill=zl > z0 + 1, lod=frame_lod,
                                   header=zh < z1 - 0.25)

    def opening_frame(self, mat, axis, b0, b1, zl, zh, cross, t, sill=True, lod="lod0", w=4.0, header=True):
        def B(u0, u1, za, zb, d=t + 2.0):
            if axis == "x":
                self.box(mat, (u0, cross - d / 2, za), (u1, cross + d / 2, zb), col=None, lod=lod)
            else:
                self.box(mat, (cross - d / 2, u0, za), (cross + d / 2, u1, zb), col=None, lod=lod)
        B(b0 - w, b0, zl, zh)
        B(b1, b1 + w, zl, zh)
        if header:  # (no header when the opening runs up to the wall top / roof underside)
            B(b0 - w, b1 + w, zh, zh + w)
        if sill:
            B(b0 - w - 2, b1 + w + 2, zl - 3, zl, d=t + 6.0)

    def slab(self, mat, x0, x1, y0, y1, z0, z1, holes=(), col="", lod="both"):
        """Rectangular slab with rectangular holes (split into strips)."""
        xs = sorted({x0, x1, *[h[0] for h in holes], *[h[1] for h in holes]})
        for u0, u1 in zip(xs[:-1], xs[1:]):
            mid = (u0 + u1) / 2
            ys = [(y0, y1)]
            for (hx0, hx1, hy0, hy1) in holes:
                if hx0 <= mid <= hx1:
                    nr = []
                    for (a, b) in ys:
                        if hy1 <= a or hy0 >= b:
                            nr.append((a, b))
                            continue
                        if hy0 > a:
                            nr.append((a, hy0))
                        if hy1 < b:
                            nr.append((hy1, b))
                    ys = nr
            for (a, b) in ys:
                self.box(mat, (u0, a, z0), (u1, b, z1), col=col, lod=lod)

    def stairs(self, mat, x, y, z_bottom, z_top, direction, width, tread=18.0, col="", lod="both",
               max_riser=15.5):
        """Straight stair climbing from (x, y, z_bottom) toward `direction` ('+x','-x','+y','-y').
        Stacked solid blocks; returns the horizontal end coordinate of the top step."""
        rise = z_top - z_bottom
        n = max(1, math.ceil(rise / max_riser))
        r = rise / n
        sgn = 1 if direction[0] == "+" else -1
        ax = direction[1]
        for k in range(n):
            a0 = sgn * k * tread
            a1 = sgn * (k + 1) * tread
            zt = z_bottom + r * (k + 1)
            if ax == "x":
                self.box(mat, (x + min(a0, a1), y - width / 2, z_bottom - 2), (x + max(a0, a1), y + width / 2, zt), col=col, lod=lod)
            else:
                self.box(mat, (x - width / 2, y + min(a0, a1), z_bottom - 2), (x + width / 2, y + max(a0, a1), zt), col=col, lod=lod)
        return (x if ax == "y" else x + sgn * n * tread), (y if ax == "x" else y + sgn * n * tread)

    def entry_steps(self, mat, x, y, z_floor, direction, width, tread=16.0, col="", lod="both"):
        """Solid steps descending from a raised floor edge at (x, y) outward along `direction`
        (risers <= 15.5 u). Block k (k = 0 next to the floor) has its top at z_floor - r(k+1);
        every block runs down to the foundation skirt depth so steps never float on slopes."""
        n = max(1, math.ceil(z_floor / 15.5))
        r = z_floor / n
        sgn = 1 if direction[0] == "+" else -1
        ax = direction[1]
        for k in range(n - 1):
            a0, a1 = sgn * k * tread, sgn * (k + 1) * tread
            top = z_floor - r * (k + 1)
            if ax == "x":
                self.box(mat, (x + min(a0, a1), y - width / 2, SKIRT_Z), (x + max(a0, a1), y + width / 2, top), col=col, lod=lod)
            else:
                self.box(mat, (x - width / 2, y + min(a0, a1), SKIRT_Z), (x + width / 2, y + max(a0, a1), top), col=col, lod=lod)

    def foundation(self, mat, x0, x1, y0, y1, z_top, z_bot=None, col=""):
        """Solid opaque plinth/foundation block from the skirt depth (default -32 u) up to
        `z_top` under the whole footprint (matching solid collision): the building never floats
        on sloped terrain and terrain can never poke up through the raised ground floor."""
        self.box(mat, (x0, y0, SKIRT_Z if z_bot is None else z_bot), (x1, y1, z_top), col=col)

    def hip_roof(self, mat, x0, x1, y0, y1, z_eave, z_ridge, col="", gable_mat=None):
        """Solid convex hip roof (ridge along the longer axis)."""
        dx, dy = x1 - x0, y1 - y0
        if dx >= dy:
            inset = dy / 2
            ridge = [((x0 + inset), (y0 + y1) / 2, z_ridge), ((x1 - inset), (y0 + y1) / 2, z_ridge)]
        else:
            inset = dx / 2
            ridge = [((x0 + x1) / 2, (y0 + inset), z_ridge), ((x0 + x1) / 2, (y1 - inset), z_ridge)]
        pts = [(x0, y0, z_eave), (x1, y0, z_eave), (x1, y1, z_eave), (x0, y1, z_eave)] + ridge
        self.hull(mat, pts, col=col)

    def gable_roof(self, mat, x0, x1, y0, y1, z_eave, z_ridge, axis="x", col="", end_mat=None, end_inset=0.0):
        """Solid convex gable roof prism; ridge along `axis`. Optional gable-end wall triangles."""
        if axis == "x":
            ym = (y0 + y1) / 2
            pts = [(x, y, z_eave) for x in (x0, x1) for y in (y0, y1)] + [(x0, ym, z_ridge), (x1, ym, z_ridge)]
        else:
            xm = (x0 + x1) / 2
            pts = [(x, y, z_eave) for x in (x0, x1) for y in (y0, y1)] + [(xm, y0, z_ridge), (xm, y1, z_ridge)]
        self.hull(mat, pts, col=col)
        if end_mat:
            e = end_inset
            if axis == "x":
                for xe, s in ((x0 + e, -1), (x1 - e, 1)):
                    zb = z_eave + COPLANAR_OFFSET  # base lifted off the roof underside plane
                    self.hull(end_mat, [(xe + s * 0.6, y0 + 6, zb), (xe + s * 0.6, y1 - 6, zb), (xe + s * 0.6, ym, z_ridge - 6),
                                        (xe - s * 2, y0 + 6, zb), (xe - s * 2, y1 - 6, zb), (xe - s * 2, ym, z_ridge - 6)],
                              col=None, lod="lod0")
            else:
                for ye, s in ((y0 + e, -1), (y1 - e, 1)):
                    zb = z_eave + COPLANAR_OFFSET
                    self.hull(end_mat, [(x0 + 6, ye + s * 0.6, zb), (x1 - 6, ye + s * 0.6, zb), (xm, ye + s * 0.6, z_ridge - 6),
                                        (x0 + 6, ye - s * 2, zb), (x1 - 6, ye - s * 2, zb), (xm, ye - s * 2, z_ridge - 6)],
                              col=None, lod="lod0")

    def rail(self, mat, p0, p1, z0, h, post_every=48.0, col_clip=True, lod="both", post_w=4.0):
        """Balustrade/handrail from p0 to p1 (XY) standing on z0: posts + top rail + mid rail.
        Collision: one movement-only clip box (bullets pass through the balusters)."""
        p0, p1 = Vector((p0[0], p0[1], z0)), Vector((p1[0], p1[1], z0))
        d = p1 - p0
        L = d.length
        n = max(1, int(L // post_every))
        for k in range(n + 1):
            p = p0 + d * (k / n)
            self.box(mat, (p.x - post_w / 2, p.y - post_w / 2, z0), (p.x + post_w / 2, p.y + post_w / 2, z0 + h), col=None, lod=lod)
        up = Vector((0, 0, 1))
        # rails butt into the end posts (trimmed by half a post width) so perpendicular runs
        # meeting at a corner post never overlap on the same horizontal plane
        trim = d.normalized() * (post_w / 2)
        for zz in (h - 2, h * 0.5):
            a, b = p0 + trim + up * zz, p1 - trim + up * zz
            self.items.append((mat, "prism", (tuple(a), tuple(b), 4.0, 3.0), None, False, lod))
        if col_clip:
            lo = (min(p0.x, p1.x) - 3, min(p0.y, p1.y) - 3, z0)
            hi = (max(p0.x, p1.x) + 3, max(p0.y, p1.y) + 3, z0 + h + 8)
            self.items.append((None, "colbox", (lo, hi), "", True, "both"))

    def post(self, mat, x, y, z0, z1, w=8.0, col="wood", lod="both", bevel=0.0):
        self.box(mat, (x - w / 2, y - w / 2, z0), (x + w / 2, y + w / 2, z1), col=col, lod=lod, bevel=bevel)

    # ---------------- anti Z-fighting ----------------
    def _resolve_coplanar(self) -> dict[int, list[tuple[list[float], list[float]]]]:
        """Visual-only box extents with zero coplanar cross-material overlaps.

        Two boxes of different materials whose same-facing faces lie on one plane (a jamb in
        the wall's cut face, a header under the wall above an opening, a sill on the wall below,
        a plinth flush with the wall face, a trim on a slab edge...) flicker in-engine. For each
        such pair the lower-priority box (visual-only detail before structure, then the smaller
        face) has that face pushed COPLANAR_OFFSET proud (grown outward); bottom faces that
        would drop below the skirt depth are pulled in instead. Iterates until stable.
        Collision keeps the authored extents (items are not modified)."""
        idxs = [i for i, it in enumerate(self.items)
                if it[1] == "box" and not (self.lod1 and it[5] == "lod0")]
        vis = {i: [list(self.items[i][2][0]), list(self.items[i][2][1])] for i in idxs}
        prio = {i: (0 if self.items[i][3] is None else 1) for i in idxs}
        oth = {0: (1, 2), 1: (0, 2), 2: (0, 1)}
        for _ in range(12):
            planes: dict[tuple[int, int, int], list[int]] = {}
            for i in idxs:
                lo, hi = vis[i]
                for a in range(3):
                    planes.setdefault((a, -1, round(lo[a] * 2)), []).append(i)
                    planes.setdefault((a, 1, round(hi[a] * 2)), []).append(i)
            moves: set[tuple[int, int, int]] = set()
            for (a, s, k), members in planes.items():
                cand = members + planes.get((a, s, k + 1), [])
                if len({self.items[i][0] for i in cand}) < 2:
                    continue
                b0, b1 = oth[a]
                for ii, i in enumerate(cand):
                    for j in cand[ii + 1:]:
                        if i == j or self.items[i][0] == self.items[j][0]:
                            continue
                        lo_i, hi_i = vis[i]
                        lo_j, hi_j = vis[j]
                        fi = lo_i[a] if s < 0 else hi_i[a]
                        fj = lo_j[a] if s < 0 else hi_j[a]
                        if abs(fi - fj) > 0.3:
                            continue
                        o0 = min(hi_i[b0], hi_j[b0]) - max(lo_i[b0], lo_j[b0])
                        o1 = min(hi_i[b1], hi_j[b1]) - max(lo_i[b1], lo_j[b1])
                        if o0 <= 1.0 or o1 <= 1.0:
                            continue
                        area_i = (hi_i[b0] - lo_i[b0]) * (hi_i[b1] - lo_i[b1])
                        area_j = (hi_j[b0] - lo_j[b0]) * (hi_j[b1] - lo_j[b1])
                        victim = i if (prio[i], area_i, -i) < (prio[j], area_j, -j) else j
                        moves.add((victim, a, s))
            if not moves:
                break
            for (v, a, s) in moves:
                lo, hi = vis[v]
                if s > 0:
                    hi[a] += COPLANAR_OFFSET
                elif a == 2 and lo[a] - COPLANAR_OFFSET < SKIRT_Z - 0.01:
                    lo[a] += COPLANAR_OFFSET  # never sink below the foundation skirt depth
                else:
                    lo[a] -= COPLANAR_OFFSET
        return self._split_floor_planes(vis, prio)

    def _split_floor_planes(self, vis, prio) -> dict[int, list[tuple[list[float], list[float]]]]:
        """Zero overlapping boxes on any horizontal plane, SAME material included.

        Two boxes whose tops (or bottoms) lie within 0.5 u of each other and overlap in XY by
        more than 1 u (a floor slab over a plinth, the top stair tread under the landing slab,
        a porch over a foundation...) render two coincident floor surfaces that flicker even
        when they share a texture. The lower-priority box (visual-only detail first, then the
        smaller footprint) is cut into butt-jointed pieces: full-height pieces outside the
        other box's footprint, and inside it only the part below (top conflict) / above (bottom
        conflict) the other box. Floors stay flush (no proud lips), UVs are world-space so the
        cuts are seamless, and collision keeps the authored extents. Returns per-item pieces."""
        pieces = {i: [(list(lo), list(hi))] for i, (lo, hi) in vis.items()}

        def xy_area(lo, hi):
            return (hi[0] - lo[0]) * (hi[1] - lo[1])

        def split(piece, other, s):
            (plo, phi), (olo, ohi) = piece, other
            out = []
            ix0, ix1 = max(plo[0], olo[0]), min(phi[0], ohi[0])
            iy0, iy1 = max(plo[1], olo[1]), min(phi[1], ohi[1])
            # full-height remainder outside the other box's footprint (up to 4 rectangles)
            for (x0, x1, y0, y1) in ((plo[0], ix0, plo[1], phi[1]), (ix1, phi[0], plo[1], phi[1]),
                                     (ix0, ix1, plo[1], iy0), (ix0, ix1, iy1, phi[1])):
                if x1 - x0 >= 0.25 and y1 - y0 >= 0.25:
                    out.append(([x0, y0, plo[2]], [x1, y1, phi[2]]))
            # inside the footprint: keep only what the other box does not occupy
            if s > 0:
                z0, z1 = plo[2], min(phi[2], olo[2])
            else:
                z0, z1 = max(plo[2], ohi[2]), phi[2]
            if z1 - z0 >= 0.25:
                out.append(([ix0, iy0, z0], [ix1, iy1, z1]))
            return out

        for _ in range(24):
            planes: dict[tuple[int, int], list[tuple[int, int]]] = {}
            for i, plist in pieces.items():
                for pi, (lo, hi) in enumerate(plist):
                    planes.setdefault((-1, round(lo[2] * 2)), []).append((i, pi))
                    planes.setdefault((1, round(hi[2] * 2)), []).append((i, pi))
            cuts: dict[tuple[int, int], tuple] = {}
            for (s, k), members in planes.items():
                cand = members + planes.get((s, k + 1), [])
                for ci, (i, pi) in enumerate(cand):
                    for (j, pj) in cand[ci + 1:]:
                        if i == j:
                            continue
                        lo_i, hi_i = pieces[i][pi]
                        lo_j, hi_j = pieces[j][pj]
                        fi = lo_i[2] if s < 0 else hi_i[2]
                        fj = lo_j[2] if s < 0 else hi_j[2]
                        if abs(fi - fj) >= 0.5:
                            continue
                        ox = min(hi_i[0], hi_j[0]) - max(lo_i[0], lo_j[0])
                        oy = min(hi_i[1], hi_j[1]) - max(lo_i[1], lo_j[1])
                        if ox <= 0.25 or oy <= 0.25 or ox * oy <= 0.5:
                            continue
                        if (prio[i], xy_area(lo_i, hi_i), -i) < (prio[j], xy_area(lo_j, hi_j), -j):
                            vic, oth_box = (i, pi), (lo_j, hi_j)
                        else:
                            vic, oth_box = (j, pj), (lo_i, hi_i)
                        if vic not in cuts:
                            cuts[vic] = (oth_box, s)
            if not cuts:
                break
            for i in {v[0] for v in cuts}:
                new_list = []
                for pi, piece in enumerate(pieces[i]):
                    if (i, pi) in cuts:
                        oth_box, s = cuts[(i, pi)]
                        new_list.extend(split(piece, oth_box, s))
                    else:
                        new_list.append(piece)
                pieces[i] = new_list
        return pieces

    # ---------------- emission ----------------
    def emit(self, collide: bool):
        accs: dict[str, Acc] = {}
        manifest = self.m
        vis = self._resolve_coplanar()

        def acc_for(mat):
            if mat not in accs:
                if mat in self.extra:
                    material = self.extra[mat]
                else:
                    material = manifest.vfs(mat)
                accs[mat] = Acc(mat.replace("/", "_"), material, units_per_tile=UV_TILE.get(mat, 96.0))
            return accs[mat]

        for idx, (mat, kind, g, col, clip, lod) in enumerate(self.items):
            if self.lod1 and lod == "lod0":
                continue
            if kind == "colbox":
                if collide and not self.lod1:
                    lo, hi = g
                    self._col_box(lo, hi, col, clip)
                continue
            a = acc_for(mat)
            if kind == "box":
                lo, hi, bevel = g
                parts = vis[idx]
                for (vlo, vhi) in parts:  # split pieces butt edge-to-edge: no bevel seams
                    a.box([(p + q) / 2 for p, q in zip(vlo, vhi)], [q - p for p, q in zip(vlo, vhi)],
                          bevel=0.0 if (self.lod1 or len(parts) > 1) else bevel)
                if collide and col is not None and not self.lod1:
                    self._col_box(lo, hi, col, clip)
            elif kind == "hull":
                a.hull(g)
                if collide and col is not None and not self.lod1:
                    self.ncol += 1
                    prop_lib.add_col_hull(f"h{self.ncol}", g, surface=col, clip=clip)
            elif kind == "cyl":
                p0, p1, r0, r1, seg = g
                a.cyl(p0, p1, r0, r1, seg=max(6, seg // 2) if self.lod1 else seg)
                if collide and col is not None and not self.lod1:
                    v0, v1 = Vector(p0), Vector(p1)
                    dd = (v1 - v0).normalized()
                    n1 = dd.cross(Vector((0, 0, 1)) if abs(dd.z) < 0.9 else Vector((1, 0, 0))).normalized()
                    n2 = dd.cross(n1)
                    pts = [v + (n1 * math.cos(t) + n2 * math.sin(t)) * r for v, r in ((v0, r0), (v1, r1))
                           for t in (j * 2 * math.pi / 8 for j in range(8))]
                    self.ncol += 1
                    prop_lib.add_col_hull(f"c{self.ncol}", pts, surface=col, clip=clip)
            elif kind == "prism":
                p0, p1, w, d = g
                a.prism(p0, p1, w, d)
        for a in accs.values():
            K.link_acc(a, sharp_deg=30.0, outward=True)

    def _col_box(self, lo, hi, col, clip):
        self.ncol += 1
        prop_lib.add_col_box(f"b{self.ncol}", [(p + q) / 2 for p, q in zip(lo, hi)],
                             [q - p for p, q in zip(lo, hi)], surface=col or "", clip=clip)
