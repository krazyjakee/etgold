#!/usr/bin/env python3
"""Dublon Island Micronesian tropical foliage & coastal kit (LOD0 + LOD1 `.glb`).

Reference-first rebuild (Batch 5B): every prop has a `reference.png` turnaround (agy CLI) in
its directory and the geometry below follows those silhouettes. Builds into
src/models/dublonisland/foliage/<name>.glb (+ _lod1.glb) and writes props/foliage/<name>/prop.toml
(+ backface-culled preview.png).

Geometry quality guards
  * Every opaque trunk / limb / root / stem / rock is a CLOSED, vertex-welded shell built in
    its own bmesh (`closed_tube`, `closed_prism`), then `bmesh.ops.recalc_face_normals` and an
    explicit signed-volume check (flip if negative) guarantee outward normals, so no tree can
    ever be seen from the inside (validate_prop.check_inverted_winding).
  * Leaves / fronds are double-sided alpha cards using the shared PALETTE.md sec. 3 textures
    from textures/make_foliage_textures.py (CLAMP_TO_EDGE + >= 3 px transparent margins, so no
    lines stick out of leaves).

Collision: opaque trunks / buttresses / prop roots / rocks get solid convex `col_wood_*` /
`col_*` hulls hugging the mesh; see-through foliage only gets movement-only `col_clip_*`
volumes (or nothing for crouch-concealment bushes). LOD0 canopies carry GPU wind-sway weights
(glTF COLOR_0); LOD1 has none and no collision.

Usage:
  blender -b --python maps/dublonisland/props/foliage/build_foliage.py -- [names...] [--no-preview]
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
from mathutils import Matrix  # noqa: E402

HERE = Path(__file__).resolve().parent
TEX = HERE / "textures"
OUT_DIR = K.MAP_DIR / "src" / "models" / "dublonisland" / "foliage"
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
        return self.m.original(key, TEX / f"{name}.png", rough=0.72, alpha_mode="MASK",
                               double_sided=True)

    def bark(self, name, rough=0.9):
        key = f"dublon_{name}"
        self.used[key] = ("tile", f"textures/{name}_albedo.jpg")
        return self.m.original(key, TEX / f"{name}_albedo.jpg", normal=TEX / f"{name}_n.png",
                               rough=rough)

    def rock(self):
        # the terrain's own volcanic_basalt set (textures/basalt_rock_*), so outcrops match the
        # ground palette exactly (PALETTE.md sec. 2 B channel)
        key = "dublon_basalt_rock"
        self.used[key] = ("tile", "textures/basalt_rock_albedo.jpg")
        return self.m.original(key, TEX / "basalt_rock_albedo.jpg", normal=TEX / "basalt_rock_n.png",
                               orm=TEX / "basalt_rock_orm.png", rough=0.85)

    def factor(self, name, srgb, rough=0.6):
        self.used[name] = ("factor", None)
        return self.m.factor(name, srgb, rough=rough)


# =============================================================================================
# Closed, welded, outward-facing solids
# =============================================================================================
def _signed_volume(faces) -> float:
    vol = 0.0
    for f in faces:
        vs = [v.co for v in f.verts]
        for i in range(1, len(vs) - 1):
            vol += vs[0].dot(vs[i].cross(vs[i + 1]))
    return vol / 6.0


def _orient_outward(bm: bmesh.types.BMesh) -> None:
    """recalc_face_normals + per-island signed-volume guard (flip any inside-out island)."""
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    bm.faces.ensure_lookup_table()
    seen = set()
    for f0 in bm.faces:
        if f0.index in seen:
            continue
        island = []
        stack = [f0]
        seen.add(f0.index)
        while stack:
            f = stack.pop()
            island.append(f)
            for e in f.edges:
                for g in e.link_faces:
                    if g.index not in seen:
                        seen.add(g.index)
                        stack.append(g)
        if _signed_volume(island) < 0.0:
            bmesh.ops.reverse_faces(bm, faces=island)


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


def closed_tube(acc: Acc, pts, radii, sides=8, v_scale=128.0, u_repeat=1.0, jitter=0.0,
                seed=0, cap_bottom=True):
    """Closed (capped both ends), vertex-welded tube along `pts` with per-loop UVs (no seam
    duplicates), outward normals guaranteed. Returns the ring positions (for collision)."""
    pts = [Vector(p) for p in pts]
    fr = frames(pts)
    bm = bmesh.new()
    uvl = bm.loops.layers.uv.verify()
    rings, ring_pos, vs = [], [], []
    s_acc = 0.0
    for i, (p, (t, n, b)) in enumerate(zip(pts, fr)):
        if i:
            s_acc += (p - pts[i - 1]).length
        ring = []
        pos = []
        for j in range(sides):
            a = 2 * math.pi * j / sides
            r = radii[i] * (1.0 + (jitter * (K.hash01(seed, i, j) - 0.5) if jitter else 0.0))
            co = p + (n * math.cos(a) + b * math.sin(a)) * r
            ring.append(bm.verts.new(co))
            pos.append(co.copy())
        rings.append(ring)
        ring_pos.append(pos)
        vs.append(s_acc / v_scale)
    for i in range(len(rings) - 1):
        r0, r1 = rings[i], rings[i + 1]
        for j in range(sides):
            j1 = (j + 1) % sides
            f = bm.faces.new([r0[j], r0[j1], r1[j1], r1[j]])
            f.smooth = True
            u0 = u_repeat * j / sides
            u1 = u_repeat * (j + 1) / sides
            for loop, uv in zip(f.loops, [(u0, vs[i]), (u1, vs[i]), (u1, vs[i + 1]), (u0, vs[i + 1])]):
                loop[uvl].uv = uv
    caps = [rings[-1]] + ([rings[0]] if cap_bottom else [])
    for ring in caps:
        if radii[rings.index(ring)] < 1e-3:
            continue
        f = bm.faces.new(ring)
        for loop, j in zip(f.loops, range(sides)):
            a = 2 * math.pi * j / sides
            loop[uvl].uv = (0.5 + 0.45 * math.cos(a), 0.5 + 0.45 * math.sin(a))
    _orient_outward(bm)
    acc._append(bm, Matrix.Identity(4))
    return ring_pos


def closed_prism(acc: Acc, bottom, top, uv_scale=96.0):
    """Closed prism between two equal-length vertex loops (bottom / top), outward normals,
    planar-projected UVs (box style per face)."""
    bm = bmesh.new()
    uvl = bm.loops.layers.uv.verify()
    vb = [bm.verts.new(Vector(p)) for p in bottom]
    vt = [bm.verts.new(Vector(p)) for p in top]
    n = len(vb)
    faces = [bm.faces.new([vb[j], vb[(j + 1) % n], vt[(j + 1) % n], vt[j]]) for j in range(n)]
    faces.append(bm.faces.new(list(reversed(vb))))
    faces.append(bm.faces.new(vt))
    _orient_outward(bm)
    for f in bm.faces:
        nrm = f.normal
        ax = max(range(3), key=lambda k: abs(nrm[k]))
        a, b = [k for k in range(3) if k != ax]
        for loop in f.loops:
            loop[uvl].uv = (loop.vert.co[a] / uv_scale, loop.vert.co[b] / uv_scale)
    acc._append(bm, Matrix.Identity(4))


def closed_sphere(acc: Acc, center, radius, scale=(1, 1, 1), seg=10, rings=7):
    bm = bmesh.new()
    bmesh.ops.create_uvsphere(bm, u_segments=seg, v_segments=rings, radius=radius)
    bmesh.ops.transform(bm, matrix=Matrix.Translation(Vector(center))
                        @ Matrix.Diagonal((scale[0], scale[1], scale[2], 1.0)), verts=bm.verts)
    for f in bm.faces:
        f.smooth = True
    _orient_outward(bm)
    acc._append(bm, Matrix.Identity(4))


# =============================================================================================
# Cards, fronds, sway, collision
# =============================================================================================
def bezier(ctrl, n):
    c = [Vector(p) for p in ctrl]
    out = []
    for k in range(n):
        t = k / (n - 1)
        if len(c) == 3:
            out.append(c[0] * (1 - t) ** 2 + c[1] * 2 * (1 - t) * t + c[2] * t * t)
        else:
            out.append(c[0] * (1 - t) ** 3 + c[1] * 3 * (1 - t) ** 2 * t
                       + c[2] * 3 * (1 - t) * t * t + c[3] * t ** 3)
    return out


def strip(acc: Acc, pts, widths, side_vecs, fold=0.0, uv_v=(0.0, 1.0)):
    """Ribbon card along `pts` (u 0..1 across, v along). `fold` drops both edges below the
    centre line (V-section palm frond / banana leaf) by fold * half-width."""
    n = len(pts)
    rows = []
    for i, p in enumerate(pts):
        side = side_vecs[i] if isinstance(side_vecs, list) else side_vecs
        w = widths[i] * 0.5
        drop = Vector((0, 0, -fold * w))
        v = uv_v[0] + (uv_v[1] - uv_v[0]) * i / (n - 1)
        rows.append([(p - side * w + drop, (0.0, v)), (p, (0.5, v)), (p + side * w + drop, (1.0, v))])
    for r0, r1 in zip(rows[:-1], rows[1:]):
        for j in range(2):
            acc.poly([r0[j][0], r0[j + 1][0], r1[j + 1][0], r1[j][0]],
                     [r0[j][1], r0[j + 1][1], r1[j + 1][1], r1[j][1]], smooth=True)


def card(acc: Acc, center, normal, size, roll=0.0, up_hint=UP, aspect=1.0, bend=0.0):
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
    acc.card(Vector(center), right, up, size * aspect, size, (0, 0, 1, 1), bend=bend)


def clump(acc: Acc, rnd, center, radius, n_cards, size, tree_center, bend=True, under=True):
    """Leaf clump: outward-facing (bent) cluster cards spread over a flattened sphere around
    `center`, oriented away from the tree axis, plus a dark underside card."""
    c = Vector(center)
    out = c - Vector(tree_center)
    out.z *= 0.5
    if out.length < 1e-3:
        out = Vector((0, 0, 1))
    out.normalize()
    for k in range(n_cards):
        g = k * 2.39996 + rnd.uniform(-0.3, 0.3)
        zt = 1 - 2 * (k + 0.5) / n_cards
        rr = math.sqrt(max(0.0, 1 - zt * zt))
        d = Vector((math.cos(g) * rr, math.sin(g) * rr, zt * 0.7))
        d = (d + out * 0.9).normalized()
        pos = c + Vector((d.x * radius * 0.55, d.y * radius * 0.55, d.z * radius * 0.35))
        nrm = (d + Vector((rnd.uniform(-0.3, 0.3), rnd.uniform(-0.3, 0.3), rnd.uniform(0.0, 0.5)))).normalized()
        sz = size * rnd.uniform(0.85, 1.15)
        card(acc, pos, nrm, sz, roll=rnd.uniform(-0.6, 0.6), bend=sz * 0.14 if bend else 0.0)
    if under:
        card(acc, c - Vector((0, 0, radius * 0.25)), Vector((0.05, 0.05, -1)), size * 1.2,
             roll=rnd.uniform(0, 3))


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


def col_rings(label, rings, step, surface="wood", clip=False, max_pts=8):
    """Convex hulls along a tube's ring positions every `step` rings (rings subsampled to
    `max_pts` points so every hull stays well under the 64 vertex / 40 face caps)."""
    idx = list(range(0, len(rings) - 1, step)) + [len(rings) - 1]
    for k, (i0, i1) in enumerate(zip(idx[:-1], idx[1:])):
        def sub(r):
            s = max(1, len(r) // max_pts)
            return r[::s][:max_pts]
        prop_lib.add_col_hull(f"{label}_{k}", sub(rings[i0]) + sub(rings[i1]), surface=surface,
                              clip=clip)


def link(acc, sharp=60.0):
    return K.link_acc(acc, recalc=False, sharp_deg=sharp)


def link_solid(acc, sharp=60.0):
    # solids are already welded + oriented outward per island in closed_tube / closed_prism
    return K.link_acc(acc, recalc=False, sharp_deg=sharp)


# =============================================================================================
# Palms (reference: S-curved ringed trunk, root bulb, multi-tier arching fronds, coconuts)
# =============================================================================================
def palm_trunk(c: FM, height, lean, lean_az, s_curve, r_base, r_top, flare, seed):
    az = math.radians(lean_az)
    d = Vector((math.cos(az), math.sin(az), 0.0))
    perp = Vector((-d.y, d.x, 0.0))
    ctrl = [Vector((0, 0, -14)), d * (-s_curve) + perp * (s_curve * 0.3) + Vector((0, 0, height * 0.35)),
            d * (lean * 0.75 + s_curve * 0.6) + Vector((0, 0, height * 0.72)),
            d * lean + Vector((0, 0, height))]
    nseg = 8 if c.lod1 else 22
    pts = bezier(ctrl, nseg + 1)
    radii = []
    for p in pts:
        s = max(0.0, (p.z + 14) / (height + 14))
        bulb = flare * math.exp(-max(0.0, p.z) / 16.0)
        radii.append(r_base + (r_top - r_base) * s ** 0.8 + bulb)
    return pts, radii


def palm(c: FM, *, height, lean, lean_az, s_curve, r_base, r_top, n_fronds, frond_len,
         frond_w, coconuts, dead_fronds, seed, collide):
    rnd = random.Random(seed)
    bark_m = c.bark("palm_bark")
    bark = Acc("trunk", bark_m, box_uv=False)
    pts, radii = palm_trunk(c, height, lean, lean_az, s_curve, r_base, r_top, r_base * 0.9, seed)
    sides = 7 if c.lod1 else 12
    rings = closed_tube(bark, pts, radii, sides=sides, v_scale=72.0, jitter=0.0 if c.lod1 else 0.05,
                        seed=seed)
    top = pts[-1]
    # exposed root bulb fingers around the base (reference: flared root ball)
    if not c.lod1:
        for k in range(9):
            a = 2 * math.pi * k / 9 + rnd.uniform(-0.15, 0.15)
            dv = Vector((math.cos(a), math.sin(a), 0.0))
            p0 = pts[0] + dv * radii[1] * 0.55 + Vector((0, 0, 20))
            p2 = Vector((pts[0].x, pts[0].y, 0)) + dv * (radii[1] + rnd.uniform(9, 15)) + Vector((0, 0, -5))
            p1 = (p0 + p2) * 0.5 + dv * 4 + Vector((0, 0, 3))
            closed_tube(bark, bezier([p0, p1, p2], 5), [5.0, 4.6, 4.0, 3.2, 2.2], sides=6,
                        v_scale=48.0)
    # crown shaft (boot bulge where the fronds attach)
    boots = Acc("crown_base", bark_m, box_uv=False)
    tdir = (pts[-1] - pts[-2]).normalized()
    closed_tube(boots, [top - tdir * 14, top - tdir * 2, top + tdir * 8, top + tdir * 16],
                [r_top * 1.05, r_top * 1.45, r_top * 1.3, r_top * 0.6], sides=sides, v_scale=40.0)
    # fronds: golden-angle azimuths, 4 tiers from upright spears to hanging lower fronds
    fr = Acc("fronds", c.leaf("palm_frond"), box_uv=False)
    n = max(8, n_fronds // 2) if c.lod1 else n_fronds
    segs = 6 if c.lod1 else 12
    crown_c = top + tdir * 8
    for i in range(n):
        az = i * 2.39996 + rnd.uniform(-0.12, 0.12)
        tier = i % 4
        e0 = math.radians({0: rnd.uniform(50, 70), 1: rnd.uniform(25, 42),
                           2: rnd.uniform(5, 20), 3: rnd.uniform(-20, -5)}[tier])
        L = frond_len * {0: 0.78, 1: 1.0, 2: 1.05, 3: 0.95}[tier] * rnd.uniform(0.9, 1.08)
        bendk = {0: 0.7, 1: 0.95, 2: 1.2, 3: 1.35}[tier] * rnd.uniform(0.9, 1.1)
        h = Vector((math.cos(az), math.sin(az), 0.0))
        side = Vector((-math.sin(az), math.cos(az), 0.0))
        base = crown_c + h * (r_top * 0.8) + Vector((0, 0, rnd.uniform(-3, 4)))
        cps = []
        p = base.copy()
        ang = e0
        step = L / segs
        for k in range(segs + 1):
            cps.append(p.copy())
            dirv = h * math.cos(ang) + UP * math.sin(ang)
            p = p + dirv * step
            ang -= bendk * (1.0 / segs) * (0.4 + 1.2 * k / segs)  # increasing droop to the tip
        wid = [frond_w * (0.45 + 0.55 * math.sin(math.pi * min(1.0, 0.12 + 0.95 * k / segs)) ** 0.6)
               for k in range(segs + 1)]
        # slight twist: leaflet plane tilts outward along the frond
        sides_v = [(side * math.cos(0.25 * k / segs) + UP * math.sin(0.25 * k / segs)).normalized()
                   for k in range(segs + 1)]
        strip(fr, cps, wid, sides_v, fold=0.0 if c.lod1 else 0.55)
    dead = None
    if dead_fronds and not c.lod1:
        dead = Acc("fronds_dead", c.leaf("palm_frond_dead"), box_uv=False)
        for i in range(dead_fronds):
            az = 2 * math.pi * (i + 0.37) / dead_fronds + 0.6
            h = Vector((math.cos(az), math.sin(az), 0.0))
            side = Vector((-math.sin(az), math.cos(az), 0.0))
            base = crown_c - tdir * 6 + h * r_top
            Ld = frond_len * 0.8
            cps = [base + h * (6 + 16 * t - 6 * t * t) - UP * (Ld * t) for t in (k / 7 for k in range(8))]
            strip(dead, cps, [frond_w * 0.55 * (0.5 + 0.5 * math.sin(math.pi * min(1, 0.15 + k / 7)))
                              for k in range(8)], side, fold=0.9)
    objs = [link_solid(bark), link_solid(boots)]
    fo = link(fr)
    do = link(dead) if dead is not None else None
    if coconuts:
        nut = Acc("coconuts", c.factor("dublon_coconut", (0.40, 0.38, 0.20), rough=0.55), box_uv=True)
        cnt = coconuts if not c.lod1 else max(3, coconuts // 3)
        for k in range(cnt):
            a = 2 * math.pi * k / cnt + rnd.uniform(-0.25, 0.25)
            rr = r_top * 1.25 + rnd.uniform(1, 4)
            cz = -4 - (k % 3) * 5 - rnd.uniform(0, 3)
            closed_sphere(nut, crown_c + Vector((math.cos(a) * rr, math.sin(a) * rr, cz)),
                          5.8, scale=(1, 1, 1.12), seg=10 if not c.lod1 else 6,
                          rings=7 if not c.lod1 else 4)
        link_solid(nut)
    if not c.lod1:
        sway(fo, crown_c, 8.0, frond_len * 1.05, 0.95)
        sway(do, crown_c, 6.0, frond_len, 0.55)
    if collide:
        col_rings("trunk", rings, max(1, len(rings) // 6))
    del objs


def build_palm_a(c, collide):  # reference: tall, gentle S-curve, prominent root bulb
    palm(c, height=520, lean=70, lean_az=25, s_curve=26, r_base=11.5, r_top=8.0, n_fronds=20,
         frond_len=212, frond_w=64, coconuts=9, dead_fronds=2, seed=11, collide=collide)


def build_palm_b(c, collide):  # reference: tallest, slender, pronounced lean
    palm(c, height=560, lean=105, lean_az=-30, s_curve=14, r_base=10.5, r_top=7.5, n_fronds=19,
         frond_len=205, frond_w=62, coconuts=11, dead_fronds=1, seed=23, collide=collide)


def build_palm_short(c, collide):  # reference: young palm, big low crown
    palm(c, height=230, lean=30, lean_az=140, s_curve=10, r_base=11.0, r_top=9.0, n_fronds=18,
         frond_len=190, frond_w=62, coconuts=6, dead_fronds=1, seed=37, collide=collide)


# =============================================================================================
# Broadleaf trees (reference: breadfruit Y-branching + clumped crown; banyan umbrella)
# =============================================================================================
def limb(acc, rnd, p0, p1, r0, r1, sides, rise=20.0, n=6):
    p0, p1 = Vector(p0), Vector(p1)
    mid = (p0 + p1) * 0.5 + Vector((rnd.uniform(-8, 8), rnd.uniform(-8, 8), rise))
    pts = bezier([p0, mid, p1], n)
    return closed_tube(acc, pts, [r0 + (r1 - r0) * k / (n - 1) for k in range(n)], sides=sides,
                       v_scale=96.0)


def root_flare(acc, rnd, base_r, n, top_z, reach, r0, sides=6):
    for k in range(n):
        a = 2 * math.pi * k / n + rnd.uniform(-0.2, 0.2)
        dv = Vector((math.cos(a), math.sin(a), 0.0))
        p0 = dv * base_r * 0.5 + Vector((0, 0, top_z))
        p2 = dv * (base_r + reach) + Vector((0, 0, -6))
        p1 = dv * (base_r * 0.9 + reach * 0.35) + Vector((0, 0, top_z * 0.25))
        closed_tube(acc, bezier([p0, p1, p2], 5), [r0, r0 * 0.9, r0 * 0.75, r0 * 0.55, r0 * 0.35],
                    sides=sides, v_scale=64.0)


def build_breadfruit(c: FM, collide):
    rnd = random.Random(41)
    bark = Acc("trunk", c.bark("tree_bark"), box_uv=False)
    sides = 6 if c.lod1 else 11
    trunk_pts = bezier([(0, 0, -12), (4, 2, 70), (2, -2, 138)], 6 if c.lod1 else 9)
    t_r = [19 - 6 * k / (len(trunk_pts) - 1) for k in range(len(trunk_pts))]
    t_r[0] += 4
    rings = closed_tube(bark, trunk_pts, t_r, sides=sides, v_scale=128.0, jitter=0.06, seed=3)
    if not c.lod1:
        root_flare(bark, rnd, 16, 6, 26, 22, 8.0)
    fork = trunk_pts[-1]
    # 4 primary limbs (reference: low Y-branching) -> 2 secondaries each -> leaf clumps
    clumps = []
    prim = []
    n_prim = 4
    for k in range(n_prim):
        a = 2 * math.pi * k / n_prim + rnd.uniform(-0.25, 0.25) + 0.4
        dv = Vector((math.cos(a), math.sin(a), 0.0))
        end = fork + dv * rnd.uniform(70, 95) + Vector((0, 0, rnd.uniform(95, 130)))
        prim.append(limb(bark, rnd, fork - Vector((0, 0, 14)), end, 11, 6.5, 6 if c.lod1 else 9,
                         rise=10))
        for s in (-1, 1):
            a2 = a + s * rnd.uniform(0.35, 0.6)
            dv2 = Vector((math.cos(a2), math.sin(a2), 0.0))
            tip = end + dv2 * rnd.uniform(55, 80) + Vector((0, 0, rnd.uniform(45, 85)))
            if not c.lod1:
                limb(bark, rnd, end, tip, 6, 3.0, 6, rise=8, n=5)
            clumps.append((tip, rnd.uniform(62, 78)))
        clumps.append((end + Vector((0, 0, 24)), 62))
        mid_a = a + math.pi / n_prim
        clumps.append((Vector((math.cos(mid_a) * 118, math.sin(mid_a) * 118, rnd.uniform(285, 320))), 58))
    # central leader up into the crown top (no floating clump)
    leader_top = fork + Vector((6, -4, 225))
    limb(bark, rnd, fork - Vector((0, 0, 10)), leader_top, 9, 4.5, 6 if c.lod1 else 8, rise=0, n=5)
    clumps.append((leader_top + Vector((0, 0, 18)), 74))
    if not c.lod1:
        for k in range(3):
            a = 2 * math.pi * k / 3 + 0.9
            clumps.append((leader_top + Vector((math.cos(a) * 55, math.sin(a) * 55, -30)), 60))
    link_solid(bark)
    leaves = Acc("crown", c.leaf("broadleaf_cluster"), box_uv=False)
    for (p, r) in clumps:
        clump(leaves, rnd, p, r * 1.3, 4 if c.lod1 else 8, r * 1.4, (0, 0, 290),
              bend=not c.lod1, under=not c.lod1)
    lo = link(leaves)
    if not c.lod1:
        fruit = Acc("fruit", c.factor("dublon_breadfruit", (0.42, 0.50, 0.24), rough=0.6), box_uv=True)
        for k in range(7):
            p, r = clumps[rnd.randrange(len(clumps))]
            a = rnd.uniform(0, 2 * math.pi)
            closed_sphere(fruit, p + Vector((math.cos(a) * r * 0.5, math.sin(a) * r * 0.5, -r * 0.45)),
                          6.5, scale=(1, 1, 1.1), seg=10, rings=6)
        link_solid(fruit)
        sway(lo, (0, 0, 220), 50, 230, 0.75)
    if collide:
        col_rings("trunk", rings, 2)
        for k, pr in enumerate(prim):
            col_rings(f"limb_{k}", pr[:4], 3)


def build_banyan(c: FM, collide):
    rnd = random.Random(53)
    sides = 6 if c.lod1 else 10
    bark = Acc("trunk", c.bark("tree_bark"), box_uv=False)
    main_rings = []
    n_stems = 3 if c.lod1 else 5
    for k in range(n_stems):  # fused twisting stems forming the massive trunk
        a = 2 * math.pi * k / n_stems + 0.4
        o = Vector((math.cos(a) * 14, math.sin(a) * 14, 0))
        o2 = Vector((math.cos(a + 0.5) * 10, math.sin(a + 0.5) * 10, 0))
        pts = bezier([o + Vector((0, 0, -12)), o2 * 0.7 + Vector((0, 0, 120)),
                      o * 0.5 + Vector((0, 0, 230)), o * 1.8 + Vector((0, 0, 285))], 6 if c.lod1 else 9)
        main_rings.append(closed_tube(bark, pts, [26 - 11 * j / (len(pts) - 1) for j in range(len(pts))],
                                      sides=sides, v_scale=128.0, jitter=0.08, seed=k))
    # plank buttress roots (closed convex fins)
    fins = []
    for k in range(6 if not c.lod1 else 4):
        a = 2 * math.pi * k / 6 + rnd.uniform(-0.2, 0.2)
        L = rnd.uniform(70, 100)
        h = rnd.uniform(70, 100)
        d = Vector((math.cos(a), math.sin(a), 0))
        s = Vector((-math.sin(a), math.cos(a), 0)) * 4.5
        p0, p1, p2 = d * 18, d * L, d * 18 + Vector((0, 0, h))
        pts = [p0 + s, p1 + s * 0.35, p2 + s * 0.8, p0 - s, p1 - s * 0.35, p2 - s * 0.8]
        pts = [p - Vector((0, 0, 8)) if p.z < 1 else p for p in pts]
        hb = bmesh.new()
        for p in pts:
            hb.verts.new(p)
        bmesh.ops.convex_hull(hb, input=list(hb.verts))
        _orient_outward(hb)
        uvl = hb.loops.layers.uv.verify()
        for f in hb.faces:
            for loop in f.loops:
                loop[uvl].uv = ((loop.vert.co.x + loop.vert.co.y) / 96.0, loop.vert.co.z / 96.0)
        bark._append(hb, Matrix.Identity(4))
        fins.append(pts)
    # spreading horizontal limbs (umbrella) + aerial prop roots dropping to the ground
    n_limbs = 6 if c.lod1 else 9
    limb_tips = []
    for k in range(n_limbs):
        a = 2 * math.pi * k / n_limbs + rnd.uniform(-0.2, 0.2)
        dv = Vector((math.cos(a), math.sin(a), 0))
        rr = rnd.uniform(205, 245)
        p0 = dv * 20 + Vector((0, 0, 255))
        p2 = dv * rr + Vector((0, 0, rnd.uniform(318, 340)))
        limb(bark, rnd, p0, p2, 12, 4.5, 6 if c.lod1 else 8, rise=25, n=6)
        limb_tips.append((dv, rr, p2))
    roots = []
    n_roots = 5 if c.lod1 else 11
    for k in range(n_roots):
        dv, rr, p2 = limb_tips[k % n_limbs]
        f = rnd.uniform(0.35, 0.85)
        top = dv * (20 + (rr - 20) * f) + Vector((0, 0, 255 + (p2.z - 255) * f + 15 * f * (1 - f) * 4 - 6))
        side = Vector((-dv.y, dv.x, 0)) * rnd.uniform(-10, 10)
        top = top + side
        bot = Vector((top.x, top.y, -8))
        r = rnd.uniform(2.2, 4.5) if k % 3 else rnd.uniform(6.0, 9.0)
        pts = [bot, (bot * 0.65 + top * 0.35) + Vector((rnd.uniform(-2, 2), rnd.uniform(-2, 2), 0)),
               (bot * 0.25 + top * 0.75), top]
        roots.append((r, closed_tube(bark, pts, [r * 1.25, r, r * 0.95, r * 0.8], sides=5 if c.lod1 else 7,
                                     v_scale=96.0)))
    link_solid(bark)
    leaves = Acc("crown", c.leaf("jungle_cluster"), box_uv=False)
    clusters = [((0, 0, 405), 80)]
    for dv, rr, p2 in limb_tips:
        clusters.append((p2 + Vector((0, 0, 22)), 70))  # outer rim, lowest layer
        clusters.append((dv * rr * 0.62 + Vector((0, 0, 372)), 72))
    if not c.lod1:
        for k in range(6):
            a = 2 * math.pi * k / 6 + 0.3
            clusters.append(((math.cos(a) * 105, math.sin(a) * 105, rnd.uniform(392, 408)), 70))
        for k in range(5):  # upper layer: layered umbrella like the reference
            a = 2 * math.pi * k / 5 + 0.9
            clusters.append(((math.cos(a) * 170, math.sin(a) * 170, rnd.uniform(380, 400)), 64))
        for dv, rr, p2 in limb_tips:  # lower drooping skirt under the rim
            clusters.append((dv * rr * 0.85 + Vector((0, 0, 318)), 56))
    for (p, r) in clusters:
        clump(leaves, rnd, p, r * 1.5, 4 if c.lod1 else 7, r * 1.25, (0, 0, 250), bend=not c.lod1,
              under=True)
    lo = link(leaves)
    if not c.lod1:
        sway(lo, (0, 0, 300), 60, 270, 0.65)
    if collide:
        for k, r in enumerate(main_rings):
            col_rings(f"trunk_{k}", r, max(1, len(r) // 3))
        for k, f in enumerate(fins):
            prop_lib.add_col_hull(f"buttress_{k}", f, surface="wood")
        for k, (r, rr) in enumerate(roots):
            if r >= 4.0:
                col_rings(f"aerial_root_{k}", rr, 3)


# =============================================================================================
# Mangroves, banana, pandanus
# =============================================================================================
def build_mangrove(c: FM, collide):
    rnd = random.Random(67)
    bark = Acc("roots_trunks", c.bark("tree_bark"), box_uv=False)
    leaves = Acc("canopy", c.leaf("mangrove_cluster"), box_uv=False)
    trees = [(-62, -40, 1.0), (58, -52, 0.88), (-34, 62, 0.92), (64, 50, 0.82)]
    for ti, (tx, ty, sc) in enumerate(trees):
        base = Vector((tx, ty, 0))
        tz = 46 * sc
        trunks = 2 if c.lod1 else 3
        tops = []
        for k in range(trunks):  # several thin trunks per tree (reference)
            a = 2 * math.pi * k / trunks + ti
            o = Vector((math.cos(a), math.sin(a), 0)) * 6
            top = base + o * 2.2 + Vector((0, 0, 150 * sc))
            closed_tube(bark, bezier([base + o + Vector((0, 0, tz - 6)), base + o * 1.5 + Vector((0, 0, 100 * sc)), top], 5),
                        [4.4 * sc + 0.8, 3.6, 3.0, 2.6, 2.2], sides=6 if c.lod1 else 7, v_scale=64.0)
            tops.append(top)
        nr = 5 if c.lod1 else 10
        for k in range(nr):  # arching stilt roots
            a = 2 * math.pi * k / nr + rnd.uniform(-0.2, 0.2)
            d = Vector((math.cos(a), math.sin(a), 0))
            start = base + d * 4 + Vector((0, 0, tz + rnd.uniform(-6, 12)))
            end = base + d * rnd.uniform(42, 62) * sc + Vector((0, 0, -6))
            mid = start + d * 32 * sc + Vector((0, 0, 16 * sc))
            npt = 5 if c.lod1 else 7
            closed_tube(bark, bezier([start, mid, end], npt),
                        [2.8 - 1.0 * j / (npt - 1) for j in range(npt)], sides=5, v_scale=48.0)
        ctop = sum(tops, Vector()) / len(tops)
        cl = [(ctop + Vector((0, 0, 18)), 50 * sc)] + [
            (ctop + Vector((math.cos(a) * 46 * sc, math.sin(a) * 46 * sc, rnd.uniform(-10, 8))), 44 * sc)
            for a in (2 * math.pi * k / 6 + ti for k in range(6 if not c.lod1 else 3))]
        if not c.lod1:
            cl += [(ctop + Vector((math.cos(a) * 30 * sc, math.sin(a) * 30 * sc, -26 * sc)), 36 * sc)
                   for a in (2 * math.pi * k / 4 + ti + 0.4 for k in range(4))]
        for (p, r) in cl:
            clump(leaves, rnd, p, r * 1.4, 4 if c.lod1 else 8, r * 1.5, ctop - Vector((0, 0, 30)),
                  bend=not c.lod1, under=True)
        if collide:
            prop_lib.add_col_box(f"roots_{ti}", (tx, ty, 28 * sc), (110 * sc, 110 * sc, 56 * sc),
                                 surface="wood", clip=True)
            prop_lib.add_col_box(f"canopy_{ti}", (tx, ty, ctop.z + 6), (130 * sc, 130 * sc, 70 * sc),
                                 surface="wood", clip=True)
    link_solid(bark)
    lo = link(leaves)
    if not c.lod1:
        sway(lo, (0, 0, 100), 20, 170, 0.6)


def banana_leaf(acc, top, az, e0_deg, L, W, segs, bendk, fold):
    h = Vector((math.cos(az), math.sin(az), 0.0))
    side = Vector((-math.sin(az), math.cos(az), 0.0))
    p = top.copy()
    ang = math.radians(e0_deg)
    pts = []
    for k in range(segs + 1):
        pts.append(p.copy())
        p = p + (h * math.cos(ang) + UP * math.sin(ang)) * (L / segs)
        ang -= bendk / segs * (0.3 + 1.4 * k / segs)
    strip(acc, pts, [W] * (segs + 1), side, fold=fold)


def build_banana(c: FM, collide):
    rnd = random.Random(71)
    stem = Acc("pseudostems", c.bark("banana_stem"), box_uv=False)
    leaf = Acc("leaves", c.leaf("banana_leaf"), box_uv=False)
    dead = Acc("leaves_dead", c.leaf("banana_leaf_dead"), box_uv=False) if not c.lod1 else None
    stems = [(0, 0, 112, 9.0), (-17, 12, 92, 7.5), (16, -12, 76, 7.0), (3, 19, 56, 5.5)]
    if c.lod1:
        stems = stems[:3]
    tops = []
    for si, (x, y, h, r) in enumerate(stems):
        base = Vector((x, y, -6))
        top = base + Vector((rnd.uniform(-5, 5), rnd.uniform(-5, 5), h))
        closed_tube(stem, [base, base * 0.5 + top * 0.5, top], [r + 2.0, r, r * 0.78],
                    sides=6 if c.lod1 else 9, v_scale=64.0)
        tops.append((top, h))
        nl = 4 if c.lod1 else 8
        for k in range(nl):
            az = k * 2.39996 + si * 1.3 + rnd.uniform(-0.2, 0.2)
            L = rnd.uniform(100, 128) * (0.72 + 0.28 * h / 112)
            e0 = rnd.uniform(60, 82) if k % 2 == 0 else rnd.uniform(32, 58)
            banana_leaf(leaf, top - Vector((0, 0, 3 + 3 * (k % 3))), az, e0, L, L * 0.36,
                        4 if c.lod1 else 8, rnd.uniform(1.0, 1.7), 0.0 if c.lod1 else 0.3)
    if dead is not None:  # dry brown hanging leaf (reference)
        top, h = tops[0]
        banana_leaf(dead, top - Vector((0, 0, 8)), 2.2, -60, 70, 22, 6, 0.6, 0.6)
    link_solid(stem)
    lo = link(leaf)
    if dead is not None:
        link(dead)
    if not c.lod1:
        bunch = Acc("bunch", c.factor("dublon_banana_bunch", (0.40, 0.46, 0.20), rough=0.6), box_uv=True)
        top, h = tops[0]
        stalk = Acc("bunch_stalk", c.bark("banana_stem"), box_uv=False)
        sp = [top - Vector((0, 0, 6)), top + Vector((12, 4, -14)), top + Vector((15, 5, -40))]
        closed_tube(stalk, sp, [2.2, 2.0, 1.8], sides=6, v_scale=48.0)
        link_solid(stalk)
        for k in range(10):
            a = 2 * math.pi * k / 5
            z = -22 - 5 * (k // 5)
            closed_sphere(bunch, top + Vector((15 + math.cos(a) * 4.5, 5 + math.sin(a) * 4.5, z)), 2.8,
                          scale=(1, 1, 2.2), seg=8, rings=5)
        link_solid(bunch)
        sway(lo, (0, 0, 60), 10, 120, 0.85)
    if collide:
        prop_lib.add_col_box("core", (0, 0, 56), (64, 64, 112), surface="wood", clip=True)


def build_pandanus(c: FM, collide):
    rnd = random.Random(83)
    bark = Acc("trunk", c.bark("tree_bark"), box_uv=False)
    sides = 6 if c.lod1 else 9
    trunk = bezier([(0, 0, 40), (10, 4, 120), (26, 8, 190)], 5 if c.lod1 else 8)
    rings = closed_tube(bark, trunk, [8.5 - 2.5 * k / (len(trunk) - 1) for k in range(len(trunk))],
                        sides=sides, v_scale=64.0, jitter=0.05, seed=5)
    nr = 4 if c.lod1 else 7
    roots = []
    for k in range(nr):  # conical stilt prop roots (reference tripod)
        a = 2 * math.pi * k / nr + rnd.uniform(-0.2, 0.2)
        top = Vector((math.cos(a) * 4, math.sin(a) * 4, rnd.uniform(46, 70)))
        bot = Vector((math.cos(a) * rnd.uniform(34, 48), math.sin(a) * rnd.uniform(34, 48), -6))
        mid = top * 0.5 + bot * 0.5 + Vector((math.cos(a) * 4, math.sin(a) * 4, 4))
        roots.append(closed_tube(bark, bezier([bot, mid, top], 4), [3.4, 3.0, 2.6, 2.4], sides=5,
                                 v_scale=48.0))
    # branching crown: 3 forks, two of them forking again (reference)
    tips = []
    fork = trunk[-1]
    forks = [(Vector((70, 12, 270)), True), (Vector((-46, 46, 290)), True), (Vector((12, -58, 262)), False)]
    for end, sub in forks:
        limb(bark, rnd, fork, end, 5.5, 3.6, 6, rise=12, n=5)
        if not c.lod1:
            d = (end - fork)
            d.z = 0
            d.normalize()
            perp = Vector((-d.y, d.x, 0))
            for s in (-1, 1):
                t2 = end + d * 26 + perp * s * 30 + Vector((0, 0, 34))
                limb(bark, rnd, end, t2, 3.6, 2.6, 6, rise=6, n=4)
                tips.append(t2)
        else:
            tips.append(end)
    link_solid(bark)
    lf = Acc("rosettes", c.leaf("pandanus_rosette"), box_uv=False)
    for t in tips:  # spiky starburst rosette: crossed vertical fans + drooping skirt
        nc = 3 if c.lod1 else 5
        sz = 104 if c.lod1 else 96
        for k in range(nc):
            a = math.pi * k / nc + rnd.uniform(-0.1, 0.1)
            out = Vector((math.cos(a), math.sin(a), 0))
            card(lf, t + Vector((0, 0, sz * 0.36)), out, sz, roll=0.0)
        if not c.lod1:
            for k in range(5):
                a = 2 * math.pi * k / 5 + 0.4
                dv = Vector((math.cos(a), math.sin(a), 0))
                card(lf, t + dv * 22 + Vector((0, 0, -6)), (dv * 0.7 + Vector((0, 0, 1))).normalized(),
                     92, roll=0.0, up_hint=dv)
    lo = link(lf)
    if not c.lod1:
        fruit = Acc("fruit", c.factor("dublon_pandanus_fruit", (0.55, 0.46, 0.20), rough=0.7), box_uv=True)
        closed_sphere(fruit, tips[0] + Vector((4, 0, -14)), 9, scale=(1, 1, 1.25), seg=10, rings=7)
        link_solid(fruit)
        sway(lo, (0, 0, 220), 20, 120, 0.75)
    if collide:
        col_rings("trunk", rings, 2)
        for k, r in enumerate(roots):
            col_rings(f"prop_root_{k}", r, 1)


# =============================================================================================
# Bamboo hedge, hibiscus bush
# =============================================================================================
def build_bamboo_hedge(c: FM, collide):
    rnd = random.Random(97)
    culm = Acc("culms", c.bark("bamboo_culm", rough=0.5), box_uv=False)
    n = 18 if c.lod1 else 44
    tops = []
    for k in range(n):
        x = -120 + 240 * (k + rnd.random() * 0.8) / n
        y = rnd.uniform(-22, 22)
        h = rnd.uniform(190, 245)
        lean = Vector((x * 0.0009 + rnd.uniform(-0.08, 0.08), y * 0.003 + rnd.uniform(-0.06, 0.06), 1)).normalized()
        base = Vector((x, y, -6))
        # Scatter samples the centre of the hedge. On a 32-degree bank the outer
        # stalks can be ~78 units above the soil. Continue the lower segment down
        # its own axis in both LODs, keeping the crowns and collision unchanged.
        root = base - lean * 96
        pts = [root, base + lean * h * 0.5, base + lean * h + Vector((lean.x, lean.y, 0)) * h * 0.06]
        closed_tube(culm, pts, [3.3, 2.9, 2.0], sides=5 if c.lod1 else 7, v_scale=128.0)
        tops.append(pts[-1])
    link_solid(culm)
    core = Acc("hedge_core", c.leaf("bamboo_leaves"), box_uv=False)
    lv = Acc("bamboo_leaves", c.leaf("bamboo_leaves"), box_uv=False)
    # dense core lattice (blocks sight; backs the solid col box)
    ys = (-14, 0, 14) if c.lod1 else (-16, -8, 0, 8, 16)
    for y in ys:
        for x in range(-104, 105, 52):
            for z in (80, 170):
                core.card(Vector((x + rnd.uniform(-8, 8), y, z)), Vector((1, 0, 0)), UP, 72, 96, (0, 0, 1, 1))
    if not c.lod1:
        for x in range(-112, 113, 28):
            core.card(Vector((x, 0, 120)), Vector((0, 1, 0)), UP, 40, 200, (0, 0, 1, 1))
    # outer feathery sprays along the upper 2/3 + top plumes (reference)
    for s in (1, -1):
        for x in range(-104, 105, 22 if not c.lod1 else 52):
            for z in ((84, 124, 164, 204) if not c.lod1 else (110, 180)):
                card(lv, Vector((x + rnd.uniform(-8, 8), s * rnd.uniform(20, 28), z + rnd.uniform(-10, 12))),
                     Vector((rnd.uniform(-0.25, 0.25), s, rnd.uniform(-0.1, 0.25))), rnd.uniform(66, 86),
                     roll=rnd.uniform(-0.5, 0.5), bend=0.0 if c.lod1 else 10.0)
    for t in tops[:: 1 if not c.lod1 else 3]:
        card(lv, t + Vector((0, 0, -16)), Vector((rnd.uniform(-0.4, 0.4), rnd.uniform(-1, 1), 0.5)),
             rnd.uniform(46, 58), roll=rnd.uniform(-0.6, 0.6))
    co = link(core)
    lo = link(lv)
    if not c.lod1:
        sway(lo, (0, 0, 0), 80, 250, 0.7)
        sway(co, (0, 0, 0), 120, 250, 0.25)
    if collide:
        prop_lib.add_col_box("hedge_core", (0, 0, 110), (240, 36, 200), surface="wood")


def build_hibiscus(c: FM, collide):
    rnd = random.Random(101)
    lf = Acc("bush", c.leaf("hibiscus_bush"), box_uv=False)
    twigs = Acc("twigs", c.bark("tree_bark"), box_uv=False) if not c.lod1 else None
    nv = 3 if c.lod1 else 4
    for k in range(nv):  # crossed vertical core cards (wider than tall: dome)
        a = math.pi * k / nv
        card(lf, Vector((0, 0, 31)), Vector((math.cos(a), math.sin(a), 0)), 62, roll=0, aspect=1.45)
    if c.lod1:
        card(lf, Vector((0, 0, 50)), Vector((0.1, 0.1, 1)), 70, roll=0.4)
    if not c.lod1:
        for k in range(10):  # outward dome shell (reference: rounded dense dome)
            g = k * 2.39996
            zt = 0.85 - 1.3 * (k + 0.5) / 10
            rr = math.sqrt(max(0.0, 1 - zt * zt))
            d = Vector((math.cos(g) * rr, math.sin(g) * rr, max(-0.2, zt)))
            card(lf, Vector((d.x * 32, d.y * 32, 28 + d.z * 16)), d, rnd.uniform(46, 56),
                 roll=rnd.uniform(-0.5, 0.5), bend=6.0)
        for k in range(3):  # gently domed top layer (tilted, never edge-on)
            a = 2 * math.pi * k / 3
            card(lf, Vector((math.cos(a) * 12, math.sin(a) * 12, 48)),
                 Vector((math.cos(a) * 0.45, math.sin(a) * 0.45, 1)), 58, roll=rnd.uniform(0, 3), bend=7.0)
        for k in range(5):  # woody stems at the base
            a = 2 * math.pi * k / 5
            p0 = Vector((math.cos(a) * 3, math.sin(a) * 3, -4))
            p1 = Vector((math.cos(a) * 18, math.sin(a) * 18, 30))
            closed_tube(twigs, [p0, (p0 + p1) * 0.5, p1], [1.8, 1.5, 1.1], sides=5, v_scale=32.0)
        link_solid(twigs)
    lo = link(lf)
    if not c.lod1:
        sway(lo, (0, 0, 0), 14, 64, 0.6)


# =============================================================================================
# Basalt outcrop (reference: stacked columnar hexagonal basalt with mossy tops)
# =============================================================================================
def hex_loop(cx, cy, r, z, rot, rnd=None, jit=0.0):
    pts = []
    for k in range(6):
        a = rot + math.pi / 3 * k
        rr = r * (1 + (rnd.uniform(-jit, jit) if rnd else 0.0))
        pts.append(Vector((cx + math.cos(a) * rr, cy + math.sin(a) * rr, z)))
    return pts


BASALT_SKIRT_Z = -56.0  # column + col_rock hull bottoms (pack.toml sinks scatter z_offset -48)
BASALT_UV = 448.0  # == pack.toml terrain/volcanic_basalt uv_world_size: same texel scale as ground


def build_basalt(c: FM, collide):
    rnd = random.Random(113)
    rock = Acc("basalt", c.rock(), box_uv=False)
    moss = Acc("moss", c.bark("moss"), box_uv=False)
    # packed hexagonal column grid over the 256 x 192 footprint (reference: tight columnar
    # jointing), heights stepping down from the back (-X) crest toward the front (+X)
    R = 21.5
    d = R * math.sqrt(3.0)
    cols = []
    for j in range(-5, 6):
        for i in range(-6, 7):
            x = d * (i + 0.5 * (j % 2))
            y = 1.5 * R * j
            if (x / 120.0) ** 2 + (y / 88.0) ** 2 > 1.0:
                continue
            crest = 1.0 - ((x + 46) / 175.0) ** 2 - (y / 112.0) ** 2
            h = 22 + 140 * max(0.0, crest)
            h = round(h / 14.0) * 14.0 + rnd.uniform(-5, 5)  # stepped terraces
            cols.append((x + rnd.uniform(-1, 1), y + rnd.uniform(-1, 1), R * rnd.uniform(0.94, 0.99),
                         max(16.0, h)))
    hulls = []
    for i, (x, y, r, h) in enumerate(cols):
        rot = math.pi / 6 + rnd.uniform(-0.04, 0.04)
        tilt_x, tilt_y = rnd.uniform(-0.1, 0.1), rnd.uniform(-0.1, 0.1)
        bottom = hex_loop(x, y, r, BASALT_SKIRT_Z, rot)  # deep root skirt: never hovers on slopes
        ch = min(6.0, h * 0.08)  # chamfer at the top rim
        mid = [Vector((p.x, p.y, h + (p.x - x) * tilt_x + (p.y - y) * tilt_y - ch))
               for p in hex_loop(x, y, r, 0, rot, rnd, 0.0)]
        top = [Vector((x + (p.x - x) * 0.82, y + (p.y - y) * 0.82, p.z + ch)) for p in mid]
        if c.lod1:  # LOD1: plain prism to the chamfer-top height, no chamfer ring
            closed_prism(rock, bottom, [Vector((q.x, q.y, q.z + ch)) for q in mid], uv_scale=BASALT_UV)
            hulls.append(bottom + mid)
            continue
        # closed: bottom -> mid prism, plus chamfer ring + top cap (one welded shell)
        bm = bmesh.new()
        uvl = bm.loops.layers.uv.verify()
        vb = [bm.verts.new(p) for p in bottom]
        vm = [bm.verts.new(p) for p in mid]
        vt = [bm.verts.new(p) for p in top]
        for j in range(6):
            j1 = (j + 1) % 6
            bm.faces.new([vb[j], vb[j1], vm[j1], vm[j]])
            bm.faces.new([vm[j], vm[j1], vt[j1], vt[j]])
        bm.faces.new(list(reversed(vb)))
        top_face = bm.faces.new(vt)
        _orient_outward(bm)
        for f in bm.faces:
            nrm = f.normal
            ax = max(range(3), key=lambda k: abs(nrm[k]))
            a, b = [k for k in range(3) if k != ax]
            for loop in f.loops:
                loop[uvl].uv = (loop.vert.co[a] / BASALT_UV, loop.vert.co[b] / BASALT_UV)
        rock._append(bm, Matrix.Identity(4))
        # moss pad: separate closed slab sunk 2u into the top (never coplanar with the rock)
        if not c.lod1 and rnd.random() < 0.45:
            mt = [Vector((x + (p.x - x) * 0.78, y + (p.y - y) * 0.78, p.z + 1.6)) for p in top]
            mb = [Vector((p.x, p.y, p.z - 3.6)) for p in mt]
            closed_prism(moss, mb, mt, uv_scale=64.0)
        hulls.append(bottom + mid + top)
        del top_face
    link_solid(rock, sharp=30.0)
    link_solid(moss, sharp=30.0)
    fern = Acc("fern_cap", c.leaf("fern_cap"), box_uv=False)
    tops = sorted(cols, key=lambda q: -q[3])[1:12:2 if not c.lod1 else 4]
    for (x, y, r, h) in tops:
        for k in range(2):
            a = math.pi * k / 3 + 0.3
            card(fern, Vector((x + rnd.uniform(-6, 6), y + rnd.uniform(-6, 6), h + 18)),
                 Vector((math.cos(a), math.sin(a), 0.15)), rnd.uniform(40, 52))
    fo = link(fern)
    if not c.lod1:
        sway(fo, (0, 0, 60), 50, 200, 0.4)
    if collide:
        for i, pts in enumerate(hulls):
            prop_lib.add_col_hull(f"rock_{i}", pts)


# =============================================================================================
PROPS = {
    "palm_coconut_tall_a": (build_palm_a, (360, 360, 600), True, True, "tree",
                            "Tall coastal coconut palm: gently S-curved ringed grey trunk on a flared root bulb, crown shaft, 18 multi-tier arching V-folded pinnate fronds, dead hanging fronds and a coconut cluster."),
    "palm_coconut_tall_b": (build_palm_b, (380, 380, 620), True, True, "tree",
                            "Tallest seaside coconut palm with a strong curved lean, 17 arching fronds, a dead frond and a heavy coconut cluster."),
    "palm_coconut_short": (build_palm_short, (300, 300, 330), True, True, "tree",
                           "Young mid-story coconut palm: short stout ringed trunk and a big low crown of arching fronds breaking sightlines along coastal roads."),
    "tree_breadfruit": (build_breadfruit, (420, 420, 520), True, True, "tree",
                        "Micronesian breadfruit tree: flared grey trunk forking low into four limbs with clumped crowns of deeply lobed leaves and green breadfruits."),
    "tree_banyan_jungle": (build_banyan, (500, 500, 540), True, True, "tree",
                           "Buttress-rooted jungle banyan: fused twisting trunk, six plank buttresses, eight spreading limbs, sixteen aerial prop roots and a broad umbrella canopy."),
    "mangrove_cluster": (build_mangrove, (300, 300, 220), True, True, "foliage",
                         "Four multi-trunk stilt-rooted mangroves for Mwanon Bay mudflats; movement-only clip volumes over roots and canopies."),
    "banana_plant_clump": (build_banana, (220, 220, 200), True, True, "foliage",
                           "Four banana pseudostems with huge arching paddle leaves, a dry hanging leaf and a fruit bunch; movement-only core."),
    "pandanus_screwpine": (build_pandanus, (260, 260, 340), True, True, "tree",
                           "Coastal pandanus screwpine on conical stilt prop roots, forking branches ending in spiky strap-leaf rosettes and a hanging fruit."),
    "jungle_bamboo_hedge": (build_bamboo_hedge, (256, 72, 250), True, True, "foliage",
                            "Dense sight-blocking bamboo hedge wall: 44 tall culms, a solid leaf-lattice core (solid col_wood box) and feathery outer sprays."),
    "tropical_bush_hibiscus": (build_hibiscus, (96, 96, 70), False, True, "foliage",
                               "Low dense dome hibiscus bush with a few red and gold flowers for crouch concealment (non-solid)."),
    "basalt_outcrop_cliff": (build_basalt, (256, 192, 160), True, True, "rock",
                             "Stepped columnar volcanic basalt outcrop textured with the terrain volcanic_basalt set: hexagonal chamfered columns rooted to z = -56 (never hover on slopes), moss pads and fern caps; each column is its own solid hull."),
}


def write_prop_toml(name, dims, solid, sway_on, cat, desc, used):
    lines = [f"# Dublon Island foliage kit piece. Built by ../build_foliage.py (Blender) into",
             f"# src/models/dublonisland/foliage/{name}.glb (+ _lod1.glb). Reference: reference.png.", "",
             "[prop]", 'map = "dublonisland"', f'name = "{name}"', f'category = "{cat}"',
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
                K.render_preview(HERE / name / "preview.png", samples=16, collision_panel=solid)
            out = OUT_DIR / (f"{name}_lod1.glb" if lod1 else f"{name}.glb")
            K.export_prop_glb(out, include_collision=not lod1)
        write_prop_toml(name, dims, solid, sway_on, cat, desc, used)


if __name__ == "__main__":
    main()
