#!/usr/bin/env python3
"""Dublon Island modular subterranean tunnel & bunker kit (LOD0 + LOD1 `.glb`).

Builds, previews and exports every kit piece into src/models/dublonisland/tunnels/<name>.glb and
<name>_lod1.glb, and writes props/tunnels/<name>/prop.toml (+ preview.png) for validation.

Kit conventions (id Tech 3 Z-up, 32 u = 1 m, +X = tunnel axis, floor walking surface z = 0):
  * Concrete vault (Tunnel 1 comms tunnel, Tunnel 2 drifts, Tunnel 4 galleries):
      clear 140 x 130 between ribs, 136 x 128 at the expansion ribs/pilasters (every 128 u),
      shell outer half-width 80 (160 wide), outer crown 140, rib bands to 144.
      `tunnel_vault_straight`   X -128..128, sockets at x = +-128 (facing +-X), centred y = 0.
      `tunnel_vault_curve45`    entry socket (-128, 0) facing -X, 45 deg left turn on a 256 u
                                centreline radius, exit socket (53.02, 74.98) heading 45 deg.
      `tunnel_vault_t_junction` main sockets x = +-128, branch socket (0, +128) facing +Y.
      `tunnel_arch_portal_med`  vault socket on its back face x = -80 (portal mouth faces +X).
  * `tunnel_arch_portal_large` (Tunnel 2 aircraft cavern): 320 x 208 segmental arch hood,
    rectangular 240 x 160 riveted steel blast doors swung open, back face x = -96 opens into
    the cavern brushwork; mouth faces +X.
  * Basalt caves (Tunnel 3 Roro HQ, Tunnel 5 Nenengua caves): 112 x 112 rough drift,
      `cave_drift_straight` X -96..96 (ends identical, tile end to end),
      `cave_portal_basalt`  back socket x = -64 matches the drift, mouth faces +X.
  * Floors are 8 u slabs below z = 0 so pieces sit flush on brush floors / terrain cutouts.

Usage:
  blender -b --python maps/dublonisland/props/tunnels/build_tunnel_kit.py -- [names...] [--no-preview]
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
OUT_DIR = K.MAP_DIR / "src" / "models" / "dublonisland" / "tunnels"
ALGAE = (K.TEX_DIR / "concrete_algae_albedo.jpg", K.TEX_DIR / "concrete_algae_n.png",
         K.TEX_DIR / "concrete_algae_orm.png")

# ---- vault cross-section -------------------------------------------------------------------
V_IN_HW, V_SPRING, V_OUT_HW = 70.0, 60.0, 80.0
RIB_IN_HW, RIB_OUT_HW = 68.0, 84.0
SLAB = 8.0


RIB_FLOOR = -2.0  # rib bottoms sink 2 u into the floor slab (never coplanar with shell bottoms)


def vprof(hw, n, floor=0.0):
    return K.vault_profile(hw, V_SPRING, floor, n)


def link(acc: Acc, **kw):
    """Link with robust outward orientation: closed ring solids get positive volume, so the
    inner vault wall faces the tunnel axis and the outer wall faces the rock."""
    kw.pop("recalc", None)
    obj = K.link_acc(acc, outward=True, **kw)
    if obj is not None:
        # prop_lib._link_mesh_object re-runs recalc_face_normals on the unwelded mesh, so
        # re-orient the linked object
        K.orient_object_outward(obj)
    return obj


def solid(obj):
    """Outward-orient a boolean / prism object (headwalls, bulkheads)."""
    K.orient_object_outward(obj)
    return obj


class Ctx:
    def __init__(self, lod1: bool):
        self.lod1 = lod1
        self.m = K.Mats()
        self.board = self.m.vfs(K.TEX_CONCRETE_BOARD, rough=0.9)
        self.conc = self.m.vfs(K.TEX_CONCRETE, rough=0.92)
        self.rust = self.m.vfs(K.TEX_RUST, rough=0.7, metal=0.0)
        self.dark = self.m.vfs(K.TEX_DARK, rough=0.6)
        self.rock = self.m.vfs(K.TEX_ROCK, rough=0.88)
        self.timber = self.m.vfs(K.TEX_TIMBER, rough=0.9)
        self.algae = self.m.original("dublon_concrete_algae", *ALGAE, rough=0.85)
        self.n_arch = 6 if lod1 else 12


# =============================================================================================
# Vault family
# =============================================================================================
def vault_ribs(c: Ctx, acc: Acc, frames_list) -> None:
    rin, rout = vprof(RIB_IN_HW, c.n_arch, RIB_FLOOR), vprof(RIB_OUT_HW, c.n_arch, RIB_FLOOR)
    for fr in frames_list:
        K.sweep_ring(acc, rin, rout, fr)


def vault_details(c: Ctx, x0: float, x1: float, frame=Matrix.Identity(4)) -> None:
    """Corroded cable tray on brackets along the -Y wall and caged crown lamps."""
    if c.lod1:
        return
    tray = Acc("cable_tray", c.rust, units_per_tile=32.0)
    cab = Acc("cables", c.dark, units_per_tile=32.0)
    y = -V_IN_HW + 6.0
    z = 50.0
    n = max(1, int((x1 - x0) // 64))
    for k in range(n + 1):
        x = x0 + 8 + (x1 - x0 - 16) * k / max(n, 1)
        tray.box((x, -V_IN_HW + 4.0, z - 3.0), (2.0, 8.0, 2.0), matrix=frame)
        tray.box((x, -V_IN_HW + 1.5, z + 2.0), (2.0, 3.0, 12.0), matrix=frame)
    tray.box(((x0 + x1) / 2, y + 2.0, z - 1.5), (x1 - x0 - 4, 10.0, 1.0), matrix=frame)
    tray.box(((x0 + x1) / 2, y + 7.0, z), (x1 - x0 - 4, 1.0, 4.0), matrix=frame)
    for j, dy in enumerate((0.0, 2.6, 5.2)):
        p0 = frame @ Vector((x0 + 2, y + dy, z + 0.8))
        p1 = frame @ Vector((x1 - 2, y + dy, z + 0.8))
        cab.cyl(p0, p1, 1.1, seg=6)
    # caged bulb at the crown centre
    xc = (x0 + x1) / 2
    top = 130.0
    tray.cyl(frame @ Vector((xc, 0, top - 6)), frame @ Vector((xc, 0, top)), 3.0, seg=8)
    cab.sphere(frame @ Vector((xc, 0, top - 9)), 3.0, seg=8, rings=5)
    for a in range(4):
        ang = a * math.pi / 2
        tray.prism(frame @ Vector((xc + 4 * math.cos(ang), 4 * math.sin(ang), top - 6)),
                   frame @ Vector((xc + 4 * math.cos(ang), 4 * math.sin(ang), top - 13)), 0.6)
    link(tray)
    link(cab)


def build_vault_straight(c: Ctx, collide: bool) -> None:
    fr = K.straight_frames(-128, 128)
    shell = Acc("shell", c.board, units_per_tile=128.0)
    # end caps are buried inside the end ribs (rib annulus 68..84 contains shell 70..80)
    K.sweep_ring(shell, vprof(V_IN_HW, c.n_arch), vprof(V_OUT_HW, c.n_arch), fr, cap0=False, cap1=False)
    link(shell)
    ribs = Acc("ribs", c.conc, units_per_tile=128.0)
    vault_ribs(c, ribs, [K.straight_frames(-128, -116), K.straight_frames(-12, 12),
                         K.straight_frames(116, 128)])
    link(ribs)
    floor = Acc("floor", c.conc, units_per_tile=128.0)
    K.sweep_slab(floor, V_OUT_HW, -SLAB, 0.0, fr)
    link(floor)
    vault_details(c, -128, 128)
    if collide:
        K.col_sweep_ring("vault", vprof(V_IN_HW, 12), vprof(V_OUT_HW, 12), fr, group=2)
        prop_lib.add_col_box("floor", (0, 0, -SLAB / 2), (256, 160, SLAB))


CURVE_R = 256.0


def build_vault_curve45(c: Ctx, collide: bool) -> None:
    steps = 4 if c.lod1 else 10
    fr = K.arc_frames(CURVE_R, 45.0, steps, start=(-128.0, 0.0))
    shell = Acc("shell", c.board, units_per_tile=128.0)
    K.sweep_ring(shell, vprof(V_IN_HW, c.n_arch), vprof(V_OUT_HW, c.n_arch), fr, cap0=False, cap1=False)
    link(shell)
    ribs = Acc("ribs", c.conc, units_per_tile=128.0)
    d_end = math.degrees(12.0 / CURVE_R)
    d_mid = math.degrees(12.0 / CURVE_R)
    rib_frames = [K.arc_frames(CURVE_R, d_end, 1, start=(-128.0, 0.0))]
    allf = K.arc_frames(CURVE_R, 45.0, 1, start=(-128.0, 0.0))
    # mid rib (22.5 deg +- 12 u) and end rib (45 deg - 12 u .. 45)
    def arc_sub(a0, a1):
        f = K.arc_frames(CURVE_R, a1 - a0, 1, start=(0.0, 0.0))
        base = K.arc_frames(CURVE_R, a0, 1, start=(-128.0, 0.0))[-1]
        return [base @ m for m in f]
    rib_frames.append(arc_sub(22.5 - d_mid, 22.5 + d_mid))
    rib_frames.append(arc_sub(45.0 - d_end, 45.0))
    del allf
    vault_ribs(c, ribs, rib_frames)
    link(ribs)
    floor = Acc("floor", c.conc, units_per_tile=128.0)
    K.sweep_slab(floor, V_OUT_HW, -SLAB, 0.0, fr)
    link(floor)
    if not c.lod1:
        f_mid = arc_sub(0.0, 0.0)[0] if False else K.arc_frames(CURVE_R, 22.5, 1, start=(-128.0, 0.0))[-1]
        lamp = Acc("lamp", c.rust, units_per_tile=32.0)
        bulb = Acc("bulb", c.dark, units_per_tile=32.0)
        lamp.cyl(f_mid @ Vector((0, 0, 124)), f_mid @ Vector((0, 0, 130)), 3.0, seg=8)
        bulb.sphere(f_mid @ Vector((0, 0, 121)), 3.0, seg=8, rings=5)
        link(lamp)
        link(bulb)
    if collide:
        cf = K.arc_frames(CURVE_R, 45.0, 3, start=(-128.0, 0.0))
        K.col_sweep_ring("vault", vprof(V_IN_HW, 12), vprof(V_OUT_HW, 12), cf, group=2)
        for i, (f0, f1) in enumerate(zip(cf[:-1], cf[1:])):
            pts = [f @ Vector((0, y, z)) for f in (f0, f1) for y in (-V_OUT_HW, V_OUT_HW)
                   for z in (-SLAB, 0.0)]
            prop_lib.add_col_hull(f"floor_{i}", pts)


def clip_wedge(acc: Acc, keep) -> None:
    """Cut the accumulated mesh along the groin planes x = +-y and drop faces outside `keep`."""
    import bmesh
    bm = acc.bm
    for nrm in ((1.0, -1.0, 0.0), (1.0, 1.0, 0.0)):
        geom = list(bm.verts) + list(bm.edges) + list(bm.faces)
        bmesh.ops.bisect_plane(bm, geom=geom, plane_co=(0, 0, 0), plane_no=nrm, dist=1e-4)
    dead = [f for f in bm.faces if not keep(f.calc_center_median())]
    bmesh.ops.delete(bm, geom=dead, context="FACES")


def build_vault_t_junction(c: Ctx, collide: bool) -> None:
    """Main vault along X with a groined branch to +Y. Equal-radius vaults intersect on the
    vertical planes |x| = |y|, so each swept ring is bisected there and keeps its own wedge."""
    n = c.n_arch
    inner, outer = vprof(V_IN_HW, n), vprof(V_OUT_HW, n)
    main = Acc("shell_main", c.board, units_per_tile=128.0)
    K.sweep_ring(main, inner, outer, K.straight_frames(-128, 128, 4), cap0=False, cap1=False)
    clip_wedge(main, lambda p: not (p.y > abs(p.x) + 1e-3))
    br = Acc("shell_branch", c.board, units_per_tile=128.0)
    K.sweep_ring(br, inner, outer, K.yaw_frames(K.straight_frames(0, 128, 4), 90.0), cap1=False)
    clip_wedge(br, lambda p: p.y > abs(p.x) - 1e-3)
    link(main, recalc=False)
    link(br, recalc=False)
    floor = Acc("floor", c.conc, units_per_tile=128.0)
    floor.box((0, 0, -SLAB / 2), (256, 160, SLAB))
    floor.box((0, 104, -SLAB / 2), (160, 48, SLAB))
    link(floor)
    ribs = Acc("ribs", c.conc, units_per_tile=128.0)
    vault_ribs(c, ribs, [K.straight_frames(-128, -116), K.straight_frames(116, 128),
                         K.yaw_frames(K.straight_frames(116, 128), 90.0),
                         K.straight_frames(-96, -84), K.straight_frames(84, 96)])
    link(ribs)
    vault_details(c, -128, -84)
    vault_details(c, 84, 128)
    if collide:
        prof = vprof(V_IN_HW, 12)
        prof_o = vprof(V_OUT_HW, 12)
        mid = len(prof) // 2
        # far (-Y) half of the main vault, full length
        K.col_sweep_ring("far", prof[:mid + 1], prof_o[:mid + 1], K.straight_frames(-128, 128),
                         group=2)
        # near (+Y) half only outside the branch opening
        for tag, xs in (("near_w", (-128, -72)), ("near_e", (72, 128))):
            K.col_sweep_ring(tag, prof[mid:], prof_o[mid:], K.straight_frames(*xs), group=2)
        # branch vault beyond the crossing
        K.col_sweep_ring("branch", prof, prof_o, K.yaw_frames(K.straight_frames(72, 128), 90.0),
                         group=2)
        prop_lib.add_col_box("floor", (0, 0, -SLAB / 2), (256, 160, SLAB))
        prop_lib.add_col_box("floor_branch", (0, 104, -SLAB / 2), (160, 48, SLAB))


def build_blast_baffle(c: Ctx, collide: bool) -> None:
    """Reinforced concrete blast wall: 24 (X) x 128 (Y) x 128, footing, chamfered cap,
    rebar stubs and spalled corners."""
    a = Acc("wall", c.board, units_per_tile=128.0)
    a.box((0, 0, 60), (24, 128, 120), bevel=0 if c.lod1 else 1.0)
    # chamfered cap
    a.hull([(x, y, z) for x in (-12, 12) for y in (-64, 64) for z in (120,)] +
           [(x, y, 128) for x in (-8, 8) for y in (-60, 60)])
    link(a)
    f = Acc("footing", c.conc, units_per_tile=128.0)
    f.box((0, 0, -2), (36, 136, 8))
    link(f)
    if not c.lod1:
        r = Acc("rebar", c.rust, units_per_tile=32.0)
        for y in (-48, -24, 0, 24, 48):
            r.cyl((-4, y, 126), (-3, y + 2, 133 + (y % 3)), 1.0, seg=5)
            r.cyl((4, y + 6, 126), (5, y + 4, 131), 1.0, seg=5)
        # steel lifting eyes on the face
        for y in (-40, 40):
            r.box((12.5, y, 96), (1.5, 8, 8))
        link(r)
        sp = Acc("spall", c.conc, units_per_tile=64.0)
        for y, z in ((-60, 118), (58, 30), (-30, 8)):
            sp.hull([(12.4, y + dy, z + dz) for dy in (-6, 6) for dz in (-5, 5)] +
                    [(9.0, y, z)])
        link(sp)
    if collide:
        prop_lib.add_col_box("wall", (0, 0, 64), (24, 128, 128))
        prop_lib.add_col_box("footing", (0, 0, -2), (36, 136, 8))


# =============================================================================================
# Portals
# =============================================================================================
def headwall_with_opening(c, name, mat, x0, x1, half_y, z0, z1, opening):
    """Headwall box with `opening` cut clean through, including below z = 0 (the vault slab
    provides the floor inside the opening, so no headwall floor face sits on the slab top)."""
    wall = K.box_object(name, (x0, -half_y, z0), (x1, half_y, z1), mat)
    deep = [(y, z0 - 4.0 if z <= 1e-6 else z) for (y, z) in opening]
    cut = K.prism_object(name + "_cut", deep, K.straight_frames(x0 - 4, x1 + 4), mat)
    K.boolean(wall, [cut], "DIFFERENCE")
    solid(wall)
    return K.finish_object(wall, 128.0)


def col_over_arch(label, opening, x0, x1, z_top, *, z_min=None, min_dy=16.0):
    """Hulls filling the wall between an arched opening's upper edge and z_top. Consecutive arc
    segments are merged until each hull is >= min_dy wide (thin slivers buried in solid
    concrete read as 'air' to the see-through check)."""
    arc = [p for p in opening if z_min is None or p[1] >= z_min - 1e-6]
    groups, cur = [], [arc[0]]
    for p in arc[1:]:
        cur.append(p)
        if abs(cur[-1][0] - cur[0][0]) >= min_dy:
            groups.append(cur)
            cur = [p]
    if len(cur) > 1:
        if groups:
            groups[-1] += cur[1:]
        else:
            groups.append(cur)
    for k, g in enumerate(groups):
        pts = [(x, y, z) for x in (x0, x1) for (y, z) in g] + \
              [(x, y, z_top) for x in (x0, x1) for y in (g[0][0], g[-1][0])]
        prop_lib.add_col_hull(f"{label}_{k}", pts)


def build_portal_med(c: Ctx, collide: bool) -> None:
    """208 x 128 x 160 vaulted concrete portal with algae-stained headwall and wing walls."""
    n = c.n_arch
    inner, throat_o = vprof(V_IN_HW, n), vprof(88.0, n)
    # throat ring (vault continues to the headwall)
    th = Acc("throat", c.board, units_per_tile=128.0)
    # cap at x = -16 is buried in the headwall; slab 2 u narrower than the headwall sides
    K.sweep_ring(th, inner, throat_o, K.straight_frames(-80, -16), cap1=False)
    K.sweep_slab(th, 86.0, -SLAB, 0.0, K.straight_frames(-80, 48))
    link(th)
    # headwall (algae concrete) with the vault opening
    opening = vprof(V_IN_HW, n)
    headwall_with_opening(c, "headwall", c.algae, -16, 8, 88, -SLAB - 2, 152, opening)
    cap = Acc("coping", c.conc, units_per_tile=128.0)
    cap.box((-4, 0, 156), (32, 184, 8), bevel=0 if c.lod1 else 1.0)
    # voussoir band around the opening, proud of the face
    K.sweep_ring(cap, vprof(V_IN_HW, n), vprof(82.0, n), K.straight_frames(8, 12))
    link(cap)
    wings = Acc("wings", c.algae, units_per_tile=128.0)
    for s in (1, -1):
        # back face buried 2 u inside the headwall, footing 2 u below the slab underside
        zb = -SLAB - 2
        p = [(6, s * 76, zb), (6, s * 88, zb), (48, s * 104, zb), (48, s * 92, zb)]
        top = [(6, s * 76, 150), (6, s * 88, 150), (48, s * 104, 40), (48, s * 92, 40)]
        wings.hull(p + top)
    link(wings)
    if not c.lod1:
        # name plaque & drainage weep pipes
        d = Acc("plaque", c.conc, units_per_tile=32.0)
        d.box((9.5, 0, 140), (3, 40, 12))
        link(d)
        r = Acc("weep", c.rust, units_per_tile=32.0)
        for s in (1, -1):  # weep pipes poking out of the wing walls' inner faces
            r.cyl((30, s * 90, 12), (30, s * 80, 12), 2.5, seg=6, caps=False)
        link(r)
    vault_details(c, -80, -24) if not c.lod1 else None
    if collide:
        K.col_sweep_ring("throat", vprof(V_IN_HW, 12), vprof(88.0, 12), K.straight_frames(-80, -16), group=2)
        hw_open = vprof(V_IN_HW, 12)
        for s in (1, -1):
            prop_lib.add_col_box(f"pier_{'l' if s > 0 else 'r'}", (-4, s * 79, 72), (24, 18, 160))
        col_over_arch("headwall", hw_open, -16, 12, 160, z_min=V_SPRING)
        for s in (1, -1):
            prop_lib.add_col_hull(f"wing_{'l' if s > 0 else 'r'}",
                                  [(8, s * 76, -SLAB), (8, s * 88, -SLAB), (48, s * 104, -SLAB),
                                   (48, s * 92, -SLAB), (8, s * 76, 150), (8, s * 88, 150),
                                   (48, s * 104, 40), (48, s * 92, 40)])
        prop_lib.add_col_box("floor", (-16, 0, -SLAB / 2), (128, 176, SLAB))


# Large portal geometry
LP_HW, LP_SPRING, LP_RISE = 160.0, 128.0, 80.0  # inner hood: 320 wide, crown 208
LP_OUT_HW, LP_OUT_RISE = 184.0, 104.0
DOOR_HW, DOOR_H, DOOR_T = 120.0, 160.0, 6.0


def lp_prof(hw, rise, n):
    return K.vault_profile(hw, LP_SPRING, 0.0, n, rise=rise)


def door_leaf(c: Ctx, s: float) -> None:
    """Riveted steel blast door leaf hinged at (-80, s*120), swung ~98 deg open toward +X."""
    ang = math.radians(98.0) * s  # swing into the hood (+X)
    hinge = Vector((-80.0, s * DOOR_HW, 0.0))
    rot = Matrix.Translation(hinge) @ Matrix.Rotation(ang, 4, "Z")
    leaf = Acc(f"door_{'l' if s > 0 else 'r'}", c.rust, units_per_tile=64.0)
    # closed-pose coordinates: leaf spans local y from 0 to -s*120 (toward centre), x = -3..3
    # leaf hangs 2 u off the floor and stops 2 u under the frame header
    leaf.box((0, -s * DOOR_HW / 2, DOOR_H / 2), (DOOR_T, DOOR_HW - 2, DOOR_H - 4), matrix=rot)
    if not c.lod1:
        for z in (24, 80, 136):  # horizontal stiffeners on the cavern-side face (+X closed)
            leaf.box((DOOR_T / 2 + 1.5, -s * DOOR_HW / 2, z), (3, DOOR_HW - 10, 8), matrix=rot)
            for k in range(12):  # rivet heads
                y = -s * (6 + k * (DOOR_HW - 12) / 11)
                leaf.box((-DOOR_T / 2 - 0.8, y, z), (1.6, 1.8, 1.8), matrix=rot)
        leaf.box((DOOR_T / 2 + 1.5, -s * (DOOR_HW - 6), DOOR_H / 2), (3, 6, DOOR_H - 8), matrix=rot)
        # diagonal brace
        p0 = rot @ Vector((DOOR_T / 2 + 1.5, -s * 8, 30))
        p1 = rot @ Vector((DOOR_T / 2 + 1.5, -s * (DOOR_HW - 10), 128))
        leaf.prism(p0, p1, 6, 3, up=rot.to_3x3() @ Vector((1, 0, 0)))
    link(leaf)
    hinges = Acc(f"hinge_{'l' if s > 0 else 'r'}", c.dark, units_per_tile=32.0)
    for z in (20, 80, 140):
        hinges.cyl((hinge.x - 4, hinge.y + s * 2, z - 8), (hinge.x - 4, hinge.y + s * 2, z + 8), 4, seg=8)
    link(hinges)


def door_col(s: float) -> None:
    ang = s * 98.0
    hinge = Vector((-80.0, s * DOOR_HW, 0.0))
    rot = Matrix.Rotation(math.radians(ang), 3, "Z")
    ctr = hinge + rot @ Vector((0, -s * DOOR_HW / 2, DOOR_H / 2))
    prop_lib.add_col_box(f"door_{'l' if s > 0 else 'r'}", ctr, (DOOR_T + 6, DOOR_HW - 2, DOOR_H),
                         surface="metal", rotation_deg=(0, 0, ang))


def build_portal_large(c: Ctx, collide: bool) -> None:
    """384 x 192 x 256 semicircular-hood concrete portal with open riveted blast doors."""
    n = c.n_arch
    inner, outer = lp_prof(LP_HW, LP_RISE, n), lp_prof(LP_OUT_HW, LP_OUT_RISE, n)
    hood = Acc("hood", c.board, units_per_tile=128.0)
    K.sweep_ring(hood, inner, outer, K.straight_frames(-80, 60), cap1=False)  # x=60 cap is in the headwall
    K.sweep_slab(hood, LP_HW, -SLAB, 0.0, K.straight_frames(-96, 96))
    link(hood)
    headwall_with_opening(c, "headwall", c.algae, 60, 92, 192, -SLAB - 2, 256, inner)
    band = Acc("band", c.conc, units_per_tile=128.0)
    K.sweep_ring(band, inner, lp_prof(LP_HW + 18, LP_RISE + 18, n), K.straight_frames(92, 96))
    # coping cap proud of the headwall top / sides / face (never coplanar with them)
    band.box((77, 0, 256), (42, 392, 8), bevel=0 if c.lod1 else 1.5)
    if not c.lod1:  # pilaster strips flanking the arch
        for s in (1, -1):
            band.box((94, s * 176, 120), (4, 16, 240))
    link(band)
    # bulkhead with the rectangular door opening at the back of the hood
    bh = K.prism_object("bulkhead", inner, K.straight_frames(-96, -80), c.board)
    cut = K.box_object("bulkhead_cut", (-100, -DOOR_HW, -1), (-76, DOOR_HW, DOOR_H), c.board)
    K.boolean(bh, [cut], "DIFFERENCE")
    solid(bh)
    K.finish_object(bh, 128.0)
    # steel door frame: jambs 2 u proud into the opening, header 2 u below the lintel, back
    # face buried 2 u in the bulkhead (no face shares the bulkhead's cut planes)
    frame = Acc("door_frame", c.dark, units_per_tile=64.0)
    for s in (1, -1):
        frame.box((-79, s * (DOOR_HW + 1), (DOOR_H - 1) / 2), (6, 6, DOOR_H + 3))  # z -2..161
    frame.box((-79, 0, DOOR_H + 1), (6, DOOR_HW * 2 + 8, 6))
    link(frame)
    for s in (1, -1):
        door_leaf(c, s)
    if not c.lod1:
        g = Acc("grates", c.dark, units_per_tile=32.0)
        for s in (1, -1):
            for k in range(7):
                g.box((70 + k * 3.2, s * 120, 0.3), (1.2, 40, 1.0))
            g.box((79.6, s * 120, 0.2), (22, 2, 0.8))
        link(g)
        lamp = Acc("lamp", c.rust, units_per_tile=32.0)
        lamp.box((40, 0, 204), (16, 10, 6))
        lamp.cyl((40, 0, 201), (40, 0, 196), 5, 6, seg=8)
        link(lamp)
    if collide:
        cin, cout = lp_prof(LP_HW, LP_RISE, 12), lp_prof(LP_OUT_HW, LP_OUT_RISE, 12)
        K.col_sweep_ring("hood", cin, cout, K.straight_frames(-80, 60), group=2)
        for s in (1, -1):
            prop_lib.add_col_box(f"pier_{'l' if s > 0 else 'r'}", (78, s * 176, 124), (36, 32, 264))
        col_over_arch("headwall", cin, 60, 96, 256, z_min=LP_SPRING, min_dy=30.0)
        for s in (1, -1):
            prop_lib.add_col_box(f"bulk_{'l' if s > 0 else 'r'}", (-88, s * (DOOR_HW + 20), DOOR_H / 2),
                                 (16, 40, DOOR_H))
        top = [p for p in cin if p[1] >= DOOR_H]
        zs = [K.arch_z(cin, -LP_HW + 1e-3)]
        pts = [(x, y, z) for x in (-96, -80) for (y, z) in top]
        for x in (-96, -80):
            for y in (-LP_HW, LP_HW):
                pts.append((x, y, DOOR_H))
        del zs
        prop_lib.add_col_hull("bulk_top", pts)
        for s in (1, -1):
            door_col(s)
        prop_lib.add_col_box("floor", (0, 0, -SLAB / 2), (192, 320, SLAB))


# =============================================================================================
# Basalt caves
# =============================================================================================
CAVE_IN = [(-54, 0), (-55, 40), (-52, 78), (-40, 100), (-17, 110), (17, 110), (40, 100),
           (52, 78), (55, 40), (54, 0)]
CAVE_LEN = 192.0


def cave_disp(x, k, amp=7.0):
    """Periodic rock displacement: zero at x = +-96 (drift ends) so pieces tile."""
    t = (x + CAVE_LEN / 2) / CAVE_LEN
    ph = K.hash01(k, 3.7) * 6.283
    ph2 = K.hash01(k, 9.1) * 6.283
    w = amp * (math.sin(math.pi * t) * (0.6 + 0.4 * math.sin(2 * math.pi * 2 * t + ph))
               + 0.35 * math.sin(2 * math.pi * 3 * t + ph2) * math.sin(math.pi * t))
    return min(1.5, w) - 0.4 * abs(w)  # mostly inward so the shell stays inside 128 u


def cave_profiles(x, scale=1.0, thick=8.0, amp=7.0):
    inner, outer = [], []
    for k, (y, z) in enumerate(CAVE_IN):
        d = cave_disp(x, k, amp) if 0 < k < len(CAVE_IN) - 1 else 0.0
        cy, cz = 0.0, 50.0
        v = Vector((y - cy, z - cz))
        if 0 < k < len(CAVE_IN) - 1:
            v = v.normalized() * (v.length + d)
        yi, zi = (cy + v.x) * scale, max(0.0, cz + v.y)
        if k in (0, len(CAVE_IN) - 1):
            zi = 0.0
        inner.append((yi, zi))
        dirv = Vector((yi, zi - 50.0)).normalized()
        outer.append((yi + dirv.x * thick, zi + dirv.y * thick if k not in (0, len(CAVE_IN) - 1) else 0.0))
    outer[0] = (inner[0][0] - thick, 0.0)
    outer[-1] = (inner[-1][0] + thick, 0.0)
    return inner, outer


def sweep_varying(acc: Acc, xs, prof_fn) -> None:
    """Ring solid whose profile changes along X (prof_fn(x) -> (inner, outer))."""
    rings = [(x, *prof_fn(x)) for x in xs]
    n = len(rings[0][1])
    P = lambda x, p: Vector((x, p[0], p[1]))  # noqa: E731
    for (x0, i0, o0), (x1, i1, o1) in zip(rings[:-1], rings[1:]):
        for k in range(n - 1):
            acc.poly([P(x0, i0[k]), P(x0, i0[k + 1]), P(x1, i1[k + 1]), P(x1, i1[k])])
            acc.poly([P(x0, o0[k]), P(x1, o1[k]), P(x1, o1[k + 1]), P(x0, o0[k + 1])])
        for k in (0, n - 1):
            acc.poly([P(x0, i0[k]), P(x1, i1[k]), P(x1, o1[k]), P(x0, o0[k])])
    for x, i, o in (rings[0], rings[-1]):
        for k in range(n - 1):
            acc.poly([P(x, i[k]), P(x, o[k]), P(x, o[k + 1]), P(x, i[k + 1])])


def timber_set(c: Ctx, acc: Acc, x: float, hw=48.0, h=100.0, lod1=False) -> None:
    for s in (1, -1):
        acc.box((x, s * hw, h / 2), (9, 9, h), bevel=0 if lod1 else 0.8)
    acc.box((x, 0, h + 4.5), (10, hw * 2 + 18, 9), bevel=0 if lod1 else 0.8)
    if not lod1:
        for s in (1, -1):  # knee braces
            acc.prism((x, s * (hw - 4), h - 22), (x, s * (hw - 22), h - 2), 5, 5)


def build_cave_drift(c: Ctx, collide: bool) -> None:
    steps = 4 if c.lod1 else 8
    xs = [-96 + 192 * k / steps for k in range(steps + 1)]
    rock = Acc("rock", c.rock, units_per_tile=128.0)
    sweep_varying(rock, xs, lambda x: cave_profiles(x, amp=4.0 if c.lod1 else 7.0))
    rock.box((0, 0, -SLAB / 2), (192, 124, SLAB))
    link(rock, sharp_deg=50.0)
    t = Acc("timber", c.timber, units_per_tile=64.0)
    for x in (-48.0, 48.0):
        timber_set(c, t, x, lod1=c.lod1)
    if not c.lod1:
        for k in range(6):  # roof lagging planks between the sets
            y = -40 + k * 16
            t.box((0, y, 110.5), (110, 12, 3))
        # rough floor boards & a fallen lagging plank
        t.box((70, 20, 1.5), (40, 10, 3), rot=(0, 0, 25))
    link(t)
    if not c.lod1:
        lamp = Acc("lantern", c.dark, units_per_tile=32.0)
        lamp.cyl((48, 0, 96), (48, 0, 90), 3.0, seg=8)
        lamp.box((48, 0, 86), (5, 5, 7))
        link(lamp)
    if collide:
        cx = [-96.0, -32.0, 32.0, 96.0]
        for i, (x0, x1) in enumerate(zip(cx[:-1], cx[1:])):
            i0, o0 = cave_profiles(x0)
            i1, o1 = cave_profiles(x1)
            for k0 in range(0, len(i0) - 1, 3):
                k1 = min(k0 + 3, len(i0) - 1)
                pts = [(x, *p) for x, (ii, oo) in ((x0, (i0, o0)), (x1, (i1, o1)))
                       for j in range(k0, k1 + 1) for p in (ii[j], oo[j])]
                prop_lib.add_col_hull(f"rock_{i}_{k0}", pts)
        prop_lib.add_col_box("floor", (0, 0, -SLAB / 2), (192, 124, SLAB))
        for x in (-48.0, 48.0):
            for s in (1, -1):
                prop_lib.add_col_box(f"post_{int(x)}_{s}", (x, s * 48, 50), (9, 9, 100), surface="wood")
            prop_lib.add_col_box(f"cap_{int(x)}", (x, 0, 104.5), (10, 114, 9), surface="wood")


def portal_profiles(x):
    """Cave mouth collar: inner = drift profile flaring toward the front, outer = rock mass."""
    t = (x + 64.0) / 104.0  # 0 at the back socket, 1 at the front face (x = 40)
    inner, _ = cave_profiles(-96.0)  # undisplaced drift profile (matches the drift ends)
    flare = 1.0 + 0.16 * t
    inner = [(y * flare, z * (1.0 + 0.08 * t)) for (y, z) in inner]
    outer = []
    for k, (y, z) in enumerate(inner):
        ang = math.atan2(z - 40.0, y)
        rr = 1.0 + 0.12 * math.sin(3 * ang + 1.3) + 0.08 * math.sin(7 * ang + K.hash01(k) * 6)
        oy = max(-80.0, min(80.0, y * 1.36 * rr))
        oz = 0.0 if k in (0, len(inner) - 1) else min(144.0, 40.0 + (z - 40.0) * 1.3 * rr + 22.0)
        outer.append((oy, oz))
    outer[0] = (-80.0, 0.0)
    outer[-1] = (80.0, 0.0)
    return inner, outer


def build_cave_portal(c: Ctx, collide: bool) -> None:
    xs = [-64.0, -24.0, 16.0, 40.0] if not c.lod1 else [-64.0, 40.0]
    rock = Acc("rock", c.rock, units_per_tile=128.0)
    sweep_varying(rock, xs, portal_profiles)
    # jagged front: boulders and an overhang lip at the mouth
    if True:
        for k, (y, z, r) in enumerate(((-66, 118, 22), (-24, 136, 20), (20, 138, 22), (62, 112, 22),
                                       (-74, 46, 16), (74, 60, 18), (0, 128, 14))):
            if c.lod1 and k > 3:
                continue
            pts = []
            for j in range(10 if not c.lod1 else 6):
                a = K.hash01(k, j) * 6.283
                b = (K.hash01(j, k, 2) - 0.5) * 3.0
                rr = r * (0.7 + 0.5 * K.hash01(k, j, 5))
                pts.append((40 + 10 + rr * math.cos(a) * math.cos(b) * 0.8 - 6,
                            max(-80, min(80, y + rr * math.sin(a) * math.cos(b))),
                            max(0.0, min(144, z + rr * math.sin(b) * 0.7))))
            rock.hull(pts)
    rock.box((-12, 0, -SLAB / 2), (104, 150, SLAB))
    link(rock, sharp_deg=50.0)
    t = Acc("timber", c.timber, units_per_tile=64.0)
    timber_set(c, t, 24.0, hw=52.0, h=104.0, lod1=c.lod1)
    timber_set(c, t, -32.0, hw=50.0, h=100.0, lod1=c.lod1)
    # overhead logs across the mouth (along Y) resting on the caps / rock
    for k, x in enumerate((8.0, 20.0, 32.0) if not c.lod1 else (20.0,)):
        t.cyl((x, -66, 118 + 2 * k % 3), (x + 2, 66, 117), 6.0, seg=8 if not c.lod1 else 6)
    if not c.lod1:
        t.cyl((-20, -58, 112), (-18, 58, 112), 5.0, seg=8)
        t.box((-4, 0, 111), (60, 100, 3))
    link(t)
    if collide:
        cx = [-64.0, -12.0, 40.0]
        for i, (x0, x1) in enumerate(zip(cx[:-1], cx[1:])):
            i0, o0 = portal_profiles(x0)
            i1, o1 = portal_profiles(x1)
            for k0 in range(0, len(i0) - 1, 3):
                k1 = min(k0 + 3, len(i0) - 1)
                pts = [(x, *p) for x, (ii, oo) in ((x0, (i0, o0)), (x1, (i1, o1)))
                       for j in range(k0, k1 + 1) for p in (ii[j], oo[j])]
                prop_lib.add_col_hull(f"rock_{i}_{k0}", pts)
        prop_lib.add_col_box("floor", (-12, 0, -SLAB / 2), (104, 150, SLAB))
        for x, hw, h in ((24.0, 52.0, 104.0), (-32.0, 50.0, 100.0)):
            for s in (1, -1):
                prop_lib.add_col_box(f"post_{int(x)}_{s}", (x, s * hw, h / 2), (9, 9, h), surface="wood")
            prop_lib.add_col_box(f"cap_{int(x)}", (x, 0, h + 4.5), (10, hw * 2 + 18, 9), surface="wood")


# =============================================================================================
# Underground fuel tank
# =============================================================================================
def build_fuel_tank(c: Ctx, collide: bool) -> None:
    R, L, ZC = 38.0, 164.0, 52.0
    seg = 12 if c.lod1 else 24
    tank = Acc("tank", c.rust, units_per_tile=96.0)
    tank.cyl((-L / 2, 0, ZC), (L / 2, 0, ZC), R, seg=seg, caps=False)
    for s in (1, -1):  # shallow dished heads
        tank.cyl((s * L / 2, 0, ZC), (s * (L / 2 + 6), 0, ZC), R, R * 0.55, seg=seg)
        tank.cyl((s * (L / 2 + 6), 0, ZC), (s * (L / 2 + 8), 0, ZC), R * 0.55, R * 0.2, seg=seg)
    link(tank, sharp_deg=60.0)
    d = Acc("fittings", c.dark, units_per_tile=32.0)
    if not c.lod1:
        for x in (-L / 2 + 4, -30.0, 30.0, L / 2 - 4):  # riveted girth seams
            d.cyl((x - 1.5, 0, ZC), (x + 1.5, 0, ZC), R + 1.2, seg=seg, caps=False)
        d.box((0, 0, ZC + R + 0.6), (L - 6, 3, 1.4))  # longitudinal seam
        d.cyl((20, 0, ZC + R - 2), (20, 0, ZC + R + 4), 11, seg=12)  # manhole
        for a in range(8):
            ang = a * math.pi / 4
            d.cyl((20 + 9 * math.cos(ang), 9 * math.sin(ang), ZC + R + 4),
                  (20 + 9 * math.cos(ang), 9 * math.sin(ang), ZC + R + 5.5), 1.2, seg=5)
        d.cyl((-50, 0, ZC + R - 2), (-50, 0, ZC + R + 5), 2.5, seg=8)  # vent
        d.cyl((-50, 0, ZC + R + 5), (-56, 0, ZC + R + 5), 2.5, seg=8)
        # outlet pipe & gate valve dropping from the tank belly beside the +X cradle
        d.cyl((76, 0, ZC - R + 2), (76, 0, 22), 3, seg=8)
        d.cyl((76, 0, 22), (76, 34, 22), 3, seg=8)
        d.cyl((76, 26, 22), (76, 26, 30), 1.2, seg=6)
        d.cyl((72, 26, 31), (80, 26, 31), 5, seg=10)
        # level gauge glass guard on the -X head
        d.box((-L / 2 - 4, -20, ZC), (3, 3, 40))
    for x in (-56.0, 56.0):  # steel hold-down straps
        d.cyl((x - 2.5, 0, ZC), (x + 2.5, 0, ZC), R + 1.6, seg=seg, caps=False)
    link(d)
    cr = Acc("cradles", c.conc, units_per_tile=64.0)
    for x in (-56.0, 56.0):
        pts = []
        for y in (-44.0, 44.0):
            for xx in (x - 14, x + 14):
                pts += [(xx, y, 0.0), (xx, y, 30.0)]
        cr.hull(pts)
        cr.box((x, 0, -2), (36, 92, 4))
    link(cr)
    if collide:
        pts = []
        for x in (-L / 2 - 6, L / 2 + 6):
            for k in range(12):
                a = 2 * math.pi * k / 12
                pts.append((x, R * math.cos(a), ZC + R * math.sin(a)))
        prop_lib.add_col_hull("tank", pts, surface="metal")
        for x in (-56.0, 56.0):
            prop_lib.add_col_box(f"cradle_{int(x)}", (x, 0, 14), (28, 88, 32))


# =============================================================================================
PROPS = {
    "tunnel_arch_portal_large": (build_portal_large, (192, 384, 264),
        "Semicircular board-formed concrete aircraft-cavern portal hood (320x208 opening) with "
        "algae-stained headwall, voussoir band, concrete bulkhead and double riveted steel "
        "blast doors swung open, drainage grates and caged lamp."),
    "tunnel_arch_portal_med": (build_portal_med, (128, 208, 168),
        "Vaulted concrete tunnel portal: 136x128 vault opening in an algae-stained headwall "
        "with coping, voussoir band, angled wing walls, name plaque and weep pipes."),
    "tunnel_vault_straight": (build_vault_straight, (256, 168, 152),
        "Modular board-formed concrete barrel-vault ring, 136x128 clear, expansion ribs and "
        "pilasters every 128 u, corroded cable tray and caged crown lamp."),
    "tunnel_vault_curve45": (build_vault_curve45, (256, 256, 152),
        "45 degree left-hand bend of the concrete vault (256 u centreline radius)."),
    "tunnel_vault_t_junction": (build_vault_t_junction, (256, 256, 152),
        "Concrete vault T-junction with a groined branch to +Y."),
    "tunnel_blast_baffle": (build_blast_baffle, (36, 136, 141),
        "Reinforced concrete interior blast baffle wall on a footing with rebar stubs."),
    "cave_portal_basalt": (build_cave_portal, (128, 160, 152),
        "Rough-hewn volcanic basalt cave mouth with heavy timber shoring sets and overhead logs."),
    "cave_drift_straight": (build_cave_drift, (192, 128, 136),
        "Timber-shored rough basalt drift (112x112 clear), tiles end to end along X."),
    "underground_fuel_tank": (build_fuel_tank, (192, 92, 104),
        "Riveted horizontal cylindrical steel diesel tank on twin concrete saddle cradles."),
}

PROP_TOML = """# Dublon Island tunnel kit piece. Built by ../build_tunnel_kit.py (Blender) into
# src/models/dublonisland/tunnels/{name}.glb (+ _lod1.glb). See the kit docstring for sockets.

[prop]
map = "dublonisland"
name = "{name}"
category = "tunnel_kit"
solid = true
has_lod1 = true
wind_sway = false
dimensions_et = [{dx:.1f}, {dy:.1f}, {dz:.1f}]
forward_axis = "+X"
description = "{desc}"

[[material]]
slot = "concrete_board"
source = "vfs"
vfs_path = "{board}"

[[material]]
slot = "concrete"
source = "vfs"
vfs_path = "{conc}"

[[material]]
slot = "basalt"
source = "vfs"
vfs_path = "{rock}"

[[material]]
slot = "timber"
source = "vfs"
vfs_path = "{timber}"

[[material]]
slot = "rusty_steel"
source = "vfs"
vfs_path = "{rust}"

[[material]]
slot = "dark_steel"
source = "vfs"
vfs_path = "{dark}"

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
        (pdir / "prop.toml").write_text(PROP_TOML.format(
            name=name, dx=dims[0], dy=dims[1], dz=dims[2], desc=desc,
            board=K.TEX_CONCRETE_BOARD, conc=K.TEX_CONCRETE, rock=K.TEX_ROCK, timber=K.TEX_TIMBER,
            rust=K.TEX_RUST, dark=K.TEX_DARK))
        for lod1 in (False, True):
            prop_lib.reset_scene()
            c = Ctx(lod1)
            fn(c, collide=not lod1)
            tris = K.tri_count()
            print(f"[{name}] {'LOD1' if lod1 else 'LOD0'} triangles: {tris}")
            if not lod1 and "--no-preview" not in flags:
                K.render_preview(pdir / "preview.png", samples=12)
            out = OUT_DIR / (f"{name}_lod1.glb" if lod1 else f"{name}.glb")
            K.export_prop_glb(out, include_collision=not lod1)


if __name__ == "__main__":
    main()
