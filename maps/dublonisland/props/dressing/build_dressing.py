#!/usr/bin/env python3
"""Dublon Island period set dressing: town, shrine, garrison, hospital, roadside and shore props.

Builds LOD0 + LOD1 `.glb` into src/models/dublonisland/props/<name>.glb and writes
props/dressing/<name>/prop.toml (+ preview.png). Geometry comes from dkit.DB (bkit.BB plus
lathes, rotated boxes, wheels, sandbags and custom-UV quads); original textures are generated
by textures/make_dressing_textures.py (run it first).

Outdoor props face +X. Furniture follows the interior set: its front (drawers, seat) faces -Y.
Wall-hung pieces (noren, flag) have their origin on the floor under the mounting plane and
face +X.

Usage:
  python3 -I maps/dublonisland/props/dressing/textures/make_dressing_textures.py
  blender -b --python maps/dublonisland/props/dressing/build_dressing.py -- [names...] [--no-preview]
"""

from __future__ import annotations

import math
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE.parent / "buildings"))
import dublon_kit as K  # noqa: E402
from bkit import (T_BOARD, T_CONC, T_CORRUGATED, T_DARK, T_FLOOR, T_LOUVER, T_RUST, T_SHINGLE,  # noqa: E402
                  T_SIDING, T_STEEL, T_STONE, T_STUCCO, T_STUCCO_CREAM, T_TIMBER)
from dkit import (DB, T_BAGS, T_BURNT, T_CANVAS, T_CRATE, T_EARTH, T_PALM, T_PLANKS, T_ROCK,  # noqa: E402
                  T_ROPE, T_SAND, T_TURF, atlas_board, atlas_kanban)
from dublon_kit import prop_lib  # noqa: E402

import bpy  # noqa: E402

OUT_DIR = K.MAP_DIR / "src" / "models" / "dublonisland" / "props"


def jitter(i, k=1.0):
    """Stable pseudo-random value in -k..k."""
    return (((i * 7919 + 104729) % 1000) / 500.0 - 1.0) * k


# =============================================================================================
# Town and civil life
# =============================================================================================
def build_rain_cistern(b: DB):
    """Japanese-era concrete rainwater cistern with a tin lid, tap and bucket."""
    b.box(T_CONC, (-40, -40, -12), (40, 40, 6), col="")
    b.cyl(T_CONC, (0, 0, 6), (0, 0, 54), 34, seg=16, col="")
    b.cyl(T_CONC, (0, 0, 50), (0, 0, 56), 36.5, seg=16, col=None, lod="lod0")      # rim band
    b.cyl(T_RUST, (0, 0, 56), (0, 0, 64), 35, 8, seg=16, col="metal")              # conical tin lid
    b.cyl(T_DARK, (0, 0, 64), (0, 0, 68), 2.5, seg=6, col=None, lod="lod0")
    b.cyl(T_DARK, (33, 0, 16), (40, 0, 16), 1.8, seg=6, col=None, lod="lod0")      # tap
    b.cyl(T_STEEL, (46, 6, 6), (46, 6, 20), 7, 8.5, seg=10, col=None, lod="lod0")  # bucket
    b.strut(T_DARK, (-34, 0, 20), (-34, 0, 110), 4, lod="lod0")                    # roof downpipe stub
    b.strut(T_DARK, (-34, 0, 108), (-46, 0, 118), 4, lod="lod0")


def build_utility_pole(b: DB):
    """Timber power / telephone pole with double crossarm, insulators and a shaded street lamp."""
    b.cyl(T_TIMBER, (0, 0, -16), (0, 0, 332), 6.5, 4.5, seg=10, col="wood")
    for z, half in ((300, 46), (276, 36)):
        b.box(T_TIMBER, (-2.5, -half, z), (2.5, half, z + 6), col=None)
        for y in (-half + 6, -half / 2, half / 2, half - 6):
            b.cyl("@ceramic_dark", (0, y, z + 6), (0, y, z + 13), 2.2, 1.4, seg=6, col=None, lod="lod0")
        b.strut(T_DARK, (0, -half * 0.6, z + 1), (0, -3, z - 20), 1.5, lod="lod0")
        b.strut(T_DARK, (0, half * 0.6, z + 1), (0, 3, z - 20), 1.5, lod="lod0")
    b.box(T_STEEL, (-9, -7, 232), (9, 7, 258), col=None, lod="lod0")               # pole transformer can
    b.strut(T_DARK, (4, 0, 196), (40, 0, 204), 2.0)                                # lamp arm
    b.strut(T_DARK, (4, 0, 176), (30, 0, 202), 1.4, lod="lod0")
    b.cyl("@enamel", (40, 0, 196), (40, 0, 203), 12, 4, seg=10, col=None)          # enamel shade
    b.cyl("@paper", (40, 0, 191), (40, 0, 196), 3.2, seg=6, col=None, lod="lod0")  # bulb


def build_handcart(b: DB):
    """Two-wheeled rear-car hand cart loaded with sacks and a crate."""
    b.box(T_SIDING, (-44, -22, 22), (28, 22, 25), col=None)                        # bed
    for sy in (-1, 1):
        b.box(T_TIMBER, (-46, sy * 22 - 1.5, 18), (78, sy * 22 + 1.5, 22), col=None)   # shafts
        b.box(T_TIMBER, (-44, sy * 22 - 1, 25), (28, sy * 22 + 1, 37), col=None)       # side boards
        b.wheel((-8, sy * 27, 20), 20, 3.0, spokes=8)
    b.box(T_TIMBER, (-45, -22, 25), (-43, 22, 37), col=None)
    b.box(T_TIMBER, (75, -24, 18), (78, 24, 22), col=None)                         # pull bar
    b.strut(T_DARK, (-8, -28, 20), (-8, 28, 20), 2.5)                              # axle
    b.strut(T_TIMBER, (40, -20, 20), (44, -20, 0), 2.5, lod="lod0")                # prop leg
    b.strut(T_TIMBER, (40, 20, 20), (44, 20, 0), 2.5, lod="lod0")
    for (x, y, z, yaw) in ((-28, -8, 30, 8), (-27, 9, 30, -5), (-4, 0, 30, 90), (-20, 0, 40, 20)):
        b.rbox(T_STUCCO_CREAM, (x, y, z), (24, 15, 10), yaw=yaw)
    b.box(T_CRATE, (8, -14, 25), (26, 6, 41), col=None)
    b.colbox((-46, -22, 16), (28, 22, 44), "wood")
    b.colbox((-46, -30, 0), (78, 30, 40), "wood", clip=True)


def build_fish_rack(b: DB):
    """Bonito / reef-fish drying rack: timber A-frames, three rails, split fish hung to cure."""
    for sy in (-1, 1):
        y = sy * 60
        b.strut(T_TIMBER, (-20, y, 0), (0, y, 84), 3.5)
        b.strut(T_TIMBER, (20, y, 0), (0, y, 84), 3.5)
        b.strut(T_TIMBER, (-12, y, 34), (12, y, 34), 2.5, lod="lod0")
    rails = ((0, 82), (-9, 46), (9, 46))
    for (x, z) in rails:
        b.strut(T_TIMBER, (x, -66, z), (x, 66, z), 2.6)
    n = 0
    for (x, z) in rails:
        for k in range(9):
            y = -52 + k * 13 + jitter(n, 2)
            L = 15 + jitter(n + 3, 3)
            b.box("@fish", (x - 0.7, y - 3.2, z - 2 - L), (x + 0.7, y + 3.2, z - 2), col=None,
                  lod="lod0" if k % 2 else "both")
            n += 1
    b.box(T_SIDING, (-18, -30, 0), (18, 30, 3), col=None, lod="lod0")              # salt board on the ground
    b.colbox((-20, -64, 0), (20, 64, 84), "wood", clip=True)
    for (x, z) in rails:                                                           # bullets only stop on the rails
        b.colbox((x - 2.6, -66, z - 2.6), (x + 2.6, 66, z + 2.6), "wood")


def build_copra_tray(b: DB):
    """Copra drying table: split coconuts spread on a woven tray over trestles."""
    for sx in (-1, 1):
        for sy in (-1, 1):
            b.box(T_TIMBER, (sx * 44 - 2, sy * 24 - 2, 0), (sx * 44 + 2, sy * 24 + 2, 26), col=None)
        b.box(T_TIMBER, (sx * 44 - 1.5, -24, 10), (sx * 44 + 1.5, 24, 13), col=None, lod="lod0")
    b.box(T_TIMBER, (-52, -30, 26), (52, 30, 29), col="wood")
    b.box("@mat", (-50, -28, 29), (50, 28, 30.5), col=None)
    n = 0
    for ix in range(7):
        for iy in range(4):
            x, y = -42 + ix * 14 + jitter(n, 2.5), -21 + iy * 14 + jitter(n + 5, 2.5)
            lod = "lod0" if (ix + iy) % 2 else "both"
            b.cyl("@husk", (x, y, 30.5), (x, y, 34.5), 5.2, 3.6, seg=7, col=None, lod=lod)
            if n % 3:
                b.cyl("@copra", (x, y, 34.5), (x, y, 35.1), 3.2, seg=7, col=None, lod="lod0")
            n += 1
    for k in range(5):                                                             # husk heap beside it
        b.cyl("@husk", (64 + jitter(k, 6), -8 + k * 5, 0), (64 + jitter(k, 6), -8 + k * 5, 7 + k % 2 * 4), 7, 4,
              seg=7, col=None, lod="lod0")
    b.colbox((-52, -30, 0), (52, 30, 26), "wood", clip=True)


def build_sake_barrels(b: DB):
    """Three straw-matted sake casks stacked on a stand, as offered at shrines and sold in town."""
    b.box(T_TIMBER, (-22, -46, 0), (22, 46, 4), col="wood")
    for (y, z) in ((-23, 4), (23, 4), (0, 42)):
        b.wrap("@sake", 0, y, z + 1, z + 37, 21.5, seg=14, phase=0.25)
        b.cyl("@mat", (0, y, z), (0, y, z + 38), 21, seg=14, col="wood")
        b.cyl(T_ROPE, (0, y, z + 30), (0, y, z + 33), 22.4, seg=14, col=None, lod="lod0")
        b.cyl(T_ROPE, (0, y, z + 5), (0, y, z + 8), 22.4, seg=14, col=None, lod="lod0")
        b.cyl(T_TIMBER, (0, y, z + 38), (0, y, z + 39.5), 17, seg=12, col=None, lod="lod0")


def jar(b: DB, cx, cy, s, mat, lid=False, col="", lod="both"):
    if b.lod1 and lod == "lod0":
        return
    # Share vertices across the wheel-thrown profile, with a single UV seam at +X.
    profile = [(8, 0), (9, 2), (15, 7), (17, 12), (18.5, 20), (18, 26),
               (16, 32), (13, 36), (9.5, 39), (11, 41), (11, 42)]
    if b.lod1:
        profile = [profile[i] for i in (0, 2, 4, 6, 8, 10)]
    if not lid:
        profile.extend([(8, 42), (7, 35)])  # rolled lip and recessed mouth
    a = K.Acc("stoneware", b.extra[mat], box_uv=False)
    n = 8 if b.lod1 else 16
    angles = [math.tau * i / n for i in range(n)]
    rings = []
    for r, z in profile:
        ring = [a.bm.verts.new((cx + r * s * math.cos(t), cy + r * s * math.sin(t), z * s))
                for t in angles]
        if rings:
            v0, v1 = rings[-1][1], (z + 1) / 44
            prev = rings[-1][0]
            for i in range(n):
                j = (i + 1) % n
                f = a.bm.faces.new((prev[i], prev[j], ring[j], ring[i]))
                u0, u1 = i / n, (i + 1) / n
                for loop, uv in zip(f.loops, ((u0, v0), (u1, v0), (u1, v1), (u0, v1))):
                    loop[a.uv].uv = uv
        rings.append((ring, (z + 1) / 44))
    for ring, v in (rings[0], rings[-1]):
        cap = a.bm.faces.new(ring)
        for loop, t in zip(cap.loops, angles):
            loop[a.uv].uv = (0.5 + 0.25 * math.cos(t), v + 0.018 * math.sin(t))
    K.link_acc(a, sharp_deg=50)
    if col is not None:
        b.colcyl((cx, cy), 18.5 * s, 0, 42 * s, col)
    if lid:
        b.cyl(T_TIMBER, (cx, cy, 42 * s), (cx, cy, 42 * s + 2.5), 12.5 * s, seg=12, col=None)


def build_jar_cluster(b: DB):
    """Glazed stoneware storage jars for water, shoyu and pickles."""
    jar(b, -12, -8, 1.15, "@jar", lid=True)
    jar(b, 20, 12, 0.9, "@jar_dark")
    jar(b, 16, -22, 0.66, "@jar", lid=True)
    jar(b, -14, 26, 0.6, "@jar_dark", col=None, lod="lod0")
    b.cyl(T_STEEL, (-12, -8, 51), (-12, -8, 55), 4.5, seg=8, col=None, lod="lod0")  # dipper cup on the lid
    b.strut(T_TIMBER, (-12, -8, 53), (4, -2, 56), 1.2, lod="lod0")


def build_noren(b: DB):
    """Indigo shop-door curtain on a rod with a paper lantern (no collision)."""
    b.strut(T_TIMBER, (0, -58, 110), (0, 58, 110), 2.4)
    for k in range(3):
        y = -34.5 + k * 34.5
        b.quad("@noren", ((k % 2) * 1.2 - 0.6, y, 92), (1, 0, 0), (0, 0, 1), 33.5, 34,
               uv=(k / 3, 0.0, (k + 1) / 3, 1.0))
    # hanging paper lantern on the hinge side
    b.lathe("@paper", 4, -70, [(3, 74), (7.5, 79), (8.5, 88), (7.5, 97), (3, 102)], seg=10)
    b.cyl(T_DARK, (4, -70, 72), (4, -70, 74.5), 3.6, seg=8, col=None, lod="lod0")
    b.cyl(T_DARK, (4, -70, 101.5), (4, -70, 104), 3.6, seg=8, col=None, lod="lod0")
    b.strut(T_DARK, (4, -70, 104), (2, -60, 110), 0.8, lod="lod0")


def build_market_stall(b: DB):
    """Street vendor's stall: trestle counter of produce under a sloped canvas awning."""
    for (x, z) in ((-30, 104), (34, 86)):
        for sy in (-1, 1):
            b.box(T_TIMBER, (x - 2, sy * 54 - 2, 0), (x + 2, sy * 54 + 2, z), col="wood")
    b.hull(T_CANVAS, [(x, y, z + dz) for (x, z) in ((-38, 107), (48, 83)) for y in (-62, 62) for dz in (0, 2)], col=None)
    b.box(T_CANVAS, (47, -62, 72), (48.5, 62, 84), col=None, lod="lod0")           # valance
    b.box(T_TIMBER, (-26, -52, 28), (30, 52, 31), col="wood")
    for sy in (-1, 1):
        b.strut(T_TIMBER, (-22, sy * 44, 0), (-6, sy * 44, 28), 3, lod="lod0")
        b.strut(T_TIMBER, (26, sy * 44, 0), (10, sy * 44, 28), 3, lod="lod0")
    goods = (("@taro", -34), ("@yam", -10), ("@husk", 14), ("@taro", 38))
    for i, (mat, y) in enumerate(goods):
        b.box(T_CRATE, (-18, y - 10, 31), (14, y + 10, 38), col=None)
        for k in range(6):
            b.rbox(mat, (-12 + (k % 3) * 10, y - 4 + (k // 3) * 8, 40 + jitter(i * 6 + k, 1)), (9, 7, 5),
                   yaw=jitter(k + i, 40), lod="lod0")
    b.cyl(T_DARK, (22, -46, 31), (22, -46, 33), 6, seg=8, col=None, lod="lod0")    # scale pan
    b.strut(T_DARK, (22, -46, 33), (22, -46, 46), 1.0, lod="lod0")
    b.box(T_SIDING, (-28, -40, 0), (-8, -14, 16), col=None, lod="lod0")            # stool / spare crate
    b.colbox((-26, -52, 0), (30, 52, 28), "wood", clip=True)


def build_air_raid_dugout(b: DB):
    """Earth-covered timber air-raid shelter (bokugo); walk-in from the +X end."""
    b.box(T_SIDING, (-88, -40, -8), (104, 40, 2), col="wood")
    for s in (-1, 1):
        b.hull(T_EARTH, [(x, s * y, z) for x in (-84, 100) for (y, z) in ((40, -24), (40, 88), (58, 88), (104, -24))],
               col="gravel")
        b.box(T_TIMBER, (-84, s * 40 - (2 if s > 0 else 0), 2), (96, s * 40 + (0 if s > 0 else 2), 86), col=None, lod="lod0")
        b.box(T_TIMBER, (92, s * 36 - 5, 2), (102, s * 36 + 5, 86), col="wood")    # door posts
        for k in range(3):                                                         # sandbag revetment by the door
            for j in range(3 - k):
                b.bag((116, s * (50 + j * 17 + k * 8.5), 6 + k * 11.5), size=(30, 16.5, 12.5))
    b.hull(T_EARTH, [(x, s * y, z) for s in (-1, 1) for (x, y, z) in
                     ((-84, 58, 88), (-84, 104, -24), (-102, 58, 88), (-140, 104, -24))], col="gravel")
    b.box(T_TIMBER, (-86, -40, 2), (-84, 40, 86), col=None, lod="lod0")
    for k in range(14):                                                            # log roof
        x = -93 + k * 15
        b.cyl(T_PALM, (x, -60, 94), (x, 60, 94), 7.5, seg=8, col=None)
    b.colbox((-100, -60, 86), (104, 60, 101), "wood")
    b.hull(T_TURF, [(x, y, 101) for x in (-102, 104) for y in (-60, 60)] + [(x, y, 116) for x in (-84, 84) for y in (-32, 32)],
           col="grass")
    b.box(T_TIMBER, (90, -46, 84), (104, 46, 93), col=None)                        # lintel log
    b.box(T_SIDING, (-80, 24, 2), (40, 38, 15), col="wood", lod="lod0")            # bench
    for x in (-60, -20, 20):
        b.box(T_TIMBER, (x - 2, 26, 2), (x + 2, 36, 13), col=None, lod="lod0")


def build_hoanden(b: DB):
    """School-yard hoanden: small concrete shrine vault on a stepped plinth."""
    b.box(T_CONC, (-44, -44, -16), (44, 44, 10), col="")
    b.box(T_CONC, (-34, -34, 10), (34, 34, 20), col="")
    for k in range(2):                                                             # front steps
        b.box(T_CONC, (44 + k * 12, -22, -16), (56 + k * 12, 22, 5 - k * 5), col="")
    b.box(T_BOARD, (-22, -22, 20), (22, 22, 92), col="")
    b.box(T_CONC, (-26, -26, 20), (26, 26, 28), col=None, lod="lod0")              # base moulding
    b.box("@bronze", (22, -11, 32), (24, 11, 78), col=None)                        # bronze doors
    b.box(T_DARK, (24, -0.8, 32), (24.8, 0.8, 78), col=None, lod="lod0")
    b.box(T_CONC, (22, -15, 78), (26, 15, 84), col=None, lod="lod0")
    b.hull(T_CONC, [(x, y, 92) for x in (-34, 34) for y in (-34, 34)] + [(x, y, 98) for x in (-34, 34) for y in (-34, 34)]
           + [(x, y, 118) for x in (-8, 8) for y in (-8, 8)], col="")
    b.cyl("@bronze", (0, 0, 118), (0, 0, 130), 4, 1.2, seg=8, col=None, lod="lod0")


def build_stele(b: DB):
    """Memorial stele: basalt tablet with a bronze inscription plate on a stepped base."""
    b.box(T_CONC, (-24, -36, -16), (24, 36, 10), col="")
    b.box(T_CONC, (-17, -27, 10), (17, 27, 22), col="")
    b.hull(T_ROCK, [(x, y, 22) for x in (-7, 7) for y in (-17, 17)] + [(x, y, 132) for x in (-6, 6) for y in (-15, 15)]
           + [(x, 0, 144) for x in (-5, 5)], col="")
    b.box("@bronze", (7, -9, 44), (8.4, 9, 118), col=None)
    for k in range(5):
        b.box(T_DARK, (8.4, -4, 52 + k * 13), (9, 4, 60 + k * 13), col=None, lod="lod0")   # raised characters
    for sy in (-1, 1):                                                             # flower vases
        b.cyl(T_CONC, (20, sy * 26, 22), (20, sy * 26, 34), 4, 5, seg=8, col=None, lod="lod0")


def build_offering_box(b: DB):
    """Shrine saisen offering box with a slatted top."""
    b.box(T_TIMBER, (-16, -32, 4), (16, 32, 32), col="wood")
    for sy in (-1, 1):
        b.box(T_LOUVER, (-18, sy * 30 - 3, 0), (18, sy * 30 + 3, 36), col=None)
    for k in range(7):
        x = -13.5 + k * 4.5
        b.box(T_LOUVER, (x - 1.2, -28, 32), (x + 1.2, 28, 35), col=None, lod="lod0")
    b.box(T_DARK, (16, -20, 12), (17.2, 20, 26), col=None, lod="lod0")
    b.box(T_LOUVER, (-18, -32, 0), (18, 32, 4), col=None, lod="lod0")


def stone_wall(half, skirt):
    def build(b: DB):
        b.box(T_ROCK, (-half, -14, -skirt), (half, 14, 46), col="")
        n = 0
        x = -float(half)
        while x < half - 1:                                                        # irregular coping stones
            w = 26 + jitter(n, 9)
            w = min(w, half - x)
            h = 8 + jitter(n + 11, 4)
            b.box(T_ROCK, (x + 1, -15 - jitter(n + 3, 2), 46), (x + w - 1, 15 + jitter(n + 7, 2), 46 + h), col=None,
                  bevel=2.5, lod="lod0" if n % 2 else "both")
            x += w
            n += 1
        for k in range(int(half * 2 // 28)):                                       # proud face stones
            x = -half + 16 + k * 28 + jitter(k + 20, 6)
            z = 8 + (k % 3) * 12
            for s in (-1, 1):
                b.box(T_ROCK, (x - 10, s * 14 - (0 if s > 0 else 2.5), z), (x + 10, s * 14 + (2.5 if s > 0 else 0), z + 11),
                      col=None, bevel=1.5, lod="lod0")
        b.colbox((-half, -14, 46), (half, 14, 54), "")
    return build


# =============================================================================================
# Garrison and field works
# =============================================================================================
def build_sandbag_wall(b: DB):
    """Straight chest-high sandbag wall, two bags deep."""
    for c in range(3):
        off = 15 if c % 2 else 0
        for k in range(5):
            x = -60 + k * 30 + off
            if x > 62:
                continue
            for y in (-8.5, 8.5):
                b.bag((x + jitter(c * 9 + k, 1.2), y, c * 11.5 + (2 if c else -1)), size=(30, 17, 13 if c else 19))
    for k in range(4):
        b.bag((-45 + k * 30, jitter(k, 2), 39.5), size=(30, 18, 12))
    b.colbox((-76, -17, -10), (76, 17, 34), "")
    b.colbox((-60, -9, 34), (60, 9, 45), "")


def build_sandbag_ring(b: DB):
    """Half-ring sandbag emplacement (opening towards -X)."""
    for c in range(4):
        radii = (75.75, 93.25) if c < 3 else (84.5,)   # 0.5 u apart: no coincident faces
        n = 9
        for k in range(n + (c % 2)):
            a = -90 + (k + (0 if c % 2 else 0.5)) * 180 / n
            if c % 2:
                a = -90 + k * 180 / n
            for R in radii:
                ar = math.radians(a)
                if c == 0:   # deep bottom course so the ring sits into uneven ground
                    b.bag((R * math.cos(ar), R * math.sin(ar), -1.5), yaw=a + 90, size=(30, 17, 26))
                else:
                    b.bag((R * math.cos(ar), R * math.sin(ar), 5 + c * 11.5), yaw=a + 90, size=(30, 17, 13))
    for k in range(6):
        a0, a1 = math.radians(-96 + k * 32), math.radians(-96 + (k + 1) * 32)
        b.colhull([(R * math.cos(a), R * math.sin(a), z) for a in (a0, a1) for R in (67, 102) for z in (-14, 34)], "")
        b.colhull([(R * math.cos(a), R * math.sin(a), z) for a in (a0, a1) for R in (76, 93) for z in (34, 46)], "")


def log_stack(b: DB, axis, a0, a1, cross, zs, r=8.0, seg=8, lod="both"):
    for i, z in enumerate(zs):
        e = jitter(i + int(abs(cross)), 3)
        if axis == "y":
            b.cyl(T_PALM, (cross, a0 - 4 + e, z), (cross, a1 + 4 + e, z), r, seg=seg, col=None, lod=lod)
        else:
            b.cyl(T_PALM, (a0 - 4 + e, cross, z), (a1 + 4 + e, cross, z), r, seg=seg, col=None, lod=lod)


def build_log_bunker(b: DB):
    """Coconut-log and coral-sand machine-gun nest: firing slit to +X, open at the rear."""
    full = (-8, 8, 24, 40)
    log_stack(b, "y", -76, 76, 68, full + (76,))
    for s in (-1, 1):                                                              # slit cheeks
        log_stack(b, "y", s * 64 - 12, s * 64 + 12, 68, (57,))
        log_stack(b, "x", -68, 76, s * 60, full + (57, 76))
        for x in (-72, 72):
            b.cyl(T_PALM, (x, s * 66, -16), (x, s * 66, 98), 9, seg=8, col="wood")
    for k in range(10):                                                            # roof logs
        x = -70 + k * 16
        b.cyl(T_PALM, (x, -84, 92), (x, 84, 92), 8, seg=8, col=None)
    b.hull(T_SAND, [(x, y, 99) for x in (-78, 82) for y in (-80, 80)] + [(x, y, 111) for x in (-60, 62) for y in (-56, 56)],
           col="gravel")
    b.colbox((60, -80, -16), (76, 80, 48), "wood")
    b.colbox((60, -80, 68), (76, 80, 84), "wood")
    for s in (-1, 1):
        b.colbox((60, min(s * 52, s * 80), 48), (76, max(s * 52, s * 80), 68), "wood")
        b.colbox((-72, min(s * 52, s * 68), -16), (76, max(s * 52, s * 68), 84), "wood")
    b.colbox((-78, -84, 84), (82, 84, 100), "wood")
    b.box(T_CRATE, (30, -44, 0), (52, -20, 16), col="wood", lod="lod0")            # ammunition boxes
    b.box(T_CRATE, (32, -42, 16), (50, -24, 28), col=None, lod="lod0")


def build_log_barricade(b: DB):
    """Coconut-log crib barricade between paired posts."""
    for s in (-1, 1):
        for x in (-11, 11):
            b.cyl(T_PALM, (x, s * 64, -16), (x, s * 64, 62 - (4 if x > 0 else 0)), 5.5, seg=8, col=None)
    for i, z in enumerate((9, 27, 45)):
        b.cyl(T_PALM, (jitter(i, 1.5), -84 + jitter(i, 5), z), (jitter(i, 1.5), 84 + jitter(i + 2, 5), z), 9, seg=8, col=None)
    b.strut(T_PALM, (14, 0, 30), (46, 0, -4), 8, lod="lod0")                       # raking shore
    b.colbox((-9, -84, -16), (9, 84, 54), "wood")


def build_log_pile(b: DB):
    """Felled coconut logs stacked for fortification work."""
    rows = ((6, 9), (5, 26), (4, 43))
    for n, z in rows:
        for k in range(n):
            y = (k - (n - 1) / 2) * 18.5
            e = jitter(k + int(z), 6)
            b.cyl(T_PALM, (-80 + e, y, z), (80 + e, y, z), 9, seg=8, col=None)
    for s in (-1, 1):
        for sy in (-1, 1):
            b.strut(T_TIMBER, (s * 50, sy * 58, -10), (s * 50, sy * 54, 30), 4)    # chocks
    b.colhull([(x, y, z) for x in (-84, 84) for (y, z) in ((-56, 0), (56, 0), (-37, 52), (37, 52))], "wood")


def build_aa_gun_25mm(b: DB):
    """Twin 25 mm naval anti-aircraft mount on a conical pedestal (static dressing)."""
    b.cyl(T_CONC, (0, 0, -8), (0, 0, 4), 34, seg=12, col="")
    b.cyl(T_STEEL, (0, 0, 4), (0, 0, 24), 20, 13, seg=12, col="metal")
    b.cyl(T_DARK, (0, 0, 24), (0, 0, 28), 24, seg=12, col=None)
    for sy in (-1, 1):
        b.box(T_STEEL, (-12, sy * 13 - 2, 28), (12, sy * 13 + 2, 58), col=None)    # trunnion cheeks
        b.rbox(T_DARK, (-26, sy * 22, 36), (14, 10, 3), col=None, lod="lod0")      # layers' seats
        b.strut(T_DARK, (-14, sy * 15, 30), (-26, sy * 22, 34), 2.2, lod="lod0")
        b.cyl(T_DARK, (-10, sy * 17.5, 46), (-10, sy * 19.5, 46), 7, seg=10, col=None, lod="lod0")   # handwheels
    pitch = 38.0
    c, s = math.cos(math.radians(pitch)), math.sin(math.radians(pitch))
    piv = (0.0, 0.0, 52.0)

    def along(d, y, up=0.0):
        return (piv[0] + c * d - s * up, y, piv[2] + s * d + c * up)

    b.rbox(T_STEEL, along(-2, 0), (34, 22, 12), pitch=pitch, col=None)             # cradle
    for sy in (-1, 1):
        y = sy * 5.5
        b.cyl(T_DARK, along(12, y), along(70, y), 1.7, seg=8, col=None)
        b.cyl(T_DARK, along(70, y), along(80, y), 1.7, 3.0, seg=8, col=None, lod="lod0")   # flash hider
        b.rbox(T_DARK, along(2, y, 13), (11, 4.5, 15), pitch=pitch, col=None)      # box magazines
    b.strut(T_DARK, along(0, 0, 8), along(4, 0, 26), 1.2, lod="lod0")              # ring sight post
    b.cyl(T_DARK, along(3, -4, 27), along(3, 4, 27), 5, seg=8, col=None, lod="lod0")
    b.colbox((-34, -26, 24), (26, 26, 62), "metal", clip=True)
    b.colbox((-12, -15, 28), (12, 15, 60), "metal")


def build_truck_wreck(b: DB):
    """Fire-damaged cargo truck. Front is +X, nearside door and bed boards are missing."""
    paint = "@wreck"
    # Twin channels, crossmembers, axles and differentials. The rear wheel on the
    # burnt side has lost its tyre but the hub is still attached to the axle.
    for y in (-18, 18):
        b.box(T_DARK, (-112, y - 3, 22), (114, y + 3, 30), col="metal")
    for x in (-104, -64, -18, 16, 58, 96):
        b.box(paint, (x - 2, -37, 29), (x + 2, 37, 34), col=None, lod="lod0")
    for x in (-88, -50, 84):
        b.cyl(T_DARK, (x, -36, 17), (x, 36, 17), 3.5, seg=8)
        b.cyl(paint, (x - 6, 0, 17), (x + 6, 0, 17), 7, seg=8, lod="lod0")
        for side in (-1, 1):
            # Leaf springs couple the axle to the underside of each chassis rail.
            b.box(T_DARK, (x - 14, side * 18 - 2, 19), (x + 14, side * 18 + 2, 23), col=None)
            y = 34 * side
            bare = x == -88 and side < 0
            radius = 11 if bare else 17
            b.cyl(paint if bare else T_DARK, (x, y - 6, 17), (x, y + 6, 17), radius,
                  seg=16, col="metal")
            b.cyl(paint, (x, y + side * 6, 17), (x, y + side * 8, 17), 9, seg=12)
            b.cyl(T_DARK, (x, y + side * 8, 17), (x, y + side * 10, 17), 4, seg=8, lod="lod0")
            if not b.lod1:
                for k in range(6):
                    t = k * math.tau / 6
                    ax, az = x + 6 * math.cos(t), 17 + 6 * math.sin(t)
                    b.cyl(T_DARK, (ax, side * 42, az), (ax, side * 43, az), 1.5, seg=5)
    # Canted bonnet, open radiator grille, one surviving headlamp and folded fenders.
    b.box(T_DARK, (58, -20, 30), (109, 20, 57), col="metal", bevel=3)
    b.rbox(paint, (84, 0, 59), (54, 44, 4), pitch=-4)
    b.box(paint, (108, -21, 29), (112, 21, 58), col="metal", bevel=1.5)
    b.box(T_DARK, (112, -17, 32), (113, 17, 54), col=None)
    for y in range(-15, 16, 4):
        b.strut(paint, (113, y, 32), (114, y + (2 if y > 0 else 0), 54), 1.8, lod="lod0")
    b.rbox(paint, (114, 0, 24), (5, 82, 6), yaw=-2, roll=5, col="metal")
    for side in (-1, 1):
        y = 31 * side
        b.box(paint, (54, y - 12, 37), (102, y + 12, 41), col="metal", bevel=1)
        b.rbox(paint, (105, y, 36), (12, 24, 3), pitch=-38 if side < 0 else -20)
        b.cyl(paint, (95, y, 46), (103, y, 46), 6, seg=10)
        b.cyl(T_DARK if side < 0 else T_STEEL, (103, y, 46), (105, y, 46), 4.5, seg=10)
        b.box(paint, (59, side * 20 - 1, 33), (100, side * 20 + 1, 58), col=None)
        for x in range(66, 90, 4):
            b.strut(T_DARK, (x, side * 22, 45), (x + 1, side * 22, 54), 1.5, lod="lod0")
    # Bent cab pillars meet the window rails, the remains of the door and the dash.
    b.box(T_DARK, (8, -34, 30), (59, 34, 35), col="metal")
    b.box(paint, (8, -33, 35), (12, 33, 66), col="metal")
    b.box(paint, (51, -33, 35), (59, 33, 62), col="metal", bevel=2)
    for side in (-1, 1):
        y = 32 * side
        b.box(paint, (10, y - 2, 34), (58, y + 2, 42 if side < 0 else 61), col="metal")
        b.box(T_DARK, (14, side * 38 - 5, 23), (53, side * 38 + 5, 26), col="metal")
        b.strut(paint, (56, y, 59), (51, y, 87), 3.5)
        b.strut(paint, (10, y, 61), (10, y, 86 + side * 3), 4)
        b.strut(paint, (10, y, 86 + side * 3), (51, y, 87), 3)
        b.box(T_BURNT, (16, side * 15 - 12, 36), (38, side * 15 + 12, 44), col=None)
        b.rbox(T_BURNT, (18, side * 15, 53), (5, 24, 22), pitch=12, lod="lod0")
    b.strut(paint, (51, -33, 87), (51, 33, 87), 4)
    b.strut(paint, (56, 0, 61), (51, 0, 87), 2)
    b.rbox(paint, (24, 0, 87), (30, 68, 3), roll=5, col="metal")
    b.strut(T_DARK, (56, 14, 46), (40, 14, 62), 2, lod="lod0")
    wheel = [(40 + 5 * math.cos(t), 14 + 8 * math.sin(t), 62 + 5 * math.cos(t))
             for t in (math.tau * k / 12 for k in range(12))]
    for k, a in enumerate(wheel):
        b.strut(T_DARK, a, wheel[(k + 1) % 12], 1.4, lod="lod0")
        if k % 4 == 0:
            b.strut(paint, a, (40, 14, 62), 1, lod="lod0")
    # Split sideboards and bent canvas supports terminate on their steel stakes.
    b.box(T_BURNT, (-112, -38, 34), (7, 38, 39), col="wood")
    for side in (-1, 1):
        y = 37 * side
        for i in range(3):
            z = 39 + 8 * i
            if side > 0:
                b.box(T_BURNT, (-112, y - 1.5, z), (7, y + 1.5, z + 7), col="wood")
            else:
                b.box(T_BURNT, (-112, y - 1.5, z), (-60 - i * 10, y + 1.5, z + 7), col="wood")
                b.box(T_BURNT, (-27 + i * 9, y - 1.5, z), (7, y + 1.5, z + 7), col="wood")
        for x in (-110, -83, -23, 4):
            b.box(paint, (x - 2, y - 2.5, 33), (x + 2, y + 2.5, 65), col=None)
    for x, lean in ((-83, 10), (-23, -5)):
        for side in (-1, 1):
            b.strut(paint, (x, side * 37, 61), (x + lean, side * 31, 81), 2.5)
            b.strut(paint, (x + lean, side * 31, 81), (x + lean, 0, 88), 2.5)
    b.rbox(T_BURNT, (-114, 0, 28), (3, 74, 22), pitch=-12, col="wood")
    b.colbox((-114, -44, 0), (116, 44, 60), "metal", clip=True)


def build_sentry_box(b: DB):
    """Timber sentry box with a pyramid roof; open to +X."""
    b.box(T_CONC, (-26, -26, -10), (26, 26, 4), col="")
    for (lo, hi) in (((-24, -24, 4), (-20, 24, 92)), ((-24, -24, 4), (24, -20, 92)), ((-24, 20, 4), (24, 24, 92))):
        b.box(T_SIDING, lo, hi, col="wood")
    for sy in (-1, 1):
        b.box(T_TIMBER, (20, sy * 22 - 3, 4), (25, sy * 22 + 3, 92), col=None)
        b.box("@white_paint", (25, sy * 22 - 2.5, 20), (25.8, sy * 22 + 2.5, 30), col=None, lod="lod0")
        b.box("@white_paint", (25, sy * 22 - 2.5, 50), (25.8, sy * 22 + 2.5, 60), col=None, lod="lod0")
    b.box(T_TIMBER, (20, -24, 84), (25, 24, 92), col=None)
    b.hull(T_CORRUGATED, [(x, y, 92) for x in (-32, 34) for y in (-32, 32)] + [(x, y, 96) for x in (-32, 34) for y in (-32, 32)]
           + [(0, 0, 118)], col="roof")
    b.box(T_SIDING, (-20, -20, 40), (-8, 20, 42), col=None, lod="lod0")            # shelf


def build_checkpoint_barrier(b: DB):
    """Counterweighted road barrier pole, raised; pivot posts at the origin."""
    b.box(T_CONC, (-14, -12, -10), (14, 12, 4), col="")
    for sx in (-1, 1):
        b.box(T_TIMBER, (sx * 7 - 3, -4, 4), (sx * 7 + 3, 4, 52), col="wood")
    b.strut(T_DARK, (-11, 0, 44), (11, 0, 44), 2.2, lod="lod0")
    ang = math.radians(72)
    c, s = math.cos(ang), math.sin(ang)
    n = 9
    for k in range(n):
        d0, d1 = -30 + k * 26, -30 + (k + 1) * 26
        b.strut("@red_paint" if k % 2 else "@white_paint", (0, c * d0, 44 + s * d0), (0, c * d1, 44 + s * d1), 4.2)
    b.rbox(T_RUST, (0, -c * 30, 44 - s * 30), (9, 12, 14), col=None)               # counterweight
    b.strut(T_ROPE, (0, c * 200, 44 + s * 200), (0, c * 200 + 6, 120), 1.0, lod="lod0")


def sign_board(i):
    def build(b: DB):
        for sy in (-1, 1):
            b.box(T_TIMBER, (-2.5, sy * 44 - 2.5, -12), (2.5, sy * 44 + 2.5, 82), col="wood")
        b.box(T_SIDING, (-1.2, -50, 48), (1.2, 50, 74), col="wood")
        b.quad("@signs", (1.35, 0, 61), (1, 0, 0), (0, 0, 1), 98, 24.5, uv=atlas_board(i))
        b.box(T_TIMBER, (-3, -52, 74), (3, 52, 77), col=None, lod="lod0")          # rain cap
    return build


def kanban(i):
    def build(b: DB):
        b.box(T_TIMBER, (-9, -12, 0), (9, 12, 4), col=None)
        b.box(T_TIMBER, (-1.5, -11, 4), (1.5, 11, 80), col="wood")
        for s in (-1, 1):
            b.quad("@signs", (s * 1.65, 0, 44), (s, 0, 0), (0, 0, 1), 17.5, 70, uv=atlas_kanban(i))
            b.strut(T_TIMBER, (s * 8, 0, 3), (s * 1.5, 0, 22), 2, lod="lod0")
        b.box(T_TIMBER, (-2.5, -12.5, 80), (2.5, 12.5, 83), col=None, lod="lod0")
    return build


def drum(b: DB, x, y, z, mat, lying=False, yaw=0.0, lod="both", col="metal"):
    r, h = 12.5, 38.0
    if not lying:
        b.cyl(mat, (x, y, z), (x, y, z + h), r, seg=10, col=col, lod=lod)
        for dz in (12, 26):
            b.cyl(mat, (x, y, z + dz), (x, y, z + dz + 1.5), r + 0.9, seg=10, col=None, lod="lod0")
        b.cyl(T_DARK, (x + 6, y, z + h), (x + 6, y, z + h + 1.2), 2, seg=6, col=None, lod="lod0")
    else:
        dx, dy = math.cos(math.radians(yaw)) * h / 2, math.sin(math.radians(yaw)) * h / 2
        b.cyl(mat, (x - dx, y - dy, z + r), (x + dx, y + dy, z + r), r, seg=10, col=col, lod=lod)


def build_drum_cluster(b: DB):
    """Fuel drums on dunnage, one tipped over."""
    b.box(T_TIMBER, (-44, -30, 0), (30, 30, 4), col=None)
    mats = (T_RUST, T_STEEL, T_DARK, T_STEEL, T_RUST, T_STEEL)
    for i, (x, y) in enumerate(((-28, -14), (-28, 13), (-2, -15), (-1, 12), (24, -2))):
        drum(b, x + jitter(i, 1.5), y + jitter(i + 4, 1.5), 4, mats[i], col=None)
    drum(b, 52, 4, 0, T_RUST, lying=True, yaw=70, col=None)
    b.colbox((-41, -28, 0), (37, 26, 42), "metal")
    b.colcyl((52, 4), 17, 0, 25, "metal")


def build_torpedo_trolley(b: DB):
    """Aerial torpedo with wooden tail fins on a four-wheel handling trolley."""
    z = 30.0
    b.cyl(T_STEEL, (-56, 0, z), (60, 0, z), 8, seg=12, col="metal")
    b.cyl(T_DARK, (60, 0, z), (78, 0, z), 8, 5.5, seg=12, col=None)                # warhead
    b.cyl(T_DARK, (78, 0, z), (86, 0, z), 5.5, 1.5, seg=12, col=None)
    b.cyl(T_STEEL, (-56, 0, z), (-88, 0, z), 8, 2.5, seg=12, col=None)             # afterbody
    b.box(T_TIMBER, (-104, -0.8, z - 11), (-82, 0.8, z + 11), col=None)            # box-tail stabilisers
    b.box(T_TIMBER, (-104, -11, z - 0.8), (-82, 11, z + 0.8), col=None)
    b.cyl("@bronze", (-92, 0, z), (-90, 0, z), 6, seg=8, col=None, lod="lod0")     # propellers
    for sy in (-1, 1):
        b.box(T_RUST, (-64, sy * 13 - 1.5, 12), (64, sy * 13 + 1.5, 16), col=None)
        for x in (-48, 48):
            b.wheel((x, sy * 17, 8), 8, 4)
    for x in (-40, 40):                                                            # cradles
        b.box(T_TIMBER, (x - 4, -14, 16), (x + 4, 14, 22.5), col=None)
        b.box(T_DARK, (x - 2.5, -9.5, 21), (x + 2.5, 9.5, 39), col=None, lod="lod0")   # retaining strap
    b.strut(T_RUST, (64, 0, 14), (104, 0, 26), 2.5)                                # tow bar
    b.strut(T_RUST, (104, -8, 26), (104, 8, 26), 2.2, lod="lod0")
    b.colbox((-64, -15, 4), (64, 15, 22), "metal", clip=True)
    for x in (-40, 40):
        b.colbox((x - 4, -14, 16), (x + 4, 14, 22.5), "wood")


def build_float_dolly(b: DB):
    """Spare seaplane main float on a timber beaching dolly."""
    st = [(-116, 0.5, 39, 41), (-70, 15, 25, 46), (-10, 19, 17, 48), (56, 19, 17, 48), (96, 12, 27, 46), (118, 1.5, 38, 42)]

    def ring(x, hw, zb, zt):
        return [(x, -hw, zt), (x, hw, zt), (x, -hw, (zb + zt) / 2), (x, hw, (zb + zt) / 2), (x, 0, zb)]

    for a, c in zip(st[:-1], st[1:]):
        b.hull(T_STEEL, ring(*a) + ring(*c), col="metal")
    b.box(T_DARK, (-40, -1, 12.5), (70, 1, 18), col=None, lod="lod0")              # keel strake
    for x in (-34, 40):                                                            # strut stubs
        b.strut(T_STEEL, (x, -8, 47), (x + 6, -10, 62), 3, 6, lod="lod0")
        b.strut(T_STEEL, (x, 8, 47), (x + 6, 10, 62), 3, 6, lod="lod0")
    for x in (-52, 52):                                                            # dolly bents
        b.box(T_TIMBER, (x - 4, -23, 6), (x + 4, 23, 12), col=None)
        for sy in (-1, 1):
            b.strut(T_TIMBER, (x, sy * 22, 12), (x, sy * 13, 30), 4)
            b.wheel((x, sy * 23, 7), 7, 4)
    for sy in (-1, 1):
        b.box(T_TIMBER, (-56, sy * 14 - 2, 12), (56, sy * 14 + 2, 16), col=None)
    b.colbox((-58, -24, 0), (58, 24, 18), "wood", clip=True)


def build_searchlight(b: DB):
    """150 cm coastal / anti-aircraft searchlight on a turntable."""
    b.box(T_CONC, (-46, -46, -12), (46, 46, 6), col="")
    b.cyl(T_DARK, (0, 0, 6), (0, 0, 14), 30, seg=14, col="metal")
    for sy in (-1, 1):
        b.hull(T_STEEL, [(x, sy * y, z) for y in (38, 44) for (x, z) in ((-16, 14), (16, 14), (-5, 76), (5, 76))], col="metal")
        b.cyl(T_DARK, (0, sy * 36, 70), (0, sy * 46, 70), 6, seg=10, col=None, lod="lod0")
    pitch = 28.0
    c, s = math.cos(math.radians(pitch)), math.sin(math.radians(pitch))

    def at(d):
        return (c * d, 0.0, 70 + s * d)

    b.cyl(T_STEEL, at(-22), at(22), 35, seg=16, col=None)
    b.cyl(T_STEEL, at(-22), at(-34), 35, 16, seg=16, col=None)                     # rear dome
    b.cyl(T_DARK, at(22), at(25), 36.5, seg=16, col=None)                          # front bezel
    b.cyl("@glass", at(23), at(25.6), 32, seg=16, col=None)
    b.cyl(T_DARK, at(-34), at(-40), 8, seg=8, col=None, lod="lod0")                # arc lamp housing
    b.colcyl((0, 0), 34, 36, 104, "metal")
    b.box(T_STEEL, (-40, 20, 6), (-22, 40, 30), col="metal", lod="lod0")           # control box


def build_water_tank(b: DB):
    """Octagonal reinforced-concrete hillside water tank with hatch, rungs and outlet valve."""
    b.cyl(T_BOARD, (0, 0, -24), (0, 0, 84), 84, seg=8, col="")
    b.cyl(T_CONC, (0, 0, 84), (0, 0, 92), 90, seg=8, col="")
    b.box(T_RUST, (-16, -16, 92), (16, 16, 96), col=None)                          # inspection hatch
    b.box(T_DARK, (10, -2, 96), (14, 2, 99), col=None, lod="lod0")
    a = math.radians(22.5)
    fx = 84 * math.cos(a)                                                          # flat face distance
    for k in range(6):
        z = 14 + k * 13
        b.strut(T_DARK, (fx + 4, -9, z), (fx + 4, 9, z), 1.6, lod="lod0")
        for sy in (-1, 1):
            b.strut(T_DARK, (fx - 1, sy * 9, z), (fx + 4, sy * 9, z), 1.6, lod="lod0")
    b.cyl(T_RUST, (0, -fx - 22, 12), (0, -fx + 2, 12), 5, seg=8, col=None)         # outlet pipe
    b.cyl(T_RUST, (0, -fx - 22, 0), (0, -fx - 22, 12), 5, seg=8, col=None, lod="lod0")
    b.cyl("@red_paint", (0, -fx - 12, 17), (0, -fx - 12, 19), 7, seg=8, col=None, lod="lod0")   # valve wheel
    b.strut(T_DARK, (0, -fx - 12, 12), (0, -fx - 12, 18), 1.6, lod="lod0")
    b.colbox((-6, -fx - 24, -4), (6, -fx, 18), "metal")


def build_fuel_pipeline(b: DB):
    """256 u run of twin fuel lines on concrete saddles with flanged joints."""
    for y in (-9, 9):
        b.cyl(T_RUST if y < 0 else T_STEEL, (-128, y, 18), (128, y, 18), 6.5, seg=10, col=None)
        for x in (-126, 0, 126):
            b.cyl(T_DARK, (x - 1.5, y, 18), (x + 1.5, y, 18), 8.6, seg=10, col=None, lod="lod0")
    for x in (-96, 0, 96):
        b.box(T_CONC, (x - 8, -20, -16), (x + 8, 20, 12), col=None)
        b.box(T_DARK, (x - 2, -17, 12), (x + 2, 17, 26), col=None, lod="lod0")
    b.colbox((-128, -16, -8), (128, 16, 25), "metal")


def build_barge_wreck(b: DB):
    """Broached landing lighter, stern to sea. Keep the well and ramp traversable."""
    paint = "@wreck"
    # Hard chine and tapered bows. Each span has its own convex floor and two
    # independent side plates so the open ramp remains the way into the well.
    stations = [(-216, 39), (-176, 44), (144, 44), (181, 40), (206, 34)]
    for (xa, wa), (xb, wb) in zip(stations, stations[1:]):
        ends = ((xa, wa), (xb, wb))
        b.hull(T_DARK, [(x, s * (w + flare), z) for x, w in ends for s in (-1, 1)
                        for flare, z in ((-5, -14), (5, -3), (5, 6))], col="metal")
        b.hull(T_PLANKS, [(x, s * w, z) for x, w in ends for s in (-1, 1)
                          for z in (6, 8)], col=None)
        for s in (-1, 1):
            b.hull(paint, [(x, s * (w + flare + t), z) for x, w in ends
                           for flare, z in ((0, 6), (3, 47)) for t in (0, 5)], col="metal")
            b.hull(T_RUST, [(x, s * (w + t), z) for x, w in ends
                            for t in (1, 9) for z in (47, 51)], col=None)
            b.strut(T_DARK, (xa, s * (wa + 5), 10), (xb, s * (wb + 5), 10), 3, 6)
    for s in (-1, 1):
        for x in range(-128, 145, 34):
            b.strut(T_RUST, (x, s * 43, 8), (x, s * 46, 47), 3, 4, lod="lod0")
            b.hull(paint, [(x + dx, s * y, z) for dx in (-1, 1)
                           for y, z in ((37, 8), (43, 8), (44, 22))], col=None, lod="lod0")
            b.strut(T_STEEL, (x, s * 49, 13), (x, s * 52, 47), 3, 2.5, lod="lod0")
            for z in (16, 44):
                y = 49 + (z - 6) * 3 / 41
                b.cyl(T_RUST, (x, s * y, z), (x, s * (y + 2.2), z), 1, seg=6, lod="lod0")

        # Slung rubber fenders with an open centre and twin lashings.
        for x, z in ((-92, 29), (104, 25)):
            n = 8 if b.lod1 else 14
            ring = [(x + 10 * math.cos(a), s * 54, z + 10 * math.sin(a))
                    for a in (2 * math.pi * i / n for i in range(n))]
            for p, q in zip(ring, ring[1:] + ring[:1]):
                b.cyl("@iron", p, q, 3.5, seg=6)
            for dx in (-2, 2):
                b.strut(T_ROPE, (x + dx, s * 46, 45), (x + dx, s * 50, 53), 1.8)
                b.strut(T_ROPE, (x + dx, s * 50, 53), (x + dx, s * 56, z + 8), 1.8)

    # Vented engine trunk and offset sloping helm shield. Cut the slot through
    # the plate, including the collision, so it also reads from the stern.
    b.box(paint, (-216, -39, 8), (-211, 39, 49), col="metal")
    b.box(paint, (-211, -38, 8), (-140, 38, 34), col="metal")
    b.box(T_RUST, (-211, -39, 34), (-139, 39, 37), col="metal")
    b.box(paint, (-204, -36, 37), (-148, -3, 63), col="metal", bevel=2)
    b.box(T_STEEL, (-205, -37, 63), (-147, -2, 66), col="metal")
    b.cyl(T_DARK, (-192, -26, 66), (-192, -26, 84), 4, seg=10)
    b.cyl(T_RUST, (-192, -26, 81), (-192, -26, 83), 5, seg=10)
    b.box(T_BURNT, (-148, -32, 41), (-146, -7, 59), col=None)
    for z in range(43, 60, 4):
        b.rbox(T_STEEL, (-145, -19.5, z), (4, 25, 1.4), pitch=-25, lod="lod0")
    for a, c, lo, hi in ((1, 37, 37, 66), (1, 37, 74, 81),
                         (1, 6, 66, 74), (32, 37, 66, 74)):
        b.hull(paint, [(-140 - (z - 37) * 0.3 - t, y, z)
                       for y in (a, c) for z in (lo, hi) for t in (0, 4)], col="metal")
    for y in (1, 35):
        b.hull(paint, [(x, y + d, z) for d in (0, 2)
                       for x, z in ((-173, 37), (-144, 37), (-157, 80))], col="metal")
    b.strut(T_RUST, (-150, 1, 75), (-150, 37, 75), 4, 2)
    b.wheel((-168, 19, 54), 9, 1.7, axis="x", spokes=4, lod="lod0")
    b.cyl(T_DARK, (-168, 19, 54), (-145, 19, 54), 2, lod="lod0")

    # Hinge at the well floor. Drop the toe into the sand (origin is 12 u
    # above the low beach sample), with tread bars following the ramp slope.
    def ramp(x):
        return 8 - (x - 206) * 0.34

    b.hull(T_RUST, [(x, y, ramp(x) - t) for x in (206, 270)
                    for y in (-34, 34) for t in (0, 4)], col="metal")
    for x in range(211, 269, 6):
        b.rbox(T_STEEL, (x, 0, ramp(x) + 0.5), (2, 64, 1.4), pitch=-18.8, lod="lod0")
    for s in (-1, 1):
        b.rbox(T_DARK, (237, 16 * s, ramp(237) + 1.4), (64, 3, 2.4), pitch=-18.8)
        b.cyl(T_DARK, (206, s * 20, 7), (206, s * 39, 7), 3, seg=10)
        b.hull(paint, [(x, s * y, z) for x, z in ((184, 48), (206, 40), (204, 58), (195, 58))
                       for y in (37, 43)], col=None)
        b.cyl(T_RUST, (201, s * 34, 52), (201, s * 45, 52), 3, seg=8)
        cable = [(201, s * 35, 52), (224, s * 34, 24), (254, s * 32, ramp(254) + 2)]
        for a, c in zip(cable, cable[1:]):
            b.cyl(T_DARK, a, c, 0.9, seg=6)
        b.cyl(T_RUST, (254, s * 30, ramp(254) + 1), (254, s * 34, ramp(254) + 1), 2.5, seg=8)


def build_outrigger_canoe(b: DB):
    """Chuukese outrigger paddling canoe drawn up on log rollers."""
    st = [(-132, 0.6, 30, 34), (-108, 5, 16, 30), (-50, 9, 8, 27), (40, 9, 8, 27), (104, 5, 16, 30), (132, 0.6, 30, 34)]

    def ring(x, hw, zb, zt):
        return [(x, -hw, zt), (x, hw, zt), (x, -hw * 0.8, (zb + zt) / 2), (x, hw * 0.8, (zb + zt) / 2), (x, 0, zb)]

    for a, c in zip(st[:-1], st[1:]):
        b.hull(T_PLANKS, ring(*a) + ring(*c), col="wood")
    for s in (-1, 1):                                                              # forked end pieces
        b.hull("@red_paint", [(s * x, y, z) for (x, z) in ((128, 30), (136, 32), (140, 48), (134, 48)) for y in (-1.2, 1.2)],
               col=None)
        b.box("@white_paint", (min(s * 50, s * 104), -9.6, 24.5), (max(s * 50, s * 104), 9.6, 26.5), col=None, lod="lod0")
    b.cyl(T_TIMBER, (-62, 74, 7), (62, 74, 7), 5, seg=8, col="wood")               # float
    for x in (-34, 34):
        b.strut(T_TIMBER, (x, -10, 29), (x, 74, 25), 3)                            # booms
        b.strut(T_TIMBER, (x, 74, 25), (x - 5, 74, 9), 2.2, lod="lod0")
        b.strut(T_TIMBER, (x, 74, 25), (x + 5, 74, 9), 2.2, lod="lod0")
    b.box(T_SIDING, (-30, 14, 28.5), (30, 46, 30), col=None, lod="lod0")           # lee platform
    b.strut(T_TIMBER, (-20, 0, 26), (48, 3, 31), 1.8, lod="lod0")                  # paddle
    b.box(T_TIMBER, (46, 0, 29), (62, 6, 30.5), col=None, lod="lod0")
    for x in (-70, 60):
        b.cyl(T_PALM, (x, -22, 4), (x, 22, 4), 4.5, seg=8, col=None)               # rollers


def thatch_roof(b: DB, x0, x1, yh, z_eave, z_ridge, t=9.0):
    for s in (-1, 1):
        b.hull("@thatch", [(x, s * y, z - dz) for x in (x0, x1) for (y, z) in ((yh, z_eave), (0, z_ridge)) for dz in (0, t)],
               col="roof")
    b.cyl("@thatch", (x0 - 2, 0, z_ridge - 1), (x1 + 2, 0, z_ridge - 1), 7, seg=8, col=None)
    for k in range(int((x1 - x0) // 44) + 1):                                      # ridge weights
        x = x0 + 10 + k * 44
        for s in (-1, 1):
            b.strut(T_TIMBER, (x, s * 22, z_ridge - 22), (x, -s * 6, z_ridge + 9), 2.4, lod="lod0")


def build_thatch_hut(b: DB):
    """Chuukese family house: coral-stone platform, plaited walls, steep pandanus thatch (door on -Y)."""
    b.box(T_STONE, (-98, -74, -28), (98, 74, 16), col="")
    b.box("@mat", (-90, -66, 16), (90, 66, 17.2), col=None)
    b.box(T_STONE, (-30, -90, -28), (30, -74, 7), col="")                          # door stone
    F, WT = 16.0, 112.0
    b.wall("@mat", "x", -88, 88, -64, 3, F, WT, [(-42, 42, F, 106)], col="wood", frame=T_TIMBER)
    b.wall("@mat", "x", -88, 88, 64, 3, F, WT, [(-24, 24, 52, 88)], col="wood", frame=T_TIMBER)
    for xc in (-88, 88):
        b.wall("@mat", "y", -62.5, 62.5, xc, 3, F, WT, [(-22, 22, 52, 88)], col="wood", frame=T_TIMBER)
    for x in (-88, 0, 88):
        for y in (-64, 64):
            if x == 0 and y < 0:
                continue
            b.cyl(T_TIMBER, (x, y, F), (x, y, WT + 6), 4.5, seg=8, col=None)
    for y in (-64, 64):
        b.box(T_TIMBER, (-92, y - 3, WT), (92, y + 3, WT + 6), col=None)
    for x in (-88, 0, 88):
        b.box(T_TIMBER, (x - 3, -64, WT), (x + 3, 64, WT + 6), col=None, lod="lod0" if x == 0 else "both")
    thatch_roof(b, -110, 110, 98, 100, 198)
    for xc in (-88, 88):                                                           # gable infill
        b.hull("@mat", [(xc + dx, y, z) for dx in (-1.5, 1.5) for (y, z) in ((-64, WT + 6), (64, WT + 6), (0, 178))], col="wood")
    b.box("@mat", (-80, 10, 17.2), (-10, 56, 18.2), col=None, lod="lod0")          # sleeping mats
    b.box("@white_cloth", (-76, 14, 18.2), (-58, 30, 21), col=None, lod="lod0")


def build_meeting_house(b: DB):
    """Open-sided village meeting house (uut): stone platform, post-and-beam frame, great thatch roof."""
    b.box(T_STONE, (-204, -116, -28), (204, 116, 12), col="")
    b.box(T_STONE, (-40, -134, -28), (40, -116, 4), col="")
    b.box(T_STONE, (-40, 116, -28), (40, 134, 4), col="")
    xs = (-184, -92, 0, 92, 184)
    for x in xs:
        for y in (-96, 96):
            b.cyl(T_PALM, (x, y, 12), (x, y, 110), 6.5, seg=8, col="wood")
        b.box(T_TIMBER, (x - 3.5, -100, 104), (x + 3.5, 100, 111), col=None)
    for x in (-184, 184):
        b.cyl(T_PALM, (x, 0, 12), (x, 0, 200), 6.5, seg=8, col="wood")
    for y in (-96, 96):
        b.box(T_TIMBER, (-190, y - 4, 110), (190, y + 4, 117), col=None)
    thatch_roof(b, -220, 220, 140, 92, 214, t=10)
    for xc in (-184, 184):
        b.hull("@mat", [(xc + dx, y, z) for dx in (-1.5, 1.5) for (y, z) in ((-58, 150), (58, 150), (0, 198))], col="wood")
    for (x0, x1, y) in ((-184, -92, -96), (92, 184, -96), (-92, 92, 96)):          # low plaited screens
        b.box("@mat", (x0 + 7, y - 1.5, 12), (x1 - 7, y + 1.5, 52), col="wood")
        b.box(T_TIMBER, (x0 + 5, y - 2.5, 52), (x1 - 5, y + 2.5, 55), col=None, lod="lod0")
    for (x, y) in ((-120, 30), (40, -20), (130, 40)):                              # sitting mats
        b.box("@mat", (x - 44, y - 30, 12), (x + 44, y + 30, 13), col=None, lod="lod0")
    b.cyl(T_STONE, (-10, 20, 12), (-10, 20, 17), 20, seg=8, col=None, lod="lod0")  # hearth ring
    b.cyl("@ash", (-10, 20, 17), (-10, 20, 17.6), 15, seg=8, col=None, lod="lod0")


def build_burned_house(b: DB):
    """Bombed-out shop house: scorched slab, charred wall stubs, standing stove chimney, fallen roofing."""
    b.box(T_CONC, (-160, -80, -32), (160, 128, 16), col="")
    b.box(T_CONC, (-160, -128, -32), (160, -80, 6), col="")
    b.box(T_BURNT, (-150, -72, 16), (150, 118, 17.2), col=None)
    b.entry_steps(T_CONC, -80, 128, 16, "+y", 80)
    G = 16.0
    stubs = (  # (lo, hi) of charred wall remnants
        ((-160, -80), (-152, -20), 72), ((-160, -20), (-152, 44), 46), ((-160, 44), (-152, 128), 98),
        ((-152, 120), (-120, 128), 98), ((-40, 120), (24, 128), 54), ((64, 120), (160, 128), 34),
        ((152, 40), (160, 120), 34), ((152, -80), (160, -28), 60),
    )
    for (x0, y0), (x1, y1), h in stubs:
        b.box(T_BURNT, (x0, y0, G), (x1, y1, G + h), col="wood")
        b.box(T_BURNT, (x0 + 1.5, y0 + 1.5, G + h), (x1 - 1.5, y1 - 1.5, G + h + 7 + jitter(int(h), 4)), col=None, lod="lod0")
    for (x, y, h, lean) in ((-154, -76, 150, 0), (154, -76, 66, 0), (-40, 24, 132, 0), (60, -30, 0, 0)):
        if h:
            b.box(T_BURNT, (x - 5, y - 5, G), (x + 5, y + 5, G + h), col="wood")
    b.rbox(T_BURNT, (4, -70, G + 52), (10, 10, 118), roll=17, col=None)            # leaning post
    b.strut(T_BURNT, (-152, 24, G + 46), (-40, 24, G + 128), 7)                    # fallen beams
    b.strut(T_BURNT, (-150, 90, G + 96), (-20, 70, G + 2), 7)
    b.strut(T_BURNT, (150, 80, G + 34), (40, 20, G + 3), 7, lod="lod0")
    b.rbox(T_CORRUGATED, (-96, 84, G + 44), (112, 86, 2.5), roll=-38, yaw=6, col="metal")   # roof sheets
    b.rbox(T_CORRUGATED, (90, -6, G + 6), (104, 70, 2.5), roll=4, yaw=-18, pitch=3, col=None)
    b.rbox(T_RUST, (20, 60, G + 5), (70, 54, 2.5), roll=-5, yaw=31, lod="lod0")
    b.box(T_STUCCO_CREAM, (92, 70, G), (132, 112, G + 40), col="")                 # kitchen stove block
    b.box(T_STUCCO_CREAM, (100, 82, G + 40), (124, 106, G + 142), col="")          # chimney
    b.box(T_BURNT, (97, 79, G + 142), (127, 109, G + 148), col=None)
    b.box(T_DARK, (104, 68.5, G + 6), (120, 70, G + 22), col=None, lod="lod0")     # fire door
    b.hull(T_BURNT, [(30, -50, G), (96, -56, G), (110, 0, G), (36, 10, G), (60, -30, G + 20), (84, -24, G + 15)], col="rubble")
    for k in range(8):
        b.rbox(T_BURNT, (-110 + k * 26 + jitter(k, 9), -40 + jitter(k + 3, 30), G + 2.5), (16, 9, 3), yaw=jitter(k, 80), lod="lod0")


# =============================================================================================
# Interiors
# =============================================================================================
def build_tatami_set(b: DB):
    """Raised tatami floor with a low round table, cushions, tea things and a charcoal brazier."""
    b.box(T_TIMBER, (-74, -50, 0), (74, 50, 5), col="wood")
    for k in range(3):
        x0 = -72 + k * 48
        b.box("@tatami", (x0 + 0.4, -48, 5), (x0 + 47.6, 48, 7), col=None)
        for sx in (0.4, 44.6):
            b.box("@heri", (x0 + sx, -48, 7), (x0 + sx + 3, 48, 7.35), col=None, lod="lod0")
    b.colbox((-74, -50, 5), (74, 50, 7), "wood")
    tx, ty = 8.0, -4.0
    b.cyl(T_LOUVER, (tx, ty, 17), (tx, ty, 19.5), 19, seg=14, col="wood")
    for k in range(4):
        a = math.radians(45 + k * 90)
        b.box(T_LOUVER, (tx + 12 * math.cos(a) - 1.5, ty + 12 * math.sin(a) - 1.5, 7),
              (tx + 12 * math.cos(a) + 1.5, ty + 12 * math.sin(a) + 1.5, 17), col=None)
    b.lathe("@ceramic", tx - 4, ty + 3, [(3, 19.5), (5, 21), (5, 24), (2.5, 26)], seg=8, lod="lod0")   # teapot
    b.strut("@ceramic", (tx + 1, ty + 3, 23), (tx + 6, ty + 3, 25), 1.2, lod="lod0")
    for (dx, dy) in ((7, -6), (-9, -8), (4, 10)):
        b.cyl("@enamel", (tx + dx, ty + dy, 19.5), (tx + dx, ty + dy, 22), 1.8, 2.4, seg=6, col=None, lod="lod0")
    for (x, y, mat, yaw) in ((tx, ty - 32, "@indigo", 4), (tx + 34, ty + 2, "@red_cloth", 92), (tx - 6, ty + 32, "@indigo", -8)):
        b.rbox(mat, (x, y, 8.6), (20, 20, 3.2), yaw=yaw)
    hx, hy = -50.0, 26.0                                                           # hibachi
    b.lathe("@ceramic_dark", hx, hy, [(8, 7), (11, 10), (11.5, 19), (10.5, 21)], seg=10, col="")
    b.cyl("@ash", (hx, hy, 20), (hx, hy, 20.6), 9.5, seg=10, col=None, lod="lod0")
    b.lathe("@iron", hx + 1, hy, [(3.5, 20.6), (5, 22), (4.5, 26), (2, 27.5)], seg=8, lod="lod0")       # kettle
    b.strut("@iron", (hx - 2, hy, 26), (hx + 4, hy, 31), 0.8, lod="lod0")


def build_futon_tansu(b: DB):
    """Stacked clothes chest (tansu) with folded bedding beside it."""
    b.box(T_LOUVER, (-52, -16, 0), (24, 18, 34), col="wood")
    b.box(T_LOUVER, (-50, -15, 34), (22, 17, 64), col="wood")
    for (z0, z1, n) in ((3, 17, 2), (19, 32, 2), (36, 48, 3), (50, 62, 1)):
        w = 72 / n
        for k in range(n):
            x0 = -50 + k * w
            b.box(T_TIMBER, (x0 + 1.5, -17.6, z0), (x0 + w - 1.5, -16, z1), col=None, lod="lod0")
            b.box("@iron", (x0 + w / 2 - 4, -18.6, (z0 + z1) / 2 - 1), (x0 + w / 2 + 4, -17.6, (z0 + z1) / 2 + 1), col=None, lod="lod0")
    for sx in (-52, 20):
        b.box("@iron", (sx, -17, 0), (sx + 4, -16, 34), col=None, lod="lod0")
    for i, (mat, h) in enumerate((("@white_cloth", 8), ("@indigo", 7), ("@white_cloth", 6), ("@red_cloth", 4))):
        z = sum((8, 7, 6, 4)[:i])
        b.box(mat, (30 + i, -15 + i, z), (72 - i, 17 - i, z + h), col=None, bevel=2.0)
    b.cyl("@white_cloth", (36, 0, 25), (66, 0, 25), 4.5, seg=8, col=None, lod="lod0")   # bolster pillow
    b.colbox((29, -16, 0), (73, 18, 25), "wood")


def build_wall_map_board(b: DB):
    """Operations chart of the lagoon on a timber easel."""
    for sx in (-1, 1):
        b.strut(T_TIMBER, (sx * 52, -8, 0), (sx * 50, 4, 94), 3.5)
        b.strut(T_TIMBER, (sx * 52, 20, 0), (sx * 50, 4, 90), 3.0)
    b.box(T_TIMBER, (-56, -5.6, 14), (56, -3, 18), col=None)                       # ledge
    tilt = math.radians(7)
    n = (0.0, -math.cos(tilt), math.sin(tilt))
    up = (0.0, math.sin(tilt), math.cos(tilt))
    c = (0.0, -3.4 + 37 * math.sin(tilt) * 1.0, 18 + 37)
    b.rbox(T_SIDING, (c[0], c[1] + 1.4, c[2]), (116, 2, 80), roll=-7, col="wood")
    b.quad("@chart", c, n, up, 106, 74)
    for (dx, mat) in ((-36, "@red_paint"), (-28, "@indigo"), (30, T_DARK)):        # pencils and rule on the ledge
        b.box(mat, (dx, -5.2, 18), (dx + 10, -4, 19.2), col=None, lod="lod0")
    b.colbox((-56, -9, 0), (56, 21, 94), "wood", clip=True)


def build_rifle_rack(b: DB):
    """Barracks arms rack holding six service rifles."""
    b.box(T_TIMBER, (-36, -9, 0), (36, 9, 5), col="wood")
    for sx in (-1, 1):
        b.box(T_TIMBER, (sx * 34 - 2, 4, 5), (sx * 34 + 2, 9, 46), col="wood")
    b.box(T_TIMBER, (-36, 5, 34), (36, 9, 39), col="wood")
    for k in range(6):
        x = -27.5 + k * 11
        b.strut(T_LOUVER, (x, -4, 5), (x, 3, 23), 3.2, 2.0)                        # butt and stock
        b.strut(T_LOUVER, (x, 3, 23), (x, 6.5, 37), 2.2, 1.8, lod="lod0" if k % 2 else "both")
        b.strut("@iron", (x, 4.2, 28), (x, 7.6, 43), 1.0)                          # barrel
        b.box("@iron", (x - 2.4, 4, 35), (x + 2.4, 5, 37), col=None, lod="lod0")   # retaining notch plate
    b.box(T_CRATE, (40, -8, 0), (62, 8, 12), col="wood", lod="lod0")               # cartridge box
    b.colbox((-36, -6, 5), (36, 5, 34), "wood", clip=True)


def build_hinomaru(b: DB):
    """National flag hung flat on a wall from a rod (origin on the floor under the wall plane)."""
    b.strut(T_TIMBER, (1.6, -34, 104), (1.6, 34, 104), 1.8)
    b.quad("@hinomaru", (1.5, 0, 83), (1, 0, 0), (0, 0, 1), 62, 41)
    for sy in (-1, 1):
        b.strut(T_ROPE, (1.5, sy * 30, 104), (0.4, sy * 22, 112), 0.6, lod="lod0")


def build_mess_table(b: DB):
    """Trestle mess table and benches laid with rice bowls, a rice tub and a kettle."""
    b.box(T_SIDING, (-64, -15, 27), (64, 15, 30), col="wood")
    for x in (-48, 48):
        b.strut(T_TIMBER, (x, -13, 0), (x, 5, 27), 3)
        b.strut(T_TIMBER, (x, 13, 0), (x, -5, 27), 3)
    b.strut(T_TIMBER, (-48, 0, 12), (48, 0, 12), 2.5, lod="lod0")
    for sy in (-1, 1):
        b.box(T_SIDING, (-60, sy * 34 - 6, 15), (60, sy * 34 + 6, 17.5), col="wood")
        for x in (-50, 50):
            b.box(T_TIMBER, (x - 2, sy * 34 - 5, 0), (x + 2, sy * 34 + 5, 15), col=None)
    for k in range(4):
        for sy in (-1, 1):
            x = -42 + k * 28
            b.cyl("@enamel", (x, sy * 8, 30), (x, sy * 8, 33), 2.4, 3.6, seg=8, col=None, lod="lod0")
    b.cyl(T_TIMBER, (0, 0, 30), (0, 0, 39), 8, 9, seg=10, col=None, lod="lod0")    # rice tub
    b.cyl(T_TIMBER, (0, 0, 39), (0, 0, 40.5), 9.6, seg=10, col=None, lod="lod0")
    b.lathe("@iron", 30, 1, [(4.5, 30), (6, 32), (5.5, 37), (2, 39)], seg=8, lod="lod0")   # kettle
    b.strut("@iron", (33, 1, 35), (39, 1, 38), 1.0, lod="lod0")
    b.colbox((-64, -15, 0), (64, 15, 27), "wood", clip=True)


def build_kamado(b: DB):
    """Cookhouse stove: plastered twin-pot range with iron rice cauldrons, flue and firewood."""
    b.box(T_STUCCO_CREAM, (-46, -20, 0), (46, 22, 26), col="")
    b.box(T_STONE, (-48, -22, 0), (48, 24, 5), col=None, lod="lod0")
    for x in (-22, 22):
        b.cyl("@iron", (x, 0, 26), (x, 0, 28), 16.5, seg=12, col=None)             # flange
        b.cyl("@iron", (x, 0, 28), (x, 0, 34), 13, seg=12, col=None)
        b.cyl(T_TIMBER, (x, 0, 34), (x, 0, 36.5), 14, seg=12, col=None)            # wooden lid
        for dy in (-5, 5):
            b.box(T_TIMBER, (x - 13, dy - 1.5, 36.5), (x + 13, dy + 1.5, 39), col=None, lod="lod0")
        b.box(T_DARK, (x - 8, -21.5, 5), (x + 8, -20, 18), col=None)               # fire mouth
        b.box("@ash", (x - 9, -30, 0), (x + 9, -20, 1.2), col=None, lod="lod0")
    b.cyl(T_RUST, (40, 14, 26), (40, 14, 64), 4.5, seg=8, col=None)                # flue
    b.cyl(T_RUST, (40, 14, 64), (40, 14, 68), 7, 3, seg=8, col=None, lod="lod0")
    for k in range(7):                                                             # split firewood
        b.rbox(T_TIMBER, (-62 + (k % 2) * 3, -12 + (k // 2) * 9, 3 + (k % 3) * 5.5), (6, 26, 5), yaw=jitter(k, 6) + 90, lod="lod0")
    b.colbox((-70, -14, 0), (-50, 18, 18), "wood")


def build_operating_table(b: DB):
    """Field operating table with an overhead lamp and an instrument trolley."""
    b.box(T_DARK, (-18, -8, 0), (18, 8, 3), col=None)
    b.cyl(T_STEEL, (0, 0, 3), (0, 0, 27), 5, seg=10, col=None)
    b.box("@enamel", (-38, -12, 27), (38, 12, 30), col="metal")
    b.box(T_DARK, (-36, -11, 30), (20, 11, 32.5), col=None)                        # pad
    b.box("@white_cloth", (-10, -12.5, 30), (36, 12.5, 33.4), col=None, lod="lod0")   # folded sheet
    b.cyl(T_DARK, (-46, 30, 0), (-46, 30, 2), 11, seg=10, col=None)                # lamp stand
    b.cyl(T_STEEL, (-46, 30, 2), (-46, 30, 92), 1.8, seg=6, col=None)
    b.strut(T_STEEL, (-46, 30, 92), (-8, 4, 86), 1.8)
    b.cyl("@enamel", (-8, 4, 78), (-8, 4, 86), 15, 7, seg=12, col=None)
    b.cyl("@paper", (-8, 4, 77), (-8, 4, 78.5), 9, seg=10, col=None, lod="lod0")
    tx, ty = 30.0, -34.0                                                           # instrument trolley
    for z in (12, 30):
        b.box("@enamel", (tx - 14, ty - 9, z), (tx + 14, ty + 9, z + 1.5), col=None)
    for sx in (-1, 1):
        for sy in (-1, 1):
            b.box(T_STEEL, (tx + sx * 13 - 1, ty + sy * 8 - 1, 0), (tx + sx * 13 + 1, ty + sy * 8 + 1, 34), col=None)
    b.box(T_STEEL, (tx - 10, ty - 6, 31.5), (tx + 4, ty + 4, 33), col=None, lod="lod0")   # instrument tray
    for k in range(3):
        b.cyl("@ceramic" if k % 2 else "@glass", (tx + 9, ty - 5 + k * 5, 31.5), (tx + 9, ty - 5 + k * 5, 38), 1.7, seg=6,
              col=None, lod="lod0")
    b.cyl("@enamel", (tx - 4, ty, 13.5), (tx - 4, ty, 18), 6, 7, seg=8, col=None, lod="lod0")   # basin
    b.colbox((-38, -12, 0), (38, 12, 27), "metal", clip=True)
    b.colbox((tx - 14, ty - 9, 0), (tx + 14, ty + 9, 32), "metal", clip=True)
    b.colcyl((-46, 30), 4, 0, 92, "metal", clip=True)


def build_stretcher(b: DB):
    """Canvas stretcher on trestles with a folded blanket."""
    for sy in (-1, 1):
        b.strut(T_TIMBER, (-46, sy * 11, 22), (46, sy * 11, 22), 2.4)
    b.box(T_CANVAS, (-34, -11, 21), (34, 11, 22.2), col=None)
    for x in (-28, 28):
        for sy in (-1, 1):
            b.strut(T_TIMBER, (x - 8, sy * 12, 0), (x + 4, sy * 12, 21), 2.4)
            b.strut(T_TIMBER, (x + 8, sy * 12, 0), (x - 4, sy * 12, 21), 2.4, lod="lod0")
        b.strut(T_TIMBER, (x, -12, 20), (x, 12, 20), 2.2, lod="lod0")
    b.box(T_LOUVER, (10, -9, 22.2), (30, 9, 26), col=None, lod="lod0", bevel=1.5)
    b.box("@white_cloth", (-32, -8, 22.2), (-18, 8, 25.5), col=None, lod="lod0", bevel=1.5)
    b.colbox((-46, -13, 0), (46, 13, 23), "wood", clip=True)


def build_radio_table(b: DB):
    """Field wireless station: transceiver, power unit, key and headphones on a small table."""
    b.box(T_SIDING, (-32, -16, 25), (32, 16, 28), col="wood")
    for sx in (-1, 1):
        for sy in (-1, 1):
            b.box(T_TIMBER, (sx * 29 - 1.5, sy * 13 - 1.5, 0), (sx * 29 + 1.5, sy * 13 + 1.5, 25), col=None)
    b.box(T_STEEL, (-28, -2, 28), (6, 14, 50), col="metal")                        # transceiver
    b.box(T_DARK, (-25, -3.2, 31), (3, -2, 47), col=None, lod="lod0")
    for (x, z, r) in ((-18, 41, 3.2), (-5, 41, 3.2), (-18, 34, 1.6), (-11, 34, 1.6), (-4, 34, 1.6)):
        b.cyl("@enamel" if r > 2 else T_RUST, (x, -4.4, z), (x, -3.2, z), r, seg=8, col=None, lod="lod0")
    b.box(T_DARK, (10, 0, 28), (28, 14, 42), col="metal")                          # power unit
    b.box(T_TIMBER, (12, -12, 28), (22, -6, 29.5), col=None, lod="lod0")           # morse key
    b.strut("@bronze", (14, -9, 30), (21, -9, 31.5), 1.2, lod="lod0")
    for sy in (-1, 1):                                                             # headphones
        b.cyl(T_DARK, (-8, -11 + sy * 4, 28), (-8, -11 + sy * 4, 30.5), 3, seg=8, col=None, lod="lod0")
    b.box(T_CRATE, (-24, -10, 0), (-4, 8, 14), col=None, lod="lod0")               # accumulator box
    b.strut("@iron", (4, 12, 50), (4, 12, 78), 0.8, lod="lod0")                    # whip aerial
    b.box(T_TIMBER, (-8, -34, 15), (8, -20, 17.5), col="wood", lod="lod0")         # stool
    for sx in (-6, 6):
        for sy in (-32, -22):
            b.box(T_TIMBER, (sx - 1.2, sy - 1.2, 0), (sx + 1.2, sy + 1.2, 15), col=None, lod="lod0")
    b.colbox((-32, -16, 0), (32, 16, 25), "wood", clip=True)


# =============================================================================================
BOARD_NAMES = ("town", "naval_hospital", "fleet_hq", "seaplane_base", "no_flames", "keep_out", "air_raid_shelter",
               "oil_store")
KANBAN_NAMES = ("trading", "general_store", "sake", "canteen", "barber", "ice", "post_office", "bonito")

# name: (builder, dimensions, solid, description)
PROPS = {
    "jp_rain_cistern": (build_rain_cistern, (96, 80, 118), True, "Japanese-era concrete rainwater cistern with conical tin lid, tap, bucket and downpipe stub"),
    "utility_pole": (build_utility_pole, (52, 92, 348), True, "Timber power and telephone pole: double crossarm with insulators, transformer can and shaded street lamp"),
    "handcart_rearcar": (build_handcart, (126, 60, 46), True, "Two-wheeled rear-car hand cart loaded with rice sacks and a crate"),
    "fish_drying_rack": (build_fish_rack, (40, 132, 84), True, "Bonito drying rack: timber A-frames and rails hung with split fish"),
    "copra_drying_tray": (build_copra_tray, (124, 60, 36), True, "Copra drying table of split coconuts on a woven tray with a husk heap"),
    "sake_barrel_stack": (build_sake_barrels, (46, 92, 84), True, "Three straw-matted sake casks stacked on a timber stand"),
    "ceramic_jar_cluster": (build_jar_cluster, (56, 64, 56), True, "Glazed stoneware storage jars with wooden lids and a dipper"),
    "shop_noren": (build_noren, (14, 150, 112), False, "Indigo shop-door curtain on a rod with a hanging paper lantern (no collision)"),
    "market_stall": (build_market_stall, (88, 124, 110), True, "Street vendor stall: produce crates on a trestle counter under a sloped canvas awning"),
    "air_raid_dugout": (build_air_raid_dugout, (264, 208, 116), True, "Earth-covered timber air-raid shelter with log roof, sandbagged door posts and a bench; walk-in from +X"),
    "school_hoanden": (build_hoanden, (112, 88, 130), True, "School-yard hoanden concrete shrine vault with bronze doors on a stepped plinth"),
    "memorial_stele": (build_stele, (48, 72, 144), True, "Basalt memorial stele with bronze inscription plate on a stepped concrete base"),
    "shrine_offering_box": (build_offering_box, (36, 66, 36), True, "Slatted timber shrine offering box"),
    "stone_wall_basalt": (stone_wall(128, 28), (256, 34, 60), True, "Dry-laid basalt terrace wall segment with irregular coping, skirted to -28 u"),
    "stone_wall_basalt_short": (stone_wall(64, 48), (128, 34, 60), True, "Short dry-laid basalt wall for steep ground and road cuttings, skirted to -48 u"),
    "sandbag_wall": (build_sandbag_wall, (152, 36, 46), True, "Straight chest-high sandbag wall two bags deep"),
    "sandbag_ring_half": (build_sandbag_ring, (104, 204, 46), True, "Half-ring sandbag emplacement open to -X"),
    "coconut_log_bunker": (build_log_bunker, (164, 168, 111), True, "Coconut-log and coral-sand machine-gun nest with a firing slit to +X and an open rear"),
    "log_barricade": (build_log_barricade, (60, 176, 62), True, "Coconut-log crib barricade between paired posts"),
    "palm_log_pile": (build_log_pile, (172, 112, 52), True, "Felled coconut logs stacked and chocked for fortification work"),
    "aa_gun_25mm_twin": (build_aa_gun_25mm, (116, 68, 104), True, "Twin 25 mm naval anti-aircraft mount on a conical pedestal with layers' seats and box magazines"),
    "truck_wreck_burnt": (build_truck_wreck, (236, 86, 91), True, "Burnt-out six-wheel navy cargo truck: buckled bumper, torn cab roof, scorched bed and bent tilt hoops"),
    "sentry_box": (build_sentry_box, (66, 64, 118), True, "Timber sentry box with pyramid roof, open to +X"),
    "checkpoint_barrier": (build_checkpoint_barrier, (28, 100, 240), True, "Counterweighted red-and-white road barrier pole, raised"),
    "fuel_drum_cluster": (build_drum_cluster, (116, 60, 44), True, "Five fuel drums on dunnage with one tipped over"),
    "torpedo_trolley": (build_torpedo_trolley, (212, 42, 42), True, "Aerial torpedo with wooden box-tail fins on a four-wheel handling trolley"),
    "seaplane_float_dolly": (build_float_dolly, (236, 50, 62), True, "Spare seaplane main float on a timber beaching dolly"),
    "searchlight_150cm": (build_searchlight, (92, 92, 122), True, "150 cm searchlight drum on a yoke and turntable over a concrete pad"),
    "octagonal_water_tank": (build_water_tank, (180, 204, 99), True, "Octagonal reinforced-concrete hillside water tank with hatch, rungs and outlet valve"),
    "fuel_pipeline_run": (build_fuel_pipeline, (256, 40, 27), True, "Twin fuel lines on concrete saddles with flanged joints (256 u run)"),
    "barge_wreck_daihatsu": (build_barge_wreck, (486, 115, 102), True, "Beached Daihatsu with flared plates, rope-slung fenders, open timber well, ribbed ramp and vented aft engine trunk"),
    "outrigger_canoe": (build_outrigger_canoe, (280, 100, 48), True, "Chuukese outrigger paddling canoe on log rollers"),
    "chuuk_thatch_hut": (build_thatch_hut, (220, 196, 206), True, "Chuukese family house on a coral-stone platform: plaited walls, door on -Y, steep pandanus thatch"),
    "chuuk_meeting_house": (build_meeting_house, (440, 280, 224), True, "Open-sided village meeting house: stone platform, palm posts, low plaited screens, great thatch roof"),
    "burned_shop_ruin": (build_burned_house, (320, 256, 166), True, "Bombed-out shop house: scorched slab, charred wall stubs and posts, standing stove chimney, fallen roofing"),
    "tatami_room_set": (build_tatami_set, (148, 100, 31), True, "Raised three-mat tatami floor with low table, cushions, tea things and hibachi"),
    "futon_tansu": (build_futon_tansu, (125, 37, 64), True, "Stacked tansu clothes chest with folded bedding"),
    "wall_map_board": (build_wall_map_board, (112, 30, 98), True, "Lagoon operations chart on a timber easel"),
    "rifle_rack": (build_rifle_rack, (98, 18, 46), True, "Barracks arms rack with six service rifles and a cartridge box"),
    "hinomaru_wall_flag": (build_hinomaru, (3, 68, 112), False, "National flag hung flat on a wall from a rod (no collision)"),
    "mess_table_set": (build_mess_table, (128, 80, 41), True, "Trestle mess table and benches laid with bowls, rice tub and kettle"),
    "cookhouse_kamado": (build_kamado, (118, 54, 68), True, "Plastered twin-pot cooking range with iron rice cauldrons, flue and firewood"),
    "operating_table": (build_operating_table, (96, 86, 92), True, "Field operating table with overhead lamp and instrument trolley"),
    "stretcher_trestle": (build_stretcher, (92, 26, 26), True, "Canvas stretcher on trestles with a folded blanket"),
    "radio_set_table": (build_radio_table, (64, 50, 78), True, "Field wireless station with transceiver, power unit, key, headphones and stool"),
}
for _i, _n in enumerate(BOARD_NAMES):
    PROPS[f"sign_board_{_n}"] = (sign_board(_i), (6, 104, 82), True, f"Whitewashed two-post direction board ({_n.replace('_', ' ')}), lettered right to left")
for _i, _n in enumerate(KANBAN_NAMES):
    PROPS[f"shop_kanban_{_n}"] = (kanban(_i), (18, 25, 83), True, f"Standing shop sign board ({_n.replace('_', ' ')}), lettered on both faces")


def write_toml(name, dims, solid, desc, mats):
    lines = ["# Dublon Island set-dressing prop. Built by ../build_dressing.py.", "", "[prop]",
             'map = "dublonisland"', f'name = "{name}"', 'category = "prop"', f"solid = {'true' if solid else 'false'}",
             "has_lod1 = true", "wind_sway = false",
             f"dimensions_et = [{dims[0]:.1f}, {dims[1]:.1f}, {dims[2]:.1f}]", 'forward_axis = "+X"',
             f'description = "{desc}"', ""]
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
        fn, dims, solid, desc = PROPS[name]
        (HERE / name).mkdir(parents=True, exist_ok=True)
        mats = {}
        for lod1 in (False, True):
            prop_lib.reset_scene()
            b = DB(lod1)
            fn(b)
            b.finish(collide=solid and not lod1)
            for o in bpy.context.scene.objects:
                if o.type == "MESH" and not prop_lib.is_collision_obj(o):
                    for ms in o.data.materials:
                        if ms is not None:
                            mats[ms.name] = ms.get("etgold_material_source", "")
            lo, hi = prop_lib.scene_render_bounds()
            print(f"[{name}] {'LOD1' if lod1 else 'LOD0'} triangles: {K.tri_count()} col: {b.ncol} "
                  f"bounds: {[round(v) for v in lo]} .. {[round(v) for v in hi]}")
            if "--no-preview" not in flags and (not lod1 or name in ("ceramic_jar_cluster", "truck_wreck_burnt", "barge_wreck_daihatsu")):
                sheet = "preview_lod1.png" if lod1 else "preview.png"
                K.render_preview(HERE / name / sheet, samples=8, collision_panel=solid and not lod1)
            K.export_prop_glb(OUT_DIR / (f"{name}_lod1.glb" if lod1 else f"{name}.glb"), include_collision=not lod1)
        write_toml(name, dims, solid, desc, mats)


if __name__ == "__main__":
    main()
