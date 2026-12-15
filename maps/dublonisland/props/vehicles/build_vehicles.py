#!/usr/bin/env python3
"""Dublon Island watercraft + amphibious tractor models (LOD0 + LOD1 `.glb`).

Vehicles (dimensions & nodes match maps/dublonisland/vehicles/<name>.vehicle.toml):
  motor_dinghy     128 x 56 x 36   2-seat ribbed wooden outboard dinghy
  troop_launch     288 x 96 x 64   Daihatsu-style open-well squad launch with raised bow ramp
  gunboat_carrier  336 x 108 x 80  armoured assault gunboat, open aft helm, shielded bow MG
                                   turret node `turret_bow` pivoting at (118, 0, 64)
  amtrac_lvt       256 x 104 x 76  LVT-style tracked amphibious tractor, armoured cab, open
                                   cargo well, `pintle_mg` node pivoting at (78, -18, 68)

Runtime contract (etgold-client VehicleGlbModel): id Tech 3 Z-up, +X forward, +Y left, origin
on the ground/keel plane at the hull centre; static geometry in the `hull` node; weapon nodes
named per [render] *_node; `tag_seat_*` empties at each seat local_offset; `tag_muzzle_mg` at the
MG muzzle (child of the weapon node). No `col_*` nodes (vehicle collision comes from the
.vehicle.toml hull). Materials are stock VFS texture paths with a linear baseColorFactor tint
(no stock pixels embedded). Destroyed wrecks reuse these models with the engine's scorch pass.

Usage:
  blender -b --python maps/dublonisland/props/vehicles/build_vehicles.py -- [names...] [--no-preview]
"""

from __future__ import annotations

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import dublon_kit as K  # noqa: E402
from dublon_kit import Acc, Vector, prop_lib  # noqa: E402

import bpy  # noqa: E402
from mathutils import Matrix  # noqa: E402

HERE = Path(__file__).resolve().parent
OUT_DIR = K.MAP_DIR / "src" / "models" / "vehicles"


# =============================================================================================
# Oriented polygon helpers
# =============================================================================================
def newell(pts):
    n = Vector((0.0, 0.0, 0.0))
    for a, b in zip(pts, pts[1:] + pts[:1]):
        n.x += (a.y - b.y) * (a.z + b.z)
        n.y += (a.z - b.z) * (a.x + b.x)
        n.z += (a.x - b.x) * (a.y + b.y)
    return n


def opoly(acc: Acc, pts, hint) -> None:
    """Add a face whose normal points along `hint` (flipping the winding if needed)."""
    pts = [Vector(p) for p in pts]
    # drop consecutive duplicates (degenerate stem stations)
    clean = []
    for p in pts:
        if not clean or (p - clean[-1]).length > 1e-4:
            clean.append(p)
    if len(clean) > 2 and (clean[0] - clean[-1]).length < 1e-4:
        clean.pop()
    if len(clean) < 3:
        return
    if newell(clean).dot(Vector(hint)) < 0:
        clean.reverse()
    acc.poly(clean)


def link_v(acc: Acc, *, closed=False, sharp_deg=35.0):
    """Link an accumulator KEEPING its authored winding (`opoly` hints, cube/cone/hull
    primitives). `prop_lib._link_mesh_object` re-runs Blender's region-based
    `recalc_face_normals`, which scrambles unwelded open skins (e.g. turns an inner transom to
    face the outer plate), so every face is restored to its pre-link normal. `closed=True`
    additionally orients watertight solids outward (track loops)."""
    if acc.is_empty():
        return None
    acc.bm.normal_update()
    want = [f.normal.copy() for f in acc.bm.faces]
    obj = acc.link()
    import bmesh
    bm = bmesh.new()
    bm.from_mesh(obj.data)
    bm.faces.ensure_lookup_table()
    for f, w in zip(bm.faces, want):
        if w.length > 1e-6 and f.normal.dot(w) < 0:
            f.normal_flip()
    bm.to_mesh(obj.data)
    bm.free()
    if closed:
        K.orient_object_outward(obj, closed_only=True)
    me = obj.data
    for p in me.polygons:
        p.use_smooth = True
    if hasattr(me, "set_sharp_from_angle"):
        me.set_sharp_from_angle(angle=math.radians(sharp_deg))
    me.update()
    return obj


def obox(acc: Acc, lo, hi, matrix=None, bevel=0.0):
    c = [(a + b) / 2 for a, b in zip(lo, hi)]
    s = [abs(b - a) for a, b in zip(lo, hi)]
    acc.box(c, s, matrix=matrix, bevel=bevel)


# =============================================================================================
# Lofted boat hull
# =============================================================================================
class Hull:
    """Hull from stations: section(x) -> starboard-half points [(y, z), ...] from the keel
    (y = 0) up to the gunwale. Builds outer skin, inner skin (offset `t`), gunwale caps,
    transom (stern) and either a pointed stem or a blunt bow transom."""

    def __init__(self, xs, section, t=1.6, z_mid=None, floor_z=None):
        self.xs = xs
        self.sec = [section(x) for x in xs]
        self.t = t
        self.z_mid = z_mid
        self.floor_z = floor_z

    def pt(self, i, j, side):
        y, z = self.sec[i][j]
        return Vector((self.xs[i], side * y, z))

    def ipt(self, i, j, side):
        y, z = self.sec[i][j]
        n = len(self.sec[i])
        yi = max(0.0, y - self.t) if j > 0 else 0.0
        zi = z + (self.t if j < n - 1 else 0.0)
        # The sole meets the skin at the same stations, without gaps around ribs or ends.
        if self.floor_z is not None:
            zi = max(zi, self.floor_z)
        return Vector((self.xs[i] + (self.t if i == 0 else 0.0), side * yi, zi))

    def build(self, outer: Acc, inner: Acc | None, cap: Acc, *, inner_end: int | None = None,
              blunt_bow=False, foredeck: Acc | None = None, foredeck_z=None):
        n = len(self.sec[0])
        last = len(self.xs) - 1
        ie = last if inner_end is None else inner_end
        zm = self.z_mid
        for side in (1, -1):
            for i in range(last):
                for j in range(n - 1):
                    q = [self.pt(i, j, side), self.pt(i + 1, j, side), self.pt(i + 1, j + 1, side),
                         self.pt(i, j + 1, side)]
                    c = sum(q, Vector()) / 4
                    hint = Vector((0, c.y, c.z - zm)) if zm is not None else Vector((0, side, -0.3))
                    if hint.length < 1e-6:
                        hint = Vector((0, side, 0))
                    opoly(outer, q, hint)
            if inner is not None:
                for i in range(ie):
                    for j in range(n - 1):
                        q = [self.ipt(i, j, side), self.ipt(i + 1, j, side),
                             self.ipt(i + 1, j + 1, side), self.ipt(i, j + 1, side)]
                        c = sum(q, Vector()) / 4
                        hint = -Vector((0, c.y, c.z - zm)) if zm is not None else Vector((0, -side, 0.3))
                        opoly(inner, q, hint)
                for i in range(ie):  # gunwale cap
                    opoly(cap, [self.pt(i, n - 1, side), self.pt(i + 1, n - 1, side),
                                self.ipt(i + 1, n - 1, side), self.ipt(i, n - 1, side)], (0, 0, 1))
        # stern transom: outer face + inner face + top cap
        sec_o = [self.pt(0, j, 1) for j in range(n)]
        sec_o = sec_o[::-1] + [self.pt(0, j, -1) for j in range(1, n)]
        opoly(outer, sec_o, (-1, 0, 0))
        if inner is not None:
            sec_i = [self.ipt(0, j, 1) for j in range(n)]
            sec_i = sec_i[::-1] + [self.ipt(0, j, -1) for j in range(1, n)]
            opoly(inner, sec_i, (1, 0, 0))
            opoly(cap, [self.pt(0, n - 1, 1), self.pt(0, n - 1, -1), self.ipt(0, n - 1, -1),
                        self.ipt(0, n - 1, 1)], (0, 0, 1))
        # bow
        sec_b = [self.pt(last, j, 1) for j in range(n)]
        sec_b = sec_b[::-1] + [self.pt(last, j, -1) for j in range(1, n)]
        opoly(outer, sec_b, (1, 0, 0))
        if inner is not None and ie < last or (inner is not None and blunt_bow):
            sec_f = [self.ipt(ie, j, 1) for j in range(n)]
            sec_f = sec_f[::-1] + [self.ipt(ie, j, -1) for j in range(1, n)]
            opoly(inner, sec_f, (-1, 0, 0))
        if foredeck is not None and ie < last:
            z = foredeck_z
            for i in range(ie, last):
                pts = [self.pt(i, n - 1, 1), self.pt(i + 1, n - 1, 1), self.pt(i + 1, n - 1, -1),
                       self.pt(i, n - 1, -1)]
                if z is not None:
                    pts = [Vector((p.x, p.y, p.z)) for p in pts]
                opoly(foredeck, pts, (0, 0, 1))
            # cap the inner skin's front edge on the gunwale line
            opoly(cap, [self.pt(ie, n - 1, 1), self.ipt(ie, n - 1, 1), self.ipt(ie, n - 1, -1),
                        self.pt(ie, n - 1, -1)], (0, 0, 1))


def band_along(acc: Acc, pts, w, d, inward_hint=None):
    """Chain of thin prisms along a polyline (frames / ribs / rubbing strakes)."""
    for a, b in zip(pts[:-1], pts[1:]):
        acc.prism(a, b, w, d, up=inward_hint)


def tags(spec: dict, parents: dict | None = None):
    for name, loc in spec.items():
        K.empty(name, loc, parent=(parents or {}).get(name))


# =============================================================================================
# Materials
# =============================================================================================
class VM:
    def __init__(self, lod1: bool):
        self.lod1 = lod1
        m = K.Mats(vehicle=True)
        self.m = m
        self.planks = m.vfs(K.TEX_PLANKS, tint=(1.0, 0.95, 0.88), rough=0.8)
        # thin hull skins are viewed from inside the boat AND outside: the skin materials are
        # double-sided so no culled face can ever leave a see-through gap in a 1.5-2 u plank
        self.deck = m.vfs(K.TEX_DECK, tint=(0.95, 0.92, 0.86), rough=0.85, double_sided=True)
        self.dark = m.vfs(K.TEX_DARK, tint=(1.0, 1.0, 1.0), rough=0.6)
        self.rust = m.vfs(K.TEX_RUST, tint=(0.9, 0.9, 0.9), rough=0.7)
        self.timber = m.vfs(K.TEX_TIMBER, tint=(1.0, 1.0, 1.0), rough=0.85)

    def steel(self, key, tint, rough=0.55, double_sided=False):
        return self.m.vfs(K.TEX_STEEL, tint=tint, rough=rough, key=key, double_sided=double_sided)


def seg(c, hi, lo):
    return lo if c.lod1 else hi


# =============================================================================================
# 1. Motor dinghy
# =============================================================================================
def dinghy_section(x):
    if x <= -10:
        u = (x + 10) / 48.0
        b = 27.0 - 3.5 * u * u
        s = 28.0 + 2.0 * u * u
        k = 0.5 + 5.5 * u * u
    else:
        u = (x + 10) / 74.0
        b = max(1.2, 27.0 * (1 - u ** 2.3))
        s = 28.0 + 8.0 * u * u
        k = 0.5 + 15.5 * u ** 3
    return [(0.0, k), (0.5 * b, k + 1.8), (0.86 * b, k + 5.5 + 2 * max(0, u if x > -10 else 0)),
            (b, k + 0.45 * (s - k)), (min(b * 1.02 + 0.3, 28.0), s)]


def build_dinghy(c: VM) -> None:
    xs = [-56, -44, -28, -10, 8, 24, 38, 48, 56, 61, 64] if not c.lod1 else [-56, -28, 8, 38, 56, 64]
    # Continuous opaque sole above the 12 u draft. Both LODs include the full well.
    h = Hull(xs, dinghy_section, t=1.5, z_mid=20.0, floor_z=16.0)
    outer = Acc("hull_outer", c.planks, units_per_tile=48.0)
    inner = Acc("hull_inner", c.planks, units_per_tile=48.0)
    cap = Acc("hull_cap", c.timber, units_per_tile=48.0)
    fore = Acc("foredeck", c.planks, units_per_tile=48.0)
    h.build(outer, inner, cap, inner_end=xs.index(56), foredeck=fore)
    fit = Acc("fittings", c.dark, units_per_tile=24.0)
    wood = Acc("wood_parts", c.timber, units_per_tile=32.0)
    # thwarts: stern (helmsman), midship, bow (scout)
    for x0, x1 in ((-42, -30), (-8, 0), (18, 30)):
        bw = min(dinghy_section(x0)[-1][0], dinghy_section(x1)[-1][0]) - 1.6
        obox(wood, (x0, -bw, 18.0), (x1, bw, 20.5))
        if not c.lod1:  # thwart knees
            for s in (1, -1):
                wood.prism(((x0 + x1) / 2, s * (bw - 1), 20.5), ((x0 + x1) / 2, s * (bw - 1), 27),
                           3, 1.5)
    # rubbing strake along the sheer
    if not c.lod1:
        for s in (1, -1):
            pts = [Vector((x, s * min(27.0, dinghy_section(x)[-1][0] + 0.3), dinghy_section(x)[-1][1] - 2.0))
                   for x in xs[:-1]]
            band_along(wood, pts, 2.0, 2.4)
        # steam-bent ribs (frames) inside the hull
        for xr in (-46, -36, -24, -14, -2, 10, 22, 34, 44):
            sec = dinghy_section(xr)
            for s in (1, -1):
                pts = [Vector((xr, s * max(0.0, y - 2.3), max(15.0, z + 2.0))) for (y, z) in sec[:-1]]
                pts.append(Vector((xr, s * (sec[-1][0] - 2.3), sec[-1][1] - 1.0)))
                band_along(wood, pts, 2.2, 1.4)
        # Raised timber runners on the sealed floor, tapering short of the stem.
        for y in (-12, -6, 0, 6, 12):
            obox(wood, (-53, y - 2.6, 15.5), (39 - abs(y), y + 2.6, 16.9))
        # oarlocks, bow cleat, painter ring, fuel can
        for s in (1, -1):
            fit.cyl((-4, s * 27.4, 28.0), (-4, s * 27.4, 31.5), 0.9, seg=6)
        fit.box((57, 0, 33.6), (6, 2, 1.4))
        fit.cyl((63.0, 0, 27), (65.5, 0, 27), 1.6, seg=8)  # painter ring 1.5 u proud of the stem
        fuel = Acc("fuel_can", c.steel("dinghy_motor", (0.42, 0.46, 0.36), rough=0.45), units_per_tile=24.0)
        obox(fuel, (-52, 8, 16.5), (-44, 18, 25), bevel=0.6)
        fit.cyl((-48, 13, 25), (-48, 13, 27), 1.2, seg=6)
        link_v(fuel)
    # outboard motor on the transom (stern = -X)
    motor = Acc("outboard", c.steel("dinghy_motor", (0.42, 0.46, 0.36), rough=0.45), units_per_tile=24.0)
    motor.box((-60.5, 0, 31.0), (7.0, 10.0, 9.0), bevel=0 if c.lod1 else 1.2)  # powerhead cowling
    motor.box((-60.5, 0, 36.0 - 1.0), (5.5, 8.0, 2.0))
    fit.cyl((-60.5, 0, 26.5), (-60.5, 0, 4.0), 1.8, seg=seg(c, 10, 6))  # leg
    fit.box((-60.5, 0, 22), (4.5, 3.5, 6.0))  # midsection
    fit.box((-60.5, 0, 3.0), (6.0, 2.4, 3.0))  # gearcase / skeg
    fit.cyl((-63.8, 0, 3.0), (-62.5, 0, 3.0), 1.2, seg=6)
    for k in range(3):  # 3-blade propeller
        a = k * 2 * math.pi / 3
        fit.box((-63.2, 3.2 * math.cos(a), 3.0 + 3.2 * math.sin(a)), (0.8, 1.6, 4.2),
                rot=(math.degrees(a), 0, 0))
    fit.box((-56.6, 0, 28.0), (2.0, 8.0, 4.0))  # transom clamp bracket
    fit.prism((-57.5, 0, 31.5), (-42.0, 0, 30.0), 1.6)  # tiller arm toward the helmsman
    fit.cyl((-43.5, 0, 30.1), (-40.0, 0, 30.0), 1.4, seg=6)
    for a in (outer, inner, cap, fore, fit, wood, motor):
        link_v(a)
    hull = K.join([o for o in bpy.context.scene.objects if o.type == "MESH"], "hull")
    tags({"tag_seat_driver": (-36.0, 0.0, 24.0), "tag_seat_pass_1": (24.0, 0.0, 24.0)})
    del hull


# =============================================================================================
# 2. Troop launch (Daihatsu-style)
# =============================================================================================
def launch_section(x):
    # flat bottom with hard chine, slight flare; bottom rises toward the blunt bow
    if x <= 80:
        b = 46.0 - 6.0 * max(0.0, (-x - 90) / 54.0) ** 2
        k = 1.0
    else:
        u = (x - 80) / 54.0
        b = 46.0 - 6.0 * u * u
        k = 1.0 + 22.0 * u ** 2.2
    s = 52.0 + (4.0 * ((x - 80) / 54.0) ** 2 if x > 80 else 0.0)
    return [(0.0, k), (b - 7.0, k), (b - 1.0, k + 6.0), (b, s - 18.0), (b + 0.5, s)]


def build_launch(c: VM) -> None:
    xs = [-140, -120, -90, -40, 20, 80, 104, 122, 134] if not c.lod1 else [-140, -90, 20, 80, 122, 134]
    h = Hull(xs, launch_section, t=2.0, z_mid=26.0)
    grey = c.steel("launch_hull", (0.78, 0.82, 0.8), double_sided=True)
    outer = Acc("hull_outer", grey, units_per_tile=96.0)
    inner = Acc("hull_inner", grey, units_per_tile=96.0)
    cap = Acc("hull_cap", c.dark, units_per_tile=64.0)
    h.build(outer, inner, cap, blunt_bow=True)
    deck = Acc("well_deck", c.deck, units_per_tile=64.0)
    obox(deck, (-84, -42, 22.0), (124, 42, 24.0))  # well floor
    obox(deck, (-138, -40, 30.0), (-84, 40, 32.0))  # raised aft deck (ends at the inner transom)
    obox(deck, (-86, -42, 22.0), (-84, 42, 32.0))  # step face
    wood = Acc("benches", c.timber, units_per_tile=48.0)
    for x in (64.0, 6.0, -48.0):  # athwartships squad benches
        obox(wood, (x - 8, -40, 24.0), (x + 8, 40, 28.0))
        if not c.lod1:
            for y in (-34, 0, 34):
                obox(wood, (x - 6, y - 2, 24.0), (x + 6, y + 2, 26.0))
    fit = Acc("fittings", c.dark, units_per_tile=32.0)
    # bow ramp (raised): inclined plate between the side walls, hinged at the well floor
    ramp = Acc("bow_ramp", grey, units_per_tile=64.0)
    hinge_x, top_x = 120.0, 138.0
    bw = launch_section(124)[-1][0] - 2.5
    ramp.hull([(hinge_x, y, 23.0) for y in (-bw, bw)] + [(hinge_x + 4, y, 23.0) for y in (-bw, bw)] +
              [(top_x, y, 60.0) for y in (-bw, bw)] + [(top_x - 4, y, 61.0) for y in (-bw, bw)])
    if not c.lod1:
        for t in (0.25, 0.5, 0.75):  # external stiffeners
            x = hinge_x + 2 + (top_x - hinge_x) * t
            z = 22 + 38 * t
            fit.box((x + 1.5, 0, z), (3, bw * 2 - 4, 3), rot=(0, -25, 0))
        for s in (1, -1):  # ramp winch chains / hinge pins
            fit.cyl((hinge_x, s * (bw - 8), 22), (hinge_x, s * (bw - 2), 22), 2.0, seg=8)
            fit.prism((top_x - 2, s * (bw - 4), 58), (104, s * 40, 52), 1.0)
    # helm: steering pedestal & wheel, coaming, engine hatch, exhaust stack
    fit.cyl((-90, 0, 32), (-90, 0, 46), 2.0, seg=8)
    wheel_c = Vector((-88.0, 0.0, 48.0))
    wseg = seg(c, 16, 8)
    for k in range(wseg):
        a0, a1 = 2 * math.pi * k / wseg, 2 * math.pi * (k + 1) / wseg
        fit.prism(wheel_c + Vector((0, 8 * math.cos(a0), 8 * math.sin(a0))),
                  wheel_c + Vector((0, 8 * math.cos(a1), 8 * math.sin(a1))), 1.2)
    for k in range(3):
        a = k * 2 * math.pi / 3
        fit.prism(wheel_c, wheel_c + Vector((0, 8 * math.cos(a), 8 * math.sin(a))), 0.8)
    obox(fit, (-100, -6, 32), (-94, 6, 36))  # helmsman's seat box
    obox(cap, (-142, -38, 32), (-112, 38, 34))  # engine hatch
    fit.cyl((-126, -32, 34), (-126, -32, 63), 3.0, seg=seg(c, 10, 6))  # exhaust stack
    if not c.lod1:
        for x in (-136, -128, -120):
            obox(fit, (x - 1, -30, 34), (x + 1, 30, 35))  # hatch louvres
        for s in (1, -1):  # bollards / fender rope
            fit.cyl((-130, s * 40, 52), (-130, s * 40, 57), 2.4, seg=8)
            fit.cyl((100, s * 44, 52), (100, s * 44, 56), 2.0, seg=8)
            pts = [Vector((x, s * (launch_section(x)[-1][0] + 1.5), 44.0)) for x in xs[:-1]]
            band_along(wood, pts, 3.0, 3.0)
        fit.cyl((-144, 0, 4), (-140, 0, 4), 3.5, seg=8)  # rudder post
        obox(fit, (-147, -1, 0), (-141, 1, 14))  # rudder
    CLOSED = (ramp,)
    for a in (outer, inner, cap, deck, wood, fit, ramp):
        link_v(a, closed=a in CLOSED)
    K.join([o for o in bpy.context.scene.objects if o.type == "MESH"], "hull")
    tags({"tag_seat_driver": (-102.0, 0.0, 36.0), "tag_seat_pass_1": (64.0, 22.0, 32.0),
          "tag_seat_pass_2": (64.0, -22.0, 32.0), "tag_seat_pass_3": (6.0, 22.0, 32.0),
          "tag_seat_pass_4": (6.0, -22.0, 32.0), "tag_seat_pass_5": (-48.0, 0.0, 32.0)})


# =============================================================================================
# 3. Gunboat carrier
# =============================================================================================
GB_PIVOT = Vector((118.0, 0.0, 64.0))


def gunboat_section(x):
    if x <= 40:
        u = max(0.0, (-x - 40) / 128.0)
        b = 53.0 - 7.0 * u * u
        k = 0.5 + 4.0 * u * u
        dead = 10.0
    else:
        u = (x - 40) / 128.0
        b = max(1.5, 53.0 * (1 - u ** 2.0))
        k = 0.5 + 18.0 * u ** 3
        dead = 10.0 + 18.0 * u
    s = 58.0 + 8.0 * (max(0.0, (x - 40) / 128.0)) ** 2
    return [(0.0, k), (0.45 * b, k + dead), (0.9 * b, k + dead + 8.0), (b, k + dead + 20.0),
            (min(b + 1.0, 54.0), s)]


def build_gunboat(c: VM) -> None:
    xs = ([-160, -140, -110, -60, 0, 40, 80, 110, 136, 154, 164, 168] if not c.lod1
          else [-160, -110, 0, 80, 136, 168])
    navy = c.steel("gunboat_hull", (0.6, 0.64, 0.68), rough=0.5, double_sided=True)
    h = Hull(xs, gunboat_section, t=2.0, z_mid=32.0, floor_z=27.0)
    outer = Acc("hull_outer", navy, units_per_tile=96.0)
    inner = Acc("hull_inner", navy, units_per_tile=96.0)
    cap = Acc("hull_cap", c.dark, units_per_tile=64.0)
    fore = Acc("forecastle", c.dark, units_per_tile=64.0)
    h.build(outer, inner, cap, inner_end=xs.index(80), foredeck=fore)
    deck = Acc("decks", c.dark, units_per_tile=64.0)
    # forecastle gun deck at z 52 (turret platform), troop well floor z 28, aft deck z 38
    bw = lambda x: gunboat_section(x)[-1][0] - 2.5  # noqa: E731
    deck.hull([(x, s * bw(x), z) for x in (78, 150) for s in (1, -1) for z in (50, 52)])  # rests on the bulkhead
    obox(deck, (-64, -46, 26.0), (80, 46, 28.0))
    obox(deck, (-158, -44, 36.0), (-64, 44, 38.0))
    obox(deck, (78, -48, 28.0), (80, 48, 52.0))  # forecastle bulkhead
    obox(deck, (-66, -46, 28.0), (-64, 46, 38.0))  # step to aft deck
    arm = Acc("armour", navy, units_per_tile=64.0)
    # Open bridge. Keep the coaming below eye level even for the older seated
    # view (z 70). No roof, centre posts or slit plates in the forward sightline.
    for side in (-1, 1):
        y = side * 34
        obox(arm, (-150, y - 2, 38), (-76, y + 2, 55))
        arm.hull([(x, y + dy, z) for x, top in ((-150, 76), (-114, 55))
                  for dy in (-2, 2) for z in (54, top)])
        cap.prism((-114, side * 34, 55), (-76, side * 34, 55), 3, 5)
    obox(arm, (-78, -32, 38), (-74, 32, 54))
    obox(cap, (-79, -36, 54), (-73, 36, 56))
    obox(arm, (-152, -32, 38), (-148, 32, 76))
    obox(cap, (-153, -36, 76), (-147, 36, 78))
    # armoured bulwark plates around the troop well (personal weapons fire over them)
    for s in (1, -1):
        pts = [Vector((x, s * (gunboat_section(x)[-1][0] - 1.0), 60.0)) for x in (-64, -20, 30, 78)]
        for a, b in zip(pts[:-1], pts[1:]):
            arm.hull([a + Vector((0, 0, dz)) + Vector((0, -s * dy, 0)) for dz in (-4, 0) for dy in (0, 2.5)] +
                     [b + Vector((0, 0, dz)) + Vector((0, -s * dy, 0)) for dz in (-4, 0) for dy in (0, 2.5)])
    fit = Acc("fittings", c.dark, units_per_tile=32.0)
    # turret ring base on the forecastle (stays with the hull)
    fit.cyl((GB_PIVOT.x, 0, 52), (GB_PIVOT.x, 0, 56), 20.0, seg=seg(c, 24, 12))
    fit.cyl((-150, 27, 78), (-150, 27, 86), 2.0, seg=6)  # wheelhouse mast stub / aerial base
    if not c.lod1:
        fit.cyl((-150, 27, 86), (-151, 27, 98), 0.6, seg=5)  # whip aerial stub
        for s in (1, -1):
            fit.cyl((150, s * 18, 52), (150, s * 18, 57), 2.4, seg=8)  # bitts
            fit.cyl((-154, s * 30, 38), (-154, s * 30, 43), 2.4, seg=8)
            for x in (-40, 20):  # rope fenders
                fit.cyl((x, s * 54.0, 30), (x, s * 54.0, 46), 3.2, seg=8)
        obox(arm, (-92, -12, 38), (-81, 12, 54))  # instrument pedestal
        fit.cyl((-99, 0, 51), (-91, 0, 51), 2, seg=8)
        fit.cyl((-98, 0, 51), (-96, 0, 51), 7, seg=14, caps=False)
        for angle in (0, 120, 240):
            a = math.radians(angle)
            fit.prism((-97, 0, 51), (-97, 7 * math.cos(a), 51 + 7 * math.sin(a)), 1.0)
        obox(fit, (-161, -1.2, 0), (-153, 1.2, 18))  # rudder
        fit.cyl((-170, 0, 6), (-160, 0, 6), 2.0, seg=8)  # prop shaft stub
        for k in range(3):
            a = k * 2 * math.pi / 3
            fit.box((-166, 5 * math.cos(a), 6 + 5 * math.sin(a)), (1.2, 2.4, 7), rot=(math.degrees(a), 0, 0))
        # ammunition lockers in the well
        obox(c_box := Acc("lockers", navy, units_per_tile=32.0), (-58, -10, 28), (-40, 10, 40))
        link_v(c_box)
    CLOSED = (deck, arm)
    for a in (outer, inner, cap, fore, deck, arm, fit):
        link_v(a, closed=a in CLOSED)
    K.join([o for o in bpy.context.scene.objects if o.type == "MESH"], "hull")

    # ---- turret_bow node: pedestal, cradle, heavy MG, curved gun shield ----
    tur_steel = navy
    sh = Acc("turret_shield", tur_steel, units_per_tile=48.0)
    gun = Acc("turret_gun", c.dark, units_per_tile=24.0)
    P = GB_PIVOT
    gun.cyl((P.x, 0, 56), (P.x, 0, 62), 3.5, seg=seg(c, 10, 6))  # pedestal post
    gun.box((P.x, 0, 63), (8, 12, 3))  # cradle yoke
    gun.box((P.x - 2, 0, 66), (20, 5, 5))  # receiver
    gun.box((P.x - 14, 0, 64), (6, 6, 2))  # spade grips mount
    for s in (1, -1):
        gun.cyl((P.x - 16, s * 3.5, 62), (P.x - 16, s * 3.5, 66), 0.9, seg=6)
    gun.cyl((P.x + 8, 0, 66), (P.x + 30, 0, 66), 2.6, seg=seg(c, 10, 6))  # cooling jacket
    gun.cyl((P.x + 30, 0, 66), (P.x + 41, 0, 66), 1.3, seg=8)  # barrel
    gun.cyl((P.x + 40, 0, 66), (P.x + 42, 0, 66), 1.9, seg=8)  # flash hider
    gun.box((P.x - 2, 5, 64.5), (8, 5, 6))  # ammunition box
    # curved shield: arc in front of the pivot, slit for the barrel
    arcs = seg(c, 10, 5)
    r_in, r_out = 20.0, 21.6
    a0, a1 = math.radians(-62), math.radians(62)
    for k in range(arcs):
        t0, t1 = a0 + (a1 - a0) * k / arcs, a0 + (a1 - a0) * (k + 1) / arcs
        for z0, z1 in ((55.0, 64.0), (68.0, 79.0)):
            pts = []
            for t in (t0, t1):
                for r in (r_in, r_out):
                    for z in (z0, z1):
                        pts.append((P.x + r * math.cos(t), r * math.sin(t), z))
            sh.hull(pts)
        # side pieces beside the barrel slit
        tm = (t0 + t1) / 2
        if abs(tm) > math.radians(8):
            pts = [(P.x + r * math.cos(t), r * math.sin(t), z) for t in (t0, t1)
                   for r in (r_in, r_out) for z in (64.0, 68.0)]
            sh.hull(pts)
    if not c.lod1:
        sh.box((P.x + 21.5, 0, 80), (2, 20, 2))  # shield top lip
    link_v(sh)
    link_v(gun)
    tur = K.join([sh_o for sh_o in bpy.context.scene.objects
                  if sh_o.type == "MESH" and sh_o.name.startswith("turret_")], "turret_bow")
    K.set_origin(tur, P)
    tags({"tag_seat_driver": (-108.0, 0.0, 46.0), "tag_seat_gunner": (104.0, 0.0, 44.0),
          "tag_seat_pass_1": (34.0, 26.0, 36.0), "tag_seat_pass_2": (34.0, -26.0, 36.0),
          "tag_seat_pass_3": (-30.0, 26.0, 36.0), "tag_seat_pass_4": (-30.0, -26.0, 36.0)})
    K.empty("tag_muzzle_mg", (P.x + 43.0, 0.0, 66.0), parent=tur)


# =============================================================================================
# 4. Amphibious tractor (LVT)
# =============================================================================================
LVT_PIVOT = Vector((78.0, -18.0, 68.0))


def track_loop(acc: Acc, y0, y1, pts_xz, hint_out=True):
    """Extrude a closed XZ outline across [y0, y1] (side faces + rim)."""
    n = len(pts_xz)
    for k in range(n):
        a, b = pts_xz[k], pts_xz[(k + 1) % n]
        q = [Vector((a[0], y0, a[1])), Vector((b[0], y0, b[1])), Vector((b[0], y1, b[1])),
             Vector((a[0], y1, a[1]))]
        mid = Vector(((a[0] + b[0]) / 2, 0, (a[1] + b[1]) / 2))
        cen = Vector((0, 0, 30))
        opoly(acc, q, (mid - cen) if hint_out else -(mid - cen))


def build_amtrac(c: VM) -> None:
    od = c.steel("lvt_hull", (0.5, 0.56, 0.4), rough=0.6)
    body = Acc("hull_body", od, units_per_tile=96.0)
    # open-topped tub between the tracks: belly with raked stern, side & rear walls
    hw = 40.0
    body.hull([(x, s * hw, z) for s in (1, -1) for (x, z) in
               ((-122, 14), (-128, 22), (-128, 18), (36, 14), (36, 18), (-108, 14))])
    for s in (1, -1):
        obox(body, (-128, s * 36 if s > 0 else -40, 14), (36, 40 if s > 0 else -36, 58))
        obox(body, (-126, s * 40 - 2.5, 58), (36, s * 40 + 2.5, 60))  # coaming
    obox(body, (-128, -40, 14), (-124, 40, 58))  # rear wall
    obox(body, (-128, -40, 56), (-124, 40, 60))  # rear coaming
    # cab / bow section (x 36..128): solid armoured block with sloped bow plates, roof z 66
    body.hull([(x, s * hw, z) for s in (1, -1) for (x, z) in
               ((36, 14), (36, 66), (92, 66), (104, 58), (127, 40), (100, 14))])
    well = Acc("cargo_well", c.rust, units_per_tile=64.0)
    obox(well, (-122, -38, 18), (34, 38, 20))  # cargo floor
    # cargo well inner walls (visible from inside)
    for s in (1, -1):
        obox(well, (-122, s * 36 - 1, 20), (34, s * 36 + 1, 58))
    obox(well, (-124, -36, 20), (-122, 36, 58))
    obox(well, (34, -36, 20), (36, 36, 58))  # cab rear bulkhead
    wood = Acc("benches", c.timber, units_per_tile=48.0)
    for s in (1, -1):  # troop benches along both sides
        obox(wood, (-100, s * 26, 28), (20, s * 34, 31))
        if not c.lod1:
            for x in (-90, -50, -10, 14):
                obox(wood, (x - 2, s * 26, 20), (x + 2, s * 34, 28))
    fit = Acc("fittings", c.dark, units_per_tile=32.0)
    # driver vision ports, cab hatches, gunner ring hatch
    for y in (8, 28):
        obox(fit, (95, y - 6, 61), (101, y + 6, 63.5))
    obox(fit, (60, 10, 66), (76, 26, 67.5))  # driver's hatch (closed)
    gseg = seg(c, 20, 10)
    fit.cyl((64, -18, 66), (64, -18, 69), 13.0, 13.0, seg=gseg, caps=False)  # gunner ring
    fit.cyl((64, -18, 66), (64, -18, 66.6), 13.0, seg=gseg)
    # tracks: belt loop, sprocket, idler, return rollers, grousers
    trk = Acc("tracks", c.dark, units_per_tile=48.0)
    loop = []
    # outline (XZ): bottom run, front rise to the idler, top run, rear sprocket
    for k in range(9):  # front idler arc (centre 104, 32, r 24) from bottom-front to top
        a = math.radians(-60 + 150 * k / 8)
        loop.append((104 + 24 * math.cos(a), 32 + 24 * math.sin(a)))
    for k in range(9):  # rear sprocket arc (centre -104, 30, r 22) top to bottom
        a = math.radians(90 + 160 * k / 8)
        loop.append((-104 + 22 * math.cos(a), 30 + 22 * math.sin(a)))
    loop.append((-80, 1.0))
    loop.append((80, 1.0))
    loop_in = [(x * 0.9, 30 + (z - 30) * 0.68) for (x, z) in loop]
    for s in (1, -1):
        y0, y1 = s * 37, s * 52
        track_loop(trk, y0, y1, loop)
        track_loop(trk, y0, y1, loop_in, hint_out=False)
        for yy, sg in ((y0, -s), (y1, s)):  # side rims between outer and inner loops
            n = len(loop)
            for k in range(n):
                a, b = loop[k], loop[(k + 1) % n]
                ai, bi = loop_in[k], loop_in[(k + 1) % n]
                opoly(trk, [Vector((a[0], yy, a[1])), Vector((b[0], yy, b[1])),
                            Vector((bi[0], yy, bi[1])), Vector((ai[0], yy, ai[1]))], (0, sg, 0))
        wseg = seg(c, 16, 8)
        trk.cyl((104, s * 38, 32), (104, s * 51, 32), 18, seg=wseg)  # idler
        trk.cyl((-104, s * 38, 30), (-104, s * 51, 30), 17, seg=wseg)  # sprocket
        if not c.lod1:
            for x in (-60, -20, 20, 60):  # bogie road wheels
                trk.cyl((x, s * 39, 14), (x, s * 50, 14), 11, seg=12)
            # W-grouser cleats on the outer run
            gr = Acc(f"grousers_{s}", c.rust, units_per_tile=16.0)
            for k in range(22):
                x = -78 + k * 7.5
                gr.box((x, s * 44.5, 0.6), (3.0, 15.0, 2.4))
                gr.box((x + 1, s * 44.5, 57.8), (3.0, 15.0, 2.4))
            link_v(gr)
        # fender / sponson top over the track
        body.hull([(x, s * yy, z) for x in (-118, 116) for yy in (36, 53) for z in (56, 58)])
    if not c.lod1:
        # headlights, tow hooks, rear splash vanes, stowed pioneer tools
        for s in (1, -1):
            fit.cyl((112, s * 28, 52), (116, s * 28, 52), 3.0, seg=8)
            fit.box((-128.5, s * 20, 30), (3, 6, 8))
        for k in range(4):
            fit.box((-128.6, -24 + k * 16, 48), (1.6, 10, 14), rot=(0, 25, 0))
        fit.prism((-60, 40.8, 50), (-10, 40.8, 50), 2.0, 1.0)
        obox(Acc_tmp := Acc("cab_plates", od, units_per_tile=64.0), (36, -40, 60), (38, 40, 66))
        link_v(Acc_tmp)
    CLOSED = (body, trk)
    for a in (body, well, wood, fit, trk):
        link_v(a, closed=a in CLOSED)
    K.join([o for o in bpy.context.scene.objects if o.type == "MESH"], "hull")

    # ---- pintle_mg node ----
    P = LVT_PIVOT
    gun = Acc("pintle_gun", c.dark, units_per_tile=24.0)
    gun.cyl((P.x, P.y, 66), (P.x, P.y, P.z - 1.0), 1.8, seg=8)  # pintle post
    gun.box((P.x, P.y, P.z), (6, 6, 2.5))  # cradle
    gun.box((P.x - 1, P.y, P.z + 2.5), (16, 4, 4))  # receiver
    gun.cyl((P.x + 7, P.y, P.z + 2.5), (P.x + 24, P.y, P.z + 2.5), 2.2, seg=seg(c, 10, 6))  # jacket
    gun.cyl((P.x + 24, P.y, P.z + 2.5), (P.x + 34, P.y, P.z + 2.5), 1.1, seg=8)
    gun.cyl((P.x + 33, P.y, P.z + 2.5), (P.x + 35, P.y, P.z + 2.5), 1.6, seg=8)
    gun.box((P.x - 1, P.y + 4.5, P.z + 1.5), (6, 4, 5))  # ammo box
    gun.box((P.x - 11, P.y, P.z + 2), (4, 4, 2))  # grips
    if not c.lod1:
        shield = Acc("pintle_shield", c.steel("lvt_hull", (0.5, 0.56, 0.4)), units_per_tile=32.0)
        shield.box((P.x + 6, P.y, P.z + 4), (1.2, 16, 12))
        link_v(shield)
    link_v(gun)
    g = K.join([o for o in bpy.context.scene.objects if o.type == "MESH" and o.name.startswith("pintle_")],
               "pintle_mg")
    K.set_origin(g, P)
    tags({"tag_seat_driver": (64.0, 18.0, 44.0), "tag_seat_mg": (64.0, -18.0, 48.0),
          "tag_seat_pass_1": (-8.0, 24.0, 38.0), "tag_seat_pass_2": (-8.0, -24.0, 38.0),
          "tag_seat_pass_3": (-68.0, 24.0, 38.0), "tag_seat_pass_4": (-68.0, -24.0, 38.0)})
    K.empty("tag_muzzle_mg", (P.x + 36.0, P.y, P.z + 2.5), parent=g)


# =============================================================================================
VEHICLES = {
    "motor_dinghy": (build_dinghy, (128, 56, 36),
        "Ribbed wooden WWII outboard dinghy: clinker-look planked hull, steam-bent ribs, three "
        "thwarts, sealed raised floorboards, oarlocks and a stern outboard motor with tiller."),
    "troop_launch": (build_launch, (288, 96, 64),
        "Daihatsu-style open-well steel squad launch: raised bow ramp, plank well deck, three "
        "squad benches, aft helm with wheel pedestal, engine hatch and exhaust stack."),
    "gunboat_carrier": (build_gunboat, (336, 108, 80),
        "Armoured steel assault gunboat: open helm with a low armoured coaming, open troop "
        "well behind armoured bulwarks, forecastle with a shielded heavy MG turret (turret_bow)."),
    "amtrac_lvt": (build_amtrac, (256, 104, 76),
        "Boxy LVT-style tracked amphibious tractor: armoured cab, gunner ring with pintle MG "
        "(pintle_mg), open rear troop well with benches, W-grouser tracks."),
}

PROP_TOML = """# Dublon Island vehicle model (definition: ../../../vehicles/{name}.vehicle.toml).
# Built by ../build_vehicles.py (Blender) into src/models/vehicles/{name}_lod0.glb / _lod1.glb.
# Vehicle collision comes from the .vehicle.toml hull, so the GLBs carry no col_* nodes.

[prop]
map = "dublonisland"
name = "{name}"
category = "vehicle"
solid = false
has_lod1 = true
wind_sway = false
dimensions_et = [{dx:.1f}, {dy:.1f}, {dz:.1f}]
forward_axis = "+X"
description = "{desc}"

[[material]]
slot = "hull_steel"
source = "vfs"
vfs_path = "{steel}"

[[material]]
slot = "planking"
source = "vfs"
vfs_path = "{planks}"

[[material]]
slot = "deck"
source = "vfs"
vfs_path = "{deck}"

[[material]]
slot = "timber"
source = "vfs"
vfs_path = "{timber}"

[[material]]
slot = "dark_steel"
source = "vfs"
vfs_path = "{dark}"

[[material]]
slot = "rust"
source = "vfs"
vfs_path = "{rust}"
"""


def main() -> None:
    flags = K.argv_flags()
    names = [n for n in flags if not n.startswith("--")] or list(VEHICLES)
    for name in names:
        fn, dims, desc = VEHICLES[name]
        pdir = HERE / name
        pdir.mkdir(parents=True, exist_ok=True)
        (pdir / "prop.toml").write_text(PROP_TOML.format(
            name=name, dx=dims[0], dy=dims[1], dz=dims[2], desc=desc, steel=K.TEX_STEEL,
            planks=K.TEX_PLANKS, deck=K.TEX_DECK, timber=K.TEX_TIMBER, dark=K.TEX_DARK,
            rust=K.TEX_RUST))
        for lod1 in (False, True):
            prop_lib.reset_scene()
            fn(VM(lod1))
            print(f"[{name}] {'LOD1' if lod1 else 'LOD0'} triangles: {K.tri_count()}")
            if "--no-preview" not in flags:
                sheet = "preview_lod1.png" if lod1 else "preview.png"
                K.render_preview(pdir / sheet, samples=8, collision_panel=False)
            K.export_vehicle_glb(OUT_DIR / f"{name}_{'lod1' if lod1 else 'lod0'}.glb")


if __name__ == "__main__":
    main()
