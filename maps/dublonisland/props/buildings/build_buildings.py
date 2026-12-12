#!/usr/bin/env python3
"""Dublon Island enterable P1 signature historical buildings (LOD0 + LOD1 `.glb`).

Builds into src/models/dublonisland/buildings/<name>.glb (+ _lod1.glb) and writes
props/buildings/<name>/prop.toml (+ preview.png). Uses bkit.BB: every wall / slab / stair /
roof piece is emitted as a visual box or hull AND an identical convex `col_*` piece.

Conventions: id Tech 3 Z-up, 32 u = 1 m, origin = ground at the footprint centre, front
(main entrance) faces -Y unless noted, doorways >= 80 x 112 u, stair risers <= 15.5 u,
window openings are open (sills shootable / vaultable), balustrades are movement-only clip.

Usage:
  blender -b --python maps/dublonisland/props/buildings/build_buildings.py -- [names...] [--no-preview]
"""

from __future__ import annotations

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import bkit as B  # noqa: E402
import dublon_kit as K  # noqa: E402
from bkit import (BB, SKIRT_Z, T_BOARD, T_CONC, T_CORRUGATED, T_DARK, T_FLOOR, T_LOUVER, T_RUST,  # noqa: E402
                  T_SHINGLE, T_SIDING, T_STEEL, T_STEEL_DOOR, T_STONE, T_STUCCO, T_STUCCO_CREAM,
                  T_TILE, T_TIMBER, T_WOOD_DOOR)
from dublon_kit import Vector, prop_lib  # noqa: E402
from mathutils import Matrix  # noqa: E402

HERE = Path(__file__).resolve().parent
OUT_DIR = K.MAP_DIR / "src" / "models" / "dublonisland" / "buildings"


def windows_along(a0, a1, z0, z1, width, spacing, doors=(), margin=24.0):
    """Evenly spaced window openings between a0..a1 avoiding door intervals."""
    out = []
    n = int((a1 - a0 - 2 * margin) // spacing) + 1
    start = (a0 + a1) / 2 - (n - 1) * spacing / 2
    for k in range(n):
        c = start + k * spacing
        b0, b1 = c - width / 2, c + width / 2
        if b0 < a0 + margin or b1 > a1 - margin:
            continue
        if any(not (b1 < d0 - 12 or b0 > d1 + 12) for (d0, d1, *_r) in doors):
            continue
        out.append((b0, b1, z0, z1))
    return out


def door(c, w, z0, h):
    return (c - w / 2, c + w / 2, z0, z0 + h)


def cot(b, x, y, z, along="y"):
    """Iron hospital cot: frame + mattress (solid collision on the frame/mattress only)."""
    lx, ly = (32, 76) if along == "y" else (76, 32)
    b.box(T_STUCCO, (x - lx / 2 + 2, y - ly / 2 + 2, z + 14), (x + lx / 2 - 2, y + ly / 2 - 2, z + 19), col=None, lod="lod0")
    b.box(T_DARK, (x - lx / 2, y - ly / 2, z + 10), (x + lx / 2, y + ly / 2, z + 14), col="metal", lod="lod0")
    for sx in (-1, 1):
        for sy in (-1, 1):
            b.box(T_DARK, (x + sx * (lx / 2 - 2) - 1, y + sy * (ly / 2 - 2) - 1, z), (x + sx * (lx / 2 - 2) + 1, y + sy * (ly / 2 - 2) + 1, z + 10),
                  col=None, lod="lod0")
    hy = y - ly / 2 if along == "y" else y
    hx = x if along == "y" else x - lx / 2
    if along == "y":
        b.box(T_DARK, (x - lx / 2, hy - 1, z + 10), (x + lx / 2, hy + 1, z + 30), col=None, lod="lod0")
    else:
        b.box(T_DARK, (hx - 1, y - ly / 2, z + 10), (hx + 1, y + ly / 2, z + 30), col=None, lod="lod0")


# =============================================================================================
# 1. Naval hospital ward pavilion (NIDS blueprint, 32.4 x 12.6 m)
# =============================================================================================
def build_hospital_ward(b: BB):
    FL, CE = 24.0, 149.0
    OX, OY = 518.5, 201.5          # outer footprint (veranda edge)
    BX, BY = 460.5, 143.5          # enclosed block (58 u veranda all round)
    t = 6.0
    # raised floor on concrete piers behind a timber skirt, on a solid concrete foundation
    FB = FL - 8.0  # floor slab underside
    b.foundation(T_CONC, -OX, OX, -OY, OY, 0.0)
    b.box(T_FLOOR, (-OX, -OY, FB), (OX, OY, FL), col="wood")
    for (lo, hi) in (((-OX, -OY, 0), (OX, -OY + 4, FB)), ((-OX, OY - 4, 0), (OX, OY, FB)),
                     ((-OX, -OY, 0), (-OX + 4, OY, FB)), ((OX - 4, -OY, 0), (OX, OY, FB))):
        b.box(T_SIDING, lo, hi, col="wood")
    for x in range(-480, 481, 96):
        for y in (-OY + 12, OY - 12):
            b.box(T_CONC, (x - 8, y - 8, 0), (x + 8, y + 8, FB), col=None, lod="lod0")
    # exterior walls: wainscot + continuous window strip + transom band
    WZ0, WZ1 = 56.0, 112.0
    d_s = door(100, 96, FL, 116)   # -Y wall into the sick bay
    d_n = door(200, 96, FL, 116)   # +Y wall into the sick bay
    d_w = door(0, 96, FL, 116)     # west end into the corridor
    for yc, d in ((-BY, d_s), (BY, d_n)):
        wins = windows_along(-BX, BX, WZ0, WZ1, 56, 64, doors=[d])
        b.wall(T_STUCCO_CREAM, "x", -BX, BX, yc, t, FL, CE, [d] + wins, frame=T_TIMBER)
        for (w0, w1, z0, _z1) in wins:  # top-hung louvered awnings propped open
            s = -1 if yc < 0 else 1
            m = Matrix.Translation(((w0 + w1) / 2, yc + s * 4, WZ1 + 4)) @ Matrix.Rotation(math.radians(-s * 55), 4, "X")
            b.mbox(T_LOUVER, (-26, -1, -26), (26, 1, 0), m, col=None, lod="lod0")  # inset 2 u from the jambs
    b.wall(T_STUCCO_CREAM, "y", -BY, BY, -BX, t, FL, CE, [d_w] + windows_along(-BY, BY, WZ0, WZ1, 56, 96, doors=[d_w]),
           frame=T_TIMBER)
    b.wall(T_STUCCO_CREAM, "y", -BY, BY, BX, t, FL, CE, windows_along(-BY, BY, WZ0, WZ1, 56, 72), frame=T_TIMBER)
    for yc in (-BY, BY):  # timber wainscot boarding
        s = -1 if yc < 0 else 1
        b.box(T_SIDING, (-BX, yc + s * (t / 2), FL), (BX, yc + s * (t / 2 + 1), WZ0 - 4), col=None, lod="lod0")
    # interior: sick bay (east) + 6 rooms off a 64 u corridor (west)
    XP = -57.5
    b.wall(T_STUCCO, "y", -BY, BY, XP, t, FL, CE, [door(0, 80, FL, 116)], lod="lod0", frame=T_TIMBER)
    rooms = [-BX, -326.0, -191.5, XP]
    for yc in (-32.0, 32.0):
        ops = [door((r0 + r1) / 2, 80, FL, 116) for r0, r1 in zip(rooms[:-1], rooms[1:])]
        b.wall(T_STUCCO, "x", -BX, XP, yc, t, FL, CE, ops, lod="lod0", frame=T_TIMBER)
    for xr in rooms[1:-1]:
        b.wall(T_STUCCO, "y", 32, BY, xr, t, FL, CE, lod="lod0")
        b.wall(T_STUCCO, "y", -BY, -32, xr, t, FL, CE, lod="lod0")
    for k in range(7):  # sick-bay cots + privacy screens
        x = -10 + 70 * k
        for y in (BY - 46, -BY + 46):
            cot(b, x, y, FL)
        if k % 2 == 0:
            b.box(T_STUCCO, (x + 30, BY - 90, FL + 4), (x + 32, BY - 8, FL + 64), col="", lod="lod0")
    for x in (-400, -260, -120):  # desks in the west rooms
        b.box(T_TIMBER, (x - 24, 60, FL), (x + 24, 84, FL + 26), col="wood", lod="lod0")
    # veranda posts and ceiling
    for x in [-OX + 6 + k * (2 * OX - 12) / 10 for k in range(11)]:
        for y in (-OY + 6, OY - 6):
            b.post(T_TIMBER, x, y, FL, CE)
    for y in [-OY + 6 + k * (2 * OY - 12) / 4 for k in range(1, 4)]:
        for x in (-OX + 6, OX - 6):
            b.post(T_TIMBER, x, y, FL, CE)
    b.box(T_SIDING, (-OX, -OY, CE - 2), (OX, OY, CE - 1), col=None, lod="lod0")
    # three entrance stairs (west end, north side, south side)
    b.entry_steps(T_CONC, -OX, 0, FL, "-x", 96)
    b.entry_steps(T_CONC, -300, OY, FL, "+y", 96)
    b.entry_steps(T_CONC, 250, -OY, FL, "-y", 96)
    b.hip_roof(T_TILE, -OX - 16, OX + 16, -OY - 16, OY + 16, CE, 208.0)


# =============================================================================================
# 2. Seaplane base HQ (blast-resistant concrete)
# =============================================================================================
def build_seaplane_hq(b: BB):
    FL, WT = 24.0, 152.0
    b.foundation(T_CONC, -288, 288, -192, 192, FL)  # raised plinth incl. verandas, skirt to -32
    x0, x1, y0, y1, t = -288.0, 192.0, -96.0, 192.0, 16.0
    dfront = door(-40, 88, FL, 112)
    drear = door(-40, 88, FL, 112)
    win = lambda cs: [(c - 32, c + 32, 72, 120) for c in cs]  # noqa: E731
    b.wall(T_BOARD, "x", x0, x1, y0 + t / 2, t, FL, WT, [dfront] + win((-220, -140, 60, 140)), frame=T_DARK)
    b.wall(T_BOARD, "x", x0, x1, y1 - t / 2, t, FL, WT, [drear] + win((-200, 80)), frame=T_DARK)
    b.wall(T_BOARD, "y", y0 + t, y1 - t, x0 + t / 2, t, FL, WT, win((0, 110)), frame=T_DARK)
    b.wall(T_BOARD, "y", y0 + t, y1 - t, x1 - t / 2, t, FL, WT, [door(48, 88, FL, 112)] + win((140,)), frame=T_DARK)
    # interior partition (radio room / office)
    b.wall(T_BOARD, "y", y0 + t, y1 - t, 40, 12, FL, WT, [door(40, 88, FL, 112)], lod="lod0")
    # recessed blast doors swung open against the inner wall faces
    for (yc, s) in ((y0 + t, 1), (y1 - t, -1)):
        for side in (-1, 1):
            xh = -40 + side * 44
            b.box(T_STEEL_DOOR, (xh - 3 if side > 0 else xh - 3, yc + s * 1, FL), (xh + 3, yc + s * 46, FL + 112), col="metal", lod="lod0")
    for (cx, yc) in ((-220, y0), (-140, y0), (60, y0), (140, y0)):  # storm shutters folded back
        for side in (-1, 1):
            b.box(T_RUST, (cx + side * 32 + side * 0.5, yc - 3, 72), (cx + side * 32 + side * 30, yc - 1, 120), col=None, lod="lod0")
    # cantilevered colonnade veranda roof on square piers (front -Y and +X faces)
    b.box(T_BOARD, (-288, -192, 140), (288, y0, WT), col="")
    b.box(T_BOARD, (x1, y0, 140), (288, 192, WT), col="")
    for x in (-276, -140, 0, 140, 276):
        b.box(T_BOARD, (x - 12, -192, FL), (x + 12, -168, 140), col="")
    for y in (-20, 80, 180):
        b.box(T_BOARD, (264, y - 12, FL), (288, y + 12, 140), col="")
    b.entry_steps(T_CONC, -40, -192, FL, "-y", 128)
    b.entry_steps(T_CONC, -40, 192, FL, "+y", 128)
    b.entry_steps(T_CONC, 288, 48, FL, "+x", 96)
    b.gable_roof(T_BOARD, x0 - 8, x1 + 8, y0 - 8, y1 + 8, WT, 176.0, axis="x", end_mat=T_BOARD)
    # radio consoles, map table, filing cabinets
    for x in (60, 100, 140):
        b.box(T_DARK, (x - 18, 150, FL), (x + 18, 176, FL + 56), col="metal", lod="lod0")
        b.box(T_STEEL, (x - 16, 148, FL + 30), (x + 16, 150, FL + 52), col=None, lod="lod0")
    b.box(T_TIMBER, (-150, 30, FL), (-70, 80, FL + 30), col="wood", lod="lod0")
    b.box(T_STEEL, (-270, 150, FL), (-246, 176, FL + 60), col="metal", lod="lod0")


# =============================================================================================
# 3. 4th Fleet Naval HQ (2 stories, wrap-around balcony at z = 144)
# =============================================================================================
def build_4th_fleet_hq(b: BB):
    # G0 = raised ground-floor slab; F2 = 144 operations floor / balcony and the chart table
    # top at F2 + 30 = 174 are fixed (map places the balcony MG42s at z + 144, cipher books
    # at z + 176).
    G0, F2, CE2 = 16.0, 144.0, 264.0
    OX, OY, BX, BY = 416.0, 224.0, 352.0, 128.0
    b.foundation(T_CONC, -OX, OX, -OY, OY, G0)
    t1, t2 = 16.0, 8.0
    # ground floor (board-formed concrete)
    win1 = lambda cs: [(c - 32, c + 32, 48, 112) for c in cs]  # noqa: E731
    d1f, d1r = door(0, 112, G0, 112), door(0, 96, G0, 112)
    b.wall(T_BOARD, "x", -BX, BX, -BY + t1 / 2, t1, G0, F2 - 8, [d1f] + win1((-296, -200, -104, 104, 200, 296)), frame=T_DARK)
    b.wall(T_BOARD, "x", -BX, BX, BY - t1 / 2, t1, G0, F2 - 8, [d1r] + win1((-296, -200, 200, 296)), frame=T_DARK)
    for xc in (-BX + t1 / 2, BX - t1 / 2):
        b.wall(T_BOARD, "y", -BY + t1, BY - t1, xc, t1, G0, F2 - 8, [door(0, 96, G0, 116)] + win1((-72, 72)), frame=T_DARK)
    for xc in (-150.0, 150.0):  # hall partitions
        b.wall(T_STUCCO_CREAM, "y", -BY + t1, BY - t1, xc, 10, G0, F2 - 8, [door(-40, 80, G0, 116)], lod="lod0", frame=T_TIMBER)
    # central staircase (9 x 15.1 u risers) along the rear wall, up to the 2nd floor
    sx0, sy = -90.0, 88.0
    b.stairs(T_FLOOR, sx0, sy, G0, F2, "+x", 64, tread=20.0)
    hole = (sx0 - 2, sx0 + 8 * 20, sy - 32, sy + 32)
    b.slab(T_FLOOR, -OX, OX, -OY, OY, F2 - 8, F2, holes=[hole])
    b.rail(T_TIMBER, (hole[0], hole[2]), (hole[1], hole[2]), F2, 34, post_every=32)
    b.rail(T_TIMBER, (hole[0], hole[2]), (hole[0], hole[3]), F2, 34, post_every=32)
    # colonnade piers carrying the balcony slab
    for x in [-OX + 12 + k * (2 * OX - 24) / 6 for k in range(7)]:
        for y in (-OY + 12, OY - 12):
            b.box(T_BOARD, (x - 12, y - 12, G0), (x + 12, y + 12, F2 - 8), col="")
    for y in (-96.0, 0.0, 96.0):
        for x in (-OX + 12, OX - 12):
            b.box(T_BOARD, (x - 12, y - 12, G0), (x + 12, y + 12, F2 - 8), col="")
    # upper floor: timber frame + stucco operations floor
    win2 = lambda cs: [(c - 48, c + 48, 176, 240) for c in cs]  # noqa: E731
    d2f, d2r = door(0, 96, F2, 112), door(-96, 96, F2, 112)
    b.wall(T_STUCCO, "x", -BX, BX, -BY + t2 / 2, t2, F2, CE2, [d2f] + win2((-288, -168, 168, 288)), frame=T_TIMBER)
    b.wall(T_STUCCO, "x", -BX, BX, BY - t2 / 2, t2, F2, CE2, [d2r, door(160, 96, F2, 112)] + win2((-288, 288, 40)), frame=T_TIMBER)
    for xc in (-BX + t2 / 2, BX - t2 / 2):
        b.wall(T_STUCCO, "y", -BY + t2, BY - t2, xc, t2, F2, CE2, [door(0, 96, F2, 112)], frame=T_TIMBER)
    b.wall(T_STUCCO, "y", -BY + t2, BY - t2, -200, 8, F2, CE2, [door(-40, 80, F2, 112)], lod="lod0", frame=T_TIMBER)
    # wrap-around balcony balustrade (gaps nowhere; doors open onto it)
    for (p0, p1) in (((-OX + 4, -OY + 4), (OX - 4, -OY + 4)), ((-OX + 4, OY - 4), (OX - 4, OY - 4)),
                     ((-OX + 4, -OY + 4), (-OX + 4, OY - 4)), ((OX - 4, -OY + 4), (OX - 4, OY - 4))):
        b.rail(T_TIMBER, p0, p1, F2, 34, post_every=40)
    for x in [-OX + 8 + k * (2 * OX - 16) / 8 for k in range(9)]:
        for y in (-OY + 8, OY - 8):
            b.post(T_TIMBER, x, y, F2, CE2)
    # operations room: chart table where the cipher books sit (z = 144), safe, desks
    b.box(T_TIMBER, (-40, -60, F2), (40, -20, F2 + 30), col="wood", lod="lod0")
    b.box(T_DARK, (300, 80, F2), (336, 112, F2 + 56), col="metal", lod="lod0")
    for x in (-300, -260):
        b.box(T_TIMBER, (x - 20, -100, F2), (x + 20, -76, F2 + 28), col="wood", lod="lod0")
    b.box(T_FLOOR, (-OX, -OY, CE2 - 2), (OX, OY, CE2 - 1), col=None, lod="lod0")
    for x in (-60.0, 60.0):  # front entrance steps
        pass
    b.entry_steps(T_CONC, 0, -OY, G0, "-y", 160)
    b.hip_roof(T_TILE, -OX - 8, OX + 8, -OY - 8, OY + 8, CE2, 288.0)


# =============================================================================================
# 4. 1928 Chuuk Civil Hospital
# =============================================================================================
def build_civil_hospital(b: BB):
    FL, WT = 16.0, 144.0
    X0, X1, Y0, Y1, t = -368.0, 368.0, -40.0, 160.0, 8.0
    b.foundation(T_CONC, X0 - 8, X1 + 8, Y0 - 8, Y1 + 8, FL)
    b.foundation(T_CONC, -96, 96, -176, Y0 - 8, FL)  # portico platform
    win = lambda cs: [(c - 24, c + 24, 40, 120) for c in cs]  # noqa: E731
    dmain = door(0, 96, FL, 120)
    b.wall(T_STUCCO, "x", X0, X1, Y0 + t / 2, t, FL, WT, [dmain] + win((-320, -256, -192, 192, 256, 320)), frame=T_TIMBER)
    b.wall(T_STUCCO, "x", X0, X1, Y1 - t / 2, t, FL, WT, [door(0, 96, FL, 116)] + win((-300, -220, -140, 140, 220, 300)), frame=T_TIMBER)
    for xc in (X0 + t / 2, X1 - t / 2):
        b.wall(T_STUCCO, "y", Y0 + t, Y1 - t, xc, t, FL, WT, win((10, 100)), frame=T_TIMBER)
    for xc in (-112.0, 112.0):  # reception hall | ward wings
        b.wall(T_STUCCO, "y", Y0 + t, Y1 - t, xc, 8, FL, WT, [door(40, 80, FL, 116)], lod="lod0", frame=T_TIMBER)
    for (cs, yc) in (((-320, -256, -192, 192, 256, 320), Y0), ((-300, -220, -140, 140, 220, 300), Y1)):
        s = -1 if yc == Y0 else 1
        for c in cs:  # concrete rain hoods
            b.box(T_CONC, (c - 30, yc + s * 2, 124), (c + 30, yc + s * 16, 128), col=None, lod="lod0")
    # projecting gabled portico on twin tapered columns with an arched front
    for x in (-64.0, 64.0):
        b.cyl(T_STUCCO, (x, -160, FL), (x, -160, 132), 14, 10, seg=16, col="")
        b.box(T_STUCCO, (x - 16, -176, 132), (x + 16, -144, 140), col=None, lod="lod0")
    b.box(T_STUCCO, (-96, -176, 132), (96, -160, 144), col="")  # front beam
    b.box(T_STUCCO, (-96, -176, 132), (-80, Y0, 144), col="")  # side beams
    b.box(T_STUCCO, (80, -176, 132), (96, Y0, 144), col="")
    for k in range(12):  # semicircular arch soffit over the entry (visual)
        a0, a1 = math.pi * k / 12, math.pi * (k + 1) / 12
        p = [(math.cos(a) * r, -168 + dy, 96 + math.sin(a) * r * 0.55) for a in (a0, a1) for r in (50.0, 56.0) for dy in (-6, 6)]
        b.hull(T_STUCCO, p, col=None, lod="lod0")
    b.entry_steps(T_CONC, 0, -176, FL, "-y", 128)
    b.entry_steps(T_CONC, 0, Y1 + 8, FL, "+y", 96)
    # ward beds
    for k in range(4):
        for xs in (-1, 1):
            cot(b, xs * (150 + 52 * k), 120, FL)
    b.box(T_TIMBER, (-60, 80, FL), (60, 104, FL + 30), col="wood", lod="lod0")  # reception counter
    b.box(T_STUCCO, (X0, Y0, WT - 2), (X1, Y1, WT - 1), col=None, lod="lod0")
    b.hip_roof(T_CORRUGATED, X0 - 16, X1 + 16, Y0 - 16, Y1 + 16, WT, 192.0)
    # portico gable eave 3 u below the hip roof eave (no shared underside plane; clears the
    # 142..143 ceiling too)
    b.gable_roof(T_CORRUGATED, -104, 104, -184, Y0 + 40, WT - 3, 184.0, axis="y", end_mat=T_STUCCO)
    m = Matrix.Translation((0, -186, 164))  # attic louver vent in the portico gable
    b.mbox(T_LOUVER, (-16, -1, -12), (16, 1, 12), m, col=None, lod="lod0")


# =============================================================================================
# 5. Navy warehouse / seaplane assembly hangar
# =============================================================================================
def build_warehouse(b: BB):
    X, Y, WT, t = 384.0, 160.0, 144.0, 6.0
    FL = 16.0  # raised concrete floor slab on a solid foundation (skirt to -32)
    b.foundation(T_CONC, -X, X, -Y, Y, FL)
    hi_win = lambda: windows_along(-X + 40, X - 40, 100, 128, 64, 128)  # noqa: E731
    pdoor = door(-200, 88, FL, 112)
    b.wall(T_CORRUGATED, "x", -X, X, -Y + t / 2, t, FL, WT, hi_win(), frame=T_TIMBER)
    b.wall(T_CORRUGATED, "x", -X, X, Y - t / 2, t, FL, WT, [pdoor] + [w for w in hi_win() if not (w[1] > -260 and w[0] < -140)],
           frame=T_TIMBER)
    for xc in (-X + t / 2, X - t / 2):  # drive-through 160 x 128 openings on both ends
        b.wall(T_CORRUGATED, "y", -Y + t, Y - t, xc, t, FL, WT, [(-80, 80, FL, WT)])
        s = 1 if xc > 0 else -1
        for side in (-1, 1):  # sliding doors parked open beside the openings
            b.box(T_SIDING, (xc + s * 4 - 2, side * 84, FL), (xc + s * 4 + 2, side * 156, 140), col="wood")
        b.box(T_DARK, (xc + s * 4 - 2, -156, 140), (xc + s * 4 + 2, 156, 146), col=None, lod="lod0")  # door rail
        # solid concrete vehicle ramp (1:4) from the slab edge down to grade, skirted to -32
        xe, xr = s * X, s * (X + 64)
        b.hull(T_CONC, [(xx, yy, zz) for yy in (-88, 88) for (xx, zz) in
                        ((xe, FL), (xe, SKIRT_Z), (xr, 0.0), (xr, SKIRT_Z))], col="")
    b.entry_steps(T_CONC, -200, Y, FL, "+y", 96)  # rear personnel door
    for x in (-192.0, 0.0, 192.0):  # timber posts clear of the centre drive lane
        for y in (-100.0, 100.0):
            b.post(T_TIMBER, x, y, FL, WT, w=12)
        b.box(T_TIMBER, (x - 6, -Y, WT - 12), (x + 6, Y, WT - 2), col=None, lod="lod0")  # tie beams
    b.gable_roof(T_CORRUGATED, -X - 8, X + 8, -Y - 8, Y + 8, WT, 184.0, axis="x", end_mat=T_SIDING)
    # clerestory ridge monitor with louvers
    b.box(T_SIDING, (-300, -28, 172), (300, 28, 200), col="")
    for x in range(-280, 281, 40):
        for s in (-1, 1):
            b.box(T_LOUVER, (x - 16, s * 28 - 1, 178), (x + 16, s * 28 + 1, 196), col=None, lod="lod0")
    b.gable_roof(T_CORRUGATED, -308, 308, -36, 36, 200, 208.0, axis="x")
    for (x, y, n) in ((-300, -110, 3), (-260, -120, 2), (280, 110, 3), (240, 120, 2), (100, -120, 2)):  # crates
        for k in range(n):
            b.box(T_TIMBER, (x - 20, y - 20, FL + k * 40), (x + 20, y + 20, FL + k * 40 + 40), col="wood", lod="lod0")


# =============================================================================================
# 6. Dublon Town shop house (machiya)
# =============================================================================================
def build_shop_house(b: BB):
    X, Y0, Y1, t = 160.0, -80.0, 128.0, 8.0
    G = 16.0                         # raised ground-floor slab (walking surface)
    F2, CE2 = G + 116.0, G + 228.0   # 2nd-floor walking surface z 132, ceiling 244
    b.foundation(T_CONC, -X, X, Y0, Y1, G)
    b.box(T_CONC, (-X, -128, SKIRT_Z), (X, Y0, 6.0), col="")  # raised +6u street-side pavement (zero terrain Z-fight!)
    b.box(T_CONC, (-112, Y0 - 16.0, 6.0), (80, Y0, 11.0), col="")  # crisp storefront entry step from +6u pavement to +16u floor
    b.entry_steps(T_CONC, -80, Y1, G, "+y", 80)               # rear door step
    # ground floor: open storefront + rear door
    b.wall(T_SIDING, "x", -X, X, Y0 + t / 2, t, G, G + 112, [(-112, 80, G, G + 112)], frame=T_TIMBER)
    b.wall(T_SIDING, "x", -X, X, Y1 - t / 2, t, G, G + 112, [door(-80, 80, G, 112), (40, 96, G + 48, G + 92)], frame=T_TIMBER)
    for xc in (-X + t / 2, X - t / 2):
        b.wall(T_SIDING, "y", Y0 + t, Y1 - t, xc, t, G, G + 112, [(0, 56, G + 48, G + 92)] if xc < 0 else [], frame=T_TIMBER)
    for k in range(3):  # sliding lattice shop doors parked to the side
        b.box(T_TIMBER, (84 + k * 2, Y0 - 6 - k * 3, G), (156, Y0 - 4 - k * 3, G + 108), col=None, lod="lod0")
    # stair to the 2nd floor along the +X wall
    sx = 128.0
    # Seven treads and a final rise onto the actual slab. Leave 48 u to
    # approach the first riser and 46 u for the turn at the top.
    _, y_end = b.stairs(T_FLOOR, sx, -24, G, F2 - (F2 - G) / 8, "+y", 48, tread=14)
    hole = (104, 152, -24, y_end)
    b.slab(T_FLOOR, -X, X, Y0, Y1, F2 - 4, F2, holes=[hole])
    b.rail(T_TIMBER, (hole[0], hole[2]), (hole[0], hole[3]), F2, 34, post_every=32)
    b.rail(T_TIMBER, (hole[0], hole[2]), (hole[1], hole[2]), F2, 34, post_every=32)
    # 2nd floor: plaster walls, balcony door, windows
    b.wall(T_STUCCO_CREAM, "x", -X, X, Y0 + t / 2, t, F2, CE2,
           [door(-8, 96, F2, 112), (-136, -64, F2 + 24, F2 + 80), (64, 136, F2 + 24, F2 + 80)], frame=T_TIMBER)
    b.wall(T_STUCCO_CREAM, "x", -X, X, Y1 - t / 2, t, F2, CE2, [(-60, 20, F2 + 24, F2 + 80)], frame=T_TIMBER)
    for xc in (-X + t / 2, X - t / 2):
        b.wall(T_STUCCO_CREAM, "y", Y0 + t, Y1 - t, xc, t, F2, CE2, [(-20, 60, F2 + 24, F2 + 80)], frame=T_TIMBER)
    # balcony over the street (doubles as the shop awning) on corner posts
    b.box(T_FLOOR, (-X, -128, F2 - 8), (X, Y0, F2), col="wood")
    for x in (-X + 6, X - 6):
        b.post(T_TIMBER, x, -122, 6.0, F2 - 8, w=10)
    b.rail(T_TIMBER, (-X + 4, -124), (X - 4, -124), F2, 34, post_every=24)
    b.rail(T_TIMBER, (-X + 4, -124), (-X + 4, Y0), F2, 34, post_every=24)
    b.rail(T_TIMBER, (X - 4, -124), (X - 4, Y0), F2, 34, post_every=24)
    b.box(T_CORRUGATED, (-X - 4, -132, F2 - 20), (X + 4, -126, F2 - 4), col=None, lod="lod0")  # awning fascia
    # Keep the counter and shelving under map-authored goods in both LODs.
    b.box(T_TIMBER, (-130, 10, G), (40, 34, G + 36), col="wood")
    # The rear door spans -120..-40. Keep the full opening and a turning bay
    # behind the counter. Open shelves only fill the pier before the rear window.
    for x in (-28, 26):
        b.box(T_TIMBER, (x, 100, G), (x + 4, 118, G + 84), col="wood")
    for h in (6, 30, 54, 81):
        b.box(T_SIDING, (-24, 100, G + h), (26, 118, G + h + 3), col="wood")
    for x in (-118, -65, -12, 28):
        b.box(T_SIDING, (x, 8, G + 3), (x + 4, 10, G + 33), col=None, lod="lod0")
    # Weatherboard fascia and exposed joists below the street balcony.
    for x in range(-140, 141, 40):
        b.box(T_TIMBER, (x - 3, -125, 116), (x + 3, -80, 124), col=None, lod="lod0")
    for x in range(-144, 145, 48):
        b.box(T_TIMBER, (x - 3, -108, 236), (x + 3, -80, 244), col=None, lod="lod0")
    b.box(T_FLOOR, (-X, Y0, CE2 - 2), (X, Y1, CE2 - 1), col=None, lod="lod0")
    b.gable_roof(T_CORRUGATED, -X - 8, X + 8, -136, Y1 + 8, CE2, CE2 + 20.0, axis="x", end_mat=T_STUCCO_CREAM)


# =============================================================================================
# 7. Natsushima school / municipal office
# =============================================================================================
def build_school(b: BB):
    FL, WT = 24.0, 152.0
    X, Y0, Y1, t = 304.0, -80.0, 128.0, 8.0
    b.foundation(T_CONC, -X, X, -144, Y1, FL)
    doors = [door(c, 80, FL, 116) for c in (-200, 0, 200)]
    fw = [(c - 48, c + 48, 64, 128) for c in (-264, -100, 100, 264)]
    b.wall(T_SIDING, "x", -X, X, Y0 + t / 2, t, FL, WT, doors + fw, frame=T_TIMBER)
    b.wall(T_SIDING, "x", -X, X, Y1 - t / 2, t, FL, WT, [(c - 48, c + 48, 56, 128) for c in (-240, -120, 0, 120, 240)], frame=T_TIMBER)
    b.wall(T_SIDING, "y", Y0 + t, Y1 - t, -X + t / 2, t, FL, WT, [door(24, 80, FL, 116)], frame=T_TIMBER)
    b.wall(T_SIDING, "y", Y0 + t, Y1 - t, X - t / 2, t, FL, WT, [(0, 64, 64, 128)], frame=T_TIMBER)
    for xc in (-100.0, 100.0):
        b.wall(T_STUCCO_CREAM, "y", Y0 + t, Y1 - t, xc, 8, FL, WT, [door(80, 80, FL, 116)], lod="lod0", frame=T_TIMBER)
    for x in [-X + 8 + k * (2 * X - 16) / 6 for k in range(7)]:  # veranda posts
        b.post(T_TIMBER, x, -138, FL, WT)
    for cx in (-200, 0, 200):  # desks in rows
        for r in range(3):
            for c in (-1, 1):
                x, y = cx + c * 36, -20 + r * 44
                b.box(T_TIMBER, (x - 16, y - 10, FL), (x + 16, y + 10, FL + 24), col="wood", lod="lod0")
    b.box(T_DARK, (-80, 118, 60), (80, 120, 110), col=None, lod="lod0")  # blackboard
    b.box(T_STUCCO_CREAM, (-X, -144, WT - 2), (X, Y1, WT - 1), col=None, lod="lod0")
    b.entry_steps(T_CONC, 0, -144, FL, "-y", 160)
    b.entry_steps(T_CONC, -X, 24, FL, "-x", 96)
    b.hip_roof(T_CORRUGATED, -X - 16, X + 16, -144 - 8, Y1 + 16, WT, 192.0)


# =============================================================================================
# 8. Dublon Catholic church
# =============================================================================================
def build_church(b: BB):
    FL, WT = 16.0, 176.0
    NX0, NX1, Y, t = -144.0, 256.0, 128.0, 12.0
    b.foundation(T_CONC, -256, NX1, -Y, Y, FL)
    win = [(c - 20, c + 20, 48, 152) for c in (-80, 0, 80, 160)]
    b.wall(T_STUCCO, "x", NX0, NX1, -Y + t / 2, t, FL, WT, win, frame=T_TIMBER)
    b.wall(T_STUCCO, "x", NX0, NX1, Y - t / 2, t, FL, WT, win[:-1] + [door(200, 80, FL, 116)], frame=T_TIMBER)
    b.wall(T_STUCCO, "y", -Y + t, Y - t, NX1 - t / 2, t, FL, WT, [(-30, 30, 100, 160)], frame=T_TIMBER)
    b.wall(T_STUCCO, "y", -Y + t, Y - t, NX0 + t / 2, t, FL, WT, [door(0, 88, FL, 128)])
    for c in (-80, 0, 80, 160):  # pointed window heads (visual)
        for s in (-1, 1):
            # base 1 u below the opening head: clear of both the wall (152) and the timber header
            # underside (150), so no shared horizontal plane with either
            p = [(c + dx, s * (Y + 1), 151 + h) for dx, h in ((-22, 0), (22, 0), (0, 19))] + \
                [(c + dx, s * (Y - 3), 151 + h) for dx, h in ((-22, 0), (22, 0), (0, 19))]
            b.hull(T_TIMBER, p, col=None, lod="lod0")
    # bell tower with the main entrance, belfry and spire
    TX0, TX1, TY, tt = -256.0, -144.0, 56.0, 12.0
    belfry = [(-24, 24, 200, 236)]
    b.wall(T_STUCCO, "y", -TY, TY, TX0 + tt / 2, tt, FL, 240, [door(0, 80, FL, 128)] + belfry, frame=T_TIMBER)
    for yc in (-TY + tt / 2, TY - tt / 2):
        b.wall(T_STUCCO, "x", TX0 + tt, TX1, yc, tt, FL, 240, [(-224, -176, 200, 236)])
    # tower east wall above the nave roof (starts 4 u below the roof underside: no shared plane)
    b.wall(T_STUCCO, "y", -TY + tt, TY - tt, TX1 - tt / 2, tt, WT - 4, 240, [(-24, 24, 200, 236)])
    b.box(T_FLOOR, (TX0 + tt, -TY + tt, 188), (TX1 - tt, TY - tt, 196), col="wood")
    b.cyl(T_RUST, (-200, 0, 232), (-200, 0, 206), 4, 14, seg=12, col=None)
    b.hull(T_CORRUGATED, [(x, y, 240) for x in (TX0 - 4, TX1 + 4) for y in (-TY - 4, TY + 4)] + [(-200, 0, 306)], col="")
    b.box(T_DARK, (-201.5, -1.5, 300), (-198.5, 1.5, 320), col=None)
    b.box(T_DARK, (-201.5, -8, 310), (-198.5, 8, 313), col=None)
    # nave furniture: pews, altar platform, communion rail
    for k in range(7):
        x = -110 + 38 * k
        for s in (-1, 1):
            b.box(T_TIMBER, (x - 8, s * 28, FL), (x + 8, s * 112, FL + 22), col="wood", lod="lod0")
    b.box(T_FLOOR, (196, -Y + t, FL), (NX1 - t, Y - t, FL + 12), col="wood", lod="lod0")
    b.box(T_STUCCO, (226, -40, FL + 12), (244, 40, FL + 52), col="", lod="lod0")
    b.box(T_TIMBER, (190, -96, FL), (194, 96, FL + 32), col=None, lod="lod0")
    b.box(T_STUCCO, (NX0, -Y, WT - 2), (NX1, Y, WT - 1), col=None, lod="lod0")
    b.entry_steps(T_CONC, -256, 0, FL, "-x", 112)
    b.gable_roof(T_CORRUGATED, NX0 - 8, NX1 + 8, -Y - 16, Y + 16, WT, 272.0, axis="x", end_mat=T_STUCCO)


# =============================================================================================
# 9. Truk Shinto shrine (honden 9.0 x 7.4 m) + torii gate
# =============================================================================================
def build_shrine(b: BB):
    X, Y = 144.0, 118.5
    PL = 20.0  # stone plinth; timber floor walking surface at PL + 4 = 24
    b.foundation(T_STONE, -X, X, -Y, Y, PL)
    b.entry_steps(T_STONE, 0, -Y, PL, "-y", 96)
    b.box(T_FLOOR, (-104, -100, PL), (104, 104, PL + 4), col="wood")
    F = PL + 4
    WT = F + 112
    b.wall(T_SIDING, "x", -96, 96, -24, 6, F, WT, [(-48, 48, F, WT)])
    b.wall(T_SIDING, "x", -96, 96, 96 - 3, 6, F, WT)
    for xc in (-96 + 3, 96 - 3):
        b.wall(T_SIDING, "y", -21, 90, xc, 6, F, WT)
    # Paired shoji panels slide wide of the door. Leave 90 u between veranda posts.
    for side in (-1, 1):
        x = side * 72
        b.box(T_STUCCO_CREAM, (x - 22, -27, F), (x + 22, -25, WT - 5), col=None)
        for dx in (-21, -11, 0, 11, 21):
            b.box(T_TIMBER, (x + dx - 1, -30, F), (x + dx + 1, -27, WT - 4), col=None, lod="lod0")
        for z in range(30, 135, 17):
            b.box(T_TIMBER, (x - 22, -32, z), (x + 22, -30, z + 2), col=None, lod="lod0")
        b.rail(T_TIMBER, (side * 112, -94), (side * 112, 96), PL, 30)
    for x in (-96, -50, 50, 96):
        b.post(T_TIMBER, x, -94, F, WT + 9, w=10)
        for z, width in ((WT - 4, 16), (WT + 2, 24)):
            b.box(T_FLOOR, (x - width / 2, -108, z), (x + width / 2, -80, z + 6), col=None)
    b.box(T_TIMBER, (-128, -100, WT), (128, -88, WT + 10), col="wood")
    b.box(T_TIMBER, (-30, 60, F), (30, 84, F + 34), col="wood", lod="lod0")  # altar
    b.cyl(T_STEEL, (0, 72, F + 40), (0, 70, F + 40), 9, seg=16, col=None, lod="lod0")  # mirror
    # A curved shingle profile made of closed, adjoining strips. The end caps sweep
    # upwards outside the posts. Give each strip its own solid roof hull for rain.
    profile = [(0, 213), (44, 178), (88, 153), (122, 141), (152, 138)]
    spans = [(-176, 15), (-126, 0), (126, 0), (176, 15)]
    for side in (-1, 1):
        for (y0, z0), (y1, z1) in zip(profile, profile[1:]):
            for (x0, up0), (x1, up1) in zip(spans, spans[1:]):
                b.hull(T_SHINGLE, [(x, side * y, z + up + t)
                       for x, up in ((x0, up0), (x1, up1))
                       for y, z in ((y0, z0), (y1, z1)) for t in (0, 9)], col="roof")
            # Dark gable fascia and exposed rafter ends.
            for x in range(-120, 121, 20):
                b.hull(T_TIMBER, [(x + dx, side * y, z + dz)
                       for dx in (-3, 3) for y, z in ((y0, z0), (y1, z1))
                       for dz in (-6, 1)], col=None, lod="lod0")
            for sign in (-1, 1):
                b.hull(T_TIMBER, [(side * x, sign * y, z + dz)
                       for x in (173, 179) for y, z in ((y0, z0), (y1, z1))
                       for dz in (6, 17)], col=None)
        # Close the gable ends below the curved roof.
        for (y0, z0), (y1, z1) in zip(profile, profile[1:3]):
            for sign in (-1, 1):
                b.hull(T_SIDING, [(side * x, sign * y, h)
                       for x in (88, 96) for y, z in ((y0, z0), (y1, z1))
                       for h in (WT, z + 1)], col="wood")
        b.box(T_TIMBER, (-99, side * 93 - 6, WT), (99, side * 93 + 6, 154), col="wood")
        for (x0, up0), (x1, up1) in zip(spans, spans[1:]):
            b.hull(T_TIMBER, [(x, side * y, z + up) for x, up in ((x0, up0), (x1, up1))
                              for y in (148, 154) for z in (129, 144)], col=None)
        for sign in (-1, 1):
            m = Matrix.Translation((side * 150, 0, 226)) @ Matrix.Rotation(math.radians(sign * 37), 4, "X")
            b.mbox(T_TIMBER, (-3, -3, -16), (3, 3, 42), m, col=None)
    b.box(T_DARK, (-138, -8, 216), (138, 8, 230), col="roof")
    for x in (-96, -48, 0, 48, 96):
        b.cyl(T_TIMBER, (x, -26, 233), (x, 26, 233), 6, seg=10)
        for side in (-1, 1):
            b.cyl(T_FLOOR, (x, side * 26, 233), (x, side * 28, 233), 5, seg=10, lod="lod0")


def build_torii(b: BB):
    for x in (-56, 56):
        b.cyl(T_TIMBER, (x, 0, 6), (x, 0, 176), 11, 9.5, seg=16, col="wood")
        b.box(T_STONE, (x - 14, -14, -16), (x + 14, 14, 8))
        b.cyl(T_DARK, (x, 0, 8), (x, 0, 24), 12, seg=16)
        b.box(T_FLOOR, (x - 15, -15, 164), (x + 15, 15, 173), col=None)
    b.box(T_TIMBER, (-78, -6, 138), (78, 6, 150), col="wood")
    b.box(T_TIMBER, (-6, -5, 150), (6, 5, 172), col="wood")

    def sag(t):
        return 123 + 14 * (t / 4) ** 2

    for i in range(-4, 4):
        b.cyl(T_FLOOR, (i * 13, -7, sag(i)), ((i + 1) * 13, -7, sag(i + 1)), 2.5, seg=8)
        if i % 2:
            for k in range(3):
                x, z = i * 13 + (k % 2) * 3, sag(i) - k * 5
                b.box(T_STUCCO, (x - 3, -9, z - 5), (x + 3, -8, z), col=None, lod="lod0")
    for a, c in ((-92, -54), (-54, 54), (54, 92)):
        for mat, z0, z1, width in ((T_TIMBER, 172, 181, 9), (T_DARK, 181, 189, 13)):
            b.hull(mat, [(x, y, z + max(0, abs(x) - 54) * 0.22)
                         for x in (a, c) for y in (-width, width) for z in (z0, z1)], col="wood")
    b.box(T_DARK, (-14, -7, 154), (14, -6, 168), col=None, lod="lod0")  # name tablet


# =============================================================================================
PROPS = {
    "ijn_hospital_ward": (build_hospital_ward, (1037, 403, 208),
        "4th Fleet Naval Hospital ward pavilion (NIDS blueprint 32.4 x 12.6 m): 24 u raised floor slab on piers behind a timber skirt over a solid concrete foundation (skirt to -32 u), 58 u wrap-around veranda on timber posts, continuous window strip with propped louvered awnings, open sick bay (518 x 230) with cots and screens, west corridor with 6 rooms, 3 entrance stairs, tiled hip roof."),
    "ijn_seaplane_hq": (build_seaplane_hq, (576, 384, 176),
        "Nukan seaplane base HQ: board-formed concrete block on a raised plinth, cantilevered colonnade veranda on square piers (front and +X), low concrete gable roof, recessed riveted blast doors swung open (88 x 112 doorways front and rear), storm shutters, radio room."),
    "ijn_4th_fleet_hq": (build_4th_fleet_hq, (832, 448, 288),
        "Two-story 4th Fleet command HQ: concrete colonnade ground floor (raised slab z 16, solid foundation to -32 u), central staircase (9 x 15.1 u risers), timber/stucco operations floor at z 144 with chart table, wrap-around balcony at z 144 on all sides (incl. +Y), tiled hip roof."),
    "chuuk_civil_hospital": (build_civil_hospital, (768, 352, 192),
        "1928 Nanyo-cho Truk Hospital: whitewashed stucco wing with tall casement windows and rain hoods, projecting gabled portico on twin tapered columns with an arched entry, reception hall and two ward wings, corrugated hip + gable roof with attic louver."),
    "jp_navy_warehouse": (build_warehouse, (768, 320, 208),
        "Kinchubu naval supply warehouse / seaplane hangar: raised concrete floor (z 16) on a solid foundation, corrugated walls and gable roof with clerestory ridge monitor, 160 x 128 drive-through openings with 1:4 vehicle ramps at both ends, sliding doors parked open, timber posts clear of the drive lane, crate stacks."),
    "jp_shop_house": (build_shop_house, (320, 256, 264),
        "Two-story Dublon Town machiya shop house: open timber storefront, counter and shelves, raised ground floor (z 16) on a solid foundation, interior stair to the 2nd floor (walking surface z 132), plaster upper floor with street balcony doubling as the awning, corrugated gable roof."),
    "jp_school_municipal": (build_school, (640, 288, 192),
        "Natsushima school / municipal office: raised concrete verandah with posts, three classrooms with desks and wide window banks, end door, corrugated hipped roof."),
    "dublon_catholic_church": (build_church, (512, 288, 320),
        "Whitewashed gable church: front bell tower with entrance, belfry and spire with cross, enterable nave with pews, altar platform and communion rail, pointed window heads."),
    "truk_shinto_shrine": (build_shrine, (358, 308, 262),
        "Truk Shrine honden (9.0 x 7.4 m) on a stone plinth (floor z 24, foundation to -32 u): timber sanctuary with open front veranda, sliding lattice doors parked aside, altar and mirror, swept shingle gable roof with katsuogi and chigi."),
    "truk_torii_gate": (build_torii, (184, 30, 198),
        "Timber torii gate with shimenawa and paper streamers: two columns on bases with -16 u foundation skirts, nuki tie beam, gakuzuka strut with name tablet, shimaki and upswept kasagi; 90 u clear walk-through."),
}

# Every other building is enterable: raised +12..+24 u ground-floor slab with entry steps and a
# solid foundation skirt to -32 u (validate_prop.py checks `enterable = true` props).
NOT_ENTERABLE = {"truk_torii_gate"}

PROP_TOML = """# Dublon Island enterable building. Built by ../build_buildings.py (Blender, bkit.py) into
# src/models/dublonisland/buildings/{name}.glb (+ _lod1.glb). Front faces -Y unless noted.

[prop]
map = "dublonisland"
name = "{name}"
category = "building"
solid = true
has_lod1 = true
wind_sway = false
enterable = {enterable}
dimensions_et = [{dx:.1f}, {dy:.1f}, {dz:.1f}]
forward_axis = "+X"
description = "{desc}"
{mats}"""


def mats_toml(used):
    out = []
    for p in sorted(used):
        out += ["", "[[material]]", f'slot = "{p.split("/")[-1]}"', 'source = "vfs"', f'vfs_path = "{p}"']
    return "\n".join(out) + "\n"


def main() -> None:
    flags = K.argv_flags()
    names = [n for n in flags if not n.startswith("--")] or list(PROPS)
    for name in names:
        fn, dims, desc = PROPS[name]
        pdir = HERE / name
        pdir.mkdir(parents=True, exist_ok=True)
        used = set()
        for lod1 in (False, True):
            prop_lib.reset_scene()
            b = BB(lod1)
            fn(b)
            used |= {it[0] for it in b.items if it[0]}
            b.emit(collide=not lod1)
            print(f"[{name}] {'LOD1' if lod1 else 'LOD0'} triangles: {K.tri_count()} col pieces: {b.ncol}")
            if "--no-preview" not in flags:
                sheet = "preview_lod1.png" if lod1 else "preview.png"
                K.render_preview(pdir / sheet, samples=8, collision_panel=not lod1)
            out = OUT_DIR / (f"{name}_lod1.glb" if lod1 else f"{name}.glb")
            K.export_prop_glb(out, include_collision=not lod1)
        (pdir / "prop.toml").write_text(PROP_TOML.format(
            name=name, dx=dims[0], dy=dims[1], dz=dims[2], desc=desc, mats=mats_toml(used),
            enterable="false" if name in NOT_ENTERABLE else "true"))


if __name__ == "__main__":
    main()
