"""Small BMesh accumulator kit for procedural ETGold props (Blender 4.x/5.x).

Builds every part of one material into a single BMesh so each prop exports a handful of
primitives (one per material), then links it with tri-planar box UVs (`prop_lib.apply_box_uv`)
or keeps hand-authored UVs (foliage cards, signs, panels).

All coordinates are id Tech 3 Z-up (32 units = 1 m), origin on the ground at the footprint
centre. Used by the Iron Valley hedgerow / objective props (`maps/iron_valley/props/*`).
"""

from __future__ import annotations

import math
from typing import Iterable, Sequence

import bmesh
import bpy
from mathutils import Euler, Matrix, Vector

import blender_prop_lib as prop_lib


def hash01(*vals: float) -> float:
    """Deterministic pseudo-random value in [0, 1) from a few numbers (no global RNG state)."""
    h = 0x811C9DC5
    for v in vals:
        iv = int(round(v * 997.0)) & 0xFFFFFFFF
        for _ in range(4):
            h ^= iv & 0xFF
            h = (h * 0x01000193) & 0xFFFFFFFF
            iv >>= 8
    h ^= h >> 15
    h = (h * 0x2C1B3C6D) & 0xFFFFFFFF
    h ^= h >> 12
    return (h & 0xFFFFFF) / float(0x1000000)


def frame_from_axis(z_axis: Vector, up_hint: Vector | None = None) -> Matrix:
    """3x3 rotation whose local +Z points along `z_axis`."""
    z = z_axis.normalized()
    ref = up_hint if up_hint is not None else Vector((0.0, 0.0, 1.0))
    if abs(z.dot(ref.normalized())) > 0.96:
        ref = Vector((1.0, 0.0, 0.0)) if abs(z.x) < 0.9 else Vector((0.0, 1.0, 0.0))
    x = ref.cross(z).normalized()
    y = z.cross(x).normalized()
    m = Matrix.Identity(3)
    m[0][0], m[1][0], m[2][0] = x.x, x.y, x.z
    m[0][1], m[1][1], m[2][1] = y.x, y.y, y.z
    m[0][2], m[1][2], m[2][2] = z.x, z.y, z.z
    return m


def rot_deg(rx: float = 0.0, ry: float = 0.0, rz: float = 0.0) -> Matrix:
    return Euler((math.radians(rx), math.radians(ry), math.radians(rz)), "XYZ").to_matrix().to_4x4()


class Acc:
    """One-material BMesh accumulator."""

    def __init__(self, name: str, material: bpy.types.Material, *, units_per_tile: float = 64.0, box_uv: bool = True):
        self.name = name
        self.material = material
        self.units_per_tile = units_per_tile
        self.box_uv = box_uv
        self.bm = bmesh.new()
        self.uv = self.bm.loops.layers.uv.verify()

    # -- low level -------------------------------------------------------------------------
    def _append(self, src: bmesh.BMesh, matrix: Matrix) -> None:
        bmesh.ops.transform(src, matrix=matrix, verts=src.verts)
        src_uv = src.loops.layers.uv.active
        vmap = {v: self.bm.verts.new(v.co) for v in src.verts}
        for f in src.faces:
            try:
                nf = self.bm.faces.new([vmap[v] for v in f.verts])
            except ValueError:
                continue
            nf.smooth = f.smooth
            if src_uv is not None:
                for l_new, l_old in zip(nf.loops, f.loops):
                    l_new[self.uv].uv = l_old[src_uv].uv
        src.free()

    def poly(self, pts: Sequence[Sequence[float]], uvs: Sequence[Sequence[float]] | None = None, *, smooth: bool = False):
        verts = [self.bm.verts.new(Vector(p)) for p in pts]
        try:
            f = self.bm.faces.new(verts)
        except ValueError:
            return None
        f.smooth = smooth
        if uvs is not None:
            for loop, uv in zip(f.loops, uvs):
                loop[self.uv].uv = uv
        return f

    # -- primitives ------------------------------------------------------------------------
    def box(self, center, size, *, rot: Sequence[float] = (0.0, 0.0, 0.0), matrix: Matrix | None = None, bevel: float = 0.0) -> None:
        tmp = bmesh.new()
        bmesh.ops.create_cube(tmp, size=1.0)
        bmesh.ops.transform(tmp, matrix=Matrix.Diagonal((size[0], size[1], size[2], 1.0)), verts=tmp.verts)
        if bevel > 0.0:
            bmesh.ops.bevel(tmp, geom=list(tmp.edges), offset=float(bevel), segments=1, affect="EDGES", clamp_overlap=True)
        m = Matrix.Translation(Vector(center)) @ rot_deg(*rot)
        if matrix is not None:
            m = matrix @ m
        self._append(tmp, m)

    def box_minmax(self, lo, hi, **kw) -> None:
        c = [(a + b) * 0.5 for a, b in zip(lo, hi)]
        s = [abs(b - a) for a, b in zip(lo, hi)]
        self.box(c, s, **kw)

    def prism(self, p0, p1, w: float, d: float | None = None, *, up: Vector | None = None) -> None:
        p0, p1 = Vector(p0), Vector(p1)
        axis = p1 - p0
        length = axis.length
        if length < 1e-4:
            return
        tmp = bmesh.new()
        bmesh.ops.create_cube(tmp, size=1.0)
        bmesh.ops.transform(tmp, matrix=Matrix.Diagonal((w, d if d is not None else w, length, 1.0)), verts=tmp.verts)
        m = Matrix.Translation((p0 + p1) * 0.5) @ frame_from_axis(axis, up).to_4x4()
        self._append(tmp, m)

    def cyl(self, p0, p1, r0: float, r1: float | None = None, *, seg: int = 8, caps: bool = True) -> None:
        p0, p1 = Vector(p0), Vector(p1)
        axis = p1 - p0
        length = axis.length
        if length < 1e-4:
            return
        tmp = bmesh.new()
        bmesh.ops.create_cone(
            tmp, cap_ends=caps, cap_tris=False, segments=int(seg), radius1=float(r0),
            radius2=float(r0 if r1 is None else r1), depth=float(length),
        )
        for f in tmp.faces:
            f.smooth = len(f.verts) == 4
        m = Matrix.Translation((p0 + p1) * 0.5) @ frame_from_axis(axis).to_4x4()
        self._append(tmp, m)

    def sphere(self, center, radius: float, *, scale=(1.0, 1.0, 1.0), seg: int = 8, rings: int = 5) -> None:
        tmp = bmesh.new()
        bmesh.ops.create_uvsphere(tmp, u_segments=seg, v_segments=rings, radius=radius)
        for f in tmp.faces:
            f.smooth = True
        m = Matrix.Translation(Vector(center)) @ Matrix.Diagonal((scale[0], scale[1], scale[2], 1.0))
        self._append(tmp, m)

    def hull(self, points: Iterable[Sequence[float]], *, matrix: Matrix | None = None) -> None:
        tmp = bmesh.new()
        for p in points:
            tmp.verts.new(Vector(p))
        res = bmesh.ops.convex_hull(tmp, input=list(tmp.verts))
        # drop interior/unused geometry left by convex_hull
        junk = {v for v in list(res.get("geom_interior", [])) + list(res.get("geom_unused", [])) if isinstance(v, bmesh.types.BMVert)}
        if junk:
            bmesh.ops.delete(tmp, geom=list(junk), context="VERTS")
        self._append(tmp, matrix if matrix is not None else Matrix.Identity(4))

    def card(self, center, right: Vector, up: Vector, w: float, h: float, uv_rect=(0.0, 0.0, 1.0, 1.0), *, bend: float = 0.0) -> None:
        """Alpha card: quad centred at `center` spanning `right`*w and `up`*h (bottom edge = v0)."""
        c, r, u = Vector(center), right.normalized(), up.normalized()
        n = r.cross(u).normalized()
        u0, v0, u1, v1 = uv_rect
        hw, hh = w * 0.5, h * 0.5
        if bend <= 0.0:
            self.poly(
                [c - r * hw - u * hh, c + r * hw - u * hh, c + r * hw + u * hh, c - r * hw + u * hh],
                [(u0, v0), (u1, v0), (u1, v1), (u0, v1)],
                smooth=True,
            )
            return
        # 2x1 bent card (centre column pushed out along normal)
        pts = [c - r * hw - u * hh, c - u * hh + n * bend, c + r * hw - u * hh,
               c + r * hw + u * hh, c + u * hh + n * bend, c - r * hw + u * hh]
        um = (u0 + u1) * 0.5
        self.poly([pts[0], pts[1], pts[4], pts[5]], [(u0, v0), (um, v0), (um, v1), (u0, v1)], smooth=True)
        self.poly([pts[1], pts[2], pts[3], pts[4]], [(um, v0), (u1, v0), (u1, v1), (um, v1)], smooth=True)

    # -- output ----------------------------------------------------------------------------
    def is_empty(self) -> bool:
        return len(self.bm.faces) == 0

    def link(self) -> bpy.types.Object | None:
        if self.is_empty():
            self.bm.free()
            return None
        obj = prop_lib._link_mesh_object(self.name, self.bm, self.material)
        if self.box_uv:
            prop_lib.apply_box_uv(obj, units_per_tile=self.units_per_tile)
        return obj


def col_box_minmax(label: str, lo, hi, *, surface: str = "", rot_z: float = 0.0) -> None:
    """Axis-aligned (optionally yaw-rotated about its centre) convex collision box."""
    c = [(a + b) * 0.5 for a, b in zip(lo, hi)]
    s = [abs(b - a) for a, b in zip(lo, hi)]
    prop_lib.add_col_box(label, center=c, size=s, surface=surface, rotation_deg=(0.0, 0.0, rot_z))


# ------------------------------------------------------------------------------------------
# Broadleaf crowns: billboard-cloud lobes on a cluster of ellipsoids (oak / beech / lime)
# ------------------------------------------------------------------------------------------


def _fib_dirs(n: int, seed: float) -> list[Vector]:
    golden = math.pi * (3.0 - math.sqrt(5.0))
    out = []
    for i in range(n):
        z = 1.0 - 2.0 * (i + 0.5) / n
        r = math.sqrt(max(0.0, 1.0 - z * z))
        a = golden * i + seed * 2.1
        out.append(Vector((math.cos(a) * r, math.sin(a) * r, z)))
    return out


def _inside_any(p: Vector, clusters, skip: int, shrink: float) -> bool:
    for j, (c, rad) in enumerate(clusters):
        if j == skip:
            continue
        d = p - Vector(c)
        q = (d.x / (rad[0] * shrink)) ** 2 + (d.y / (rad[1] * shrink)) ** 2 + (d.z / (rad[2] * shrink)) ** 2
        if q < 1.0:
            return True
    return False


def crown_card(bm: bmesh.BMesh, uv_layer, center: Vector, normal: Vector, size_w: float, size_h: float,
               uv_rect, *, roll: float = 0.0, bulge: float = 0.0, flip_u: bool = False, grid: int = 2) -> None:
    """Outward-facing leaf card centred at `center`; `bulge` pushes the centre out (cupped dome)."""
    n = normal.normalized()
    up = Vector((0.0, 0.0, 1.0))
    if abs(n.dot(up)) > 0.92:
        up = Vector((1.0, 0.0, 0.0))
    right = up.cross(n).normalized()
    cup = n.cross(right).normalized()
    if roll:
        cr, sr = math.cos(roll), math.sin(roll)
        right, cup = right * cr + cup * sr, cup * cr - right * sr
    u0, v0, u1, v1 = uv_rect
    if flip_u:
        u0, u1 = u1, u0
    verts = []
    for r in range(grid + 1):
        row = []
        for c in range(grid + 1):
            s = c / grid * 2.0 - 1.0
            t = r / grid * 2.0 - 1.0
            b = bulge * (1.0 - s * s) * (1.0 - t * t)
            p = center + right * (s * size_w * 0.5) + cup * (t * size_h * 0.5) + n * b
            row.append((bm.verts.new(p), (u0 + (u1 - u0) * (c / grid), v0 + (v1 - v0) * (r / grid))))
        verts.append(row)
    for r in range(grid):
        for c in range(grid):
            q = [verts[r][c], verts[r][c + 1], verts[r + 1][c + 1], verts[r + 1][c]]
            try:
                f = bm.faces.new([v for v, _ in q])
            except ValueError:
                continue
            f.smooth = True
            for loop, (_, uv) in zip(f.loops, q):
                loop[uv_layer].uv = uv


def add_lobe_crown(bm: bmesh.BMesh, uv_layer, clusters, *, n_total: int, card: float, uv_rect,
                   seed: float = 0.0, min_dir_z: float = -0.5, depth: float = 0.8,
                   bulge: float = 12.0, grid: int = 2, tilt: float = 0.45) -> int:
    """Scatter outward leaf cards over the visible surface of overlapping ellipsoid clusters.

    `clusters`: [((cx, cy, cz), (rx, ry, rz)), ...]. Cards sit at `depth` x the surface radius,
    facing outward; points buried inside another cluster are skipped. Returns the card count.
    """
    areas = [r[0] * r[1] + r[1] * r[2] + r[0] * r[2] for _, r in clusters]
    tot = sum(areas)
    count = 0
    for ci, ((cx, cy, cz), rad) in enumerate(clusters):
        n = max(4, int(round(n_total * areas[ci] / tot)))
        for k, d in enumerate(_fib_dirs(n, seed + ci * 3.7)):
            if d.z < min_dir_z:
                continue
            surf = Vector((cx + d.x * rad[0], cy + d.y * rad[1], cz + d.z * rad[2]))
            if _inside_any(surf, clusters, ci, 0.92):
                continue
            nrm = Vector((d.x / rad[0], d.y / rad[1], d.z / rad[2])).normalized()
            h = hash01(seed, ci, k)
            # random tilt off the surface normal so rim cards still show their face to side views
            jit = Vector((hash01(seed, ci, k, 2.0) - 0.5, hash01(seed, ci, k, 3.0) - 0.5, hash01(seed, ci, k, 4.0) - 0.5))
            nrm = (nrm + jit * (2.0 * tilt)).normalized()
            p = Vector((cx, cy, cz)) + (surf - Vector((cx, cy, cz))) * (depth + 0.08 * h)
            s = card * (0.82 + 0.36 * hash01(seed, ci, k, 1.0))
            crown_card(bm, uv_layer, p, nrm, s * 1.08, s, uv_rect, roll=(h - 0.5) * 1.4,
                       bulge=bulge, flip_u=h > 0.5, grid=grid)
            count += 1
    return count


def add_core_ellipsoids(acc: "Acc", clusters, *, scale: float = 0.6, seg: int = 8, rings: int = 5) -> None:
    """Opaque dark leaf-mass cores inside crown clusters (keeps distant crowns dense)."""
    for (cx, cy, cz), (rx, ry, rz) in clusters:
        acc.sphere((cx, cy, cz), 1.0, scale=(rx * scale, ry * scale, rz * scale), seg=seg, rings=rings)
