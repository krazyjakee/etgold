#!/usr/bin/env python3
"""Dublon Island core military fortifications & objective centrepieces (LOD0 + LOD1 `.glb`).

Builds into src/models/dublonisland/props/<name>.glb (+ _lod1.glb) and writes
props/military/<name>/prop.toml (+ preview.png). Stock W:ET textures by VFS path only, plus the
kit's original algae-stained concrete. id Tech 3 Z-up, 32 u = 1 m, origin on the ground.

  oil_tank_10000t (+ _damaged)      riveted 704 u steel tank on a 768 u foundation, helical
                                    56 u wide helical stair (13 x 15.2 u risers, 64 u pad, 80 u roof landing), 36 u rails; damaged:
                                    buckled scorched shell, collapsed roof, two walk-through
                                    breaches on the X axis (138 u wide x ~120 u high).
  harbor_seawall_gate (+ _wreck) solid floodgate and piers, broad faces along +/-Y.
  comms_sluice_valve, causeway_gatehouse, roro_hq_pillars, citadel_bulkhead, hospital_rail_depot
                                    paired intact and destroyed models in objective_props.py.
  oil_depot_pumps (+ _destroyed)    pump house core exactly inside solid_boxes
                                    "-96 -64 0 96 64 96", pipe manifold, valves, pumps.
  kuchua_bridge_span (+ _destroyed) X -512..512, Y -168..168, deck top z = 0 (slab -24..0),
                                    parapets |y| 152..168 z 0..36, girders to z -60; destroyed:
                                    halves hinged at x = +-512 drooping into the bay, rubble on
                                    the bay bed (z >= -224).
  aa_gun_revetment                  320 u ring, 48 u wall above ground, pit floor z = -16 (the
                                    gun's base goes at z = -12 on the steel ring), 6 niches,
                                    rear (-X) entry ramp.
  gun_type89_127mm                  twin 12.7 cm/40 mount, barrels to +X at 18 deg elevation.
  aa_fire_control (+ _destroyed)    octagonal lookout pit, stereo rangefinder, comms mast.
  ijn_pillbox                       144 x 144 x 144 casemate, 18 u walls, 64 x 18 slits at
                                    z 48..66 on +X and +Y, open 80 x 112 rear (-X) door, MG shelves.

Usage:
  blender -b --python maps/dublonisland/props/military/build_military.py -- [names...] [--no-preview]
"""

from __future__ import annotations

from functools import partial
import math
import random
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import dublon_kit as K  # noqa: E402
from dublon_kit import Acc, Vector, prop_lib  # noqa: E402

sys.path.insert(0, str(Path(__file__).resolve().parent))
import objective_props as objectives  # noqa: E402

import bpy  # noqa: E402
from mathutils import Matrix  # noqa: E402

HERE = Path(__file__).resolve().parent
OUT_DIR = K.MAP_DIR / "src" / "models" / "dublonisland" / "props"
ALGAE = (K.TEX_DIR / "concrete_algae_albedo.jpg", K.TEX_DIR / "concrete_algae_n.png",
         K.TEX_DIR / "concrete_algae_orm.png")
TEX_RUBBLE = "textures/stone/mxrock1aa"
TEX_BURNT = "textures/rubble/burn_flr_m01"


class MM:
    def __init__(self, lod1: bool):
        self.lod1 = lod1
        m = K.Mats()
        self.m = m
        self.conc = m.vfs(K.TEX_CONCRETE, rough=0.92)
        self.board = m.vfs(K.TEX_CONCRETE_BOARD, rough=0.9)
        self.rust = m.vfs(K.TEX_RUST, rough=0.7)
        self.steel = m.vfs(K.TEX_STEEL, rough=0.55)
        self.dark = m.vfs(K.TEX_DARK, rough=0.65)
        self.rubble = m.vfs(TEX_RUBBLE, rough=0.95)
        self.burnt = m.vfs(TEX_BURNT, rough=0.95)

    @property
    def algae(self):
        return self.m.original("dublon_concrete_algae", *ALGAE, rough=0.85)


# =============================================================================================
# Helpers
# =============================================================================================
def newell(pts):
    n = Vector((0.0, 0.0, 0.0))
    for a, b in zip(pts, pts[1:] + pts[:1]):
        n.x += (a.y - b.y) * (a.z + b.z)
        n.y += (a.z - b.z) * (a.x + b.x)
        n.z += (a.x - b.x) * (a.y + b.y)
    return n


def opoly(acc: Acc, pts, hint, uvs=None):
    pts = [Vector(p) for p in pts]
    if newell(pts).dot(Vector(hint)) < 0:
        pts.reverse()
        uvs = list(reversed(uvs)) if uvs else None
    acc.poly(pts, uvs)


def obox(acc, lo, hi, **kw):
    acc.box([(a + b) / 2 for a, b in zip(lo, hi)], [abs(b - a) for a, b in zip(lo, hi)], **kw)


def col_box(label, lo, hi, surface="", rot_z=0.0, clip=False):
    prop_lib.add_col_box(label, [(a + b) / 2 for a, b in zip(lo, hi)], [abs(b - a) for a, b in zip(lo, hi)],
                         surface=surface, rotation_deg=(0, 0, rot_z), clip=clip)


def box_corners(lo, hi, m: Matrix | None = None):
    pts = [Vector((x, y, z)) for x in (lo[0], hi[0]) for y in (lo[1], hi[1]) for z in (lo[2], hi[2])]
    return [m @ p for p in pts] if m is not None else pts


def mbox(acc, lo, hi, m: Matrix):
    """Box transformed by matrix m (via hull of its corners)."""
    acc.hull(box_corners(lo, hi, m))


def chunk(acc, center, size, seed, n=9):
    """Irregular convex rubble chunk; returns its points (for a matching collision hull)."""
    rnd = random.Random(seed)
    c = Vector(center)
    pts = []
    for k in range(n):
        d = Vector((rnd.uniform(-1, 1), rnd.uniform(-1, 1), rnd.uniform(-0.6, 0.6)))
        pts.append(c + Vector((d.x * size[0], d.y * size[1], d.z * size[2])))
    acc.hull(pts)
    return pts


def cyl_uv_wall(acc, R, thick, a0, a1, z_rows, disp=lambda a, z: 0.0, uv=256.0, top=True, bottom=True,
                caps=False):
    """One angular segment of a cylindrical wall with cylindrical UVs. z_rows: list of
    (z at a0, z at a1) from bottom to top. Returns the segment's points."""
    def P(a, z, r):
        d = disp(a, z)
        return Vector((math.cos(a) * (r + d), math.sin(a) * (r + d), z))

    pts = []
    rows = [[(P(a0, za, R), P(a1, zb, R), P(a0, za, R - thick), P(a1, zb, R - thick), za, zb)
             for (za, zb) in [row]][0] for row in z_rows]
    for (o0, o1, i0, i1, za, zb), (O0, O1, I0, I1, Za, Zb) in zip(rows[:-1], rows[1:]):
        uvs = [(a0 * R / uv, za / uv), (a1 * R / uv, zb / uv), (a1 * R / uv, Zb / uv), (a0 * R / uv, Za / uv)]
        mid = (a0 + a1) / 2
        out = Vector((math.cos(mid), math.sin(mid), 0))
        opoly(acc, [o0, o1, O1, O0], out, uvs)
        opoly(acc, [i0, i1, I1, I0], -out, uvs)
        if caps:
            t0 = Vector((-math.sin(a0), math.cos(a0), 0))
            t1 = Vector((-math.sin(a1), math.cos(a1), 0))
            opoly(acc, [o0, O0, I0, i0], -t0)
            opoly(acc, [o1, O1, I1, i1], t1)
        pts += [o0, o1, i0, i1]
    o0, o1, i0, i1, *_ = rows[-1]
    pts += [o0, o1, i0, i1]
    if top:
        opoly(acc, [o0, o1, i1, i0], (0, 0, 1))
    if bottom:
        o0, o1, i0, i1, *_ = rows[0]
        opoly(acc, [o0, o1, i1, i0], (0, 0, -1))
    return pts


def revolve(acc, prof, a0, a1, steps, caps=True):
    """Revolve a closed (r, z) profile about Z between angles a0..a1 (box-UV acc)."""
    rings = []
    for k in range(steps + 1):
        a = a0 + (a1 - a0) * k / steps
        rings.append([Vector((math.cos(a) * r, math.sin(a) * r, z)) for (r, z) in prof])
    n = len(prof)
    cen_r = sum(p[0] for p in prof) / n
    cen_z = sum(p[1] for p in prof) / n
    for k in range(steps):
        a = a0 + (a1 - a0) * (k + 0.5) / steps
        for j in range(n):
            j1 = (j + 1) % n
            q = [rings[k][j], rings[k][j1], rings[k + 1][j1], rings[k + 1][j]]
            mr = (prof[j][0] + prof[j1][0]) / 2 - cen_r
            mz = (prof[j][1] + prof[j1][1]) / 2 - cen_z
            opoly(acc, q, Vector((math.cos(a) * mr, math.sin(a) * mr, mz)))
    if caps:
        opoly(acc, rings[0], Vector((math.sin(a0), -math.cos(a0), 0)))
        opoly(acc, rings[-1], Vector((-math.sin(a1), math.cos(a1), 0)))
    return rings


def col_revolve(label, prof, a0, a1, surface=""):
    pts = []
    for a in (a0, (a0 + a1) / 2, a1):
        pts += [(math.cos(a) * r, math.sin(a) * r, z) for (r, z) in prof]
    prop_lib.add_col_hull(label, pts, surface=surface)


def link_all(*accs, sharp=35.0):
    for a in accs:
        if a is not None:
            K.link_acc(a, outward=True, sharp_deg=sharp)


# =============================================================================================
# Oil tanks
# =============================================================================================
TR, TH, T_APEX = 352.0, 224.0, 248.0
# Wide climbable helical stair (playtest #2): 56 u clear between stringers, inner stringer
# >= 2 u outside both the intact shell hull (24-gon, r <= 355.0) and the damaged buckled wall
# (r <= ~359 below the break). Entry pad top z 12, 13 treads + top landing at 15.21 u risers
# (W:ET STEPSIZE 18), treads 26 u deep at the inner edge, 30 u at the rail.
ST_IN0, ST_IN1 = 362.0, 366.0        # inner stringer
ST_OUT0, ST_OUT1 = 422.0, 426.0      # outer stringer / handrail line
ST_RC = (ST_IN1 + ST_OUT0) / 2       # walking-line radius (394)
ST_TH0 = math.radians(-112.0)        # start of the entry pad
PAD_TOP, PAD_LEN = 12.0, 64.0
N_TREAD = 13
LAND_TOP = TH + 1.0                  # landing 1 u proud of the roof rim (225)
RISER = (LAND_TOP - PAD_TOP) / (N_TREAD + 1)   # 15.21
TREAD_D = 28.0 / ST_RC               # angular tread depth (28 u on the walking line)
TREAD_T = 4.0                        # tread plate thickness
LAND_R0, LAND_LEN = TR - 6.0, 80.0   # landing laps 6 u over the roof rim; 80 u long
RAIL_H = 36.0
TH_S = ST_TH0 + PAD_LEN / ST_RC      # first tread
TH_T = TH_S + N_TREAD * TREAD_D      # top landing start
TH_E = TH_T + LAND_LEN / ST_RC       # top landing end
SHELL_COL_N = 24


def tread_z(k):
    """Top of tread k (1..N_TREAD); k = 0 is the entry pad, k = N_TREAD + 1 the landing."""
    return PAD_TOP + RISER * k


def nosing_z(th):
    """Stair pitch line through the leading edge of every tread."""
    return tread_z(1) + RISER * (th - TH_S) / TREAD_D


def polar(r, th, z):
    return Vector((math.cos(th) * r, math.sin(th) * r, z))


def sector_pts(r0, r1, th0, th1, z0, z1):
    return [polar(r, th, z) for r in (r0, r1) for th in (th0, th1) for z in (z0, z1)]


def in_arc(a, a0, a1, pad=0.0):
    """Angle a inside [a0 - pad, a1 + pad] (mod 2 pi)."""
    d = (a - (a0 - pad)) % (2 * math.pi)
    return d <= (a1 - a0) + 2 * pad


def sweep_stringer(acc, r0, r1, th0, th1, steps, z_lo, z_hi):
    """Closed swept channel between radii r0..r1 following z_lo(th)..z_hi(th)."""
    ths = [th0 + (th1 - th0) * j / steps for j in range(steps + 1)]
    rings = [[polar(r0, t, z_lo(t)), polar(r1, t, z_lo(t)), polar(r1, t, z_hi(t)), polar(r0, t, z_hi(t))]
             for t in ths]
    for q0, q1, t in zip(rings[:-1], rings[1:], ths):
        for j in range(4):
            acc.poly([q0[j], q0[(j + 1) % 4], q1[(j + 1) % 4], q1[j]])
    acc.poly(rings[0])
    acc.poly(rings[-1][::-1])


def build_stairs(c, acc_tread, acc_rail, acc_pad, collide, upto=N_TREAD, fallen=0):
    """Wide helical stair: entry pad, `upto` treads (all N_TREAD + top landing when intact),
    inner/outer swept stringers, waist-high outer handrail. Every tread / pad / landing has a
    solid convex `col_metal` hull; the outer rail is movement-only `col_clip_metal`."""
    full = upto >= N_TREAD
    # entry pad (concrete, sunk into the ground, top z 12): 64 x 64 u
    pad = sector_pts(ST_IN0, ST_OUT1, ST_TH0, TH_S, -8.0, PAD_TOP)
    acc_pad.hull(pad)
    if collide:
        prop_lib.add_col_hull("stair_pad", pad)
    for k in range(1, upto + 1):
        th0 = TH_S + (k - 1) * TREAD_D
        z = tread_z(k)
        pts = sector_pts(ST_IN1, ST_OUT0, th0, th0 + TREAD_D, z - TREAD_T, z)
        acc_tread.hull(pts)
        if collide:
            prop_lib.add_col_hull(f"tread_{k}", pts, surface="metal")
    th_end = TH_S + upto * TREAD_D
    if full:
        land = sector_pts(LAND_R0, ST_OUT1, TH_T, TH_E, LAND_TOP - TREAD_T, LAND_TOP)
        acc_tread.hull(land)
        if collide:
            prop_lib.add_col_hull("landing", land, surface="metal")
    # stringers (visual): channel from 16 u below to 2 u above the pitch line
    steps = max(1, upto)
    for (r0, r1) in ((ST_IN0, ST_IN1), (ST_OUT0, ST_OUT1)):
        sweep_stringer(acc_rail, r0, r1, TH_S, th_end, steps,
                       lambda t: nosing_z(t) - 16.0, lambda t: nosing_z(t) + 2.0)
    # outer handrail: posts every 2 treads, top + mid rails (LOD1: top rail only)
    rr = (ST_OUT0 + ST_OUT1) / 2
    ths = [TH_S + j * TREAD_D for j in range(0, upto + 1, 2 if not c.lod1 else 4)]
    if ths[-1] < th_end - 1e-6:
        ths.append(th_end)
    tops, mids = [], []
    for t in ths:
        zb = nosing_z(t)
        p = polar(rr, t, zb)
        acc_rail.prism(p, p + Vector((0, 0, RAIL_H + 2)), 2.5)
        tops.append(p + Vector((0, 0, RAIL_H + 2)))
        mids.append(p + Vector((0, 0, RAIL_H * 0.5 + 2)))
    for line in ((tops, mids) if not c.lod1 else (tops,)):
        for a, b in zip(line[:-1], line[1:]):
            acc_rail.prism(a, b, 2.0)
    if full:  # landing rails: outer edge + the far end (roof side stays open)
        n_l = 3
        lt = [polar(rr, TH_T + (TH_E - TH_T) * j / n_l, LAND_TOP) for j in range(n_l + 1)]
        end_r = [ST_OUT0 - 24.0, ST_OUT0 - 48.0, TR + 4.0]
        le = [polar(r, TH_E - 0.01, LAND_TOP) for r in end_r]
        for p in lt[1:] + le:
            acc_rail.prism(p, p + Vector((0, 0, RAIL_H)), 2.5)
        top = [p + Vector((0, 0, RAIL_H)) for p in lt + le]
        for a, b in zip(top[:-1], top[1:]):
            acc_rail.prism(a, b, 2.0)
    if collide:
        # movement-only clip rail along the outer edge, chunked so each hull stays convex
        bounds = [TH_S + j * TREAD_D for j in range(0, upto + 1, 3)]
        if bounds[-1] < th_end - 1e-6:
            bounds.append(th_end)
        for j, (t0, t1) in enumerate(zip(bounds[:-1], bounds[1:])):
            pts = [polar(r, t, nosing_z(t) + dz) for t in (t0, t1) for r in (ST_OUT0, ST_OUT1)
                   for dz in (-2.0, RAIL_H + 6.0)]
            prop_lib.add_col_hull(f"stair_rail_{j}", pts, surface="metal", clip=True)
        if full:
            pts = sector_pts(ST_OUT0, ST_OUT1, TH_T, TH_E, LAND_TOP, LAND_TOP + RAIL_H + 4)
            prop_lib.add_col_hull("landing_rail_out", pts, surface="metal", clip=True)
            pts = sector_pts(TR + 2.0, ST_OUT1, TH_E - 0.02, TH_E, LAND_TOP, LAND_TOP + RAIL_H + 4)
            prop_lib.add_col_hull("landing_rail_end", pts, surface="metal", clip=True)
    rnd = random.Random(5)
    for f in range(fallen):  # twisted treads lying at the foot of the broken stair
        th = TH_S + rnd.uniform(0.0, 0.25)
        ctr = polar(ST_OUT1 + 30 + 14 * f, th, 3 + 5 * f)
        acc_tread.box(ctr, (56, 28, 4), rot=(rnd.uniform(-25, 25), rnd.uniform(-20, 20), math.degrees(th) + 40 * f))


def tank_foundation(c, collide, burnt=False):
    f = Acc("foundation", c.conc, units_per_tile=192.0)
    prof = [(0.0, -8.0), (TR + 8, -8.0), (TR + 8, 4.0), (0.0, 4.0)]
    revolve(f, prof, 0, 2 * math.pi, 24 if not c.lod1 else 12, caps=False)
    link_all(f)
    if collide:
        pts = []
        for k in range(16):
            a = 2 * math.pi * k / 16
            pts += [((TR + 8) * math.cos(a), (TR + 8) * math.sin(a), z) for z in (-8.0, 4.0)]
        prop_lib.add_col_hull("foundation", pts)
    if burnt:
        fl = Acc("burnt_floor", c.burnt, units_per_tile=128.0)
        # thin closed disc (a lone n-gon has no inside/outside and could end up facing down)
        revolve(fl, [(0.0, 4.6), (TR - 6, 4.6), (TR - 6, 6.0), (0.0, 6.0)], 0, 2 * math.pi, 24, caps=False)
        link_all(fl)


def tank_fittings(c, det):
    """Service bay beside the stair landing, with a staff gauge and roof breather."""
    steel = Acc("service_steel", c.steel, units_per_tile=80)
    paint = Acc("gauge_marks", c.m.factor("dublon_ivory", (0.76, 0.72, 0.58), rough=0.9))
    red = Acc("valve_wheels", c.m.factor("dublon_oxide_red", (0.73, 0.19, 0.095), rough=0.78))
    n = 8 if c.lod1 else 12
    # Raised collars, rain hoods and radial seams break up the broad conical roof.
    for a, r in ((0.6, 200), (3.4, 160), (0, 0)):
        x, y = r * math.cos(a), r * math.sin(a)
        z = T_APEX - (T_APEX - TH) * r / TR
        det.cyl((x, y, z - 4), (x, y, z + 6), 22, seg=n)
        steel.cyl((x, y, z + 6), (x, y, z + 10), 25, seg=n)
        if r == 0:
            det.cyl((x, y, z + 10), (x, y, z + 21), 14, seg=n)
            steel.cyl((x, y, z + 21), (x, y, z + 30), 24, 6, seg=n)
        elif not c.lod1:
            for dx in (-10, 10):
                det.box((x + dx, y, z + 12), (3, 4, 5))
            det.box((x, y, z + 15), (23, 4, 3))
    if not c.lod1:
        for k in range(16):
            a = k * math.tau / 16
            det.prism(polar(20, a, T_APEX - 1), polar(TR - 1, a, TH + 0.5), 3, 4)

    # The gauge and riser follow one tangent to the shell, clear of the stairs.
    a = math.radians(-15)
    frame = Matrix.Translation(polar(TR, a, 0)) @ Matrix.Rotation(a, 4, "Z")
    det.box((2, 0, 122), (6, 24, 188), matrix=frame)
    for z in range(38, 212, 30 if c.lod1 else 10):
        width = 16 if (z - 38) % 30 == 0 else 8
        paint.box((6, -9 + width / 2, z), (2, width, 3), matrix=frame)
    red.box((8, 2, 152), (3, 21, 6), matrix=frame)
    low, high = [frame @ Vector((15, -32, z)) for z in (27, TH - 12)]
    steel.cyl(low, high, 8, seg=n)
    for p in (low, high):
        det.cyl(p, p - polar(30, a, 0), 8, seg=n)
    for z in (58, 114, 170, 194):
        det.box((6, -32, z), (20, 20, 5), matrix=frame)
        p = frame @ Vector((15, -32, z))
        det.cyl(p, p + Vector((0, 0, 6)), 12, seg=n)
    for y in (-40, 40):
        det.cyl((TR - 6, y, 22), (382, y, 22), 10, seg=n)
        steel.cyl((TR + 12, y, 22), (TR + 16, y, 22), 14, seg=n)
        steel.cyl((374, y, 29), (374, y, 44), 2.5, seg=6)
        valve_wheel(red, 374, y, 44, c.lod1)
    link_all(steel, paint, red)


def build_oil_tank(c: MM, collide):
    n = 24 if c.lod1 else 48
    shell = Acc("shell", c.rust, box_uv=False)
    for i in range(n):
        a0, a1 = 2 * math.pi * i / n, 2 * math.pi * (i + 1) / n
        cyl_uv_wall(shell, TR, 4.0, a0, a1, [(4.0, 4.0), (TH, TH)])
    roof = Acc("roof", c.rust, units_per_tile=192.0)
    for i in range(n):
        a0, a1 = 2 * math.pi * i / n, 2 * math.pi * (i + 1) / n
        rim0 = Vector((math.cos(a0) * TR, math.sin(a0) * TR, TH))
        rim1 = Vector((math.cos(a1) * TR, math.sin(a1) * TR, TH))
        apex = Vector((0, 0, T_APEX))
        dn = Vector((0, 0, 2))
        opoly(roof, [rim0, rim1, apex], (0, 0, 1))
        opoly(roof, [rim0 - dn, rim1 - dn, apex - dn], (0, 0, -1))
        # 2 u rim band closes the roof plate into a solid (no single-sided inward ceiling)
        mid = (a0 + a1) / 2
        opoly(roof, [rim0, rim1, rim1 - dn, rim0 - dn], (math.cos(mid), math.sin(mid), 0))
    det = Acc("details", c.dark, units_per_tile=64.0)
    lip = Acc("roof_lip", c.rust, box_uv=False)
    gap0, gap1 = TH_E, TH_T + 2 * math.pi  # low steel lip around the rim, open at the landing
    for i in range(n):
        a0, a1 = gap0 + (gap1 - gap0) * i / n, gap0 + (gap1 - gap0) * (i + 1) / n
        cyl_uv_wall(lip, TR + 1.5, 2.5, a0, a1, [(TH - 2, TH - 2), (TH + 10, TH + 10)],
                    caps=i in (0, n - 1))
    for z in (58.0, 114.0, 170.0):  # keep the three dark courses visible at range
        for i in range(n):
            a0, a1 = 2 * math.pi * i / n, 2 * math.pi * (i + 1) / n
            cyl_uv_wall(det, TR + 1.8, 2, a0, a1, [(z - 1.5, z - 1.5), (z + 1.5, z + 1.5)])
    if not c.lod1:
        for course, (z0, z1) in enumerate(((4, 58), (58, 114), (114, 170), (170, TH))):
            for k in range(24):  # staggered vertical plate seams
                a = 2 * math.pi * (k + 0.5 * (course % 2)) / 24
                # seams stop 2 u short of the course bands / shell rim so no faces share a plane
                det.box((math.cos(a) * (TR + 0.6), math.sin(a) * (TR + 0.6), (z0 + z1) / 2), (1.6, 3.0, z1 - z0 - 4),
                        rot=(0, 0, math.degrees(a)))
    tank_fittings(c, det)
    # waist-high roof-rim handrail (36 u above the rim walkway), open across the stair landing
    rail = Acc("handrail", c.dark, units_per_tile=64.0)
    n_post = 48 if not c.lod1 else 16
    walk = TH + 10.0  # rim walkway height on the shell collision hull
    posts = []
    for k in range(n_post + 1):
        a = gap0 + (gap1 - gap0) * k / n_post
        p = polar(TR - 4, a, TH - 1.0)
        rail.prism(p, p + Vector((0, 0, walk + RAIL_H - TH + 1.0)), 2.0)
        posts.append(p + Vector((0, 0, walk + RAIL_H - TH + 1.0)))
    for zoff in ((0.0, -RAIL_H * 0.5) if not c.lod1 else (0.0,)):
        line = [q + Vector((0, 0, zoff)) for q in posts]
        for a, b in zip(line[:-1], line[1:]):
            rail.prism(a, b, 2.0)
    treads = Acc("stairs", c.rust, units_per_tile=64.0)
    pad = Acc("stair_pad", c.conc, units_per_tile=128.0)
    build_stairs(c, treads, rail, pad, collide)
    link_all(shell, roof, det, lip, rail, treads, pad)
    tank_foundation(c, collide)
    if collide:
        pts = []
        rc = TR / math.cos(math.pi / SHELL_COL_N)  # 24-gon: corners at r 355.0 (stair at 362)
        for k in range(SHELL_COL_N):
            a = 2 * math.pi * (k + 0.5) / SHELL_COL_N
            pts += [(rc * math.cos(a), rc * math.sin(a), z) for z in (0.0, TH + 10)]
        pts.append((0, 0, T_APEX))
        prop_lib.add_col_hull("shell", pts, surface="metal")
        for k in range(8):  # roof rail clip, in 8 arcs around the rim (landing gap excluded)
            a0, a1 = gap0 + (gap1 - gap0) * k / 8, gap0 + (gap1 - gap0) * (k + 1) / 8
            pts = [(math.cos(a) * r, math.sin(a) * r, z) for a in (a0, (a0 + a1) / 2, a1)
                   for r in (TR - 6, TR - 2) for z in (walk, walk + RAIL_H + 4)]
            prop_lib.add_col_hull(f"roof_rail_{k}", pts, surface="metal", clip=True)


def buckle(a, z):
    """Inward bomb buckle of the damaged tank wall (0 at the base)."""
    def g(a, c, w):
        d = math.atan2(math.sin(a - c), math.cos(a - c))
        return math.exp(-(d / w) ** 2)
    k = max(g(a, math.radians(62), 0.45), 0.75 * g(a, math.radians(255), 0.5), 0.4 * g(a, math.radians(140), 0.3))
    t = max(0.0, z / TH) ** 1.5
    return -k * 70.0 * t - 6.0 * t * math.sin(a * 9 + z * 0.05)


def top_z(a):
    def g(c, w):
        d = math.atan2(math.sin(a - c), math.cos(a - c))
        return math.exp(-(d / w) ** 2)
    return TH - 78 * max(g(math.radians(62), 0.5), 0.8 * g(math.radians(255), 0.55)) - 10 * (0.5 + 0.5 * math.sin(a * 7))


def build_oil_tank_damaged(c: MM, collide):
    n = 32
    rust = Acc("shell_rust", c.rust, box_uv=False)
    burnt = Acc("shell_scorched", c.dark, box_uv=False)
    ribs = Acc("torn_ribs", c.rust, units_per_tile=80)
    rail = Acc("broken_rail", c.steel, units_per_tile=64)
    breach = {0, 31, 15, 16}  # 2 segments centred on +X and on -X
    steps = 4 if c.lod1 else 12  # match the scorched joint at half height in both LODs
    for i in range(n):
        a0, a1 = 2 * math.pi * i / n, 2 * math.pi * (i + 1) / n
        zt0, zt1 = top_z(a0), top_z(a1)
        if i in breach:
            zb0 = 118 + 14 * math.sin(a0 * 13)
            zb1 = 118 + 14 * math.sin(a1 * 13)
        else:
            zb0 = zb1 = 4.0
        rows = [(zb0 + (zt0 - zb0) * j / steps, zb1 + (zt1 - zb1) * j / steps) for j in range(steps + 1)]
        split = steps // 2
        lo_rows = rows[:split + 1] if i not in breach else []
        hi_rows = rows[split:] if i not in breach else rows
        pts = []
        if lo_rows:
            pts += cyl_uv_wall(rust, TR, 4.0, a0, a1, lo_rows, buckle, top=False,
                               caps=(i + 1) % n in breach or (i - 1) % n in breach)
        # scorched upper courses are lapped 4 u proud of the rusty lower courses on both faces
        # (riveted lap joint) so the two materials never share a plane at the transition
        pts += cyl_uv_wall(burnt, TR + 4.0, 12.0, a0, a1, hi_rows, buckle, bottom=True,
                           caps=(i + 1) % n in breach or (i - 1) % n in breach or i in breach)
        if collide:
            prop_lib.add_col_hull(f"wall_{i}", pts, surface="metal")
        if i not in breach:
            # Stiffeners follow the creases in the same courses as the wall mesh.
            for row in (steps // 4, 3 * steps // 4):
                radius = TR + (5 if row > split else 1)
                za, zb = rows[row]
                beam = ribs if row > split else rail
                beam.prism(polar(radius + buckle(a0, za), a0, za),
                           polar(radius + buckle(a1, zb), a1, zb), 5, 4)
            if not c.lod1 and (i - 1) % n not in breach:
                for j in range(0, steps, 2):
                    r = TR + (5 if j >= split else 1)
                    z0, z1 = rows[j][0], rows[j + 2][0]
                    rail.prism(polar(r + buckle(a0, z0), a0, z0),
                               polar(r + buckle(a0, z1), a0, z1), 3.5)
    # Curl torn plate edges out from the jambs, away from the walkable openings.
    for i, side in ((1, 1), (15, -1), (17, 1), (31, -1)):
        a = i * math.tau / n
        for z, length in ((8, 19), (43, 32), (78, 14)):
            base = polar(TR + buckle(a, z) - 2, a, z)
            tip = base + polar(length, a + side * 0.65, 11)
            tab = [base, polar(TR + buckle(a, z + 34) - 2, a, z + 34),
                   tip + Vector((0, 0, 8)), tip]
            ribs.hull(tab + [p + polar(3, a + side * math.pi / 2, 0) for p in tab])
    # The roof rail survives in three runs. Bent ends lean into the missing spans.
    for first, last in ((-2, 4), (9, 15), (17, 21)):
        previous = None
        for i in range(first, last + 1):
            a = i * math.tau / n
            z = top_z(a)
            root = polar(TR - 2 + buckle(a, z), a, z - 3)
            lean = -1 if i == first else 1 if i == last else 0
            tip = root + polar(lean * 26, a + math.pi / 2, 15 if lean else 42)
            rail.prism(root, tip, 3)
            if previous is not None:
                rail.prism(previous[1], tip, 3)
                if not c.lod1:
                    rail.prism(previous[0].lerp(previous[1], 0.5), root.lerp(tip, 0.5), 2)
            previous = (root, tip)
    # collapsed roof: sagging remnant plates hanging from the rim + plates on the floor
    roof = Acc("roof_remnants", c.dark, units_per_tile=192.0)
    rnd = random.Random(9)
    plates = []
    for first, last, drop in ((8, 12, 110), (13, 15, 65), (18, 21, 90), (25, 28, 120), (29, 31, 68)):
        a0, a1 = first * math.tau / n, last * math.tau / n
        # Pin the torn sheets to actual shell vertices. The two above the
        # breaches stay high enough to preserve the through route.
        p0, p1 = [polar(TR - 2 + buckle(a, top_z(a)), a, top_z(a) - 3) for a in (a0, a1)]
        am = (a0 + a1) / 2
        end = polar(158, am, top_z(am) - drop)
        # Shear the free edge within the plate plane, keeping each piece convex.
        p2 = p1.lerp(end, 0.83)
        p3 = p0.lerp(end, 0.56)
        corners = [p0, p1, p2, p3]
        pts = corners + [p - Vector((0, 0, 4)) for p in corners]
        roof.hull(pts)
        ribs.prism(p0, p3, 7)
        ribs.prism(p1, p2, 7)
        if not c.lod1:
            ribs.prism(p0.lerp(p1, 0.5), p3.lerp(p2, 0.5), 5)
        plates.append(pts)
    for k in range(6 if not c.lod1 else 3):  # fallen plates beside the cleared walkway
        a = rnd.uniform(0.6, 2.5) * (1 if k % 2 else -1)
        r = rnd.uniform(140, 280)
        cx, cy = math.cos(a) * r, math.sin(a) * r
        if abs(cy) < 90:
            cy = 90 * (1 if cy >= 0 else -1) + cy
        m = Matrix.Translation((cx, cy, 14)) @ Matrix.Rotation(rnd.uniform(0, 6.28), 4, "Z") @ \
            Matrix.Rotation(math.radians(rnd.uniform(10, 35)), 4, "X")
        pts = box_corners((-48, -30, -1.5), (48, 30, 1.5), m)
        roof.hull(pts)
        plates.append(pts)
    det = Acc("details", c.dark, units_per_tile=64.0)
    treads = Acc("stairs", c.rust, units_per_tile=64.0)
    pad = Acc("stair_pad", c.conc, units_per_tile=128.0)
    build_stairs(c, treads, det, pad, collide, upto=7, fallen=0 if c.lod1 else 3)
    link_all(rust, burnt, roof, ribs, rail, det, treads, pad)
    tank_foundation(c, collide, burnt=True)
    if collide:
        for k, pts in enumerate(plates):
            prop_lib.add_col_hull(f"plate_{k}", pts, surface="metal")


# =============================================================================================
# Oil depot pumps
# =============================================================================================
PIPE_Y = (-24.0, 0.0, 24.0)


def valve_wheel(rim, x, y, z, lod1):
    """Open cast wheel on the vertical stem, small enough for the 24 u pipe spacing."""
    if lod1:
        rim.cyl((x, y, z - 1), (x, y, z + 1), 9, seg=8)
        return
    n = 12
    points = [(x + 9 * math.cos(i * math.tau / n), y + 9 * math.sin(i * math.tau / n), z)
              for i in range(n)]
    for a, b in zip(points, points[1:] + points[:1]):
        rim.prism(a, b, 2.2)
    for i in (0, n // 4):
        rim.prism(points[i], points[i + n // 2], 1.6)
    rim.cyl((x, y, z - 2), (x, y, z + 2), 3, seg=6)


def pump_details(c, acc_pipe, acc_conc, acc_dark, broken=False):
    valves = Acc("valve_wheels", c.m.factor("dublon_oxide_red", (0.73, 0.19, 0.095), rough=0.78))
    steel = Acc("pump_castings", c.steel, units_per_tile=48)
    for side in (1, -1):
        for yi, y in enumerate(PIPE_Y):
            x0, x1 = side * 88, side * 150
            if broken and yi == 1 and side == 1:
                acc_pipe.cyl((x0, y, 18), (x0 + 30, y, 18), 7, seg=10)
                acc_pipe.cyl((x0 + 34, y, 18), (x0 + 60, y + 18, 40), 7, seg=10)  # bent stub
                continue
            if broken and yi == 2 and side == -1:
                acc_pipe.cyl((x0, y, 18), (x0 - 24, y, 18), 7, seg=10)
                acc_pipe.cyl((x0 - 40, y + 6, 6), (x1, y + 10, 8), 7, seg=10)  # fallen section
                continue
            acc_pipe.cyl((x0, y, 18), (x1, y, 18), 7, seg=10 if not c.lod1 else 6)
            # The two outer feeds continue into manifold_brushes in the map.
            if yi == 1:
                acc_pipe.cyl((x1, y, 18), (x1, y, -4), 7, seg=10 if not c.lod1 else 6)
            if not c.lod1:
                for xf in range(int(abs(x0)) + 22, int(abs(x1)), 28):  # clear of plinth faces
                    acc_pipe.cyl((side * xf, y, 18), (side * (xf + 2), y, 18), 9.5, seg=10)
            if not broken or yi != 0:
                xv = side * 123
                acc_dark.cyl((xv - 6, y, 18), (xv + 6, y, 18), 10, seg=6 if c.lod1 else 10)
                steel.cyl((xv, y, 26), (xv, y, 34), 7, 4, seg=6)
                steel.cyl((xv, y, 33), (xv, y, 42), 1.6, seg=5)
                valve_wheel(valves, xv, y, 42, c.lod1)
        for xs in (110, 142):
            obox(acc_conc, (side * xs - 6, -32, 0), (side * xs + 6, 32, 11))
    # pump skids
    for k, x in enumerate((-40.0, 40.0)):
        obox(acc_conc, (x - 22, 62, 0), (x + 22, 92, 10))
        if broken and k == 1:
            m = Matrix.Translation((x + 10, 84, 14)) @ Matrix.Rotation(math.radians(70), 4, "X") @ \
                Matrix.Rotation(math.radians(30), 4, "Z")
            acc_dark.hull([m @ Vector((dx, 10 * math.cos(a), 10 * math.sin(a)))
                           for dx in (-18, 18) for a in (j * math.pi / 4 for j in range(8))])
            continue
        acc_dark.cyl((x - 20, 78, 22), (x + 4, 78, 22), 10, seg=10)  # motor
        acc_pipe.cyl((x + 6, 70, 22), (x + 6, 88, 22), 12, seg=10)  # volute
        acc_pipe.cyl((x + 6, 70, 22), (x + 6, 56, 22), 5, seg=8)  # into the wall
        steel.box((x - 9, 78, 12), (21, 22, 5))
        if not c.lod1:
            for dx in (-17, -12, -7, -2):
                steel.cyl((x + dx, 78, 22), (x + dx + 2, 78, 22), 11, seg=10)
            acc_dark.cyl((x + 6, 87, 22), (x + 6, 91, 22), 8, seg=10)
    link_all(valves, steel)


def pump_vent(c, frame, steel, dark):
    """Raised roof monitor with a folded rain cap. The same unit lands in the wreck."""
    dark.box((0, 0, 8), (76, 30, 18), matrix=frame)
    for side in (-1, 1):
        steel.box((0, side * 10, 19), (88, 22, 3), rot=(-side * 16, 0, 0), matrix=frame)
        if not c.lod1:
            for z in (4, 9, 14):
                steel.box((0, side * 16, z), (74, 3, 4), rot=(side * 25, 0, 0), matrix=frame)
            for x in (-37, 0, 37):
                steel.box((x, side * 17, 8), (3, 4, 17), matrix=frame)


def build_pumps(c: MM, collide):
    house = Acc("house", c.board, units_per_tile=128.0)
    obox(house, (-88, -56, 0), (88, 56, 88))
    roof = Acc("roof", c.conc, units_per_tile=128.0)
    obox(roof, (-96, -64, 88), (96, 64, 96), bevel=0 if c.lod1 else 1.5)
    det = Acc("details", c.dark, units_per_tile=64.0)
    steel = Acc("shutters", c.steel, units_per_tile=48)
    piers = Acc("stained_piers", c.algae, units_per_tile=100)
    for x in (-84, 84):
        for y in (-52, 52):
            piers.box((x, y, 44), (14, 16, 88))
            roof.box((x, y, 81), (18, 20, 10))
    # Leave the middle bay free for the four server objective plates.
    for side in (-1, 1):
        for x in (-54, 54):
            if side == -1 and x < 0:
                continue
            det.box((x, side * 57, 54), (36, 3, 32))
            for z in (37, 71):
                roof.box((x, side * 59, z), (40, 8, 4))
            for z in range(43, 69, 6 if not c.lod1 else 12):
                steel.box((x, side * 60, z), (33, 3, 5), rot=(side * 28, 0, 0))
    det.box((-54, -57, 36), (38, 3, 72))
    steel.box((-54, -59, 35), (32, 2, 69))
    roof.box((-54, -59, 74), (42, 9, 5))
    pump_vent(c, Matrix.Translation((-16, 0, 96)), steel, det)
    for x, y, h in ((57, 30, 122), (65, 4, 112)):
        det.cyl((x, y, 95), (x, y, h), 5)
        steel.cyl((x, y, h), (x, y, h + 5), 10, 3)
    if not c.lod1:
        for z in (10, 58):
            det.box((-66, -61, z), (12, 3, 4))
        det.box((-42, -61, 33), (3, 4, 10))
        for z in (18, 48):
            steel.box((-54, -61, z), (18, 2, 20), bevel=0.8)
        for x in (-86, 86):
            det.box((x, 0, 96), (4, 122, 4))
    pipe = Acc("pipes", c.rust, units_per_tile=64.0)
    conc2 = Acc("plinths", c.conc, units_per_tile=64.0)
    pump_details(c, pipe, conc2, det)
    link_all(house, roof, det, steel, piers, pipe, conc2)
    if collide:
        col_box("house", (-88, -56, 0), (88, 56, 88))
        col_box("roof", (-96, -64, 88), (96, 64, 96))
        for side in (1, -1):
            for yi, y in enumerate(PIPE_Y):
                pts = [(x, y + 7 * math.cos(a), 18 + 7 * math.sin(a)) for x in (side * 88, side * 150)
                       for a in (j * math.pi / 4 for j in range(8))]
                prop_lib.add_col_hull(f"pipe_{side}_{yi}", pts, surface="metal")
        for x in (-40.0, 40.0):
            col_box(f"skid_{int(x)}", (x - 22, 62, 0), (x + 22, 92, 34))
        for side in (1, -1):
            for xs in (110, 142):
                col_box(f"support_{side}_{xs}", (side * xs - 6, -32, 0), (side * xs + 6, 32, 11))


def build_pumps_destroyed(c: MM, collide):
    rnd = random.Random(77)
    walls = Acc("walls", c.board, units_per_tile=96.0)
    scorch = Acc("scorched", c.dark, units_per_tile=96.0)
    steel = Acc("buckled_steel", c.steel, units_per_tile=48)
    rebar = Acc("exposed_rebar", c.rust, units_per_tile=32)
    rub = Acc("rubble", c.rubble, units_per_tile=96.0)
    cols = []
    # Each wall follows one continuous fracture line, lowest at the south breach.
    wall_defs = [((-88, -56), (88, -56), "x", 0.25), ((-88, 56), (88, 56), "x", 0.8),
                 ((-88, -56), (-88, 56), "y", 0.7), ((88, -56), (88, 56), "y", 0.55)]
    for wi, (p0, p1, ax, keep) in enumerate(wall_defs):
        along_x = ax == "x"
        start = p0[0] if along_x else p0[1] + 5
        end = p1[0] if along_x else p1[1] - 5
        ns = int((end - start) // 16)
        prev = 50 * keep
        for k in range(ns):
            h = 58 * keep * rnd.uniform(0.55, 1.15)
            if wi == 0 and 4 <= k <= 7:
                h = rnd.uniform(0, 14)  # blast hole
            h = min(88.0, max(6.0, h))
            u = start + (end - start) * k / ns
            v = start + (end - start) * (k + 1) / ns
            pts = [(t, p0[1] + d, z) if along_x else (p0[0] + d, t, z)
                   for t, top in ((u, prev), (v, h)) for d in (-5, 5) for z in (0, top)]
            walls.hull(pts)
            cols.append(pts)
            if not c.lod1 and h > 18 and k % 2 == 0:
                root = Vector((v, p0[1], h)) if along_x else Vector((p0[0], v, h))
                bend = root + Vector((2, -1, 9))
                rebar.prism(root - Vector((0, 0, 4)), bend, 1.6)
                rebar.prism(bend, bend + Vector((5 if k % 4 else -5, wi * 5 - 8, 6)), 1.6)
            prev = h
    fl = Acc("floor", c.burnt, units_per_tile=96.0)
    obox(fl, (-84, -52, 0), (84, 52, 1))
    # roof: one slab dropped and leaning on the back wall, one cracked piece on the ground
    m1 = Matrix.Translation((-30, 10, 26)) @ Matrix.Rotation(math.radians(15), 4, "X") @ Matrix.Rotation(math.radians(8), 4, "Y")
    slab = [m1 @ Vector((x, y, z)) for z in (-4, 4)
            for x, y in ((-62, -32), (-20, -50), (40, -36), (62, 19), (50, 50), (-62, 50))]
    scorch.hull(slab)
    pump_vent(c, m1 @ Matrix.Translation((-9, 10, 4)) @ Matrix.Rotation(-0.21, 4, "Z"),
              steel, scorch)
    # The blown-out south door is slumped against the sill.
    steel.box((-51, -68, 9), (34, 3, 68), rot=(-76, 0, 23))
    m2 = Matrix.Translation((64, -86, 10)) @ Matrix.Rotation(math.radians(14), 4, "Y") @ Matrix.Rotation(math.radians(20), 4, "Z")
    mbox(walls, (-34, -14, -4), (34, 14, 4), m2)
    roof_pts = [slab, box_corners((-34, -14, -4), (34, 14, 4), m2)]
    rubble_pts = []
    for k in range(14 if not c.lod1 else 7):
        a = rnd.uniform(0, 6.28)
        r = rnd.uniform(20, 140)
        x, y = math.cos(a) * r, math.sin(a) * r * 0.7
        s = rnd.uniform(8, 18)
        rubble_pts.append(chunk(rub, (x, y, s * 0.4), (s, s * 0.8, s * 0.6), 300 + k))
    pipe = Acc("pipes", c.rust, units_per_tile=64.0)
    conc2 = Acc("plinths", c.conc, units_per_tile=64.0)
    det = Acc("details", c.dark, units_per_tile=64.0)
    pump_details(c, pipe, conc2, det, broken=True)
    link_all(walls, scorch, steel, rebar, rub, fl, pipe, conc2, det)
    if collide:
        for k, pts in enumerate(cols):
            prop_lib.add_col_hull(f"wall_{k}", pts)
        for k, pts in enumerate(roof_pts):
            prop_lib.add_col_hull(f"roof_{k}", pts)
        for k, pts in enumerate(rubble_pts):
            prop_lib.add_col_hull(f"rubble_{k}", pts, surface="rubble")
        for x in (-40.0, 40.0):
            col_box(f"plinth_{int(x)}", (x - 22, 62, 0), (x + 22, 92, 10))


# =============================================================================================
# Kuchua bridge span (widened to 336 u total / 284 u clear roadway for tanks, trucks & amtracs)
# =============================================================================================
BRIDGE_HW = 168.0  # +/-168 u -> 336 u total width (parapets 152..168, curbs 142..152, clear deck 284 u)


def span_parts(c, x0, x1, m: Matrix, accs, lod1, cols, tag):
    deck, para, dark = accs
    # parapet face 1.5 u proud of the deck edge, coping 2 u proud of the parapet, so no two
    # materials share a side plane (even once the destroyed halves are tilted)
    parts = [("deck", deck, (x0, -BRIDGE_HW, -24), (x1, BRIDGE_HW, 0)),
             ("para_l", para, (x0, 152, 0), (x1, BRIDGE_HW + 1.5, 32)),
             ("para_r", para, (x0, -(BRIDGE_HW + 1.5), 0), (x1, -152, 32)),
             ("cope_l", deck, (x0, 150, 32), (x1, BRIDGE_HW + 3.5, 36)),
             ("cope_r", deck, (x0, -(BRIDGE_HW + 3.5), 32), (x1, -150, 36)),
             ("curb_l", deck, (x0, 142, 0), (x1, 152, 6)),
             ("curb_r", deck, (x0, -152, 0), (x1, -142, 6))]
    for y in (-112.0, -38.0, 38.0, 112.0):
        parts.append((f"girder_{int(y)}", deck, (x0, y - 10, -60), (x1, y + 10, -24)))
    for name, acc, lo, hi in parts:
        mbox(acc, lo, hi, m)
        if name.startswith(("deck", "para", "curb", "girder")):
            cols.append((f"{tag}_{name}", box_corners(lo, hi, m)))
    if not lod1:
        for x in range(int(x0) + 64, int(x1) - 16, 128):  # pilasters & diaphragms
            for s in (1, -1):
                # pilasters stand 2 u proud of the coping (sides & top), footing buried in the curb
                mbox(para, (x - 6, 146 if s > 0 else -(BRIDGE_HW + 5.5), 2),
                     (x + 6, (BRIDGE_HW + 5.5) if s > 0 else -146, 38), m)
            mbox(deck, (x - 4, -124, -50), (x + 4, 124, -24), m)
        for x in range(int(x0) + 128, int(x1), 256):  # expansion joints
            mbox(dark, (x - 2, -140, -2), (x + 2, 140, 1.5), m)
        for x in range(int(x0) + 32, int(x1), 64):  # scuppers
            for s in (1, -1):
                mbox(dark, (x - 4, 167.0 if s > 0 else -171.0, 2),
                     (x + 4, 171.0 if s > 0 else -167.0, 8), m)


def build_bridge(c: MM, collide):
    deck = Acc("deck", c.conc, units_per_tile=192.0)
    para = Acc("parapets", c.board, units_per_tile=128.0)
    dark = Acc("details", c.dark, units_per_tile=64.0)
    cols = []
    span_parts(c, -512, 512, Matrix.Identity(4), (deck, para, dark), c.lod1, cols, "span")
    link_all(deck, para, dark)
    if collide:
        col_box("deck", (-512, -BRIDGE_HW, -24), (512, BRIDGE_HW, 0))
        col_box("parapet_l", (-512, 152, 0), (512, BRIDGE_HW + 1.5, 36))
        col_box("parapet_r", (-512, -(BRIDGE_HW + 1.5), 0), (512, -152, 36))
        col_box("curb_l", (-512, 142, 0), (512, 152, 6))
        col_box("curb_r", (-512, -152, 0), (512, -142, 6))
        for y in (-112.0, -38.0, 38.0, 112.0):
            col_box(f"girder_{int(y)}", (-512, y - 10, -60), (512, y + 10, -24))


def build_bridge_destroyed(c: MM, collide):
    deck = Acc("deck", c.conc, units_per_tile=192.0)
    para = Acc("parapets", c.board, units_per_tile=128.0)
    dark = Acc("details", c.dark, units_per_tile=64.0)
    rub = Acc("rubble", c.rubble, units_per_tile=96.0)
    K.engineer_cases(c.m, [(-490, 100, 0), (490, 100, 0)], c.lod1)
    cols = []
    aL, aR = math.radians(20.5), math.radians(22.0)
    mL = Matrix.Translation((-512, 0, 0)) @ Matrix.Rotation(aL, 4, "Y") @ Matrix.Translation((512, 0, 0))
    mR = Matrix.Translation((512, 0, 0)) @ Matrix.Rotation(-aR, 4, "Y") @ Matrix.Translation((-512, 0, 0))
    span_parts(c, -512, -96, mL, (deck, para, dark), c.lod1, cols, "left")
    span_parts(c, 128, 512, mR, (deck, para, dark), c.lod1, cols, "right")
    # Visible engineer construction-site crate stacks & steel girders on BOTH abutment lips
    # so players immediately spot where to use pliers to construct the bridge span!
    id4 = Matrix.Identity(4)
    for sx in (-1, 1):
        cx0 = sx * 512 - (44 if sx > 0 else 0)
        cx1 = sx * 512 + (0 if sx > 0 else 44)
        # Level sleepers support the cases over the drooping slab.
        mbox(dark, (cx0 + 1, 74, -16), (cx1 - 1, 126, 0), id4)
        mbox(dark, (cx0, -124, 0), (cx1, -68, 16), id4)
        mbox(para, (cx0 + 6, -118, 16), (cx1 - 6, -74, 28), id4)
        cols.append((f"crate_{'e' if sx > 0 else 'w'}", box_corners((cx0, 72, 0), (cx1, 128, 50), id4)))
        cols.append((f"beam_{'e' if sx > 0 else 'w'}", box_corners((cx0, -124, 0), (cx1, -68, 28), id4)))
    rnd = random.Random(41)
    chunks = []
    # jagged broken ends + rebar
    for m, xe, sgn in ((mL, -96, 1), (mR, 128, -1)):
        for k in range(6 if not c.lod1 else 2):
            y = -135 + 54 * k + rnd.uniform(-8, 8)
            p = m @ Vector((xe + sgn * rnd.uniform(4, 16), y, -12))
            chunks.append(chunk(deck, p, (16, 14, 14), 500 + k + xe))
        if not c.lod1:
            for k in range(14):
                y = -144 + 22 * k
                p0 = m @ Vector((xe, y, -8))
                p1 = m @ Vector((xe + sgn * rnd.uniform(14, 30), y + rnd.uniform(-6, 6), rnd.uniform(-20, 8)))
                dark.prism(p0, p1, 1.6)
    # collapsed centre span slabs on the bay bed
    for k in range(7 if not c.lod1 else 4):
        x = rnd.uniform(-60, 100)
        y = rnd.uniform(-75, 75)
        m = Matrix.Translation((x, y, -186 + rnd.uniform(0, 10))) @ Matrix.Rotation(rnd.uniform(0, 3), 4, "Z") @ \
            Matrix.Rotation(math.radians(rnd.uniform(-14, 14)), 4, "X") @ Matrix.Rotation(math.radians(rnd.uniform(-10, 10)), 4, "Y")
        lo, hi = (-rnd.uniform(30, 56), -rnd.uniform(24, 44), -12), (rnd.uniform(30, 56), rnd.uniform(24, 44), 12)
        mbox(rub if k % 2 else deck, lo, hi, m)
        chunks.append(box_corners(lo, hi, m))
    link_all(deck, para, dark, rub)
    if collide:
        for name, pts in cols:
            prop_lib.add_col_hull(name, pts)
        for k, pts in enumerate(chunks):
            prop_lib.add_col_hull(f"rubble_{k}", pts, surface="rubble")


# =============================================================================================
# AA gun revetment
# =============================================================================================
RV_IN, RV_OUT, RV_FLOOR, RV_TOP = 128.0, 160.0, -16.0, 48.0
NICHE_ANG = (25, 75, 125, -25, -75, -125)
GAP = math.radians(22.5)


def rv_profile(niche=False):
    if not niche:
        return [(RV_IN, RV_FLOOR), (RV_OUT, RV_FLOOR), (RV_OUT, RV_TOP - 4), (RV_OUT - 4, RV_TOP),
                (RV_IN + 6, RV_TOP), (RV_IN, RV_TOP - 6)]
    return None


def build_revetment(c: MM, collide):
    wall = Acc("ring_wall", c.algae, units_per_tile=128.0)
    nw = math.radians(6.5)  # niche half-angle (~28 u)
    spans = []
    a = -math.pi + GAP
    end = math.pi - GAP
    niches = sorted(math.radians(n) for n in NICHE_ANG)
    edges = [a]
    for n in niches:
        edges += [n - nw, n + nw]
    edges.append(end)
    for k in range(len(edges) - 1):
        spans.append((edges[k], edges[k + 1], k % 2 == 1))
    full = rv_profile()
    for (a0, a1, is_niche) in spans:
        steps = max(1, int((a1 - a0) / math.radians(7.5 if not c.lod1 else 15)))
        if not is_niche:
            revolve(wall, full, a0, a1, steps)
            if collide:
                ks = max(1, int((a1 - a0) / math.radians(15)))
                for j in range(ks):
                    b0 = a0 + (a1 - a0) * j / ks
                    b1 = a0 + (a1 - a0) * (j + 1) / ks
                    col_revolve(f"wall_{math.degrees(b0):.0f}", full, b0, b1)
        else:
            lower = [(RV_IN, RV_FLOOR), (RV_OUT, RV_FLOOR), (RV_OUT, -8.0), (RV_IN, -8.0)]
            back = [(RV_IN + 14, -8.0), (RV_OUT, -8.0), (RV_OUT, 20.0), (RV_IN + 14, 20.0)]
            upper = [(RV_IN, 20.0), (RV_OUT, 20.0), (RV_OUT, RV_TOP - 4), (RV_OUT - 4, RV_TOP),
                     (RV_IN + 6, RV_TOP), (RV_IN, RV_TOP - 6)]
            for nm, prof in (("lo", lower), ("back", back), ("up", upper)):
                revolve(wall, prof, a0, a1, 1)
                if collide:
                    col_revolve(f"niche_{math.degrees(a0):.0f}_{nm}", prof, a0, a1)
    floor = Acc("pit_floor", c.conc, units_per_tile=128.0)
    revolve(floor, [(0.0, RV_FLOOR - 8), (RV_IN + 2, RV_FLOOR - 8), (RV_IN + 2, RV_FLOOR), (0.0, RV_FLOOR)],
            0, 2 * math.pi, 24 if not c.lod1 else 12, caps=False)
    # rear entry ramp through the gap (-X), ground z = 0 at the outer face down to the pit floor
    ramp_pts = [Vector((x, y, z)) for (x, z) in ((-RV_OUT - 2, 0.0), (-RV_IN + 14, RV_FLOOR))
                for y in (-44.0, 44.0)] + \
               [Vector((x, y, RV_FLOOR - 8)) for x in (-RV_OUT - 2, -RV_IN + 14) for y in (-44.0, 44.0)]
    floor.hull(ramp_pts)
    ring = Acc("gun_ring", c.rust, units_per_tile=48.0)
    revolve(ring, [(40.0, RV_FLOOR), (50.0, RV_FLOOR), (50.0, RV_FLOOR + 4), (40.0, RV_FLOOR + 4)],
            0, 2 * math.pi, 32 if not c.lod1 else 16, caps=False)
    if not c.lod1:
        for k in range(24):  # holding-down bolts
            a = 2 * math.pi * k / 24
            ring.cyl((math.cos(a) * 45, math.sin(a) * 45, RV_FLOOR + 4), (math.cos(a) * 45, math.sin(a) * 45, RV_FLOOR + 6), 1.4, seg=6)
        sh = Acc("shells", c.steel, units_per_tile=32.0)  # ready rounds in two niches
        for n in (NICHE_ANG[0], NICHE_ANG[4]):
            a = math.radians(n)
            for j in range(3):
                off = (j - 1) * 7
                p = Vector((math.cos(a) * (RV_IN + 8) - math.sin(a) * off, math.sin(a) * (RV_IN + 8) + math.cos(a) * off, -9))
                sh.cyl(p, p + Vector((0, 0, 21)), 2.4, seg=8)  # base sunk 1 u into the niche sill
        link_all(sh)
    link_all(wall, floor, ring)
    if collide:
        pts = []
        for k in range(16):
            a = 2 * math.pi * k / 16
            pts += [(math.cos(a) * (RV_IN + 2), math.sin(a) * (RV_IN + 2), z) for z in (RV_FLOOR - 8, RV_FLOOR)]
        prop_lib.add_col_hull("pit_floor", pts)
        prop_lib.add_col_hull("entry_ramp", [tuple(p) for p in ramp_pts])


# =============================================================================================
# Type 89 12.7 cm twin gun
# =============================================================================================
G_TRUN = Vector((0.0, 0.0, 62.0))
G_ELEV = math.radians(18.0)


def build_gun89(c: MM, collide):
    steel = Acc("mount", c.steel, units_per_tile=64.0)
    dark = Acc("ordnance", c.dark, units_per_tile=48.0)
    seg = 10 if c.lod1 else 20
    steel.cyl((0, 0, 0), (0, 0, 4), 44, seg=seg)  # base flange
    steel.cyl((0, 0, 4), (0, 0, 24), 34, 30, seg=seg)  # pedestal drum
    obox(steel, (-46, -30, 24), (22, 30, 50))  # carriage deck
    for s in (1, -1):  # trunnion cheeks
        obox(steel, (-24, s * 22 - 4, 40), (18, s * 22 + 4, 74))
    # shield: curved hood open at the rear, wide embrasure for the barrels
    shield = Acc("shield", c.steel, units_per_tile=64.0)
    R_in, R_out = 58.0, 60.0
    na = 10 if c.lod1 else 20
    a_lim = math.radians(105)
    emb = math.radians(24)
    shield_cols = []
    for k in range(na):
        a0 = -a_lim + 2 * a_lim * k / na
        a1 = -a_lim + 2 * a_lim * (k + 1) / na
        am = (a0 + a1) / 2
        z0 = 20.0
        z_hi = 100.0
        if abs(am) < emb:
            z_hi = 58.0
        pts = cyl_uv_wall(shield, R_out, R_out - R_in, a0, a1, [(z0, z0), (z_hi, z_hi)], top=True, bottom=True,
                          caps=(k == 0 or k == na - 1))
        shield_cols.append(pts)
    # roof plate over the hood (annular sector) leaving the embrasure open
    for (a0, a1) in ((-a_lim, -emb), (emb, a_lim)):
        n = 4 if c.lod1 else 8
        for k in range(n):
            b0 = a0 + (a1 - a0) * k / n
            b1 = a0 + (a1 - a0) * (k + 1) / n
            pts = [Vector((math.cos(b) * r, math.sin(b) * r, z)) for b in (b0, b1) for r in (22.0, R_out) for z in (98.0, 101.0)]
            shield.hull(pts)
            shield_cols.append(pts)
    if not c.lod1:
        for k in range(9):  # external vertical ribs
            a = -a_lim + 2 * a_lim * (k + 0.5) / 9
            if abs(a) < emb:
                continue
            shield.box((math.cos(a) * (R_out + 1.5), math.sin(a) * (R_out + 1.5), 60), (3, 3, 78),
                       rot=(0, 0, math.degrees(a)))
    # twin barrels at y +-14, elevated 18 deg
    d = Vector((math.cos(G_ELEV), 0, math.sin(G_ELEV)))
    barrels = []
    for y in (-14.0, 14.0):
        base = G_TRUN + Vector((0, y, 0))
        breech0 = base - d * 40
        muzzle = base + d * 116
        dark.cyl(breech0, base + d * 6, 9, seg=seg)  # breech ring / slide
        dark.cyl(base + d * 6, base + d * 40, 6, 5, seg=seg)
        dark.cyl(base + d * 40, muzzle, 4.6, 3.8, seg=seg)
        dark.cyl(muzzle - d * 4, muzzle, 4.6, seg=seg)
        if not c.lod1:
            dark.cyl(base + d * 6 + Vector((0, 0, 9)), base + d * 50 + Vector((0, 0, 9)), 3.2, seg=10)  # recoil cylinder
        barrels.append((breech0, muzzle))
    if not c.lod1:
        for s in (1, -1):  # elevation / training handwheels
            dark.cyl((-10, s * 44, 52), (-10, s * 47, 52), 9, seg=14)
            dark.cyl((-10, s * 30, 52), (-10, s * 44, 52), 1.4, seg=6)
        obox(dark, (-44, -24, 50), (-30, -8, 64))  # fuze setter
        obox(steel, (-62, -20, 24), (-44, 20, 30))  # loading platform step
        for s in (1, -1):  # sight periscopes on the hood
            dark.cyl((30, s * 30, 100), (30, s * 30, 112), 3, seg=8)
            obox(dark, (26, s * 30 - 4, 110), (36, s * 30 + 4, 116))
        obox(steel, (-58, -50, 4), (-40, -32, 34))  # layer's seat post
        obox(steel, (-58, 32, 4), (-40, 50, 34))
    link_all(steel, shield, dark)
    if collide:
        pts = []
        for k in range(12):
            a = 2 * math.pi * k / 12
            pts += [(math.cos(a) * 44, math.sin(a) * 44, 0.0), (math.cos(a) * 34, math.sin(a) * 34, 24.0)]
        prop_lib.add_col_hull("pedestal", pts, surface="metal")
        col_box("carriage", (-46, -30, 24), (22, 30, 74), surface="metal")
        for k in range(0, len(shield_cols), 2):
            grp = [p for g in shield_cols[k:k + 2] for p in g]
            prop_lib.add_col_hull(f"shield_{k}", grp[:64], surface="metal")
        for k, (b0, m) in enumerate(barrels):
            pts = []
            for p, r in ((b0, 9.0), (m, 4.6)):
                for j in range(8):
                    a = 2 * math.pi * j / 8
                    pts.append(p + Vector((-math.sin(G_ELEV) * math.cos(a) * r, math.sin(a) * r, math.cos(G_ELEV) * math.cos(a) * r)))
            prop_lib.add_col_hull(f"barrel_{k}", pts, surface="metal")


# =============================================================================================
# AA fire control
# =============================================================================================
FC_R, FC_T, FC_H = 112.0, 14.0, 48.0
MAST = Vector((-84.0, 44.0, 0.0))


def oct_pts(r, k):
    a = math.radians(22.5 + 45 * k)
    return Vector((math.cos(a) * r, math.sin(a) * r, 0))


def fc_side(k, frac0=0.0, frac1=1.0, h0=FC_H, h1=FC_H):
    ri = FC_R - FC_T / math.cos(math.radians(22.5))
    o0, o1, i0, i1 = oct_pts(FC_R, k), oct_pts(FC_R, k + 1), oct_pts(ri, k), oct_pts(ri, k + 1)
    oa, ob = o0.lerp(o1, frac0), o0.lerp(o1, frac1)
    ia, ib = i0.lerp(i1, frac0), i0.lerp(i1, frac1)
    return [oa, ob, ia, ib, oa + Vector((0, 0, h0)), ob + Vector((0, 0, h1)), ia + Vector((0, 0, h0)), ib + Vector((0, 0, h1))]


def build_fire_control(c: MM, collide, destroyed=False):
    rnd = random.Random(61)
    wall = Acc("pit_walls", c.burnt if destroyed else c.algae, units_per_tile=128.0)
    scorch = Acc("scorched", c.dark, units_per_tile=96.0)
    rub = Acc("rubble", c.rubble, units_per_tile=96.0)
    sides = []
    for k in range(8):
        if destroyed:
            # Break the silhouette on every approach, including the rear of the pit.
            count = 2 if c.lod1 else 4
            for j in range(count):
                h = 38 if k in (2, 4, 6) else 24
                sides.append(fc_side(k, j / count, (j + 1) / count,
                                     rnd.uniform(8, h), rnd.uniform(8, h)))
            continue
        mid_a = 22.5 + 45 * k + 22.5
        if abs(((mid_a + 180) % 360) - 360) < 1 or abs(mid_a - 180) < 1:  # rear (-X) side: entry gap
            sides += [fc_side(k, 0.0, 0.32), fc_side(k, 0.68, 1.0)]
        else:
            sides.append(fc_side(k))
    for pts in sides:
        wall.hull(pts)
    fl = Acc("floor", c.burnt if destroyed else c.conc, units_per_tile=128.0)
    fl.hull([oct_pts(FC_R, k) + Vector((0, 0, z)) for k in range(8) for z in (-8.0, 0.0)])
    st = Acc("instrument", c.steel, units_per_tile=48.0)
    dk = Acc("dark", c.dark, units_per_tile=48.0)
    conc = Acc("pedestal", c.conc, units_per_tile=64.0)
    extra_cols = []
    if not destroyed:
        conc.cyl((0, 0, -2), (0, 0, 40), 16, seg=12)  # bases sunk 2 u into the floor slab
        st.cyl((0, 0, 40), (0, 0, 58), 6, seg=10)
        obox(st, (-8, -8, 56), (8, 8, 62))  # yoke
        st.cyl((0, -74, 68), (0, 74, 68), 5, seg=12)  # rangefinder tube
        for s in (1, -1):
            obox(st, (-7, s * 74 - 6, 60), (7, s * 74 + 6, 76))  # end prisms
            dk.box((7.5, s * 74, 68), (2, 8, 8))  # objective windows (1.5 u proud of the prisms)
        obox(st, (-13, -11, 60), (13, 11, 78))  # centre body
        for s in (1, -1):
            dk.cyl((-13, s * 5, 70), (-22, s * 5, 70), 2.0, seg=8)  # eyepieces
        dk.cyl((-6, 12, 62), (-6, 22, 62), 1.5, seg=6)
        dk.cyl((-6, 22, 58), (-6, 22, 66), 4, seg=10)  # hand crank
        mast_top = MAST + Vector((0, 0, 200))
        dk.cyl(MAST - Vector((0, 0, 2)), mast_top, 3.0, 2.2, seg=8)
        dk.prism(MAST + Vector((0, -30, 184)), MAST + Vector((0, 30, 184)), 2.0)
        if not c.lod1:
            for p in (oct_pts(FC_R - 6, 2), oct_pts(FC_R - 6, 5), oct_pts(FC_R - 6, 7)):
                dk.prism(MAST + Vector((0, 0, 194)), p + Vector((0, 0, FC_H)), 0.5)
            obox(dk, (-96, -20, 24), (-90, -4, 40))  # telephone box
            obox(st, (40, -70, -2), (64, -40, 28))  # plotting table
        if collide:
            tube_pts = [(5 * math.cos(a), y, 68 + 5 * math.sin(a)) for y in (-80, 80) for a in (j * math.pi / 4 for j in range(8))]
            extra_cols += [("rangefinder_tube", tube_pts, "metal"),
                           ("rangefinder_body", [(x, y, z) for x in (-13, 13) for y in (-11, 11) for z in (60, 78)], "metal"),
                           ("pedestal", [(math.cos(a) * 16, math.sin(a) * 16, z) for a in (j * math.pi / 4 for j in range(8)) for z in (0, 58)], ""),
                           ("mast", [(MAST.x + math.cos(a) * 3, MAST.y + math.sin(a) * 3, z) for a in (j * math.pi / 3 for j in range(6)) for z in (0, 200)], "metal")]
    else:
        conc.hull([(math.cos(a) * 16, math.sin(a) * 16, 0) for a in (j * math.pi / 4 for j in range(8))] +
                  [(math.cos(a) * 15, math.sin(a) * 15, 22 + 10 * K.hash01(j)) for j, a in enumerate(j * math.pi / 4 for j in range(8))])
        # rangefinder wreck on the floor: two bent tube halves and the tilted centre body
        for (p0, p1) in (((-40, -60, 8), (10, -6, 14)), ((20, 20, 6), (60, 88, 10))):
            st.cyl(p0, p1, 5, seg=10)
            dd = (Vector(p1) - Vector(p0)).normalized()
            n1 = dd.cross(Vector((0, 0, 1))).normalized()
            n2 = dd.cross(n1)
            extra_cols.append((f"tube_{p0[0]}", [Vector(p) + (n1 * math.cos(a) + n2 * math.sin(a)) * 5 for p in (p0, p1)
                                                 for a in (j * math.pi / 4 for j in range(8))], "metal"))
        m = Matrix.Translation((14, 4, 10)) @ Matrix.Rotation(0.5, 4, "Z") @ Matrix.Rotation(0.6, 4, "X")
        mbox(scorch, (-13, -11, -9), (13, 11, 9), m)
        extra_cols.append(("body", box_corners((-13, -11, -9), (13, 11, 9), m), "metal"))
        # snapped mast: stub + fallen upper section across the pit
        dk.cyl(MAST - Vector((0, 0, 2)), MAST + Vector((0, 0, 70)), 3.0, seg=8)
        top = MAST + Vector((0, 0, 70))
        far = Vector((52, -64, 6))
        dk.cyl(top, far, 2.6, seg=8)
        extra_cols.append(("mast_stub", [(MAST.x + math.cos(a) * 3, MAST.y + math.sin(a) * 3, z) for a in (j * math.pi / 3 for j in range(6)) for z in (0, 70)], "metal"))
        d = (far - top).normalized()
        nrm = d.cross(Vector((0, 0, 1))).normalized()
        b = d.cross(nrm)
        extra_cols.append(("mast_fallen", [p + (nrm * math.cos(a) + b * math.sin(a)) * 2.6 for p in (top, far)
                                           for a in (j * math.pi / 3 for j in range(6))], "metal"))
        for k in range(12 if not c.lod1 else 6):
            a = rnd.uniform(0, math.tau)
            r = rnd.uniform(70, 130)
            s = rnd.uniform(8, 16)
            extra_cols.append((f"rubble_{k}", chunk(rub, (math.cos(a) * r, math.sin(a) * r, s * 0.4), (s, s, s * 0.6), 700 + k), "rubble"))
    link_all(wall, fl, st, dk, conc, scorch, rub)
    if collide:
        for k, pts in enumerate(sides):
            prop_lib.add_col_hull(f"wall_{k}", pts)
        prop_lib.add_col_hull("floor", [oct_pts(FC_R, k) + Vector((0, 0, z)) for k in range(8) for z in (-8.0, 0.0)])
        for name, pts, surf in extra_cols:
            prop_lib.add_col_hull(name, pts, surface=surf)


# =============================================================================================
# IJN pillbox (+6 u raised floor & -24 u solid foundation skirt -> zero terrain Z-fight/poke!)
# =============================================================================================
PB_FL = 6.0
PB_DOOR = 112.0
PB_CEILING = PB_DOOR + 8.0


def pillbox_boxes():
    """(label, lo, hi) solid pieces: walls split around slits and the door, shelves."""
    W, I, F, R0 = 72.0, 54.0, PB_FL, PB_FL + PB_CEILING
    b = [
        # +X wall (slit y -32..32, z F+48..F+66)
        ("px_a", (I, -W, F), (W, -32, R0)), ("px_b", (I, 32, F), (W, W, R0)),
        ("px_low", (I, -32, F), (W, 32, F + 48)), ("px_top", (I, -32, F + 66), (W, 32, R0)),
        # +Y wall (slit x -10..54)
        ("py_a", (-I, I, F), (-10, W, R0)), ("py_low", (-10, I, F), (I, W, F + 48)),
        ("py_top", (-10, I, F + 66), (I, W, R0)),
        # Centered, straight approach even with the player box at 45 degrees to the door.
        ("nx_a", (-W, -W, F), (-I, -40, R0)), ("nx_b", (-W, 40, F), (-I, W, R0)),
        ("nx_lintel", (-W, -40, F + PB_DOOR), (-I, 40, R0)),
        ("ny", (-I, -W, F), (I, -I, R0)),
        # MG shelves under the slits
        ("shelf_x", (40, -34, F + 40), (I, 34, F + 46)), ("shelf_y", (-8, 40, F + 40), (I, I, F + 46)),
    ]
    return b


def build_pillbox(c: MM, collide):
    F = PB_FL
    walls = Acc("walls", c.algae, units_per_tile=128.0)
    inner = Acc("interior", c.conc, units_per_tile=128.0)
    # Solid concrete foundation plinth (-24..+6 u) so pillbox seals sloped bluffs & never Z-fights terrain
    obox(inner, (-72, -72, -24), (72, 72, F))
    for label, lo, hi in pillbox_boxes():
        obox(inner if label.startswith("shelf") else walls, lo, hi)
    ceiling = F + PB_CEILING
    roof_pts = [Vector((x, y, ceiling)) for x in (-72, 72) for y in (-72, 72)] + \
               [Vector((x, y, ceiling + 10)) for x in (-72, 72) for y in (-72, 72)] + \
               [Vector((x, y, ceiling + 18)) for x in (-60, 60) for y in (-60, 60)]
    walls.hull(roof_pts)
    if not c.lod1:
        det = Acc("details", c.dark, units_per_tile=48.0)
        # splayed embrasure frames on the outer faces
        for (p, axis) in (((72, 0, F + 57), "x"), ((-1, 72, F + 57), "y")):
            for s in (1, -1):
                if axis == "x":
                    walls.hull([(72, s * 32, F + 48), (72, s * 32, F + 66), (73.5, s * 40, F + 44), (73.5, s * 40, F + 70),
                                (72, s * 34, F + 48), (72, s * 34, F + 66)])
                else:
                    walls.hull([(22 + s * 32, 72, F + 48), (22 + s * 32, 72, F + 66), (22 + s * 40, 73.5, F + 44),
                                (22 + s * 40, 73.5, F + 70), (22 + s * 34, 72, F + 48), (22 + s * 34, 72, F + 66)])
            if axis == "x":
                walls.hull([(72, -40, F + 66), (72, 40, F + 66), (73.5, -40, F + 70), (73.5, 40, F + 70), (72, -40, F + 68), (72, 40, F + 68)])
            else:
                walls.hull([(-18, 72, F + 66), (62, 72, F + 66), (-18, 73.5, F + 70), (62, 73.5, F + 70), (-18, 72, F + 68), (62, 72, F + 68)])
        # Trim stays outside the clear opening.
        lintel = F + PB_DOOR
        for y in (-44, 40):
            obox(det, (-74, y, F), (-72, y + 4, lintel))
        obox(det, (-74, -44, lintel), (-72, 44, lintel + 4))
        for y in (-20.0, 20.0):  # MG pintle sockets on the shelf
            det.cyl((47, y, F + 46), (47, y, F + 50), 2.5, seg=8)
        det.cyl((0, 0, ceiling - 2), (0, 0, ceiling + 1), 6, seg=10)  # vent collar, 2 u proud of the ceiling
        link_all(det)
    link_all(walls, inner)
    if collide:
        col_box("floor_plinth", (-72, -72, -24), (72, 72, F))
        for label, lo, hi in pillbox_boxes():
            col_box(label, lo, hi)
        prop_lib.add_col_hull("roof", [tuple(p) for p in roof_pts])


def build_seawall_gate(c: MM, collide):
    """The pier stumps and torn gate replace this assembly after the breach."""
    piers = Acc("piers", c.algae, units_per_tile=128)
    coping = Acc("coping", c.board, units_per_tile=96)
    leaves = Acc("leaves", c.dark, units_per_tile=96)
    straps = Acc("straps", c.rust, units_per_tile=64)
    hardware = Acc("hardware", c.steel, units_per_tile=48) if not c.lod1 else None
    obox(coping, (-128, -32, 0), (128, 32, 10))
    # Recess the centre joint without leaving daylight through the solid gate.
    obox(leaves, (-2, -20, 10), (2, 20, 120))
    for side in (-1, 1):
        piers.hull([(side * x, sy * depth, z)
                    for z, edge, depth in [(10, 126, 31), (116, 120, 28)]
                    for x in (80, edge) for sy in (-1, 1)])
        coping.hull([(side * x, sy * depth, z)
                     for z, lo, hi, depth in [(116, 78, 122, 31), (120, 78, 122, 31),
                                              (128, 84, 116, 25)]
                     for x in (lo, hi) for sy in (-1, 1)])
        obox(leaves, (side, -23, 10), (side * 80, 23, 122), bevel=0 if c.lod1 else 1)
        for face in (-1, 1):
            for z in (26, 104):
                straps.box((side * 42, face * 24, z), (74, 3, 9))
                if hardware is not None:
                    hardware.cyl((side * 78, face * 25, z - 10),
                                 (side * 78, face * 25, z + 10), 4, seg=8)
                    for x in (20, 36, 52, 68):
                        hardware.cyl((side * x, face * 25, z),
                                     (side * x, face * 27.5, z), 1.7, seg=6)
            straps.prism((side * 10, face * 27, 23), (side * 70, face * 27, 107), 6)
    for face in (-1, 1):
        leaves.box((0, face * 25, 65), (38, 7, 42))  # stand-off behind the centre sign
    link_all(piers, coping, leaves, straps, hardware)
    if collide:
        col_box("gate", (-128, -32, 0), (128, 32, 128))


# =============================================================================================
# These wrecks dress traversable floors. The other two keep their existing
# server-side rubble boxes, just as they did before the target markings.
DEBRIS = {
    "harbor_seawall_gate_wreck": (partial(objectives.broken_gate, harbor=True),
        (284, 96, 40), "Broken seawall piers and twisted steel leaves flanking a clear breach."),
    "causeway_gatehouse_destroyed": (partial(objectives.broken_gate, harbor=False),
        (316, 96, 36), "Shattered gatehouse footings with the roadway open between them."),
    "comms_sluice_valve_destroyed": (objectives.broken_sluice, (132, 96, 24),
        "Severed pipe ends and the fallen handwheel of the flooded gallery."),
    "roro_hq_pillars_destroyed": (partial(objectives.broken_concrete, bunker=False),
        (152, 152, 24), "Shattered pillar bases with exposed bent steel."),
    "citadel_bulkhead_destroyed": (partial(objectives.broken_concrete, bunker=True),
        (152, 184, 24), "Bunker doors knocked flat amid fragments of the vault."),
    "hospital_rail_depot_wreck": (objectives.broken_depot, (228, 160, 24),
        "Blackened boards, buckled straps and scattered rails."),
}

PROPS = {
    **DEBRIS,
    "comms_sluice_valve": (objectives.sluice, (98, 64, 96),
        "Tunnel sluice housing with a red handwheel and paired return pipes."),
    "causeway_gatehouse": (objectives.gatehouse, (288, 64, 134),
        "Stone gatehouse with battered jambs and a banded steel gate across the road."),
    "roro_hq_pillars": (objectives.pillars, (132, 132, 120),
        "Four tapered War Room supports bound together by steel hoops."),
    "citadel_bulkhead": (objectives.bulkhead, (132, 160, 114),
        "Armoured double doors set in the concrete vault of the Citadel gallery."),
    "hospital_rail_depot": (objectives.rail_depot, (196, 126, 101),
        "Two tiers of banded timber freight cases on a short length of track."),
    "harbor_seawall_gate": (build_seawall_gate, (256, 64, 128),
        "Dublon Harbor floodgate with tapered concrete piers, paired steel leaves and diagonal braces. Broad faces along +/-Y."),
    "oil_tank_10000t": (build_oil_tank, (768, 768, 278),
        "Riveted 10,000-ton steel fuel-oil tank with a staff gauge, riser, gate valves, ribbed conical roof, access hatches and hooded breather. Climbable 56 u wide helical stairway with concrete entry pad, 13 x 15.2 u risers, 80 x 70 u roof landing and 36 u handrails."),
    "oil_tank_10000t_damaged": (build_oil_tank_damaged, (768, 768, 264),
        "Bomb-buckled 10,000-ton oil tank with torn roof plates, bent guardrails, scorched courses and burnt floor. Broken 56 u wide stair with 7 climbable treads and two walk-through breaches on the X axis."),
    "oil_depot_pumps": (build_pumps, (320, 192, 128),
        "Concrete fuel manifold pump house (core inside solid_boxes -96 -64 0 96 64 96) with stained piers, louvered bays, raised roof monitor, three-pipe manifold with red gate valves and twin pumps."),
    "oil_depot_pumps_destroyed": (lambda c, collide: build_pumps_destroyed(c, collide), (320, 192, 128),
        "Blasted pump house: fractured walls with exposed rebar, slumped steel door, collapsed roof monitor, ruptured manifold and overturned pump."),
    "kuchua_bridge_span": (build_bridge, (1024, 224, 96),
        "Kuchua Causeway centre span: concrete deck (top z = 0), board-formed parapets with coping and pilasters, curbs, three girders with diaphragms, expansion joints and scuppers."),
    "kuchua_bridge_span_destroyed": (build_bridge_destroyed, (1024, 339, 260),
        "Demolished Kuchua span: both halves hinged at the abutments drooping into the bay, jagged ends with rebar, collapsed slabs on the bay bed and marked construction cases at both ends."),
    "aa_gun_revetment": (build_revetment, (320, 320, 72),
        "Circular concrete 12.7 cm AA gun revetment: algae-stained ring wall with chamfered coping, six recessed ready-ammunition niches, sunken pit floor with a bolted steel gun ring, rear entry ramp."),
    "gun_type89_127mm": (build_gun89, (224, 128, 128),
        "Twin 12.7 cm/40 Type 89 dual-purpose naval gun mount: pedestal, carriage, curved ribbed shield hood with embrasure, twin barrels with recoil cylinders, handwheels, fuze setter, sights."),
    "aa_fire_control": (lambda c, collide: build_fire_control(c, collide, False), (224, 224, 200),
        "Octagonal concrete fire-control lookout pit with a twin-arm stereoscopic rangefinder on a pedestal, comms mast with yard and guys, telephone box and plotting table."),
    "aa_fire_control_destroyed": (lambda c, collide: build_fire_control(c, collide, True), (224, 224, 90),
        "Wrecked fire-control pit: shattered scorched walls, broken pedestal, rangefinder wreckage on the burnt floor, snapped mast lying across the pit, rubble."),
    "ijn_pillbox": (build_pillbox, (144, 144, 144),
        "Shoreline concrete MG casemate: 18 u algae-stained walls, chamfered roof slab, two 64 x 18 firing slits (z 48..66) with splayed frames on +X and +Y, MG shelves, 80 x 112 rear doorway."),
}

PROP_TOML = """# Dublon Island military prop. Built by ../build_military.py (Blender) into
# src/models/dublonisland/props/{name}.glb (+ _lod1.glb). See the script docstring for alignment.

[prop]
map = "dublonisland"
name = "{name}"
category = "military"
solid = {solid}
has_lod1 = true
wind_sway = false
dimensions_et = [{dx:.1f}, {dy:.1f}, {dz:.1f}]
forward_axis = "+X"
description = "{desc}"

[[material]]
slot = "concrete"
source = "vfs"
vfs_path = "{conc}"

[[material]]
slot = "concrete_board"
source = "vfs"
vfs_path = "{board}"

[[material]]
slot = "rusty_steel"
source = "vfs"
vfs_path = "{rust}"

[[material]]
slot = "painted_steel"
source = "vfs"
vfs_path = "{steel}"

[[material]]
slot = "dark_steel_scorch"
source = "vfs"
vfs_path = "{dark}"

[[material]]
slot = "rubble"
source = "vfs"
vfs_path = "{rubble}"

[[material]]
slot = "burnt_floor"
source = "vfs"
vfs_path = "{burnt}"
"""

ALGAE_MATERIAL = """
[[material]]
slot = "algae_concrete"
name = "dublon_concrete_algae"
source = "original"
albedo = "../../textures/concrete_algae_albedo.jpg"
license = "Original / ETGold"
"""


def main() -> None:
    flags = K.argv_flags()
    names = [n for n in flags if not n.startswith("--")] or list(PROPS)
    for name in names:
        fn, dims, desc = PROPS[name]
        pdir = HERE / name
        pdir.mkdir(parents=True, exist_ok=True)
        manifest = PROP_TOML.format(
            name=name, solid="false" if name in DEBRIS else "true",
            dx=dims[0], dy=dims[1], dz=dims[2], desc=desc, conc=K.TEX_CONCRETE,
            board=K.TEX_CONCRETE_BOARD, rust=K.TEX_RUST, steel=K.TEX_STEEL, dark=K.TEX_DARK,
            rubble=TEX_RUBBLE, burnt=TEX_BURNT)
        if name == "kuchua_bridge_span_destroyed":
            manifest += f"""
[[material]]
slot = "chest"
source = "vfs"
vfs_path = "{K.TEX_PLANKS}"

[[material]]
slot = "chevron"
source = "factor"
name = "dublon_ochre"
"""
        elif (name == "oil_depot_pumps" or name.startswith(("harbor_seawall_gate", "aa_fire_control"))
              or (name not in DEBRIS and name not in objectives.MARKS and not name.startswith("oil_"))):
            manifest += ALGAE_MATERIAL
        if name in DEBRIS:
            manifest += """
[[material]]
slot = "cinders"
source = "factor"
name = "dublon_soot"
"""
        if name in objectives.MARKS:
            manifest += """
[[material]]
slot = "sign_plate"
source = "factor"
name = "dublon_charcoal"

[[material]]
slot = "demolition_cross"
source = "factor"
name = "dublon_signal_yellow"
"""
        if name == "oil_tank_10000t":
            manifest += """
[[material]]
slot = "gauge_marks"
source = "factor"
name = "dublon_ivory"
"""
        if name.startswith(("comms_sluice_valve", "oil_depot_pumps")) or name == "oil_tank_10000t":
            manifest += """
[[material]]
slot = "handwheel"
source = "factor"
name = "dublon_oxide_red"
"""
        if name.startswith("hospital_rail_depot"):
            manifest += f"""
[[material]]
slot = "cases"
source = "vfs"
vfs_path = "{K.TEX_PLANKS}"

[[material]]
slot = "sleepers"
source = "vfs"
vfs_path = "{K.TEX_TIMBER}"
"""
        if name.startswith("causeway_gatehouse"):
            manifest += f"""
[[material]]
slot = "ashlar"
source = "vfs"
vfs_path = "{objectives.ASHLAR}"
"""
        (pdir / "prop.toml").write_text(manifest)
        for lod1 in (False, True):
            prop_lib.reset_scene()
            c = MM(lod1)
            fn(c, collide=not lod1)
            if name in objectives.MARKS:
                objectives.target_plates(c, objectives.MARKS[name])
            print(f"[{name}] {'LOD1' if lod1 else 'LOD0'} triangles: {K.tri_count()}")
            if "--no-preview" not in flags:
                sheet = "preview_lod1.png" if lod1 else "preview.png"
                K.render_preview(pdir / sheet, samples=8, collision_panel=not lod1 and name not in DEBRIS)
            out = OUT_DIR / (f"{name}_lod1.glb" if lod1 else f"{name}.glb")
            K.export_prop_glb(out, include_collision=not lod1)


if __name__ == "__main__":
    main()
