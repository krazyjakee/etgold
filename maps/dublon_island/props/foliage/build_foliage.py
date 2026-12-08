#!/usr/bin/env python3
"""Dublon Island Micronesian tropical foliage & coastal kit (LOD0 + LOD1 `.glb`).

Builds into src/models/dublon/foliage/<name>.glb (+ _lod1.glb) and writes
props/foliage/<name>/prop.toml (+ preview.png). All textures are original procedural images
from props/foliage/textures/make_foliage_textures.py (alpha-tested, double-sided leaf cards);
basalt uses the stock W:ET rock texture by VFS path only.

Collision: opaque trunks / buttresses / prop roots / rocks get solid convex `col_wood_*` /
`col_*` hulls hugging the mesh; see-through foliage only gets movement-only `col_clip_*`
volumes (or nothing for crouch-concealment bushes). LOD0 canopies carry GPU wind-sway weights
(glTF COLOR_0); LOD1 has none.

Usage:
  blender -b --python maps/dublon_island/props/foliage/build_foliage.py -- [names...] [--no-preview]
"""

from __future__ import annotations

import math
import random
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import dublon_kit as K  # noqa: E402
from dublon_kit import Acc, Vector, prop_lib  # noqa: E402

import bmesh  # noqa: E402
import bpy  # noqa: E402

HERE = Path(__file__).resolve().parent
TEX = HERE / "textures"
OUT_DIR = K.MAP_DIR / "src" / "models" / "dublon" / "foliage"
UP = Vector((0.0, 0.0, 1.0))


# =============================================================================================
# Materials
# =============================================================================================
class FM:
    def __init__(self, lod1: bool):
        self.lod1 = lod1
        self.m = K.Mats()
        self.used: dict[str, tuple] = {}

    def leaf(self, name):
        key = f"dublon_{name}"
        self.used[key] = ("card", f"textures/{name}.png")
        return self.m.original(key, TEX / f"{name}.png", rough=0.75, alpha_mode="MASK",
                               double_sided=True)

    def bark(self, name, rough=0.9):
        key = f"dublon_{name}"
        self.used[key] = ("tile", f"textures/{name}_albedo.jpg")
        return self.m.original(key, TEX / f"{name}_albedo.jpg", normal=TEX / f"{name}_n.png",
                               rough=rough)

    def rock(self):
        return self.m.vfs(K.TEX_ROCK, rough=0.9)

    def factor(self, name, srgb, rough=0.6):
        self.used[name] = ("factor", None)
        return self.m.factor(name, srgb, rough=rough)


# =============================================================================================
# Geometry helpers (hand UVs: Acc(box_uv=False))
# =============================================================================================
def frames(pts):
    """Parallel-transport (tangent, normal, binormal) frames along a polyline."""
    tans = []
    for i in range(len(pts)):
        a = pts[max(i - 1, 0)]
        b = pts[min(i + 1, len(pts) - 1)]
        tans.append((b - a).normalized())
    ref = Vector((1, 0, 0)) if abs(tans[0].dot(Vector((1, 0, 0)))) < 0.9 else Vector((0, 1, 0))
    n = tans[0].cross(ref).normalized()
    out = []
    for t in tans:
        n = (n - t * n.dot(t)).normalized()
        out.append((t, n, t.cross(n).normalized()))
    return out


def tube(acc: Acc, pts, radii, sides=8, v_scale=128.0, u_repeat=1.0, cap_top=True, jitter=0.0,
         seed=0):
    pts = [Vector(p) for p in pts]
    fr = frames(pts)
    rings = []
    s_acc = 0.0
    for i, (p, (t, n, b)) in enumerate(zip(pts, fr)):
        if i:
            s_acc += (p - pts[i - 1]).length
        ring = []
        for j in range(sides + 1):
            a = 2 * math.pi * j / sides
            r = radii[i] * (1.0 + (jitter * (K.hash01(seed, i, j % sides) - 0.5) if jitter else 0))
            ring.append((p + (n * math.cos(a) + b * math.sin(a)) * r, (u_repeat * j / sides, s_acc / v_scale)))
        rings.append(ring)
    for r0, r1 in zip(rings[:-1], rings[1:]):
        for j in range(sides):
            acc.poly([r0[j][0], r0[j + 1][0], r1[j + 1][0], r1[j][0]],
                     [r0[j][1], r0[j + 1][1], r1[j + 1][1], r1[j][1]])
    if cap_top:
        top = rings[-1][:-1]
        acc.poly([q[0] for q in top], [(0.5 + 0.5 * math.cos(2 * math.pi * j / sides),
                                         0.5 + 0.5 * math.sin(2 * math.pi * j / sides)) for j in range(sides)])
    return rings


def bezier(p0, p1, p2, n):
    p0, p1, p2 = Vector(p0), Vector(p1), Vector(p2)
    return [p0 * (1 - t) ** 2 + p1 * 2 * (1 - t) * t + p2 * t * t for t in (k / (n - 1) for k in range(n))]


def strip(acc: Acc, pts, widths, side_fn, fold=0.0, uv_v=(0.0, 1.0)):
    """Ribbon card along `pts` (u 0..1 across, v along). `fold` drops the edges below the
    centre line (V-section frond) by fold * half-width."""
    n = len(pts)
    rows = []
    for i, p in enumerate(pts):
        side = side_fn(i, p)
        w = widths[i] * 0.5
        drop = Vector((0, 0, -fold * w))
        v = uv_v[0] + (uv_v[1] - uv_v[0]) * i / (n - 1)
        rows.append([(p - side * w + drop, (0.0, v)), (p, (0.5, v)), (p + side * w + drop, (1.0, v))])
    for r0, r1 in zip(rows[:-1], rows[1:]):
        for j in range(2):
            acc.poly([r0[j][0], r0[j + 1][0], r1[j + 1][0], r1[j][0]],
                     [r0[j][1], r0[j + 1][1], r1[j + 1][1], r1[j][1]])


def card(acc: Acc, center, normal, size, roll=0.0, up_hint=UP, uv=(0, 0, 1, 1), aspect=1.0):
    """Square-ish alpha card centred at `center` facing `normal` (bottom edge = v0)."""
    n = Vector(normal).normalized()
    up = (up_hint - n * up_hint.dot(n))
    if up.length < 1e-3:
        up = Vector((0, 1, 0)) - n * n.y
    up.normalize()
    right = up.cross(n).normalized()
    if roll:
        c, s = math.cos(roll), math.sin(roll)
        right, up = right * c + up * s, -right * s + up * c
    acc.card(Vector(center), right, up, size * aspect, size, uv)


def sway(obj, center, r0, r1, max_w=0.9, power=1.3):
    if obj is None:
        return
    c = Vector(center)

    def w(co):
        d = (co - c).length
        return max(0.0, min(1.0, (d - r0) / max(1e-3, r1 - r0))) ** power * max_w

    def ph(co):
        return 0.5 + 0.5 * math.sin(co.x * 0.05 + co.y * 0.07 + co.z * 0.03)

    prop_lib.apply_sway_weights(obj, w, phase_fn=ph)


def col_tube(label, rings, step, surface="wood", clip=False):
    """Convex hulls along a tube (ring vertex lists) every `step` rings."""
    idx = list(range(0, len(rings) - 1, step)) + [len(rings) - 1]
    for k, (i0, i1) in enumerate(zip(idx[:-1], idx[1:])):
        pts = [q[0] for q in rings[i0][:-1]] + [q[0] for q in rings[i1][:-1]]
        prop_lib.add_col_hull(f"{label}_{k}", pts, surface=surface, clip=clip)


def link(acc, sharp=60.0):
    return K.link_acc(acc, recalc=False, sharp_deg=sharp)


# =============================================================================================
# Palms
# =============================================================================================
def palm(c: FM, *, height, lean, lean_az, r_base, r_top, n_fronds, frond_len, coconuts,
         dead_fronds, seed, collide):
    rnd = random.Random(seed)
    bark = Acc("trunk", c.bark("palm_bark"), box_uv=False)
    nseg = 7 if c.lod1 else 14
    az = math.radians(lean_az)
    pts, radii = [], []
    for k in range(nseg + 1):
        s = k / nseg
        off = lean * (s ** 1.7)
        wob = 0 if c.lod1 else 3.0 * math.sin(s * 7 + seed)
        pts.append(Vector((math.cos(az) * off + wob * 0.3, math.sin(az) * off, -8 + (height + 8) * s)))
        flare = 7.0 * max(0.0, 1 - s * 14)
        radii.append(r_base + (r_top - r_base) * s + flare)
    rings = tube(bark, pts, radii, sides=6 if c.lod1 else 10, v_scale=96.0, cap_top=True)
    top = pts[-1]
    # frond boots / crown shaft
    boots = Acc("crown_base", c.bark("palm_bark"), box_uv=False)
    tube(boots, [top - Vector((0, 0, 10)), top + Vector((0, 0, 6)), top + Vector((0, 0, 14))],
         [r_top * 1.25, r_top * 1.5, r_top * 0.8], sides=6 if c.lod1 else 10, v_scale=48.0)
    fr = Acc("fronds", c.leaf("palm_frond"), box_uv=False)
    dead = Acc("fronds_dead", c.leaf("palm_frond_dead"), box_uv=False) if dead_fronds else None
    n = max(6, n_fronds // 2) if c.lod1 else n_fronds
    for i in range(n):
        a = 2 * math.pi * i / n + rnd.uniform(-0.15, 0.15)
        tier = i % 2
        e0 = math.radians(rnd.uniform(28, 45) if tier == 0 else rnd.uniform(8, 22))
        L = frond_len * rnd.uniform(0.9, 1.1)
        droop = rnd.uniform(0.85, 1.15)
        h = Vector((math.cos(a), math.sin(a), 0.0))
        side = Vector((-math.sin(a), math.cos(a), 0.0))
        base = top + Vector((0, 0, 10)) + h * 4
        segs = 5 if c.lod1 else 9
        cps = []
        for k in range(segs + 1):
            t = k / segs
            cps.append(base + h * (L * t * math.cos(e0)) + UP * (L * t * math.sin(e0) - droop * L * t * t))
        wid = [frond_len * 0.48 * math.sin(math.pi * min(1.0, 0.1 + t * 0.95)) ** 0.5
               for t in (k / segs for k in range(segs + 1))]
        strip(fr, cps, wid, lambda _i, _p, s=side: s, fold=0.0 if c.lod1 else 0.45)
    if dead is not None and not c.lod1:
        for i in range(dead_fronds):
            a = 2 * math.pi * (i + 0.5) / dead_fronds + 0.3
            h = Vector((math.cos(a), math.sin(a), 0.0))
            side = Vector((-math.sin(a), math.cos(a), 0.0))
            base = top + h * 6
            cps = [base + h * (8 + 10 * t) - UP * (frond_len * 0.85 * t) for t in (k / 6 for k in range(7))]
            strip(dead, cps, [frond_len * 0.3] * 7, lambda _i, _p, s=side: s, fold=0.6)
    objs = [link(bark), link(boots)]
    fo = link(fr)
    do = link(dead) if dead is not None else None
    if coconuts:
        nut = Acc("coconuts", c.factor("dublon_coconut", (0.42, 0.40, 0.16), rough=0.5), box_uv=True)
        for k in range(coconuts if not c.lod1 else max(2, coconuts // 3)):
            a = 2 * math.pi * k / coconuts + rnd.uniform(-0.3, 0.3)
            rr = r_top + 5 + rnd.uniform(0, 4)
            nut.sphere(top + Vector((math.cos(a) * rr, math.sin(a) * rr, -2 - rnd.uniform(0, 10))),
                       6.5, seg=8 if not c.lod1 else 6, rings=5 if not c.lod1 else 4)
        link(nut)
    if not c.lod1:
        sway(fo, top, 10.0, frond_len, 0.9)
        sway(do, top, 10.0, frond_len, 0.6)
    if collide:
        col_tube("trunk", rings, max(1, nseg // 4))
    del objs


def build_palm_a(c, collide):
    palm(c, height=500, lean=48, lean_az=20, r_base=11, r_top=8, n_fronds=14, frond_len=96,
         coconuts=6, dead_fronds=2, seed=11, collide=collide)


def build_palm_b(c, collide):
    palm(c, height=548, lean=86, lean_az=-30, r_base=12, r_top=8.5, n_fronds=16, frond_len=100,
         coconuts=12, dead_fronds=3, seed=23, collide=collide)


def build_palm_short(c, collide):
    palm(c, height=270, lean=22, lean_az=140, r_base=10, r_top=8.5, n_fronds=12, frond_len=84,
         coconuts=4, dead_fronds=2, seed=37, collide=collide)


# =============================================================================================
# Broadleaf trees
# =============================================================================================
def crown(acc: Acc, rnd, clusters, cards_per, size_rng, center):
    """Clusters of outward-facing alpha cards (plus one flat underside card per cluster)."""
    for (p, r) in clusters:
        p = Vector(p)
        out = (p - Vector(center))
        out.z *= 0.6
        if out.length < 1e-3:
            out = Vector((0, 0, 1))
        out.normalize()
        for k in range(cards_per):
            dirv = (out + Vector((rnd.uniform(-0.7, 0.7), rnd.uniform(-0.7, 0.7), rnd.uniform(-0.3, 0.6)))).normalized()
            pos = p + dirv * r * rnd.uniform(0.2, 0.7)
            card(acc, pos, dirv, rnd.uniform(*size_rng), roll=rnd.uniform(-0.5, 0.5))
        card(acc, p - Vector((0, 0, r * 0.4)), Vector((0.05, 0.05, -1)), r * 2.0, roll=rnd.uniform(0, 3))


def limb_tubes(acc, base, targets, r0, r1, sides, rnd):
    out = []
    for t in targets:
        t = Vector(t)
        mid = (Vector(base) + t) * 0.5 + Vector((0, 0, 20)) + Vector((rnd.uniform(-10, 10), rnd.uniform(-10, 10), 0))
        pts = bezier(base, mid, t, 5)
        out.append(tube(acc, pts, [r0 + (r1 - r0) * k / 4 for k in range(5)], sides=sides, v_scale=96.0))
    return out


def build_breadfruit(c: FM, collide):
    rnd = random.Random(41)
    bark = Acc("trunk", c.bark("tree_bark"), box_uv=False)
    sides = 6 if c.lod1 else 10
    trunk_pts = [Vector((0, 0, -10)), Vector((2, 1, 60)), Vector((4, 2, 120)), Vector((3, 0, 168))]
    rings = tube(bark, trunk_pts, [20, 15, 13, 12], sides=sides, v_scale=128.0, cap_top=False)
    if not c.lod1:  # root flare
        for k in range(5):
            a = 2 * math.pi * k / 5 + 0.3
            tube(bark, [Vector((math.cos(a) * 10, math.sin(a) * 10, 22)), Vector((math.cos(a) * 30, math.sin(a) * 30, -4))],
                 [7, 4], sides=6, v_scale=64.0, cap_top=False)
    tops = []
    for k in range(5):
        a = 2 * math.pi * k / 5 + rnd.uniform(-0.3, 0.3)
        rr = rnd.uniform(70, 105)
        tops.append((math.cos(a) * rr, math.sin(a) * rr, rnd.uniform(260, 320)))
    limb_tubes(bark, trunk_pts[-1], tops + [(0, 0, 360)], 10, 4, 6 if c.lod1 else 8, rnd)
    link(bark)
    leaves = Acc("crown", c.leaf("broadleaf_cluster"), box_uv=False)
    clusters = [((0, 0, 370), 64)]
    for k in range(8 if not c.lod1 else 5):
        a = 2 * math.pi * k / (8 if not c.lod1 else 5) + rnd.uniform(-0.2, 0.2)
        rr = rnd.uniform(75, 100)
        clusters.append(((math.cos(a) * rr, math.sin(a) * rr, rnd.uniform(250, 320)), 56))
    for k in range(4 if not c.lod1 else 0):
        a = 2 * math.pi * k / 4 + 0.7
        clusters.append(((math.cos(a) * 55, math.sin(a) * 55, rnd.uniform(330, 390)), 55))
    crown(leaves, rnd, clusters, 6 if not c.lod1 else 3, (74, 104), (0, 0, 300))
    lo = link(leaves)
    if not c.lod1:
        sway(lo, (0, 0, 230), 40, 190, 0.8)
    if collide:
        col_tube("trunk", rings, 1)


def build_banyan(c: FM, collide):
    rnd = random.Random(53)
    sides = 6 if c.lod1 else 10
    bark = Acc("trunk", c.bark("tree_bark"), box_uv=False)
    main_rings = []
    for k in range(4):  # fused stems forming the massive trunk
        a = 2 * math.pi * k / 4 + 0.4
        o = Vector((math.cos(a) * 12, math.sin(a) * 12, 0))
        pts = [o + Vector((0, 0, -10)), o * 0.8 + Vector((0, 0, 90)), o * 0.6 + Vector((0, 0, 190)),
               o * 1.6 + Vector((0, 0, 230))]
        main_rings.append(tube(bark, pts, [18, 15, 13, 10], sides=sides, v_scale=128.0, cap_top=False))
    # buttress roots: thin triangular fins
    fins = []
    for k in range(6):
        a = 2 * math.pi * k / 6 + rnd.uniform(-0.2, 0.2)
        L = rnd.uniform(80, 110)
        h = rnd.uniform(70, 95)
        d = Vector((math.cos(a), math.sin(a), 0))
        s = Vector((-math.sin(a), math.cos(a), 0)) * 4.0
        p0, p1, p2 = d * 18, d * L, d * 18 + Vector((0, 0, h))
        pts = [p0 + s, p1 + s * 0.4, p2 + s * 0.8, p0 - s, p1 - s * 0.4, p2 - s * 0.8]
        pts = [p - Vector((0, 0, 6)) if p.z < 1 else p for p in pts]
        bark.hull(pts)
        fins.append(pts)
    # limbs and aerial prop roots
    targets = []
    for k in range(6):
        a = 2 * math.pi * k / 6 + rnd.uniform(-0.25, 0.25)
        rr = rnd.uniform(95, 125)
        targets.append((math.cos(a) * rr, math.sin(a) * rr, rnd.uniform(250, 290)))
    limb_tubes(bark, (0, 0, 220), targets, 12, 5, 6 if c.lod1 else 8, rnd)
    roots = []
    nroots = 7 if not c.lod1 else 4
    for k in range(nroots):
        a = 2 * math.pi * k / nroots + 0.25
        rr = rnd.uniform(95, 140)
        top = Vector((math.cos(a) * rr, math.sin(a) * rr, rnd.uniform(235, 265)))
        bot = Vector((top.x * 1.05, top.y * 1.05, -6))
        roots.append(tube(bark, [bot, (bot + top) * 0.5 + Vector((rnd.uniform(-3, 3), rnd.uniform(-3, 3), 0)), top],
                          [5.5, 4.5, 3.5], sides=6, v_scale=96.0, cap_top=False))
    link(bark)
    leaves = Acc("crown", c.leaf("jungle_cluster"), box_uv=False)
    clusters = [((0, 0, 400), 70)]
    for k in range(10 if not c.lod1 else 6):
        a = 2 * math.pi * k / (10 if not c.lod1 else 6) + rnd.uniform(-0.2, 0.2)
        rr = rnd.uniform(88, 118)
        clusters.append(((math.cos(a) * rr, math.sin(a) * rr, rnd.uniform(300, 360)), 62))
    for k in range(5 if not c.lod1 else 0):
        a = 2 * math.pi * k / 5 + 0.6
        clusters.append(((math.cos(a) * 60, math.sin(a) * 60, rnd.uniform(370, 400)), 58))
    crown(leaves, rnd, clusters, 7 if not c.lod1 else 3, (80, 110), (0, 0, 320))
    lo = link(leaves)
    if not c.lod1:
        sway(lo, (0, 0, 280), 50, 230, 0.7)
    if collide:
        trunk_pts = [p for r in main_rings for ring in (r[0], r[2]) for p in (q[0] for q in ring[:-1])]
        prop_lib.add_col_hull("trunk_low", trunk_pts[:64], surface="wood")
        up_pts = [q[0] for r in main_rings for q in r[2][:-1]] + [q[0] for r in main_rings for q in r[3][:-1]]
        prop_lib.add_col_hull("trunk_high", up_pts[:64], surface="wood")
        for k, f in enumerate(fins):
            prop_lib.add_col_hull(f"buttress_{k}", f, surface="wood")
        for k, r in enumerate(roots):
            col_tube(f"aerial_root_{k}", r, 2)


# =============================================================================================
# Mangroves, banana, pandanus
# =============================================================================================
def build_mangrove(c: FM, collide):
    rnd = random.Random(67)
    bark = Acc("roots_trunks", c.bark("tree_bark"), box_uv=False)
    leaves = Acc("canopy", c.leaf("mangrove_cluster"), box_uv=False)
    trees = [(-62, -40, 1.0), (58, -52, 0.85), (-30, 62, 0.9), (64, 54, 0.8)]
    for ti, (tx, ty, sc) in enumerate(trees):
        base = Vector((tx, ty, 0))
        tz = 44 * sc
        trunk = [base + Vector((0, 0, tz)), base + Vector((3, 2, tz + 30 * sc)), base + Vector((0, 4, 96 * sc + 10))]
        tube(bark, trunk, [5.5 * sc + 1, 4.5, 3.0], sides=6 if c.lod1 else 8, v_scale=64.0)
        nr = 5 if c.lod1 else 9
        for k in range(nr):  # arching stilt roots
            a = 2 * math.pi * k / nr + rnd.uniform(-0.2, 0.2)
            d = Vector((math.cos(a), math.sin(a), 0))
            start = base + Vector((0, 0, tz + rnd.uniform(-6, 10)))
            end = base + d * rnd.uniform(38, 58) * sc + Vector((0, 0, -4))
            mid = start + d * 30 * sc + Vector((0, 0, 14 * sc))
            tube(bark, bezier(start, mid, end, 5 if c.lod1 else 7), [2.6, 2.4, 2.2, 2.0, 1.8, 1.8, 1.8][:5 if c.lod1 else 7],
                 sides=5, v_scale=48.0, cap_top=False)
        top = trunk[-1]
        cl = [(top + Vector((0, 0, 18)), 34 * sc)] + [
            (top + Vector((math.cos(a) * 36 * sc, math.sin(a) * 36 * sc, rnd.uniform(-6, 10))), 30 * sc)
            for a in (2 * math.pi * k / 4 + ti for k in range(4 if not c.lod1 else 2))]
        crown(leaves, rnd, cl, 5 if not c.lod1 else 3, (50 * sc, 72 * sc), top)
        if collide:
            prop_lib.add_col_box(f"roots_{ti}", (tx, ty, 26 * sc), (100 * sc, 100 * sc, 52 * sc),
                                 surface="wood", clip=True)
            prop_lib.add_col_box(f"canopy_{ti}", (tx, ty, top.z + 14), (110 * sc, 110 * sc, 48 * sc),
                                 surface="wood", clip=True)
    link(bark)
    lo = link(leaves)
    if not c.lod1:
        sway(lo, (0, 0, 70), 20, 140, 0.6)


def build_banana(c: FM, collide):
    rnd = random.Random(71)
    stem = Acc("pseudostems", c.bark("banana_stem"), box_uv=False)
    leaf = Acc("leaves", c.leaf("banana_leaf"), box_uv=False)
    stems = [(0, 0, 100, 8), (-26, 18, 78, 6.5), (24, -20, 64, 6)]
    for si, (x, y, h, r) in enumerate(stems):
        base = Vector((x, y, -4))
        top = base + Vector((rnd.uniform(-4, 4), rnd.uniform(-4, 4), h))
        tube(stem, [base, (base + top) * 0.5, top], [r + 1.5, r, r * 0.8], sides=6 if c.lod1 else 8, v_scale=64.0)
        nl = 3 if c.lod1 else 6
        for k in range(nl):
            a = 2 * math.pi * k / nl + si + rnd.uniform(-0.3, 0.3)
            hdir = Vector((math.cos(a), math.sin(a), 0))
            side = Vector((-math.sin(a), math.cos(a), 0))
            L = rnd.uniform(58, 74) * (0.8 + 0.2 * h / 100)
            e0 = math.radians(rnd.uniform(35, 70))
            seg = 4 if c.lod1 else 7
            pts = [top + hdir * (L * t * math.cos(e0)) + UP * (L * t * math.sin(e0) - 0.7 * L * t * t)
                   for t in (j / seg for j in range(seg + 1))]
            pts = [top + Vector((0, 0, -6))] + pts[1:]
            strip(leaf, pts, [26 * min(1, 0.3 + j / seg * 2) for j in range(seg + 1)],
                  lambda _i, _p, s=side: s, fold=0.0 if c.lod1 else 0.25)
    link(stem)
    lo = link(leaf)
    if not c.lod1:
        bunch = Acc("bunch", c.factor("dublon_banana_bunch", (0.45, 0.52, 0.18)), box_uv=True)
        bunch.cyl((6, 4, 92), (12, 6, 62), 7, 3, seg=8)
        bunch.sphere((13, 6, 56), 4.5, seg=8, rings=5)
        link(bunch)
        sway(lo, (0, 0, 80), 8, 80, 0.85)
    if collide:
        prop_lib.add_col_box("core", (0, 0, 48), (56, 56, 96), surface="wood", clip=True)


def build_pandanus(c: FM, collide):
    rnd = random.Random(83)
    bark = Acc("trunk", c.bark("tree_bark"), box_uv=False)
    sides = 6 if c.lod1 else 8
    trunk = [Vector((0, 0, 30)), Vector((4, 2, 70)), Vector((10, 4, 110))]
    rings = tube(bark, trunk, [7, 6, 5.5], sides=sides, v_scale=64.0, cap_top=False)
    nr = 4 if c.lod1 else 8
    roots = []
    for k in range(nr):  # stilt prop roots
        a = 2 * math.pi * k / nr + rnd.uniform(-0.2, 0.2)
        top = Vector((math.cos(a) * 4, math.sin(a) * 4, rnd.uniform(36, 52)))
        bot = Vector((math.cos(a) * rnd.uniform(26, 38), math.sin(a) * rnd.uniform(26, 38), -4))
        roots.append(tube(bark, [bot, top], [3.0, 2.4], sides=5, v_scale=48.0, cap_top=False))
    tips = [Vector((40, 10, 136)), Vector((-26, 28, 146)), Vector((6, -34, 128))]
    for t in tips:
        mid = (trunk[-1] + t) * 0.5 + Vector((0, 0, 10))
        tube(bark, bezier(trunk[-1], mid, t, 4), [5, 4.2, 3.6, 3.2], sides=6, v_scale=64.0)
    link(bark)
    lf = Acc("rosettes", c.leaf("pandanus_rosette"), box_uv=False)
    for t in tips:
        nc = 3 if c.lod1 else 6
        for k in range(nc):
            a = math.pi * k / nc
            out = Vector((math.cos(a), math.sin(a), 0))
            card(lf, t + Vector((0, 0, 16)), out, 56, roll=0.0)
        if not c.lod1:
            for k in range(3):  # drooping outer skirt
                a = 2 * math.pi * k / 3 + 0.5
                card(lf, t + Vector((math.cos(a) * 12, math.sin(a) * 12, 4)),
                     Vector((math.cos(a), math.sin(a), 0.9)), 58, roll=0.0)
    lo = link(lf)
    if not c.lod1:
        fruit = Acc("fruit", c.factor("dublon_pandanus_fruit", (0.76, 0.46, 0.12), rough=0.7), box_uv=True)
        fruit.sphere(tips[0] + Vector((4, 0, -8)), 8, seg=10, rings=6, scale=(1, 1, 1.2))
        link(fruit)
        sway(lo, (0, 0, 120), 10, 90, 0.75)
    if collide:
        col_tube("trunk", rings, 1)
        for k, r in enumerate(roots):
            if k % 2 == 0:
                col_tube(f"prop_root_{k}", r, 1)


# =============================================================================================
# Bamboo hedge, hibiscus bush
# =============================================================================================
def build_bamboo_hedge(c: FM, collide):
    rnd = random.Random(97)
    culm = Acc("culms", c.bark("bamboo_culm", rough=0.5), box_uv=False)
    n = 22 if c.lod1 else 46
    for k in range(n):
        x = -122 + 244 * (k + rnd.random() * 0.8) / n
        y = rnd.uniform(-20, 20)
        h = rnd.uniform(112, 152)
        lean = Vector((rnd.uniform(-0.12, 0.12), rnd.uniform(-0.12, 0.12), 1)).normalized()
        base = Vector((x, y, -4))
        tube(culm, [base, base + lean * h * 0.5, base + lean * h], [3.2, 2.9, 2.4],
             sides=5 if c.lod1 else 6, v_scale=128.0, cap_top=True)
    link(culm)
    core = Acc("hedge_core", c.leaf("jungle_cluster"), box_uv=False)
    lv = Acc("bamboo_leaves", c.leaf("bamboo_leaves"), box_uv=False)
    # dense core: lattice of cards along X (y planes), across (x planes) and horizontal layers
    ys = (-14, -2, 10) if c.lod1 else (-14, -6, 2, 10)
    for y in ys:
        for x in range(-96, 97, 64):
            core.card(Vector((x + rnd.uniform(-6, 6), y, 70)), Vector((1, 0, 0)), UP, 72, 140, (0, 0, 1, 1))
    if not c.lod1:
        for x in range(-108, 109, 24):
            core.card(Vector((x, 0, 72)), Vector((0, 1, 0)), UP, 34, 136, (0, 0, 1, 1))
        for z in (30, 60, 90, 120):
            for x in range(-96, 97, 64):
                core.card(Vector((x, 0, z)), Vector((1, 0, 0)), Vector((0, 1, 0)), 70, 34, (0, 0, 1, 1))
    # outer leafy sprays
    for s in (1, -1):
        for x in range(-96, 97, 32 if not c.lod1 else 64):
            for z in ((56, 104) if not c.lod1 else (84,)):
                card(lv, Vector((x + rnd.uniform(-6, 6), s * rnd.uniform(14, 18), z + rnd.uniform(-8, 10))),
                     Vector((rnd.uniform(-0.2, 0.2), s, rnd.uniform(-0.1, 0.2))), rnd.uniform(52, 62),
                     roll=rnd.uniform(-0.4, 0.4))
    for x in range(-100, 101, 28 if not c.lod1 else 56):  # top plumes
        card(lv, Vector((x, rnd.uniform(-8, 8), rnd.uniform(128, 136))), Vector((rnd.uniform(-0.3, 0.3), rnd.uniform(-1, 1), 0.6)),
             rnd.uniform(44, 54), roll=rnd.uniform(-0.6, 0.6))
    co = link(core)
    lo = link(lv)
    if not c.lod1:
        sway(lo, (0, 0, 0), 60, 170, 0.7)
        sway(co, (0, 0, 0), 90, 170, 0.25)
    if collide:
        prop_lib.add_col_box("hedge_core", (0, 0, 70), (248, 32, 140), surface="wood")


def build_hibiscus(c: FM, collide):
    rnd = random.Random(101)
    lf = Acc("bush", c.leaf("hibiscus_bush"), box_uv=False)
    nv = 3 if c.lod1 else 5
    for k in range(nv):
        a = math.pi * k / nv
        card(lf, Vector((0, 0, 32)), Vector((math.cos(a), math.sin(a), 0)), 70, roll=0)
    if not c.lod1:
        for k in range(8):
            a = 2 * math.pi * k / 8 + rnd.uniform(-0.2, 0.2)
            d = Vector((math.cos(a), math.sin(a), 0.35)).normalized()
            card(lf, Vector((math.cos(a) * 24, math.sin(a) * 24, rnd.uniform(26, 38))), d, rnd.uniform(46, 58),
                 roll=rnd.uniform(-0.5, 0.5))
        for k in range(3):
            card(lf, Vector((rnd.uniform(-12, 12), rnd.uniform(-12, 12), 52 + 4 * k)), Vector((0.1, 0.2, 1)), 56,
                 roll=rnd.uniform(0, 3))
    lo = link(lf)
    if not c.lod1:
        sway(lo, (0, 0, 0), 12, 64, 0.6)


# =============================================================================================
# Basalt outcrop
# =============================================================================================
def build_basalt(c: FM, collide):
    rnd = random.Random(113)
    rock = Acc("basalt", c.rock(), units_per_tile=128.0)
    moss = Acc("moss", c.bark("moss"), units_per_tile=96.0)
    specs = [((-60, -10), 70, 128, 0.0), ((30, -30), 62, 104, 0.4), ((80, 40), 48, 78, 1.1),
             ((-20, 52), 52, 90, 0.8), ((-100, 50), 36, 56, 2.0), ((100, -60), 34, 48, 0.2),
             ((-10, -72), 40, 40, 1.6)]
    if c.lod1:
        specs = specs[:5]
    hulls = []
    for i, ((x, y), r, h, rot) in enumerate(specs):
        pts = []
        ns = 6
        tilt = Vector((rnd.uniform(-0.25, 0.25), rnd.uniform(-0.25, 0.25), 0))
        for k in range(ns):  # columnar hexagonal block, jagged tilted top
            a = rot + 2 * math.pi * k / ns + rnd.uniform(-0.15, 0.15)
            rr = r * rnd.uniform(0.75, 1.0)
            px, py = x + math.cos(a) * rr, y + math.sin(a) * rr
            pts.append(Vector((px, py, -10)))
            top = h * rnd.uniform(0.72, 1.0) + (px - x) * tilt.x + (py - y) * tilt.y
            pts.append(Vector((px * 0.97 + x * 0.03, py * 0.97 + y * 0.03, max(20.0, top))))
        pts.append(Vector((x + rnd.uniform(-8, 8), y + rnd.uniform(-8, 8), h * rnd.uniform(0.95, 1.08))))
        bm = bmesh.new()
        for p in pts:
            bm.verts.new(p)
        bmesh.ops.convex_hull(bm, input=list(bm.verts))
        bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
        for f in bm.faces:
            target = moss if f.normal.z > 0.72 and not c.lod1 or (c.lod1 and f.normal.z > 0.8) else rock
            target.poly([v.co.copy() for v in f.verts])
        bm.free()
        hulls.append(pts)
    K.link_acc(rock, recalc=False, sharp_deg=30.0)
    K.link_acc(moss, recalc=False, sharp_deg=30.0)
    fern = Acc("fern_cap", c.leaf("fern_cap"), box_uv=False)
    tops = [((-60, -10), 118), ((30, -30), 96), ((-20, 52), 84), ((80, 40), 72)]
    for (x, y), z in (tops if not c.lod1 else tops[:2]):
        for k in range(3 if not c.lod1 else 2):
            a = math.pi * k / 3 + 0.3
            card(fern, Vector((x + rnd.uniform(-10, 10), y + rnd.uniform(-10, 10), z + 14)),
                 Vector((math.cos(a), math.sin(a), 0.15)), rnd.uniform(40, 54))
    fo = link(fern)
    if not c.lod1:
        sway(fo, (0, 0, 60), 50, 160, 0.4)
    if collide:
        for i, pts in enumerate(hulls):
            prop_lib.add_col_hull(f"rock_{i}", pts)


# =============================================================================================
PROPS = {
    "palm_coconut_tall_a": (build_palm_a, (160, 160, 560), True, True, "tree",
                            "Tall gently leaning coastal coconut palm: ringed grey trunk with root flare, crown shaft, 14 arching V-folded pinnate fronds, dead hanging fronds and a coconut cluster."),
    "palm_coconut_tall_b": (build_palm_b, (160, 160, 620), True, True, "tree",
                            "Tall seaside coconut palm with a strong curved lean, 16 fronds, dead fronds and a heavy coconut cluster."),
    "palm_coconut_short": (build_palm_short, (144, 144, 320), True, True, "tree",
                           "Young mid-story coconut palm breaking sightlines along coastal roads."),
    "tree_breadfruit": (build_breadfruit, (320, 320, 448), True, True, "tree",
                        "Broad dark-green Micronesian breadfruit tree: flared grey trunk, five spreading limbs and a dome of deeply lobed leaf cluster cards."),
    "tree_banyan_jungle": (build_banyan, (384, 384, 480), True, True, "tree",
                           "Buttress-rooted jungle banyan: fused trunk, six plank buttresses, aerial prop roots dropping to the ground and a broad dense canopy."),
    "mangrove_cluster": (build_mangrove, (256, 256, 160), True, True, "foliage",
                         "Four interlocking stilt-rooted mangroves for Mwanon Bay mudflats; movement-only clip volumes over roots and canopies."),
    "banana_plant_clump": (build_banana, (128, 128, 144), True, True, "foliage",
                           "Three banana pseudostems with broad torn paddle leaves and a fruit bunch; movement-only core."),
    "pandanus_screwpine": (build_pandanus, (144, 144, 192), True, True, "tree",
                           "Coastal pandanus screwpine on stilt prop roots, three branches with spiky strap-leaf rosettes and an orange fruit."),
    "jungle_bamboo_hedge": (build_bamboo_hedge, (256, 64, 160), True, True, "foliage",
                            "Dense sight-blocking bamboo hedge wall: 46 culms, a solid lattice leaf core (solid col_wood box) and leafy outer sprays."),
    "tropical_bush_hibiscus": (build_hibiscus, (96, 96, 64), False, True, "foliage",
                               "Low dense hibiscus bush with red flowers for crouch concealment (non-solid)."),
    "basalt_outcrop_cliff": (build_basalt, (256, 192, 160), True, True, "rock",
                             "Jagged columnar volcanic basalt boulder cluster with moss-covered tops and fern caps; each block is its own solid hull."),
}


def write_prop_toml(name, dims, solid, sway_on, cat, desc, used):
    lines = [f"# Dublon Island foliage kit piece. Built by ../build_foliage.py (Blender) into",
             f"# src/models/dublon/foliage/{name}.glb (+ _lod1.glb).", "", "[prop]",
             'map = "dublon_island"', f'name = "{name}"', f'category = "{cat}"',
             f"solid = {'true' if solid else 'false'}", "has_lod1 = true",
             f"wind_sway = {'true' if sway_on else 'false'}",
             f"dimensions_et = [{dims[0]:.1f}, {dims[1]:.1f}, {dims[2]:.1f}]", 'forward_axis = "+X"',
             f'description = "{desc}"', ""]
    for mat, (kind, path) in sorted(used.items()):
        lines += ["[[material]]", f'slot = "{mat.replace("dublon_", "")}"', f'name = "{mat}"']
        if kind == "factor":
            lines += ['source = "factor"', ""]
            continue
        lines += ['source = "original"', f'albedo = "../{path}"', 'license = "Original / ETGold"']
        if kind == "card":
            lines += ['alpha_mode = "MASK"', "double_sided = true"]
        lines.append("")
    if name == "basalt_outcrop_cliff":
        lines += ["[[material]]", 'slot = "basalt"', 'source = "vfs"', f'vfs_path = "{K.TEX_ROCK}"', ""]
    (HERE / name / "prop.toml").write_text("\n".join(lines))


def main() -> None:
    flags = K.argv_flags()
    names = [n for n in flags if not n.startswith("--")] or list(PROPS)
    for name in names:
        fn, dims, solid, sway_on, cat, desc = PROPS[name]
        (HERE / name).mkdir(parents=True, exist_ok=True)
        used = {}
        for lod1 in (False, True):
            prop_lib.reset_scene()
            c = FM(lod1)
            fn(c, collide=not lod1 and solid)
            used.update(c.used)
            print(f"[{name}] {'LOD1' if lod1 else 'LOD0'} triangles: {K.tri_count()}")
            if not lod1 and "--no-preview" not in flags:
                K.render_preview(HERE / name / "preview.png", samples=12, collision_panel=solid)
            out = OUT_DIR / (f"{name}_lod1.glb" if lod1 else f"{name}.glb")
            K.export_prop_glb(out, include_collision=not lod1)
        write_prop_toml(name, dims, solid, sway_on, cat, desc, used)


if __name__ == "__main__":
    main()
