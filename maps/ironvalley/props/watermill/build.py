#!/usr/bin/env python3
"""Blender Python build script for Iron Valley static prop: watermill.

Millford's hero building: an enterable two-storey Central European watermill. Rubble-stone
ground storey (the meal floor) with ashlar quoins, a cream-plaster Fachwerk upper storey (the
stone floor) under a steep red clay-tile roof, a large overshot water wheel on the local +X
(river) side turning in a stone-walled mill race, fed by a timber flume (launder) on trestles.

Coordinates: id Tech 3 Z-up (32 units = 1 m), origin on the ground at the footprint centre, front
door facing -Y, roof ridge along X, plinth sunk to Z = -24. Place it with local +X toward the river.

Layout (local units):
- Mill house walls: X -304..+176, Y -176..+176 (24u stone / plaster walls), eaves X -328..+200,
  Y -200..+200, ridge Z ~482.
- Ground floor Z = 4: front door x = -120 (96w x 128h), rear door x = +60 (80w x 112h).
- Stair along the -X wall (x -280..-216) rising +Y from y = -136 (Z 4) to y = +128 (Z 180):
  11 risers of 16u, walkable `col_wood_stair` ramp hull; stairwell railings on the upper floor.
- Upper floor Z = 180 with a stud partition at x = -40 (96w x 120h doorway at y = -40..+56).
- Machinery cover: pit-wheel casing (x 88..152, y -56..+56), upright shaft (x 40, y 0), grain
  bins and sack stacks on the meal floor; two millstone tuns with hoppers on the stone floor.
- Mill race: stone channel X +196..+276 (floor Z 2, water Z 16, walls to Z 40, revetment footing
  to Z -64 for river banks) along Y -240..+240;
  overshot wheel R = 136 on an axle at (x 236, y 0, z 128); flume deck Z 272..300 from y +240 to
  the wheel crown on two trestles (y +168, +232) and wall struts.

Usage:
    blender --background --python maps/ironvalley/props/watermill/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/watermill/textures.json
"""

from __future__ import annotations

import argparse
import math
import sys
from pathlib import Path
from typing import Sequence

import bmesh
import bpy
from mathutils import Vector

PROP_DIR = Path(__file__).resolve().parent
REPO_ROOT = PROP_DIR
for candidate in [PROP_DIR, *PROP_DIR.parents, Path.cwd()]:
    if (candidate / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts").is_dir():
        REPO_ROOT = candidate
        break

sys.path.insert(0, str(REPO_ROOT / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts"))
import blender_prop_lib as prop_lib  # noqa: E402

PROP_NAME = PROP_DIR.name
SHARED_TEX = PROP_DIR.parent / "_shared" / "textures"

# ---------------------------------------------------------------------------
# Master dimensions
# ---------------------------------------------------------------------------
X0, X1 = -304.0, 176.0          # outer walls
Y0, Y1 = -176.0, 176.0
WALL_T = 24.0
IX0, IX1 = X0 + WALL_T, X1 - WALL_T     # -280 .. +152
IY0, IY1 = Y0 + WALL_T, Y1 - WALL_T     # -152 .. +152
OVERHANG = 24.0
SINK_Z = -24.0
FLOOR0_Z = 4.0
FLOOR1_Z = 180.0
SLAB_T = 16.0
WALL_TOP_Z = 324.0
PITCH = math.radians(42.0)
RIDGE_Z = WALL_TOP_Z + (Y1 + 0.0) * math.tan(PITCH)
ROOF_T = 10.0

# Stair (along -X wall, rising toward +Y)
STAIR_X0, STAIR_X1 = IX0, IX0 + 64.0    # -280 .. -216
STAIR_Y0 = -96.0                         # 56u bottom landing from IY0 (-152)
STAIR_STEPS = 11
STAIR_RISE = (FLOOR1_Z - FLOOR0_Z) / STAIR_STEPS  # 16
STAIR_RUN = 20.0                         # 11 * 20 = 220u run (slope ~38.7 deg, walkable)
STAIR_Y1 = STAIR_Y0 + STAIR_STEPS * STAIR_RUN     # +124
HOLE_Y0 = STAIR_Y0 + 36.0               # -60 (>= 102u standing headroom under upper slab)

# Partition on the upper floor
PART_X = -40.0
PART_T = 12.0
PART_DOOR = (-40.0, 56.0)

# Mill race / wheel / flume
RACE_X0, RACE_X1 = 196.0, 276.0
RACE_WALL_T = 24.0
RACE_Y0, RACE_Y1 = -240.0, 240.0
RACE_FLOOR_Z = 2.0
WATER_Z = 16.0
RACE_WALL_Z = 40.0
RACE_SINK_Z = -64.0    # deep revetment footing so the race reads as a bank wall on slopes
WHEEL_X = 236.0
WHEEL_HALF_W = 32.0
WHEEL_R = 136.0
AXLE_Z = 128.0
FLUME_Z0 = 272.0
FLUME_Z1 = 300.0
FLUME_X0, FLUME_X1 = 208.0, 264.0

# Openings: (kind, centre along wall, width, z0, z1)
FRONT_OPENINGS = [
    ("door", -120.0, 96.0, FLOOR0_Z, FLOOR0_Z + 128.0),
    ("window", 60.0, 56.0, 68.0, 120.0),
    ("window", -200.0, 64.0, 216.0, 288.0),
    ("window", 100.0, 64.0, 216.0, 288.0),
]
REAR_OPENINGS = [
    ("door", 60.0, 80.0, FLOOR0_Z, FLOOR0_Z + 112.0),
    ("window", -150.0, 56.0, 68.0, 120.0),
    ("window", -150.0, 64.0, 216.0, 288.0),
    ("window", 100.0, 64.0, 216.0, 288.0),
]
WEST_OPENINGS = [
    ("window", 40.0, 64.0, 216.0, 288.0),
]
EAST_OPENINGS = [
    ("window", 100.0, 56.0, 68.0, 120.0),
    ("window", -90.0, 64.0, 216.0, 288.0),
]


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    p.add_argument("--interior-shots", help="Optional directory for extra interior check renders")
    return p.parse_args(argv)


# ---------------------------------------------------------------------------
# Geometry accumulator (one mesh object per material)
# ---------------------------------------------------------------------------
BOX_FACES = [
    (0, 3, 2, 1),  # -Z
    (4, 5, 6, 7),  # +Z
    (0, 1, 5, 4),  # -Y
    (2, 3, 7, 6),  # +Y
    (1, 2, 6, 5),  # +X
    (3, 0, 4, 7),  # -X
]


class Acc:
    def __init__(self, name: str, material: bpy.types.Material) -> None:
        self.name = name
        self.material = material
        self.bm = bmesh.new()
        self.uv = self.bm.loops.layers.uv.verify()

    def _uv_face(self, face, upt: float, fit) -> None:
        if fit is not None:
            origin, u_axis, v_axis, su, sv = fit
            for loop in face.loops:
                d = loop.vert.co - origin
                loop[self.uv].uv = (d.dot(u_axis) / su, d.dot(v_axis) / sv)
            return
        inv = 1.0 / upt
        n = face.normal
        ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
        for loop in face.loops:
            co = loop.vert.co
            if az >= ax and az >= ay:
                u, v = co.x * inv, co.y * inv
            elif ax >= ay:
                u, v = co.y * inv, co.z * inv
            else:
                u, v = co.x * inv, co.z * inv
            loop[self.uv].uv = (u, v)

    def mesh(self, verts, faces, *, upt: float = 128.0, fit=None) -> None:
        vs = [self.bm.verts.new(Vector(v)) for v in verts]
        for f in faces:
            try:
                face = self.bm.faces.new([vs[i] for i in f])
            except ValueError:
                continue
            face.normal_update()
            self._uv_face(face, upt, fit)

    def box(self, x0, x1, y0, y1, z0, z1, *, upt: float = 128.0, fit=None) -> None:
        xa, xb = sorted((x0, x1))
        ya, yb = sorted((y0, y1))
        za, zb = sorted((z0, z1))
        if xb - xa < 1e-3 or yb - ya < 1e-3 or zb - za < 1e-3:
            return
        verts = [
            (xa, ya, za), (xb, ya, za), (xb, yb, za), (xa, yb, za),
            (xa, ya, zb), (xb, ya, zb), (xb, yb, zb), (xa, yb, zb),
        ]
        self.mesh(verts, BOX_FACES, upt=upt, fit=fit)

    def obox(self, center, u, v, size, *, upt: float = 128.0, fit=None) -> None:
        """Oriented box: `u`, `v` unit axes (w = u x v), `size` = (su, sv, sw)."""
        c = Vector(center)
        u = Vector(u).normalized()
        v = Vector(v).normalized()
        w = u.cross(v).normalized()
        hu, hv, hw = 0.5 * size[0], 0.5 * size[1], 0.5 * size[2]
        verts = []
        for sz in (-1, 1):
            for sy, sx in ((-1, -1), (-1, 1), (1, 1), (1, -1)):
                verts.append(c + u * (sx * hu) + v * (sy * hv) + w * (sz * hw))
        self.mesh(verts, BOX_FACES, upt=upt, fit=fit)

    def prism(self, poly, z0, z1, *, upt: float = 128.0) -> None:
        """Vertical prism from a convex XY polygon (counter-clockwise)."""
        n = len(poly)
        verts = [(p[0], p[1], z0) for p in poly] + [(p[0], p[1], z1) for p in poly]
        faces = [tuple(reversed(range(n))), tuple(range(n, 2 * n))]
        for i in range(n):
            j = (i + 1) % n
            faces.append((i, j, n + j, n + i))
        self.mesh(verts, faces, upt=upt)

    def cyl_x(self, x0, x1, cy, cz, r, n=12, *, upt: float = 64.0) -> None:
        """Cylinder along X."""
        ring = [(cy + r * math.cos(2 * math.pi * k / n), cz + r * math.sin(2 * math.pi * k / n)) for k in range(n)]
        verts = [(x0, y, z) for y, z in ring] + [(x1, y, z) for y, z in ring]
        faces = [tuple(reversed(range(n))), tuple(range(n, 2 * n))]
        for i in range(n):
            j = (i + 1) % n
            faces.append((i, j, n + j, n + i))
        self.mesh(verts, faces, upt=upt)

    def finalize(self) -> bpy.types.Object | None:
        if not self.bm.faces:
            self.bm.free()
            return None
        return prop_lib._link_mesh_object(self.name, self.bm, self.material)


def ngon(cx: float, cy: float, r: float, n: int, phase: float = 0.0) -> list[tuple[float, float]]:
    return [
        (cx + r * math.cos(phase + 2 * math.pi * k / n), cy + r * math.sin(phase + 2 * math.pi * k / n))
        for k in range(n)
    ]


# ---------------------------------------------------------------------------
# Collision helpers
# ---------------------------------------------------------------------------
_col_counter = [0]


def col_box(label: str, x0, x1, y0, y1, z0, z1, surface: str = "", *, clip: bool = False, numbered: bool = True) -> None:
    """`clip=True` emits a movement-only `col_clip_*` box; `numbered=False` keeps `label` as-is
    (sub-pieces of an already numbered hull, so the running counter / later names stay stable)."""
    xa, xb = sorted((x0, x1))
    ya, yb = sorted((y0, y1))
    za, zb = sorted((z0, z1))
    if xb - xa < 0.5 or yb - ya < 0.5 or zb - za < 0.5:
        return
    if numbered:
        _col_counter[0] += 1
        label = f"{label}_{_col_counter[0]:03d}"
    prop_lib.add_col_box(
        label,
        ((xa + xb) * 0.5, (ya + yb) * 0.5, (za + zb) * 0.5),
        (xb - xa, yb - ya, zb - za),
        surface=surface,
        clip=clip,
    )


def col_hull(label: str, points, surface: str = "") -> None:
    _col_counter[0] += 1
    prop_lib.add_col_hull(f"{label}_{_col_counter[0]:03d}", points, surface=surface)


def col_prism(label: str, poly, z0, z1, surface: str = "") -> None:
    pts = [(p[0], p[1], z0) for p in poly] + [(p[0], p[1], z1) for p in poly]
    col_hull(label, pts, surface)


# ---------------------------------------------------------------------------
# Materials
# ---------------------------------------------------------------------------
def create_materials(manifest: dict[str, dict], *, lod1: bool = False) -> dict[str, bpy.types.Material]:
    def vfs(path: str, srgb, rough: float = 0.9, **kw) -> bpy.types.Material:
        return prop_lib.make_vfs_material(
            path, fallback_srgb=srgb, roughness=rough, metallic=0.0, preview_manifest=manifest, **kw
        )

    mats = {
        "stone": vfs("textures/town_wall/town_c38a", (0.33, 0.31, 0.28)),
        "quoin": vfs("textures/castle_wall/castle_c17", (0.47, 0.46, 0.43)),
        "plaster": vfs("textures/egypt_walls_sd/stucco02", (0.62, 0.58, 0.52), 0.93),
        "timber": vfs("textures/town_wood/wood_c01", (0.27, 0.24, 0.22), 0.88),
        "darkwood": vfs("textures/wood/wood_m06a", (0.20, 0.15, 0.11), 0.86),
        "planks": vfs("textures/wood/wood_m02", (0.26, 0.21, 0.17), 0.86),
        "flags": vfs("textures/town_floor/floor_d01", (0.36, 0.36, 0.35), 0.9),
        "iron": vfs("textures/metals_sd/detail_b", (0.30, 0.29, 0.28), 0.6),
        "shutter": vfs("textures/town_window/shudder_c04", (0.30, 0.25, 0.21), 0.85),
        "water": vfs("textures/liquids_sd/siwa_water", (0.20, 0.27, 0.27), 0.2, double_sided=True),
    }
    mats["roof"] = prop_lib.make_original_material(
        "iv_clay_roof",
        SHARED_TEX / "clay_roof_albedo.jpg",
        normal_path=None if lod1 else SHARED_TEX / "clay_roof_n.jpg",
        roughness=0.82,
    )
    return mats


class Parts:
    def __init__(self, mats: dict[str, bpy.types.Material], prefix: str) -> None:
        self.a = {k: Acc(f"{prefix}_{k}", m) for k, m in mats.items()}

    def __getitem__(self, k: str) -> Acc:
        return self.a[k]

    def finalize(self) -> None:
        for acc in self.a.values():
            acc.finalize()


# ---------------------------------------------------------------------------
# Walls with openings
# ---------------------------------------------------------------------------
def wall_pieces(a0: float, a1: float, z0: float, z1: float, openings) -> list[tuple[float, float, float, float]]:
    """Split a wall span [a0, a1] x [z0, z1] into solid rectangles around openings in that band."""
    ops = sorted(
        [(c - 0.5 * w, c + 0.5 * w, max(oz0, z0), min(oz1, z1)) for _, c, w, oz0, oz1 in openings
         if oz1 > z0 + 0.5 and oz0 < z1 - 0.5],
    )
    out = []
    cur = a0
    for o0, o1, oz0, oz1 in ops:
        if o0 > cur:
            out.append((cur, o0, z0, z1))
        if oz0 > z0:
            out.append((o0, o1, z0, oz0))
        if oz1 < z1:
            out.append((o0, o1, oz1, z1))
        cur = max(cur, o1)
    if a1 > cur:
        out.append((cur, a1, z0, z1))
    return out


def wall_coords(side: str, a0, a1, z0, z1, inset: float = 0.0, thick: float = WALL_T):
    """Box coords of a wall slice. `side` in {"front","rear","west","east"}."""
    if side == "front":
        return (a0, a1, Y0 + inset, Y0 + inset + thick, z0, z1)
    if side == "rear":
        return (a0, a1, Y1 - inset - thick, Y1 - inset, z0, z1)
    if side == "west":
        return (X0 + inset, X0 + inset + thick, a0, a1, z0, z1)
    return (X1 - inset - thick, X1 - inset, a0, a1, z0, z1)


SIDES = {
    "front": (X0, X1, FRONT_OPENINGS),
    "rear": (X0, X1, REAR_OPENINGS),
    "west": (Y0, Y1, WEST_OPENINGS),
    "east": (Y0, Y1, EAST_OPENINGS),
}


def outward(side: str) -> Vector:
    return {
        "front": Vector((0, -1, 0)),
        "rear": Vector((0, 1, 0)),
        "west": Vector((-1, 0, 0)),
        "east": Vector((1, 0, 0)),
    }[side]


def face_box(side: str, a0, a1, z0, z1, t0, t1):
    """Box on a wall face: t0..t1 = distance outward from the outer wall plane (negative = inside)."""
    if side == "front":
        return (a0, a1, Y0 - t1, Y0 - t0, z0, z1)
    if side == "rear":
        return (a0, a1, Y1 + t0, Y1 + t1, z0, z1)
    if side == "west":
        return (X0 - t1, X0 - t0, a0, a1, z0, z1)
    return (X1 + t0, X1 + t1, a0, a1, z0, z1)


def build_walls(p: Parts, *, collision: bool) -> None:
    for side, (a0, a1, openings) in SIDES.items():
        # Ground storey: rubble stone. Upper storey: plaster.
        for (b0, b1, z0, z1) in wall_pieces(a0, a1, SINK_Z, FLOOR1_Z, openings):
            p["stone"].box(*wall_coords(side, b0, b1, z0, z1), upt=128.0)
        for (b0, b1, z0, z1) in wall_pieces(a0, a1, FLOOR1_Z, WALL_TOP_Z, openings):
            p["plaster"].box(*wall_coords(side, b0, b1, z0, z1), upt=128.0)
        if collision:
            for (b0, b1, z0, z1) in wall_pieces(a0, a1, SINK_Z, WALL_TOP_Z, openings):
                col_box(f"wall_{side}", *wall_coords(side, b0, b1, z0, z1))


def build_quoins_and_trim(p: Parts) -> None:
    # Ashlar quoins on the ground-storey corners (alternating long/short blocks).
    corners = [(X0, Y0, -1, -1), (X1, Y0, 1, -1), (X0, Y1, -1, 1), (X1, Y1, 1, 1)]
    for cx, cy, sx, sy in corners:
        z = SINK_Z + 8.0
        k = 0
        while z < FLOOR1_Z - 4.0:
            h = 28.0
            long_a, long_b = (40.0, 22.0) if k % 2 == 0 else (22.0, 40.0)
            z1 = min(z + h, FLOOR1_Z)
            # block along X face and along Y face, proud by 3u
            xa = cx - sx * long_a
            p["quoin"].box(min(cx + sx * 3, xa), max(cx + sx * 3, xa), cy + sy * 3, cy - sy * 10, z, z1 - 2, upt=64.0)
            ya = cy - sy * long_b
            p["quoin"].box(cx + sx * 3, cx - sx * 10, min(cy + sy * 3, ya), max(cy + sy * 3, ya), z, z1 - 2, upt=64.0)
            z += h
            k += 1
    # Stone plinth course and timber belt beam between storeys.
    p["quoin"].box(X0 - 4, X1 + 4, Y0 - 4, Y1 + 4, SINK_Z, 12.0, upt=96.0)
    p["timber"].box(X0 - 5, X1 + 5, Y0 - 5, Y1 + 5, FLOOR1_Z - 12.0, FLOOR1_Z + 4.0, upt=96.0)
    p["timber"].box(X0 - 4, X1 + 4, Y0 - 4, Y1 + 4, WALL_TOP_Z - 10.0, WALL_TOP_Z, upt=96.0)


def build_openings_trim(p: Parts, *, collision: bool) -> None:
    for side, (_a0, _a1, openings) in SIDES.items():
        for kind, c, w, z0, z1 in openings:
            o0, o1 = c - 0.5 * w, c + 0.5 * w
            ground = z1 <= FLOOR1_Z
            frame = p["quoin"] if ground else p["timber"]
            fw = 10.0
            # jambs (proud of the facade) and head
            frame.box(*face_box(side, o0 - fw, o0, z0 if kind == "door" else z0 - 6, z1 + fw, -2, 3), upt=64.0)
            frame.box(*face_box(side, o1, o1 + fw, z0 if kind == "door" else z0 - 6, z1 + fw, -2, 3), upt=64.0)
            frame.box(*face_box(side, o0 - fw - 4, o1 + fw + 4, z1, z1 + 14, -2, 4), upt=64.0)
            # reveal linings so the wall thickness reads (timber)
            for lin0, lin1 in ((o0, o0 + 3), (o1 - 3, o1)):
                p["timber"].box(*face_box(side, lin0, lin1, z0, z1, -WALL_T, 0.0), upt=64.0)
            p["timber"].box(*face_box(side, o0, o1, z1 - 3, z1, -WALL_T, 0.0), upt=64.0)
            if kind == "window":
                # projecting stone sill outside, timber sill board inside (lean-on cover)
                p["quoin"].box(*face_box(side, o0 - 8, o1 + 8, z0 - 6, z0, -2, 7), upt=64.0)
                p["planks"].box(*face_box(side, o0 - 6, o1 + 6, z0 - 4, z0, -WALL_T - 8, -WALL_T + 1), upt=64.0)
                # mullion cross
                p["timber"].box(*face_box(side, c - 2, c + 2, z0, z1, -14, -10), upt=64.0)
                p["timber"].box(*face_box(side, o0, o1, 0.5 * (z0 + z1) - 2, 0.5 * (z0 + z1) + 2, -14, -10), upt=64.0)
                if not ground:
                    # open shutters on the plaster storey (one half of the stock pair texture each)
                    sh_w = 0.5 * w
                    for s0, s1, u0 in ((o0 - fw - sh_w, o0 - fw, 0.0), (o1 + fw, o1 + fw + sh_w, 0.5)):
                        bx = face_box(side, s0, s1, z0, z1, 3, 5)
                        if side in ("front", "rear"):
                            u_axis = Vector((1, 0, 0))
                            origin = Vector((s0, 0, z0))
                        else:
                            u_axis = Vector((0, 1, 0))
                            origin = Vector((0, s0, z0))
                        # Map each leaf onto its half of the stock shutter-pair texture.
                        origin = origin - u_axis * (u0 * sh_w * 2.0)
                        fit = (origin, u_axis, Vector((0, 0, 1)), sh_w * 2.0, z1 - z0)
                        p["shutter"].box(*bx, fit=fit)
            else:
                # threshold step
                p["quoin"].box(*face_box(side, o0 - 4, o1 + 4, SINK_Z, FLOOR0_Z, -WALL_T, 14), upt=64.0)
                if collision:
                    col_box("threshold", *face_box(side, o0, o1, SINK_Z, FLOOR0_Z, -WALL_T, 14))


def build_fachwerk(p: Parts) -> None:
    """Dark timber framing proud of the upper-storey plaster (posts, rails, corner braces)."""
    zb, zt = FLOOR1_Z + 4.0, WALL_TOP_Z - 10.0
    for side, (a0, a1, openings) in SIDES.items():
        wins = [(c - 0.5 * w - 10, c + 0.5 * w + 10, z0, z1) for k, c, w, z0, z1 in openings if z0 >= FLOOR1_Z]
        # sill rail under the windows and a mid rail
        p["timber"].box(*face_box(side, a0, a1, 204.0, 212.0, 0, 3), upt=96.0)
        # posts
        posts = [a0 + 8.0, a1 - 8.0]
        for o0, o1, _z0, _z1 in wins:
            posts += [o0 - 5.0, o1 + 5.0]
        span = a1 - a0
        n = int(span // 72.0)
        for i in range(1, n):
            a = a0 + span * i / n
            if all(not (o0 - 12 < a < o1 + 12) for o0, o1, _, _ in wins) and all(abs(a - q) > 30 for q in posts):
                posts.append(a)
        for a in posts:
            p["timber"].box(*face_box(side, a - 5, a + 5, zb, zt, 0, 3), upt=96.0)
        # corner braces (diagonal) in the end bays
        for end, sgn in ((a0 + 13.0, 1.0), (a1 - 13.0, -1.0)):
            run = 56.0
            if any(o0 - 4 < end + sgn * run < o1 + 4 or o0 - 4 < end < o1 + 4 for o0, o1, _, _ in wins):
                continue
            mid_a = end + sgn * run * 0.5
            mid_z = 0.5 * (zb + 204.0)
            length = math.hypot(run, 204.0 - zb)
            n_out = outward(side)
            if side in ("front", "rear"):
                along = Vector((sgn, 0, 0))
                centre = Vector((mid_a, (Y0 if side == "front" else Y1), mid_z)) + n_out * 1.5
            else:
                along = Vector((0, sgn, 0))
                centre = Vector(((X0 if side == "west" else X1), mid_a, mid_z)) + n_out * 1.5
            dirv = (along * run + Vector((0, 0, 204.0 - zb))).normalized()
            p["timber"].obox(centre, dirv, n_out, (length, 3.0, 9.0), upt=96.0)


def build_gables_and_roof(p: Parts, *, collision: bool, lod1: bool = False) -> None:
    tanp = math.tan(PITCH)
    eave_z = WALL_TOP_Z - OVERHANG * tanp
    # Gable triangles (plaster) on the -X and +X ends.
    for gx0, gx1, sgn in ((X0, X0 + WALL_T, -1.0), (X1 - WALL_T, X1, 1.0)):
        tri = [(Y0, WALL_TOP_Z), (Y1, WALL_TOP_Z), (0.0, RIDGE_Z)]
        verts = [(gx0, y, z) for y, z in tri] + [(gx1, y, z) for y, z in tri]
        faces = [(0, 2, 1), (3, 4, 5), (0, 1, 4, 3), (1, 2, 5, 4), (2, 0, 3, 5)]
        p["plaster"].mesh(verts, faces, upt=128.0)
        if collision:
            col_hull("gable", verts)
        if not lod1:
            xo = (gx0 if sgn < 0 else gx1) + sgn * 1.5
            # king post, collar and struts
            p["timber"].box(xo - 1.5, xo + 1.5, -5, 5, WALL_TOP_Z, RIDGE_Z - 6, upt=96.0)
            cz = WALL_TOP_Z + 70.0
            half = (RIDGE_Z - cz) / tanp
            p["timber"].box(xo - 1.5, xo + 1.5, -half, half, cz - 4, cz + 4, upt=96.0)
            for sy in (-1.0, 1.0):
                y_a = sy * (Y1 - 30.0)
                c = Vector((xo, 0.5 * (y_a + sy * 10.0), 0.5 * (WALL_TOP_Z + cz)))
                d = Vector((0, sy * 10.0 - y_a, cz - WALL_TOP_Z))
                p["timber"].obox(c, d.normalized(), Vector((1, 0, 0)), (d.length, 3.0, 8.0), upt=96.0)
            # small attic vent / sack-hoist opening (dark panel)
            p["darkwood"].box(xo - 2, xo + 2, -22, 22, cz + 12, cz + 52, upt=64.0)
    # Roof slabs.
    rx0, rx1 = X0 - OVERHANG, X1 + OVERHANG
    slope_len = (Y1 + OVERHANG) / math.cos(PITCH)
    for sy in (-1.0, 1.0):
        up = Vector((0, -sy * math.cos(PITCH), math.sin(PITCH)))  # up-slope direction
        n = Vector((0, sy * math.sin(PITCH), math.cos(PITCH)))     # outward normal
        eave = Vector((0, sy * (Y1 + OVERHANG), eave_z))
        centre_bottom = eave + up * (0.5 * slope_len)
        centre = centre_bottom + n * (0.5 * ROOF_T)
        fit = (eave, Vector((1, 0, 0)), up, 128.0, 128.0)
        p["roof"].obox(
            (0.5 * (rx0 + rx1), centre.y, centre.z), Vector((1, 0, 0)), up, (rx1 - rx0, slope_len, ROOF_T), fit=fit
        )
        if collision:
            pts = []
            for x in (rx0, rx1):
                for s in (0.0, slope_len):
                    for t in (0.0, ROOF_T):
                        q = eave + up * s + n * t
                        pts.append((x, q.y, q.z))
            col_hull("roof", pts, surface="roof")
        if not lod1:
            # timber fascia/bargeboards
            p["timber"].obox(
                (0.5 * (rx0 + rx1), eave.y + sy * 2.0, eave.z - 3.0), Vector((1, 0, 0)), Vector((0, 0, 1)),
                (rx1 - rx0, 14.0, 6.0), upt=96.0,
            )
            for x in (rx0 - 1.0, rx1 + 1.0):
                c = eave + up * (0.5 * slope_len) + n * 2.0
                p["timber"].obox((x, c.y, c.z), up, Vector((1, 0, 0)), (slope_len, 18.0, 6.0), upt=96.0)
    # Ridge cap (clay).
    p["roof"].obox((0.5 * (rx0 + rx1), 0.0, RIDGE_Z + ROOF_T * 0.6), Vector((1, 0, 0)), Vector((0, 1, 0)),
                   (rx1 - rx0, 22.0, 14.0), upt=128.0)
    if not lod1:
        # Exposed tie beams under the roof inside the stone floor.
        for x in (-232.0, -136.0, 8.0, 104.0):
            p["darkwood"].box(x - 7, x + 7, IY0, IY1, WALL_TOP_Z - 14, WALL_TOP_Z, upt=96.0)
        p["darkwood"].box(X0 + WALL_T, X1 - WALL_T, -7, 7, RIDGE_Z - 40, RIDGE_Z - 26, upt=96.0)


def build_floors_and_stairs(p: Parts, *, collision: bool) -> None:
    # Ground floor flagstones (and the solid floor under it).
    p["flags"].box(IX0, IX1, IY0, IY1, SINK_Z, FLOOR0_Z, upt=128.0)
    if collision:
        col_box("floor0", IX0, IX1, IY0, IY1, SINK_Z, FLOOR0_Z)
    # Upper plank floor with a stairwell over the stair top.
    z0, z1 = FLOOR1_Z - SLAB_T, FLOOR1_Z
    slabs = [
        (STAIR_X1, IX1, IY0, IY1),
        (IX0, STAIR_X1, IY0, HOLE_Y0),
        (IX0, STAIR_X1, STAIR_Y1, IY1),
    ]
    for x0, x1, y0, y1 in slabs:
        p["planks"].box(x0, x1, y0, y1, z0, z1, upt=128.0)
        if collision:
            col_box("floor1", x0, x1, y0, y1, z0, z1, surface="wood")
    # Floor joists (visible from the meal floor) and a main summer beam.
    for x in range(-248, 152, 56):
        if STAIR_X0 - 8 < x < STAIR_X1 + 8:
            continue
        p["darkwood"].box(x - 6, x + 6, IY0, IY1, z0 - 12, z0, upt=96.0)
    p["darkwood"].box(STAIR_X1, IX1, -10, 10, z0 - 22, z0, upt=96.0)
    # Stair: solid stepped timber blocks + walkable ramp hull.
    for i in range(STAIR_STEPS):
        sy0 = STAIR_Y0 + i * STAIR_RUN
        top = FLOOR0_Z + (i + 1) * STAIR_RISE
        p["planks"].box(STAIR_X0, STAIR_X1, sy0, sy0 + STAIR_RUN + (IY1 - STAIR_Y1 if i == STAIR_STEPS - 1 else 0.0),
                        FLOOR0_Z, top, upt=64.0)
    # Stringer on the open side.
    sl = Vector((0, STAIR_Y1 - STAIR_Y0, FLOOR1_Z - FLOOR0_Z))
    c = Vector((STAIR_X1 + 3, 0.5 * (STAIR_Y0 + STAIR_Y1), 0.5 * (FLOOR0_Z + FLOOR1_Z) + 4))
    p["darkwood"].obox(c, sl.normalized(), Vector((1, 0, 0)), (sl.length, 20.0, 6.0), upt=96.0)
    if collision:
        x0, x1 = STAIR_X0, STAIR_X1
        col_hull(
            "stair",
            [
                (x0, STAIR_Y0, FLOOR0_Z), (x1, STAIR_Y0, FLOOR0_Z),
                (x0, STAIR_Y1, FLOOR0_Z), (x1, STAIR_Y1, FLOOR0_Z),
                (x0, STAIR_Y1, FLOOR1_Z), (x1, STAIR_Y1, FLOOR1_Z),
            ],
            surface="wood",
        )
    # Stairwell railings (crouch-height cover on the upper floor) with an exit gap at the top.
    rail_z0, rail_z1 = FLOOR1_Z, FLOOR1_Z + 40.0
    rails = [
        (STAIR_X1 - 4, STAIR_X1 + 4, HOLE_Y0, 80.0),
        (STAIR_X0, STAIR_X1 + 4, HOLE_Y0 - 8, HOLE_Y0),
    ]
    for x0, x1, y0, y1 in rails:
        p["darkwood"].box(x0, x1, y0, y1, rail_z1 - 6, rail_z1, upt=64.0)
        # balusters
        if x1 - x0 < y1 - y0:
            balusters = [(x0 + 2, x1 - 2, y - 2, y + 2) for y in range(int(y0) + 8, int(y1), 20)]
        else:
            balusters = [(x - 2, x + 2, y0 + 2, y1 - 2) for x in range(int(x0) + 8, int(x1), 20)]
        for bx0, bx1, by0, by1 in balusters:
            p["darkwood"].box(bx0, bx1, by0, by1, rail_z0, rail_z1 - 6, upt=64.0)
        if collision:
            # Open balustrade: the full volume only blocks movement (col_clip_*); the handrail
            # and balusters get thin solid boxes so bullets / sight pass between them.
            col_box("rail", x0, x1, y0, y1, rail_z0, rail_z1, surface="wood", clip=True)
            base = f"rail_{_col_counter[0]:03d}"
            col_box(f"{base}_top", x0, x1, y0, y1, rail_z1 - 6, rail_z1, surface="wood", numbered=False)
            for i, (bx0, bx1, by0, by1) in enumerate(balusters):
                col_box(f"{base}_bal{i}", bx0, bx1, by0, by1, rail_z0, rail_z1 - 6, surface="wood", numbered=False)


def build_partition(p: Parts, *, collision: bool) -> None:
    """Upper-floor stud partition at x = PART_X with a 96u doorway."""
    d0, d1 = PART_DOOR
    z0, z1 = FLOOR1_Z, WALL_TOP_Z
    door_top = FLOOR1_Z + 120.0
    x0, x1 = PART_X - 0.5 * PART_T, PART_X + 0.5 * PART_T
    pieces = [(IY0, d0, z0, z1), (d1, IY1, z0, z1), (d0, d1, door_top, z1)]
    for y0, y1, za, zb in pieces:
        p["plaster"].box(x0, x1, y0, y1, za, zb, upt=128.0)
        if collision:
            col_box("partition", x0, x1, y0, y1, za, zb)
    # exposed studs, head and door posts on both faces
    for side in (-1.0, 1.0):
        xf = PART_X + side * (0.5 * PART_T + 1.5)
        for y in (IY0 + 6, d0 - 5, d1 + 5, IY1 - 6, -110.0, 110.0):
            p["timber"].box(xf - 1.5, xf + 1.5, y - 5, y + 5, z0, z1, upt=96.0)
        p["timber"].box(xf - 1.5, xf + 1.5, d0 - 10, d1 + 10, door_top, door_top + 10, upt=96.0)
        p["timber"].box(xf - 1.5, xf + 1.5, IY0, IY1, z0, z0 + 8, upt=96.0)


def build_machinery(p: Parts, *, collision: bool) -> None:
    # Pit-wheel casing where the wheel axle enters (meal floor, against the +X wall).
    p["darkwood"].box(88.0, IX1, -56.0, 56.0, FLOOR0_Z, FLOOR1_Z - SLAB_T - 12.0, upt=96.0)
    for y in (-56.0, 0.0, 56.0):
        p["timber"].box(84.0, 92.0, y - 5, y + 5, FLOOR0_Z, FLOOR1_Z - SLAB_T, upt=96.0)
    if collision:
        col_box("pitwheel", 88.0, IX1, -56.0, 56.0, FLOOR0_Z, FLOOR1_Z - SLAB_T, surface="wood")
    # Wallower axle through the casing toward the upright shaft (overhead).
    p["darkwood"].cyl_x(40.0, 96.0, 0.0, AXLE_Z, 9.0, 8)
    # Upright shaft through both floors to the crown wheel under the roof.
    p["darkwood"].box(28.0, 52.0, -12.0, 12.0, FLOOR0_Z, RIDGE_Z - 40.0, upt=96.0)
    if collision:
        col_box("shaft", 28.0, 52.0, -12.0, 12.0, FLOOR0_Z, FLOOR1_Z - SLAB_T, surface="wood")
        col_box("shaft", 28.0, 52.0, -12.0, 12.0, FLOOR1_Z, WALL_TOP_Z, surface="wood")
    # Great spur wheel (overhead on the meal floor) and crown wheel (under the roof).
    p["darkwood"].prism(ngon(40.0, 0.0, 60.0, 16), 112.0, 126.0, upt=64.0)
    p["iron"].prism(ngon(40.0, 0.0, 22.0, 8), 106.0, 132.0, upt=64.0)
    p["darkwood"].prism(ngon(40.0, 0.0, 44.0, 12), WALL_TOP_Z - 40.0, WALL_TOP_Z - 28.0, upt=64.0)
    if collision:
        col_prism("spurwheel", ngon(40.0, 0.0, 60.0, 16), 112.0, 126.0, surface="wood")
    # Meal bins against the rear wall and sack stacks by the front wall (crouch cover).
    bins = [(-200.0, -128.0, IY1 - 56.0, IY1, 56.0), (-104.0, -48.0, IY1 - 56.0, IY1, 56.0)]
    for x0, x1, y0, y1, h in bins:
        p["planks"].box(x0, x1, y0, y1, FLOOR0_Z, FLOOR0_Z + h, upt=64.0)
        p["darkwood"].box(x0 - 2, x1 + 2, y0 - 2, y0 + 4, FLOOR0_Z + h - 6, FLOOR0_Z + h + 2, upt=64.0)
        if collision:
            col_box("bin", x0, x1, y0, y1, FLOOR0_Z, FLOOR0_Z + h, surface="wood")
    sacks = [(-40.0, 16.0, IY0, IY0 + 40.0, 44.0), (-28.0, 4.0, IY0, IY0 + 32.0, 72.0)]
    for x0, x1, y0, y1, h in sacks:
        p["plaster"].box(x0, x1, y0, y1, FLOOR0_Z, FLOOR0_Z + h, upt=48.0)
        if collision:
            col_box("sacks", x0, x1, y0, y1, FLOOR0_Z, FLOOR0_Z + h)
    # Stone floor: two millstone tuns with horse frames and hoppers (waist-high mass for cover).
    for ty in (-84.0, 84.0):
        tun = ngon(100.0, ty, 42.0, 8, math.pi / 8)
        p["darkwood"].prism(tun, FLOOR1_Z, FLOOR1_Z + 34.0, upt=64.0)
        p["flags"].prism(ngon(100.0, ty, 38.0, 12), FLOOR1_Z + 34.0, FLOOR1_Z + 38.0, upt=64.0)
        # horse frame legs and hopper
        for dx, dy in ((-24, -24), (24, -24), (24, 24), (-24, 24)):
            p["timber"].box(100 + dx - 3, 100 + dx + 3, ty + dy - 3, ty + dy + 3, FLOOR1_Z + 34.0, FLOOR1_Z + 76.0)
        hop0, hop1 = FLOOR1_Z + 70.0, FLOOR1_Z + 104.0
        verts = [
            (100 - 10, ty - 10, hop0), (100 + 10, ty - 10, hop0), (100 + 10, ty + 10, hop0), (100 - 10, ty + 10, hop0),
            (100 - 30, ty - 30, hop1), (100 + 30, ty - 30, hop1), (100 + 30, ty + 30, hop1), (100 - 30, ty + 30, hop1),
        ]
        p["planks"].mesh(verts, BOX_FACES, upt=64.0)
        if collision:
            col_prism("tun", tun, FLOOR1_Z, FLOOR1_Z + 38.0, surface="wood")
            col_hull("hopper", verts + [(100 - 26, ty - 26, FLOOR1_Z + 38.0), (100 + 26, ty + 26, FLOOR1_Z + 38.0),
                                        (100 - 26, ty + 26, FLOOR1_Z + 38.0), (100 + 26, ty - 26, FLOOR1_Z + 38.0)],
                     surface="wood")
    # Grain crates in the west upper room.
    for x0, x1, y0, y1, h in ((-96.0, -52.0, 70.0, 118.0, 48.0), (-96.0, -60.0, IY0 + 2.0, IY0 + 42.0, 40.0)):
        p["planks"].box(x0, x1, y0, y1, FLOOR1_Z, FLOOR1_Z + h, upt=48.0)
        if collision:
            col_box("crate", x0, x1, y0, y1, FLOOR1_Z, FLOOR1_Z + h, surface="wood")


def build_race(p: Parts, *, collision: bool) -> None:
    # Channel floor and the two walls (the inner one hugs the mill's +X wall).
    p["quoin"].box(RACE_X0, RACE_X1, RACE_Y0, RACE_Y1, RACE_SINK_Z, RACE_FLOOR_Z, upt=96.0)
    walls = [
        (X1, RACE_X0, RACE_Y0, RACE_Y1),
        (RACE_X1, RACE_X1 + RACE_WALL_T, RACE_Y0, RACE_Y1),
    ]
    for x0, x1, y0, y1 in walls:
        p["quoin"].box(x0, x1, y0, y1, RACE_SINK_Z, RACE_WALL_Z, upt=96.0)
        p["quoin"].box(x0 - 3, x1 + 3, y0, y1, RACE_WALL_Z, RACE_WALL_Z + 6, upt=64.0)
        if collision:
            col_box("race_wall", x0, x1, y0, y1, RACE_SINK_Z, RACE_WALL_Z + 6)
    if collision:
        col_box("race_floor", RACE_X0, RACE_X1, RACE_Y0, RACE_Y1, RACE_SINK_Z, RACE_FLOOR_Z)
    # Water surface (non-solid).
    p["water"].mesh(
        [(RACE_X0, RACE_Y0, WATER_Z), (RACE_X1, RACE_Y0, WATER_Z), (RACE_X1, RACE_Y1, WATER_Z), (RACE_X0, RACE_Y1, WATER_Z)],
        [(0, 1, 2, 3)],
        upt=256.0,
    )
    # Axle bearing pier on the outer race wall.
    p["quoin"].box(RACE_X1, RACE_X1 + RACE_WALL_T, -28.0, 28.0, RACE_WALL_Z, AXLE_Z - 12.0, upt=64.0)
    p["darkwood"].box(RACE_X1 - 2, RACE_X1 + RACE_WALL_T + 2, -18.0, 18.0, AXLE_Z - 12.0, AXLE_Z + 12.0, upt=64.0)
    if collision:
        col_box("pier", RACE_X1, RACE_X1 + RACE_WALL_T, -28.0, 28.0, RACE_WALL_Z, AXLE_Z + 12.0)


def build_wheel(p: Parts, *, collision: bool, lod1: bool = False) -> None:
    yz = lambda r, a: (r * math.cos(a), AXLE_Z + r * math.sin(a))  # noqa: E731
    xa, xb = WHEEL_X - WHEEL_HALF_W, WHEEL_X + WHEEL_HALF_W
    if lod1:
        ring = [yz(WHEEL_R, 2 * math.pi * k / 16) for k in range(16)]
        verts = [(xa + 4, y, z) for y, z in ring] + [(xb - 4, y, z) for y, z in ring]
        faces = [tuple(reversed(range(16))), tuple(range(16, 32))] + [
            (i, (i + 1) % 16, 16 + (i + 1) % 16, 16 + i) for i in range(16)
        ]
        p["darkwood"].mesh(verts, faces, upt=96.0)
        p["iron"].cyl_x(X1 - 8, RACE_X1 + 8, 0.0, AXLE_Z, 10.0, 8)
        return
    seg = 24
    rim_depth = 20.0
    rim_t = 8.0
    # Two rims (shrouds) of 24 curved felloe segments each.
    for xr in (xa + 0.5 * rim_t, xb - 0.5 * rim_t):
        for k in range(seg):
            a = 2 * math.pi * (k + 0.5) / seg
            r_mid = WHEEL_R - 0.5 * rim_depth
            y, z = yz(r_mid, a)
            tangent = Vector((0, -math.sin(a), math.cos(a)))
            radial = Vector((0, math.cos(a), math.sin(a)))
            length = 2 * math.pi * WHEEL_R / seg * 1.04
            p["darkwood"].obox((xr, y, z), tangent, radial, (length, rim_depth, rim_t), upt=64.0)
            del radial
        # 8 spokes per rim.
        for k in range(8):
            a = 2 * math.pi * k / 8 + math.pi / 16
            r0, r1 = 20.0, WHEEL_R - rim_depth + 2
            y, z = yz(0.5 * (r0 + r1), a)
            radial = Vector((0, math.cos(a), math.sin(a)))
            p["darkwood"].obox((xr, y, z), radial, Vector((1, 0, 0)), (r1 - r0, 10.0, 10.0), upt=64.0)
    # Buckets (slanted boards) and sole boards between the rims.
    for k in range(seg):
        a = 2 * math.pi * k / seg
        y, z = yz(WHEEL_R - 9.0, a)
        tangent = Vector((0, -math.sin(a), math.cos(a)))
        radial = Vector((0, math.cos(a), math.sin(a)))
        board = (radial * 0.85 + tangent * 0.5).normalized()
        p["planks"].obox((WHEEL_X, y, z), Vector((1, 0, 0)), board, (2 * WHEEL_HALF_W - 2 * rim_t, 20.0, 3.0), upt=64.0)
        y2, z2 = yz(WHEEL_R - rim_depth - 1.5, a + math.pi / seg)
        p["planks"].obox((WHEEL_X, y2, z2), Vector((1, 0, 0)), Vector((0, -math.sin(a + math.pi / seg), math.cos(a + math.pi / seg))),
                         (2 * WHEEL_HALF_W - 2 * rim_t, 2 * math.pi * (WHEEL_R - rim_depth) / seg * 1.02, 3.0), upt=64.0)
    # Hub, iron bands and the axle through the mill wall and onto the pier bearing.
    p["darkwood"].cyl_x(xa - 6, xb + 6, 0.0, AXLE_Z, 24.0, 12)
    p["iron"].cyl_x(xa - 8, xa - 2, 0.0, AXLE_Z, 26.0, 12)
    p["iron"].cyl_x(xb + 2, xb + 8, 0.0, AXLE_Z, 26.0, 12)
    p["iron"].cyl_x(X1 - WALL_T - 4.0, RACE_X1 + RACE_WALL_T + 4.0, 0.0, AXLE_Z, 10.0, 10)
    if collision:
        ring = [yz(WHEEL_R, 2 * math.pi * k / 16) for k in range(16)]
        pts = [(xa, y, z) for y, z in ring] + [(xb, y, z) for y, z in ring]
        col_hull("wheel", pts, surface="wood")


def build_flume(p: Parts, *, collision: bool, lod1: bool = False) -> None:
    y_end = 8.0  # flume lip over the wheel crown
    yb = RACE_Y1
    # Trough: floor + two sides.
    p["planks"].box(FLUME_X0, FLUME_X1, y_end, yb, FLUME_Z0, FLUME_Z0 + 8.0, upt=64.0)
    p["planks"].box(FLUME_X0, FLUME_X0 + 6.0, y_end, yb, FLUME_Z0 + 8.0, FLUME_Z1, upt=64.0)
    p["planks"].box(FLUME_X1 - 6.0, FLUME_X1, y_end, yb, FLUME_Z0 + 8.0, FLUME_Z1, upt=64.0)
    p["water"].mesh(
        [(FLUME_X0 + 6, y_end, FLUME_Z0 + 18), (FLUME_X1 - 6, y_end, FLUME_Z0 + 18),
         (FLUME_X1 - 6, yb, FLUME_Z0 + 18), (FLUME_X0 + 6, yb, FLUME_Z0 + 18)],
        [(0, 1, 2, 3)],
        upt=256.0,
    )
    if collision:
        col_box("flume", FLUME_X0, FLUME_X1, y_end, yb, FLUME_Z0, FLUME_Z1, surface="wood")
    if lod1:
        for ty in (168.0, 232.0):
            p["darkwood"].box(FLUME_X0, FLUME_X1, ty - 6, ty + 6, RACE_FLOOR_Z, FLUME_Z0)
        return
    # Trestles standing in the race beyond the wheel.
    for ty in (168.0, 232.0):
        for tx in (FLUME_X0 + 2.0, FLUME_X1 - 2.0):
            p["darkwood"].box(tx - 6, tx + 6, ty - 6, ty + 6, RACE_FLOOR_Z, FLUME_Z0, upt=64.0)
            if collision:
                col_box("trestle", tx - 6, tx + 6, ty - 6, ty + 6, RACE_FLOOR_Z, FLUME_Z0, surface="wood")
        p["darkwood"].box(FLUME_X0 - 6, FLUME_X1 + 6, ty - 6, ty + 6, FLUME_Z0 - 14, FLUME_Z0, upt=64.0)
        c = Vector((0.5 * (FLUME_X0 + FLUME_X1), ty, 0.5 * (RACE_WALL_Z + FLUME_Z0 - 14)))
        d = Vector((FLUME_X1 - FLUME_X0 - 8, 0, FLUME_Z0 - 14 - RACE_WALL_Z))
        p["darkwood"].obox(c, d.normalized(), Vector((0, 1, 0)), (d.length, 8.0, 5.0), upt=64.0)
    # Diagonal struts from the mill wall carrying the cantilevered end.
    for sy in (40.0, 112.0):
        a = Vector((X1, sy, FLOOR1_Z + 20.0))
        b = Vector((FLUME_X0 + 8.0, sy, FLUME_Z0))
        p["darkwood"].obox((a + b) * 0.5, (b - a).normalized(), Vector((0, 1, 0)), ((b - a).length, 8.0, 8.0), upt=64.0)
        p["darkwood"].box(X1, FLUME_X0 + 8.0, sy - 4, sy + 4, FLUME_Z0 - 8.0, FLUME_Z0, upt=64.0)


# ---------------------------------------------------------------------------
# LOD0 / LOD1
# ---------------------------------------------------------------------------
def build_lod0(manifest: dict[str, dict]) -> None:
    p = Parts(create_materials(manifest), "watermill")
    build_walls(p, collision=True)
    build_quoins_and_trim(p)
    build_openings_trim(p, collision=True)
    build_fachwerk(p)
    build_gables_and_roof(p, collision=True)
    build_floors_and_stairs(p, collision=True)
    build_partition(p, collision=True)
    build_machinery(p, collision=True)
    build_race(p, collision=True)
    build_wheel(p, collision=True)
    build_flume(p, collision=True)
    p.finalize()


def build_lod1(manifest: dict[str, dict]) -> None:
    mats = create_materials(manifest, lod1=True)
    p = Parts(mats, "watermill_lod1")
    p["quoin"].box(X0 - 4, X1 + 4, Y0 - 4, Y1 + 4, SINK_Z, 12.0, upt=96.0)
    p["stone"].box(X0, X1, Y0, Y1, 12.0, FLOOR1_Z, upt=128.0)
    p["plaster"].box(X0, X1, Y0, Y1, FLOOR1_Z, WALL_TOP_Z, upt=128.0)
    p["timber"].box(X0 - 5, X1 + 5, Y0 - 5, Y1 + 5, FLOOR1_Z - 12.0, FLOOR1_Z + 4.0, upt=96.0)
    build_fachwerk(p)
    # Dark opening panels so the window rhythm reads at distance.
    for side, (_a0, _a1, openings) in SIDES.items():
        for _kind, c, w, z0, z1 in openings:
            p["darkwood"].box(*face_box(side, c - 0.5 * w, c + 0.5 * w, z0, z1, 0.0, 1.5), upt=64.0)
    build_gables_and_roof(p, collision=False, lod1=True)
    # Race, wheel and flume.
    p["quoin"].box(X1, RACE_X0, RACE_Y0, RACE_Y1, RACE_SINK_Z, RACE_WALL_Z, upt=96.0)
    p["quoin"].box(RACE_X1, RACE_X1 + RACE_WALL_T, RACE_Y0, RACE_Y1, RACE_SINK_Z, RACE_WALL_Z, upt=96.0)
    p["quoin"].box(RACE_X0, RACE_X1, RACE_Y0, RACE_Y1, RACE_SINK_Z, RACE_FLOOR_Z, upt=96.0)
    p["water"].mesh(
        [(RACE_X0, RACE_Y0, WATER_Z), (RACE_X1, RACE_Y0, WATER_Z), (RACE_X1, RACE_Y1, WATER_Z), (RACE_X0, RACE_Y1, WATER_Z)],
        [(0, 1, 2, 3)],
        upt=256.0,
    )
    build_wheel(p, collision=False, lod1=True)
    build_flume(p, collision=False, lod1=True)
    p.finalize()


def render_interior_shots(out_dir: Path) -> None:
    """Extra Blender check renders from inside the mill (not committed)."""
    out_dir.mkdir(parents=True, exist_ok=True)
    scene = bpy.context.scene
    for obj in scene.objects:
        if prop_lib.is_collision_obj(obj):
            obj.hide_render = True
    cam_data = bpy.data.cameras.new("InteriorCam")
    cam_data.lens = 14.0
    cam_data.clip_start = 1.0
    cam_data.clip_end = 20000.0
    cam = bpy.data.objects.new("InteriorCam", cam_data)
    scene.collection.objects.link(cam)
    scene.camera = cam
    light_data = bpy.data.lights.new("InteriorLight", type="POINT")
    light_data.energy = 4.0e6
    light_data.shadow_soft_size = 50.0
    light = bpy.data.objects.new("InteriorLight", light_data)
    scene.collection.objects.link(light)
    shots = {
        "meal_floor": ((-200.0, -120.0, 60.0), (100.0, 40.0, 80.0), (-100.0, 0.0, 140.0)),
        "stone_floor": ((-200.0, -110.0, 240.0), (100.0, 60.0, 220.0), (-60.0, 0.0, 300.0)),
        "wheel_side": ((620.0, -360.0, 200.0), (236.0, 0.0, 140.0), (500.0, -300.0, 600.0)),
    }
    scene.render.resolution_x = 960
    scene.render.resolution_y = 540
    for name, (pos, target, lpos) in shots.items():
        cam.location = Vector(pos)
        direction = (Vector(target) - Vector(pos)).normalized()
        cam.rotation_euler = direction.to_track_quat("-Z", "Y").to_euler()
        light.location = Vector(lpos)
        scene.render.filepath = str(out_dir / f"watermill_{name}.png")
        bpy.ops.render.render(write_still=True)


def main() -> None:
    args = parse_args()
    manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    prop_lib.reset_scene()
    build_lod0(manifest)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(PROP_DIR / "preview.png", panel_size=384, samples=16, show_collision_panel=True)
    if args.interior_shots:
        render_interior_shots(Path(args.interior_shots))
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    prop_lib.reset_scene()
    build_lod1(manifest)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
