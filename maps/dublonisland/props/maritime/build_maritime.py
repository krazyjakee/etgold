#!/usr/bin/env python3
"""Dublon Island maritime, flag & objective props (LOD0 + LOD1 `.glb`).

Builds into src/models/dublonisland/props/<name>.glb (+ _lod1.glb), writes props/maritime/<name>/
prop.toml (+ preview.png).

  wharf_crane_10t        Kokuso dock tower crane: concrete plinth, lattice tower (solid thin
                         corner posts + col_clip_metal volume), slewing ring, solid cab,
                         horizontal truss jib (col_clip_metal) with counterweight and hook.
  assault_footbridge_unbuilt   timber trestle stubs and construction cases on both banks.
  seaplane_wreck_jake    bomb-damaged Aichi E13A-type floatplane on the apron: scorched
                         fuselage, buckled port wing with torn skin and exposed ribs, twin floats (solid col_metal).
  ijn_cipher_books       two bound codebooks + brass dispatch case (carryable, no collision).
  flagpole_axis / _allies / _neutral   octagonal plinth, steel pole, wind-swayed banner
                         (col on plinth + pole only).
  jp_gate_pillars        twin fluted concrete gate posts with a kanji plaque, 224 u clear gap.

Usage:
  blender -b --python maps/dublonisland/props/maritime/build_maritime.py -- [names...] [--no-preview]
"""

from __future__ import annotations

import math
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE.parent / "buildings"))
import dublon_kit as K  # noqa: E402
from bkit import BB, T_CONC, T_DARK, T_RUST, T_STEEL  # noqa: E402
from dublon_kit import Acc, Vector, prop_lib  # noqa: E402

import bpy  # noqa: E402
from mathutils import Matrix  # noqa: E402

TEX = HERE / "textures"
OUT_DIR = K.MAP_DIR / "src" / "models" / "dublonisland" / "props"


def prism_chain(b: BB, mat, pts, w, lod="both"):
    for a, c in zip(pts[:-1], pts[1:]):
        b.items.append((mat, "prism", (tuple(a), tuple(c), w, w), None, False, lod))


def strut(b: BB, mat, a, c, w, lod="both"):
    b.items.append((mat, "prism", (tuple(a), tuple(c), w, w), None, False, lod))


# =============================================================================================
# Wharf crane
# =============================================================================================
def build_crane(b: BB):
    b.box(T_CONC, (-48, -48, 0), (48, 48, 16), col="")
    T, Z0, Z1 = 28.0, 16.0, 208.0
    for sx in (-1, 1):
        for sy in (-1, 1):
            b.box(T_RUST, (sx * T - 2.5, sy * T - 2.5, Z0), (sx * T + 2.5, sy * T + 2.5, Z1), col="metal")
    panels = 6
    for k in range(panels + 1):  # horizontal struts
        z = Z0 + (Z1 - Z0) * k / panels
        for (a, c) in (((-T, -T), (T, -T)), ((T, -T), (T, T)), ((T, T), (-T, T)), ((-T, T), (-T, -T))):
            strut(b, T_RUST, (a[0], a[1], z), (c[0], c[1], z), 2.5)
    for k in range(panels):  # X bracing on every face
        za, zb = Z0 + (Z1 - Z0) * k / panels, Z0 + (Z1 - Z0) * (k + 1) / panels
        for (a, c) in (((-T, -T), (T, -T)), ((T, -T), (T, T)), ((T, T), (-T, T)), ((-T, T), (-T, -T))):
            strut(b, T_RUST, (a[0], a[1], za), (c[0], c[1], zb), 1.6, lod="lod0")
            strut(b, T_RUST, (c[0], c[1], za), (a[0], a[1], zb), 1.6, lod="lod0")
    b.items.append((None, "colbox", ((-T - 3, -T - 3, Z0), (T + 3, T + 3, Z1)), "metal", True, "both"))
    # ladder up one face
    for z in range(int(Z0) + 8, int(Z1), 12):
        strut(b, T_DARK, (T + 3, -6, z), (T + 3, 6, z), 1.2, lod="lod0")
    b.cyl(T_DARK, (0, 0, Z1), (0, 0, Z1 + 8), 38, seg=24, col="metal")
    # cab
    b.box(T_STEEL, (-20, -26, Z1 + 8), (30, 26, Z1 + 48), col="metal")
    b.box(T_DARK, (30, -18, Z1 + 26), (31, 18, Z1 + 42), col=None, lod="lod0")
    for s in (-1, 1):
        b.box(T_DARK, (-8, s * 26 - (0 if s > 0 else 1), Z1 + 26), (20, s * 26 + (1 if s > 0 else 0), Z1 + 42), col=None, lod="lod0")
    b.box(T_STEEL, (-24, -30, Z1 + 48), (34, 30, Z1 + 52), col="metal")
    # horizontal truss jib (+X working arm, -X counter-jib) and counterweight
    JZ0, JZ1 = Z1 + 52, Z1 + 74
    for zc in (JZ0, JZ1):
        for y in (-10.0, 10.0):
            strut(b, T_RUST, (-92, y, zc), (96, y, zc), 3.0)
    for k in range(17):
        x0 = -92 + k * 11.75
        x1 = x0 + 11.75
        for y in (-10.0, 10.0):
            strut(b, T_RUST, (x0, y, JZ0), (x0, y, JZ1), 2.0)
            strut(b, T_RUST, (x0, y, JZ0), (x1, y, JZ1), 1.4, lod="lod0")
        strut(b, T_RUST, (x0, -10, JZ1), (x0, 10, JZ1), 1.4, lod="lod0")
    b.items.append((None, "colbox", ((-92, -13, JZ0 - 2), (96, 13, JZ1 + 2)), "metal", True, "both"))
    b.box(T_CONC, (-96, -18, JZ0 - 28), (-66, 18, JZ0 + 2), col="")
    # A-frame apex + tie rods
    apex = (0, 0, 316)
    for x in (-14.0, 14.0):
        strut(b, T_RUST, (x, -10, JZ1), apex, 3.0)
        strut(b, T_RUST, (x, 10, JZ1), apex, 3.0)
    strut(b, T_DARK, apex, (96, 0, JZ1), 1.5)
    strut(b, T_DARK, apex, (-92, 0, JZ1), 1.5)
    # trolley, cable and hook block
    b.box(T_DARK, (78, -12, JZ0 - 8), (94, 12, JZ0), col=None)
    strut(b, T_DARK, (86, 0, JZ0 - 8), (86, 0, 178), 0.8)
    b.box(T_DARK, (80, -6, 166), (92, 6, 178), col=None)
    b.cyl(T_RUST, (86, -1, 160), (86, 1, 160), 6, seg=10, col=None, lod="lod0")


def build_landing(b: BB, lod1=False):
    """Match the built timber span's 96 u deck and 100 u trestle pitch."""
    for x in (-250, -150, -50, 50, 150, 250):
        end = abs(x) == 250
        for side in (-1, 1):
            y = side * 40
            top = 54 if end else (18 + (x + side * 5) % 17)
            b.cyl(K.TEX_TIMBER, (x, y, -200), (x, y, top), 8, 7, seg=8, col="wood")
        if end:
            b.box(K.TEX_PLANKS, (x - 8, -53, 54), (x + 8, 53, 60), col="wood")
    for sign in (-1, 1):
        x = sign * 265
        b.box(K.TEX_DECK, (x - 35, -48, 60), (x + 35, 48, 72), col="wood")
        for y in (-40, 36):
            b.box(K.TEX_PLANKS, (x - 33, y, 72), (x + 33, y + 6, 80), col="wood")
        if not lod1:
            prop_lib.add_col_box(f"chest_{sign}", (x, 0, 97), (44, 56, 50), surface="wood")
    b.emit(collide=not lod1)
    K.engineer_cases(b.m, [(-265, 0, 72), (265, 0, 72)], lod1)


# =============================================================================================
# Jake floatplane wreck
# =============================================================================================
def loft(acc: Acc, sections, n=12):
    """Loft closed elliptical sections [(x, cy, cz, ry, rz)] along X."""
    rings = []
    for (x, cy, cz, ry, rz) in sections:
        rings.append([Vector((x, cy + math.cos(2 * math.pi * k / n) * ry, cz + math.sin(2 * math.pi * k / n) * rz))
                      for k in range(n)])
    for r0, r1 in zip(rings[:-1], rings[1:]):
        for k in range(n):
            k1 = (k + 1) % n
            acc.poly([r0[k], r1[k], r1[k1], r0[k1]])
    for r, s in ((rings[0], 1), (rings[-1], -1)):
        acc.poly(r if s > 0 else list(reversed(r)))
    return rings


def build_jake(b: BB, lod1=False):
    n = 8 if lod1 else 14
    steel = b.m.vfs(T_STEEL)
    dark = b.m.vfs(T_DARK)
    fus = Acc("fuselage", steel, units_per_tile=96.0)
    scorch = Acc("scorched", dark, units_per_tile=96.0)
    secs = [(150, 0, 86, 24, 24), (128, 0, 86, 26, 26), (90, 0, 88, 24, 30), (40, 0, 88, 22, 30),
            (-20, 0, 88, 18, 26), (-80, 0, 90, 13, 18), (-140, 0, 94, 8, 11), (-184, 0, 98, 3, 4)]
    front, rear = secs[:5], secs[4:]
    r_front = loft(fus, front, n)
    r_rear = loft(scorch, rear, n)  # burnt-out tail section
    canopy = Acc("canopy", dark, units_per_tile=48.0)
    canopy.hull([(x, y, z) for x in (-30, 96) for y in (-14, 14) for z in (108, 112)] + [(x, 0, 124) for x in (-24, 88)])
    cowl = Acc("engine", dark, units_per_tile=48.0)
    cowl.cyl((140, 0, 86), (156, 0, 86), 27, 25, seg=n * 2)
    cowl.cyl((156, 0, 86), (160, 0, 86), 8, seg=10)
    for k, ang in enumerate((90, 210, 330)):  # bent propeller
        a = math.radians(ang)
        bend = 0.5 if k == 1 else 0.0
        cowl.prism((161, 0, 86), (161 + bend * 30, math.cos(a) * 52, 86 + math.sin(a) * 52), 3.0, 8.0)
    wing = Acc("wings", steel, units_per_tile=96.0)
    def wing_panel(acc, y0, y1, c0, c1, z, m=Matrix.Identity(4)):
        pts = []
        for y, c in ((y0, c0), (y1, c1)):
            for x in (60 - c * 0.3, 60 - c * 0.3 - c):
                for dz in (0.0, 6.0):
                    pts.append(m @ Vector((x, y, z + dz)))
        acc.hull(pts)
        return pts
    wpts = [wing_panel(wing, -224, 0, 46, 84, 60), wing_panel(wing, 0, 120, 84, 70, 60)]
    hinge = Matrix.Translation((0, 120, 60)) @ Matrix.Rotation(math.radians(28), 4, "X") @ Matrix.Translation((0, -120, -60))
    wpts.append(wing_panel(scorch, 120, 224, 70, 46, 60, hinge))
    # Continuous centre spar and root fairings carry both wings into the belly.
    wing.box((-3, 0, 67), (80, 24, 10))
    for side in (-1, 1):
        wing.hull([(x, side * y, z) for x in (-38, 32)
                   for y, z in ((8, 65), (28, 65), (10, 82))])
    # Peeled skin and exposed ribs at the kink. The underlying wing stays closed.
    torn = Acc("torn_skin", b.m.vfs(T_RUST), units_per_tile=48.0)
    for i, x in enumerate((-26, -10, 6, 22)):
        torn.prism((x, 105, 66), (x, 140, 77), 3.0, 3.0)
        if not lod1:
            torn.hull([(x + dx, y, z + dz) for dx, y, z in
                       ((-6, 100, 65), (6, 101, 65), (5, 117, 76 + 3 * i), (-3, 122, 73))
                       for dz in (0, 1)])
    tail = Acc("tail", dark, units_per_tile=64.0)
    tail.hull([(x, y, z) for x in (-186, -150) for y in (-2, 2) for z in (96,)] + [(-184, y, 128) for y in (-1.5, 1.5)] +
              [(-168, y, 124) for y in (-1.5, 1.5)])
    tail.hull([(x, y, 96) for x in (-182, -152) for y in (-64, 64)] + [(x, y, 99) for x in (-182, -152) for y in (-64, 64)])
    floats = Acc("floats", steel, units_per_tile=96.0)
    fl_rings = []
    for side in (-1, 1):
        yc = side * 76
        crush = 0.0 if side < 0 else 14.0
        fs = [(150 - crush, yc, 18 - crush * 0.6, 3, 3), (130, yc, 17, 12, 13), (90, yc, 16, 15, 16), (20, yc, 16, 15, 16),
              (-40, yc, 15, 12, 14), (-100, yc, 13, 6, 8), (-120, yc, 12, 2, 3)]
        fl_rings.append(loft(floats, fs, n))
        for x in (24.0, -10.0):  # float struts up to the wing / fuselage
            strut(b, T_DARK, (x, yc, 30), (x + 6, yc * 0.6, 60), 3.0)
            strut(b, T_DARK, (x, yc, 30), (x, yc, 60), 3.0)
    for a in (fus, scorch, canopy, cowl, wing, tail, floats, torn):
        K.link_acc(a, outward=True, sharp_deg=40.0)
    b.emit(collide=False)  # float struts
    if not lod1:
        def ring_pts(rings, idxs):
            return [p for i in idxs for p in rings[i]]
        prop_lib.add_col_hull("fuselage_front", ring_pts(r_front, (0, len(r_front) - 1)) + [p for p in r_front[2]][:12], surface="metal")
        prop_lib.add_col_hull("fuselage_rear", ring_pts(r_rear, (0, len(r_rear) - 1)) + r_rear[1][:12], surface="metal")
        for k, pts in enumerate(wpts):
            prop_lib.add_col_hull(f"wing_{k}", pts, surface="metal")
        for k, rings in enumerate(fl_rings):
            prop_lib.add_col_hull(f"float_{k}_front", ring_pts(rings, (0, 1, 2, 3))[:56], surface="metal")
            prop_lib.add_col_hull(f"float_{k}_rear", ring_pts(rings, (3, 4, 5, 6))[:56], surface="metal")


# =============================================================================================
# Cipher books
# =============================================================================================
def build_cipher_books(b: BB, lod1=False):
    m = b.m
    cover = m.original("dublon_cipher_cover", TEX / "cipher_cover.jpg", rough=0.8)
    pages = m.factor("dublon_book_pages", (0.86, 0.82, 0.70), rough=0.9)
    brass = m.factor("dublon_brass", (0.72, 0.56, 0.26), rough=0.35, metal=0.8)
    string = m.factor("dublon_book_string", (0.70, 0.66, 0.56), rough=0.9)
    cv = Acc("covers", cover, box_uv=False)
    pg = Acc("pages", pages, units_per_tile=8.0)
    for k, (dx, dy, rot) in enumerate(((0.0, 0.0, 0.0), (0.6, -0.4, 6.0))):
        z0 = k * 4.6
        m4 = Matrix.Translation((dx - 1, dy, 0)) @ Matrix.Rotation(math.radians(rot), 4, "Z")
        for zb in (z0, z0 + 3.8):  # front/back boards with the stamped cover on top
            q = [m4 @ Vector(p) for p in ((-12, -9, zb + 0.8), (12, -9, zb + 0.8), (12, 9, zb + 0.8), (-12, 9, zb + 0.8))]
            cv.poly(q, [(0, 0), (1, 0), (1, 1), (0, 1)])
            q2 = [m4 @ Vector(p) for p in ((-12, 9, zb), (12, 9, zb), (12, -9, zb), (-12, -9, zb))]
            cv.poly(q2, [(0, 1), (1, 1), (1, 0), (0, 0)])
            for (a, c) in (((-12, -9), (12, -9)), ((12, -9), (12, 9)), ((12, 9), (-12, 9)), ((-12, 9), (-12, -9))):
                cv.poly([m4 @ Vector((a[0], a[1], zb)), m4 @ Vector((c[0], c[1], zb)), m4 @ Vector((c[0], c[1], zb + 0.8)),
                         m4 @ Vector((a[0], a[1], zb + 0.8))], [(0, 0), (1, 0), (1, 0.05), (0, 0.05)])
        pg.hull([m4 @ Vector((x, y, z)) for x in (-11.5, 11.5) for y in (-8.5, 8.5) for z in (z0 + 0.8, z0 + 3.8)])
    K.link_acc(cv, recalc=True)
    K.link_acc(pg, recalc=True)
    br = Acc("dispatch_case", brass, units_per_tile=8.0)
    br.box((3, 1, 11.6), (16, 10, 4.8), bevel=0 if lod1 else 0.6)
    br.box((11.5, 1, 11.6), (1.2, 3, 2))
    K.link_acc(br, recalc=True)
    if not lod1:
        st = Acc("string", string, units_per_tile=8.0)
        st.box((0, 0, 4.6), (25, 0.8, 9.6))
        st.box((-1, 0, 4.6), (0.8, 19, 9.6))
        K.link_acc(st, recalc=True)


# =============================================================================================
# Flagpoles
# =============================================================================================
def build_flagpole(b: BB, which: str, lod1=False):
    b.cyl(T_CONC, (0, 0, 0), (0, 0, 18), 24, 22, seg=8, col="")
    b.cyl(T_CONC, (0, 0, 18), (0, 0, 24), 18, 16, seg=8, col="")
    b.cyl(T_STEEL, (0, 0, 24), (0, 0, 158), 2.4, 1.8, seg=8, col="metal")
    b.cyl(T_RUST, (0, 0, 157), (0, 0, 161), 3.5, seg=8, col=None)
    b.emit(collide=not lod1)
    mat = b.m.original(f"dublon_flag_{which}", TEX / f"flag_{which}.jpg", rough=0.9, double_sided=True)
    cl = Acc("banner", mat, box_uv=False)
    nu, nv = (2, 1) if lod1 else (10, 4)
    W, H, Z0, X0 = 64.0, 40.0, 112.0, 2.5

    def P(i, j):
        u, v = i / nu, j / nv
        x = X0 + u * W
        y = (0 if lod1 else 5.0 * math.sin(u * 7.0 + v * 1.2) * u + 2.0 * u)
        z = Z0 + v * H - (0 if lod1 else 6.0 * u * u)
        return Vector((x, y, z)), (u, v)

    for i in range(nu):
        for j in range(nv):
            q = [P(i, j), P(i + 1, j), P(i + 1, j + 1), P(i, j + 1)]
            cl.poly([p for p, _ in q], [uv for _, uv in q])
    o = K.link_acc(cl, recalc=False, sharp_deg=80.0)
    if not lod1 and o is not None:
        prop_lib.apply_canopy_sway_weights(o, [(0, 0, Z0 + k * 10) for k in range(5)], anchor_radius=4.0,
                                           falloff_radius=60.0, max_weight=0.95)
    # halyard
    hal = Acc("halyard", b.m.vfs(T_DARK), units_per_tile=16.0)
    hal.prism((2.6, 0.5, 30), (2.6, 0.5, 156), 0.5)
    K.link_acc(hal)


# =============================================================================================
# Gate pillars
# =============================================================================================
def build_gate_pillars(b: BB, lod1=False):
    plaque = b.m.original("dublon_plaque_kanji", TEX / "plaque_kanji.jpg", rough=0.8)
    for side in (-1, 1):
        cx = side * 128.0
        # plinth carries a solid foundation skirt to z = -16 so the posts never float on slopes
        b.box(T_CONC, (cx - 20, -24, -16), (cx + 20, 24, 12), col="")
        b.box(T_CONC, (cx - 16, -20, 12), (cx + 16, 20, 84), col="")
        b.box(T_CONC, (cx - 20, -24, 84), (cx + 20, 24, 92), col="")
        b.hull(T_CONC, [(cx + x, y, 92) for x in (-16, 16) for y in (-20, 20)] + [(cx + x, y, 96) for x in (-10, 10) for y in (-14, 14)], col="")
        for k in (-8, 0, 8):  # fluting ribs on the faces
            b.box(T_CONC, (cx + k - 1.5, -21.5, 16), (cx + k + 1.5, -20, 80), col=None, lod="lod0")
            b.box(T_CONC, (cx + k - 1.5, 20, 16), (cx + k + 1.5, 21.5, 80), col=None, lod="lod0")
            b.box(T_CONC, (cx - 17.5 if side < 0 else cx + 16, k - 1.5, 16), (cx - 16 if side < 0 else cx + 17.5, k + 1.5, 80),
                  col=None, lod="lod0")
    # plaque sits 2 u proud of the fluting ribs inside a raised concrete border that overlaps its
    # edges (no coplanar faces, no visible gap behind the plaque)
    x0, x1, z0, z1, y = -128 - 11, -128 + 11, 22, 78, -23.5
    for lo, hi in (((x0 - 2, -25, z0 - 2), (x0 + 1, -20, z1 + 3)), ((x1 - 1, -25, z0 - 2), (x1 + 2, -20, z1 + 3)),
                   ((x0 - 2, -25, z0 - 2), (x1 + 2, -20, z0 + 1)), ((x0 - 2, -25, z1 - 1), (x1 + 2, -20, z1 + 3))):
        b.box(T_CONC, lo, hi, col=None, lod="lod0")
    b.emit(collide=not lod1)
    pl = Acc("plaque", plaque, box_uv=False)
    pl.poly([Vector((x0, y, z0)), Vector((x1, y, z0)), Vector((x1, y, z1)), Vector((x0, y, z1))], [(0, 0), (1, 0), (1, 1), (0, 1)])
    obj = K.link_acc(pl, recalc=False)
    if obj is not None and obj.data.polygons[0].normal.y > 0:  # face the -Y front explicitly
        obj.data.flip_normals()
        obj.data.update()


# =============================================================================================
PROPS = {
    "wharf_crane_10t": ("bb", build_crane, (192, 192, 320), True, False,
        "Kokuso dock 10-ton tower crane: concrete plinth, lattice tower (solid corner posts + clip volume), slewing ring, solid cab, horizontal truss jib with counterweight, A-frame ties, trolley and hook."),
    "assault_footbridge_unbuilt": ("raw", build_landing, (600, 106, 324), True, False,
        "Mwanon Bay timber trestle stubs with marked engineer chests on both banks."),
    "seaplane_wreck_jake": ("raw", build_jake, (384, 448, 128), True, False,
        "Bomb-damaged Aichi E13A-type floatplane wreck: scorched tail, bent propeller, buckled port wing with torn skin and exposed ribs, crushed float nose; solid metal cover hulls on floats, fuselage and wings."),
    "ijn_cipher_books": ("raw", build_cipher_books, (28, 20, 14), False, False,
        "Two bound IJN 4th Fleet codebooks stamped 機密 tied with string, with a brass dispatch case (carryable, no collision)."),
    "flagpole_axis": ("flag", "axis", (48, 48, 160), True, True,
        "Capture-flag pole: octagonal concrete plinth, steel pole, crimson sunburst naval banner (wind sway)."),
    "flagpole_allies": ("flag", "allies", (48, 48, 160), True, True,
        "Capture-flag pole: octagonal concrete plinth, steel pole, blue star-and-bar Allied banner (wind sway)."),
    "flagpole_neutral": ("flag", "neutral", (48, 48, 160), True, True,
        "Capture-flag pole: octagonal concrete plinth, steel pole, weathered white/tan neutral banner (wind sway)."),
    "jp_gate_pillars": ("gate", build_gate_pillars, (288, 48, 96), True, False,
        "Twin fluted concrete compound gate posts with a carved 第四艦隊司令部 name plaque, 224 u clear vehicle gap."),
}


def write_toml(name, dims, solid, sway, desc, mats):
    lines = ["# Dublon Island maritime / flag / objective prop. Built by ../build_maritime.py.", "", "[prop]",
             'map = "dublonisland"', f'name = "{name}"', 'category = "prop"', f"solid = {'true' if solid else 'false'}",
             "has_lod1 = true", f"wind_sway = {'true' if sway else 'false'}",
             f"dimensions_et = [{dims[0]:.1f}, {dims[1]:.1f}, {dims[2]:.1f}]", 'forward_axis = "+X"', f'description = "{desc}"', ""]
    for mname, src in sorted(mats.items()):
        lines += ["[[material]]", f'slot = "{mname.split("/")[-1]}"']
        if src == "vfs":
            lines += ['source = "vfs"', f'vfs_path = "{mname}"']
        elif src == "original":
            lines += [f'name = "{mname}"', 'source = "original"', 'license = "Original / ETGold"']
        else:
            lines += [f'name = "{mname}"', 'source = "factor"']
        lines.append("")
    (HERE / name / "prop.toml").write_text("\n".join(lines))


def main() -> None:
    flags = K.argv_flags()
    names = [n for n in flags if not n.startswith("--")] or list(PROPS)
    for name in names:
        kind, fn, dims, solid, sway, desc = PROPS[name]
        (HERE / name).mkdir(parents=True, exist_ok=True)
        mats = {}
        for lod1 in (False, True):
            prop_lib.reset_scene()
            b = BB(lod1)
            if kind == "bb":
                fn(b)
                b.emit(collide=not lod1)
            elif kind == "flag":
                build_flagpole(b, fn, lod1)
            else:
                fn(b, lod1)
            for o in bpy.context.scene.objects:
                if o.type == "MESH" and not prop_lib.is_collision_obj(o):
                    for ms in o.data.materials:
                        if ms is not None:
                            mats[ms.name] = ms.get("etgold_material_source", "")
            print(f"[{name}] {'LOD1' if lod1 else 'LOD0'} triangles: {K.tri_count()}")
            if "--no-preview" not in flags:
                sheet = "preview_lod1.png" if lod1 else "preview.png"
                K.render_preview(HERE / name / sheet, samples=8, collision_panel=solid and not lod1)
            K.export_prop_glb(OUT_DIR / (f"{name}_lod1.glb" if lod1 else f"{name}.glb"), include_collision=not lod1)
        write_toml(name, dims, solid, sway, desc, mats)


if __name__ == "__main__":
    main()
