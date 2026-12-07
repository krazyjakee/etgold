#!/usr/bin/env python3
"""Deterministic Blender builder for `blitz_cab_interior` (Opel Blitz truck cab interior).

The built-in transport truck renders the stock W:ET Opel Blitz shell
(`models/mapobjects/blitz_sd/blitzbody.md3`, read from pak0 at runtime). That shell is a single
outward-facing skin with no interior, so this asset supplies everything seen from the driver's
seat: a painted-steel cab liner (rear wall, doors, pillars, roof) with the side windows and split
windscreen cut out to the shell's glass outlines, a diamond-plate floor with gearbox tunnel and toe
board, a dashboard with gauges / switches / glovebox, a raked steering column and separate
`steering_wheel` node, pedals, gear and handbrake levers, door furniture and a buttoned leather
bench seat.

Coordinates: id Tech 3 Z-up, 32 u = 1 m, in the truck's *centered hull space* (the vehicle origin
on the ground at the footprint centre, +X forward, +Y left). The client places it under the stock
body exactly like the old procedural interior (`blitzbody.md3` local = hull + (140, 0, 0)). All
dimensions below were measured from `blitzbody.md3` (cab centreline y = +1.31) so the liner sits
~1.4 u inside the shell with no gaps or z-fighting; no stock geometry is copied.

The driver (left-hand drive) sits at y = +18; eye (52, 18, 88.5) per
`transport_truck.vehicle.toml`. The steering wheel is its own `steering_wheel` node whose origin
is the hub and whose local +Z is the steering column axis (rotate about local Z to animate).

Usage:
    python3 tools/blitz_cab_interior/gen_textures.py
    python3 .agents/skills/etgold-prop-pipeline/scripts/et_textures.py extract \
      textures/metals_sd/wall_b textures/metals_sd/duct_a2 textures/metal_misc/diamond_m03 \
      textures/props/controlpanel_c02 --hd auto \
      --out-dir /tmp/etgold-prop-cache/blitz_cab_interior \
      --manifest /tmp/etgold-prop-cache/blitz_cab_interior/textures.json
    blender --background --python tools/blitz_cab_interior/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/blitz_cab_interior/textures.json \
      [--shell-obj /tmp/blitzcab/blitzbody.md3.obj --shell-texture /tmp/.../blitz_sd.png]

`--shell-obj` (an OBJ dump of the stock body, md3-local coordinates, kept in /tmp only) is used
purely to render the fit-check preview panels; it is deleted before export.
"""

from __future__ import annotations

import argparse
import math
import sys
import tempfile
from pathlib import Path

import bmesh
import bpy
import numpy as np
from mathutils import Matrix, Vector

PROP_DIR = Path(__file__).resolve().parent
REPO_ROOT = PROP_DIR
for candidate in [PROP_DIR, *PROP_DIR.parents, Path.cwd()]:
    if (candidate / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts").is_dir():
        REPO_ROOT = candidate
        break
sys.path.insert(0, str(REPO_ROOT / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts"))
import blender_prop_lib as prop_lib  # noqa: E402
import blender_mesh_kit as kit  # noqa: E402

TEX_DIR = PROP_DIR / "textures"
OUT_GLB = (
    REPO_ROOT
    / "crates"
    / "etgold-client"
    / "assets"
    / "vehicles"
    / "blitz_cab_interior"
    / "blitz_cab_interior.glb"
)

# Cab centreline (the stock body is modelled 1.31 u off-axis).
CY = 1.31
# Body-local x offset of the stock md3 relative to centered hull space.
MD3_X_OFFSET = -140.0

# Driver (LHD) and controls.
DRIVER_Y = 18.0
EYE = Vector((52.0, DRIVER_Y, 88.5))
WHEEL_HUB = Vector((65.5, DRIVER_Y, 77.5))
COLUMN_AXIS = Vector((-0.78, 0.0, 0.62)).normalized()  # hub -> driver (wheel plane normal)
WHEEL_R = 8.5
FLOOR_Z = 50.5

# Liner inset from the stock shell and wall thickness.
LINER_INSET = 1.4
LINER_THICK = 1.0

# ---------------------------------------------------------------------------------------------
# Measured stock shell (x, half_width_from_centreline, z); half_width 0 = on the centreline.
# ---------------------------------------------------------------------------------------------
SHELL_POINTS = [
    # rear wall + rounded rear roof edge
    (27.27, 43.37, 49.0), (26.86, 43.37, 77.16), (27.83, 43.37, 103.05), (27.83, 0.0, 103.05),
    (27.27, 0.0, 49.0),
    # rear corner chamfers / B-pillar line
    (31.6, 50.25, 49.0), (31.34, 49.86, 66.39), (31.45, 49.13, 77.42), (31.7, 47.47, 99.2),
    (32.08, 43.12, 108.14), (33.06, 0.0, 108.81),
    # side window frame / cant rail
    (38.59, 48.21, 81.86), (38.67, 47.02, 97.0), (40.19, 46.75, 98.55), (37.34, 46.5, 102.56),
    (57.44, 41.08, 107.62), (57.44, 0.0, 108.3), (58.55, 44.67, 102.16),
    # door front / A-pillar
    (78.4, 46.0, 49.0), (78.33, 45.38, 66.58), (77.83, 44.91, 77.66), (68.81, 45.64, 80.39),
    (70.77, 45.31, 82.41), (67.86, 44.55, 97.45), (70.3, 44.52, 95.75), (74.0, 43.28, 101.17),
    (74.17, 38.83, 105.78), (74.17, 0.0, 106.45),
    # windscreen header and frame
    (77.22, 36.9, 102.97), (77.22, 0.0, 102.97), (78.16, 26.34, 99.06), (78.16, 0.0, 99.25),
    (78.53, 30.77, 97.53), (79.05, 32.8, 95.38), (82.25, 37.72, 80.84), (82.83, 34.64, 79.59),
    (82.84, 0.0, 81.75), (82.83, 23.56, 80.31),
    # front of footwell, kept behind the windscreen plane's downward extension (the stock scuttle
    # top bulges ahead of the glass, which would push the liner outside the windscreen)
    (86.73, 39.25, 62.0), (86.8, 39.13, 49.0), (85.3, 37.6, 70.5), (85.3, 0.0, 70.5),
]

# Side window glass outline (x, half_width, z) on the left (+Y) side, mirrored for the right.
SIDE_GLASS = [
    (38.59, 48.21, 81.86), (40.11, 48.21, 80.2), (68.81, 45.64, 80.39), (70.77, 45.31, 82.41),
    (70.23, 43.46, 95.7), (67.8, 43.49, 97.41), (40.12, 45.69, 98.5), (38.61, 45.96, 96.94),
]
# Left windscreen pane outline (x, half_width, z); the right pane mirrors it.
SCREEN_PANE = [
    (82.84, 0.0, 81.75), (82.83, 23.56, 80.31), (82.83, 34.64, 79.59), (78.12, 32.79, 94.98),
    (77.61, 30.76, 97.16), (77.23, 26.34, 98.69), (77.23, 0.0, 98.88),
]

# Side wall half-width grid (inner shell surface) for placing door furniture.
_SIDE_X = [31.5, 38.6, 58.0, 70.8, 78.0]
_SIDE_Z = [49.0, 66.4, 77.5, 81.0, 97.0, 102.3]
_SIDE_W = [
    [50.25, 49.61, 47.85, 46.69, 46.04],
    [49.86, 49.17, 47.37, 46.15, 45.41],
    [49.13, 48.48, 46.71, 45.55, 44.90],
    [48.90, 48.21, 46.56, 45.40, 44.50],
    [47.47, 47.02, 45.40, 44.52, 43.60],
    [46.80, 46.50, 44.67, 43.60, 42.00],
]


def side_w(x: float, z: float) -> float:
    """Bilinear stock-shell side half-width at (x, z)."""
    xi = np.interp(x, _SIDE_X, range(len(_SIDE_X)))
    zi = np.interp(z, _SIDE_Z, range(len(_SIDE_Z)))
    x0, z0 = int(min(math.floor(xi), len(_SIDE_X) - 2)), int(min(math.floor(zi), len(_SIDE_Z) - 2))
    fx, fz = xi - x0, zi - z0
    w = _SIDE_W
    a = w[z0][x0] * (1 - fx) + w[z0][x0 + 1] * fx
    b = w[z0 + 1][x0] * (1 - fx) + w[z0 + 1][x0 + 1] * fx
    return float(a * (1 - fz) + b * fz)


def P(x: float, w: float, z: float, side: float = 1.0) -> Vector:
    """Point at half-width `w` on `side` (+1 left / driver, -1 right) of the cab centreline."""
    return Vector((x, CY + side * w, z))


def mirrored(points):
    out = []
    for x, w, z in points:
        out.append(P(x, w, z, 1.0))
        if w > 1e-6:
            out.append(P(x, w, z, -1.0))
    return out


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--shell-obj", help="/tmp OBJ dump of blitzbody.md3 for fit-check renders only")
    p.add_argument("--shell-texture", help="/tmp preview image of blitz_sd for the shell render")
    p.add_argument("--skip-preview", action="store_true")
    p.add_argument("--preview-dir", help="Write preview PNGs here instead of the asset directory")
    p.add_argument("--skip-export", action="store_true")
    p.add_argument("--panel-size", type=int, default=640)
    p.add_argument("--samples", type=int, default=24)
    return p.parse_args(argv)


# ---------------------------------------------------------------------------------------------
# Materials
# ---------------------------------------------------------------------------------------------


def factor_material(name: str, srgb, roughness: float, metallic: float) -> bpy.types.Material:
    mat = bpy.data.materials.new(name=name)
    mat["etgold_material_source"] = "original"
    _, bsdf = prop_lib._ensure_principled(mat)
    bsdf.inputs["Base Color"].default_value = (
        prop_lib.srgb_to_linear(srgb[0]),
        prop_lib.srgb_to_linear(srgb[1]),
        prop_lib.srgb_to_linear(srgb[2]),
        1.0,
    )
    bsdf.inputs["Roughness"].default_value = roughness
    bsdf.inputs["Metallic"].default_value = metallic
    return mat


def make_materials(manifest: dict) -> dict[str, bpy.types.Material]:
    return {
        "paint": prop_lib.make_vfs_material(
            "textures/metals_sd/wall_b", (0.14, 0.14, 0.12), roughness=0.78, metallic=0.25,
            preview_manifest=manifest,
        ),
        "trim": prop_lib.make_vfs_material(
            "textures/metals_sd/duct_a2", (0.13, 0.12, 0.10), roughness=0.7, metallic=0.4,
            preview_manifest=manifest,
        ),
        "floor": prop_lib.make_vfs_material(
            "textures/metal_misc/diamond_m03", (0.17, 0.12, 0.08), roughness=0.75, metallic=0.5,
            preview_manifest=manifest,
        ),
        "gauge": prop_lib.make_vfs_material(
            "textures/props/controlpanel_c02", (0.2, 0.2, 0.18), roughness=0.4, metallic=0.0,
            preview_manifest=manifest,
        ),
        "leather": prop_lib.make_original_material(
            "blitz_cab_leather",
            TEX_DIR / "leather_albedo.png",
            normal_path=TEX_DIR / "leather_n.png",
            orm_path=TEX_DIR / "leather_orm.png",
            roughness=0.6,
        ),
        "bakelite": factor_material("blitz_cab_bakelite", (0.035, 0.03, 0.027), 0.55, 0.0),
        "steel": factor_material("blitz_cab_steel", (0.13, 0.13, 0.125), 0.5, 0.7),
        "chrome": factor_material("blitz_cab_bright_metal", (0.46, 0.45, 0.42), 0.32, 0.9),
    }


# ---------------------------------------------------------------------------------------------
# Geometry helpers
# ---------------------------------------------------------------------------------------------


def hull_object(name: str, points, material, *, units_per_tile: float = 96.0) -> bpy.types.Object:
    acc = kit.Acc(name, material, units_per_tile=units_per_tile)
    acc.hull([tuple(p) for p in points])
    return acc.link()


def apply_modifier(obj: bpy.types.Object, mod: bpy.types.Modifier) -> None:
    bpy.ops.object.select_all(action="DESELECT")
    bpy.context.view_layer.objects.active = obj
    obj.select_set(True)
    bpy.ops.object.modifier_apply(modifier=mod.name)


def offset_polygon(points, amount: float):
    """Shrink (amount > 0) a planar polygon toward its centroid by `amount` units."""
    c = sum(points, Vector()) / len(points)
    return [p + (c - p).normalized() * amount for p in points]


def cutter(points, normal: Vector, depth: float) -> bpy.types.Object:
    """Convex prism cutter through a window outline along `normal`."""
    pts = [p + normal * depth for p in points] + [p - normal * depth for p in points]
    bm = bmesh.new()
    for p in pts:
        bm.verts.new(p)
    res = bmesh.ops.convex_hull(bm, input=list(bm.verts))
    junk = list({g for g in res["geom_interior"] + res["geom_unused"] if isinstance(g, bmesh.types.BMVert)})
    if junk:
        bmesh.ops.delete(bm, geom=junk, context="VERTS")
    me = bpy.data.meshes.new("_cutter")
    bm.to_mesh(me)
    bm.free()
    obj = bpy.data.objects.new("_cutter", me)
    bpy.context.scene.collection.objects.link(obj)
    return obj


def build_liner(m) -> bpy.types.Object:
    """Painted-steel cab liner: inset hull of the shell, hollowed, with the glass cut out."""
    bm = bmesh.new()
    for p in mirrored(SHELL_POINTS):
        bm.verts.new(p)
    res = bmesh.ops.convex_hull(bm, input=list(bm.verts))
    junk = list({g for g in res["geom_interior"] + res["geom_unused"] if isinstance(g, bmesh.types.BMVert)})
    if junk:
        bmesh.ops.delete(bm, geom=junk, context="VERTS")
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    # Drop the floor plane (the diamond-plate floor closes the bottom).
    bottom = [f for f in bm.faces if f.normal.z < -0.95 and f.calc_center_median().z < 50.0]
    bmesh.ops.delete(bm, geom=bottom, context="FACES")
    bm.normal_update()
    # Inset along vertex normals so the outer face sits inside the stock shell.
    for v in bm.verts:
        n = v.normal.copy()
        if v.co.z < 49.5:
            n.z = 0.0
        if n.length > 1e-6:
            v.co -= n.normalized() * LINER_INSET
    me = bpy.data.meshes.new("liner")
    bm.to_mesh(me)
    bm.free()
    liner = bpy.data.objects.new("liner", me)
    bpy.context.scene.collection.objects.link(liner)
    me.materials.append(m["paint"])

    sol = liner.modifiers.new("solidify", "SOLIDIFY")
    sol.thickness = LINER_THICK
    sol.offset = -1.0
    sol.use_even_offset = True
    sol.use_rim = True
    apply_modifier(liner, sol)

    cutters = []
    for side in (1.0, -1.0):
        glass = [P(x, w, z, side) for x, w, z in SIDE_GLASS]
        cutters.append(cutter(offset_polygon(glass, 0.6), Vector((0.0, side, 0.0)), 8.0))
        pane = [P(x, w, z, side) for x, w, z in SCREEN_PANE]
        # Keep a 2.2 u centre divider bar between the two panes.
        pane = [p + Vector((0.0, side * 1.1, 0.0)) if abs(p.y - CY) < 1e-3 else p for p in pane]
        n = (pane[1] - pane[5]).cross(pane[2] - pane[0]).normalized()
        if n.x < 0:
            n = -n
        cutters.append(cutter(offset_polygon(pane, 0.6), n, 8.0))
    for c in cutters:
        b = liner.modifiers.new("cut", "BOOLEAN")
        b.operation = "DIFFERENCE"
        b.solver = "EXACT"
        b.object = c
        apply_modifier(liner, b)
        bpy.data.objects.remove(c, do_unlink=True)

    # Flat shading + world-unit box UVs.
    for poly in liner.data.polygons:
        poly.use_smooth = False
    prop_lib.apply_box_uv(liner, units_per_tile=96.0)
    return liner


# ---------------------------------------------------------------------------------------------
# Interior furniture
# ---------------------------------------------------------------------------------------------


def floor_and_tunnel(m) -> None:
    floor_pts = []
    for x, w in ((28.4, 42.4), (32.2, 48.8), (78.2, 44.6), (85.6, 38.0)):
        for z in (48.4, FLOOR_Z):
            floor_pts += [P(x, w, z, 1.0), P(x, w, z, -1.0)]
    hull_object("floor", floor_pts, m["floor"], units_per_tile=48.0)

    # Gearbox tunnel hump with a rounded crown.
    tunnel = []
    for x in (60.0, 85.4):
        for w, z in ((8.0, FLOOR_Z - 0.4), (7.6, 54.6), (6.2, 56.6), (3.2, 57.4)):
            tunnel += [P(x, w, z, 1.0), P(x, w, z, -1.0)]
    tunnel_paint = kit.Acc("tunnel", m["paint"], units_per_tile=48.0)
    tunnel_paint.hull([tuple(p) for p in tunnel])
    # Raised toe board in the footwells (both sides of the tunnel).
    for side in (1.0, -1.0):
        toe = []
        for x, z in ((76.0, FLOOR_Z - 0.4), (76.6, FLOOR_Z + 0.4), (85.4, 61.0), (85.4, FLOOR_Z - 0.4)):
            for w in (7.8, 37.2 if x > 80 else 42.0):
                toe.append(P(x, w, z, side))
        tunnel_paint.hull([tuple(p) for p in toe])
    tunnel_paint.link()


def dashboard(m) -> None:
    paint = kit.Acc("dashboard", m["paint"], units_per_tile=64.0)
    dash = []
    for w, x, z in (
        (42.6, 76.6, 68.6), (42.6, 76.6, 78.4), (41.8, 77.4, 79.2),
        (35.6, 82.2, 79.4), (39.2, 84.2, 68.6), (38.2, 84.6, 74.0),
    ):
        dash += [P(x, w, z, 1.0), P(x, w, z, -1.0)]
    paint.hull([tuple(p) for p in dash])
    # Instrument panel plate (driver of centre) and glovebox door on the passenger side.
    paint.box_minmax((75.9, CY - 14.0, 69.6), (76.8, CY + 11.5, 77.9), bevel=0.3)
    paint.box_minmax((76.1, CY - 38.5, 70.2), (76.8, CY - 21.5, 77.6), bevel=0.25)
    paint.link()

    trim = kit.Acc("dash_trim", m["trim"], units_per_tile=32.0)
    # Top crash roll and lower lip along the full dash width.
    trim.box_minmax((75.8, CY - 42.2, 68.0), (77.0, CY + 42.2, 69.0))
    trim.link()
    roll = kit.Acc("dash_roll", m["paint"], units_per_tile=32.0)
    roll.cyl(P(76.8, 41.6, 78.4, -1.0), P(76.8, 41.6, 78.4, 1.0), 1.05, seg=8)
    roll.link()

    steel = kit.Acc("dash_hardware", m["chrome"], units_per_tile=16.0)
    gauge = kit.Acc("gauges", m["gauge"], box_uv=False)
    # (y offset from centreline, z, face radius, texture centre u/v and radii from
    #  `textures/props/controlpanel_c02`: big dial, three small dials).
    gauges = [
        (6.0, 74.4, 3.05, (0.904, 0.795, 0.052, 0.104)),
        (-1.8, 74.9, 1.75, (0.822, 0.619, 0.040, 0.080)),
        (-6.4, 74.9, 1.75, (0.532, 0.391, 0.040, 0.080)),
        (-11.0, 74.9, 1.75, (0.532, 0.180, 0.038, 0.076)),
    ]
    face_x = 75.55
    seg = 16
    for dy, z, r, (cu, cv, ru, rv) in gauges:
        c = Vector((face_x, CY + dy, z))
        # Bright bezel ring (tube from panel to bezel front).
        steel.cyl(Vector((75.95, CY + dy, z)), Vector((75.2, CY + dy, z)), r + 0.42, seg=seg, caps=False)
        steel.cyl(Vector((75.2, CY + dy, z)), Vector((75.1, CY + dy, z)), r + 0.42, r + 0.05, seg=seg, caps=False)
        steel.cyl(Vector((75.1, CY + dy, z)), Vector((75.5, CY + dy, z)), r + 0.05, seg=seg, caps=False)
        # Dial face: driver's right is -Y, so map texture +u along -Y.
        pts, uvs = [], []
        for i in range(seg):
            a = 2.0 * math.pi * i / seg
            pts.append(c + Vector((0.0, -math.cos(a) * r, math.sin(a) * r)))
            uvs.append((cu + math.cos(a) * ru, cv + math.sin(a) * rv))
        gauge.poly(pts, uvs)
        # Back of the dial so the face never shows a hole edge-on.
        gauge.poly(
            [p + Vector((0.4, 0.0, 0.0)) for p in reversed(pts)], list(reversed(uvs))
        )
    gauge.link()

    # Toggle switches, starter button and glovebox knob.
    for dy in (-1.8, -5.0, -8.2):
        base = Vector((75.85, CY + dy, 71.6))
        steel.cyl(base, base + Vector((-0.5, 0.0, 0.0)), 0.5, seg=8)
        steel.prism(base + Vector((-0.4, 0.0, 0.0)), base + Vector((-1.6, 0.0, 0.45)), 0.28)
    steel.cyl(Vector((76.1, CY - 30.0, 76.2)), Vector((75.5, CY - 30.0, 76.2)), 0.45, seg=8)
    steel.box_minmax((75.95, CY - 37.0, 70.0), (76.25, CY - 23.0, 70.5))  # glovebox hinge
    steel.link()

    knobs = kit.Acc("dash_knobs", m["bakelite"], units_per_tile=16.0)
    knobs.cyl(Vector((75.9, CY - 12.2, 71.4)), Vector((74.7, CY - 12.2, 71.4)), 0.32, seg=6)
    knobs.sphere(Vector((74.4, CY - 12.2, 71.4)), 0.75, seg=8, rings=5)
    knobs.cyl(Vector((75.9, CY + 9.0, 71.0)), Vector((75.1, CY + 9.0, 71.0)), 0.7, seg=8)
    knobs.link()


def steering(m) -> None:
    # Column: from the hub down through the dash to the floor-mounted steering box.
    col = kit.Acc("steering_column", m["steel"], units_per_tile=16.0)
    axis_out = -COLUMN_AXIS
    col.cyl(WHEEL_HUB + axis_out * 0.8, WHEEL_HUB + axis_out * 23.0, 1.05, seg=10)
    col.cyl(WHEEL_HUB + axis_out * 2.2, WHEEL_HUB + axis_out * 5.2, 1.55, 1.3, seg=10)  # collar
    # Column clamp bracket under the dash.
    clamp = WHEEL_HUB + axis_out * 13.5
    col.box(tuple(clamp), (1.0, 4.2, 1.0))
    col.link()

    # Separate steering wheel node: built around the origin with the column on local +Z.
    rim = kit.Acc("_wheel_rim", m["bakelite"], units_per_tile=8.0)
    # Torus rim (24 x 6).
    n_major, n_minor, r_minor = 24, 6, 0.6
    tbm = bmesh.new()
    uvl = tbm.loops.layers.uv.verify()
    ring = []
    for i in range(n_major):
        a = 2.0 * math.pi * i / n_major
        row = []
        for j in range(n_minor):
            b = 2.0 * math.pi * j / n_minor
            rr = WHEEL_R + r_minor * math.cos(b)
            row.append(tbm.verts.new((rr * math.cos(a), rr * math.sin(a), r_minor * math.sin(b))))
        ring.append(row)
    for i in range(n_major):
        for j in range(n_minor):
            f = tbm.faces.new(
                [ring[i][j], ring[(i + 1) % n_major][j], ring[(i + 1) % n_major][(j + 1) % n_minor], ring[i][(j + 1) % n_minor]]
            )
            f.smooth = True
            for k, loop in enumerate(f.loops):
                loop[uvl].uv = ((i + (k in (1, 2))) / 6.0, (j + (k in (2, 3))) / n_minor)
    rim._append(tbm, Matrix.Identity(4))
    # Horn button.
    rim.cyl((0.0, 0.0, -0.2), (0.0, 0.0, 1.5), 2.1, 1.7, seg=12)
    rim_obj = rim.link()

    spokes = kit.Acc("_wheel_spokes", m["steel"], units_per_tile=8.0)
    spokes.cyl((0.0, 0.0, -1.4), (0.0, 0.0, 0.2), 1.6, seg=10)  # hub boss
    for deg in (0.0, 90.0, 180.0, 270.0):
        a = math.radians(deg)
        d = Vector((math.cos(a), math.sin(a), 0.0))
        # Slightly dished: spokes rise from the hub toward the rim.
        spokes.prism(d * 1.4 + Vector((0, 0, -0.3)), d * (WHEEL_R - 0.3), 0.75, 0.32, up=Vector((0, 0, 1)))
    spokes_obj = spokes.link()

    emblem = kit.Acc("_wheel_emblem", m["steel"], units_per_tile=8.0)
    emblem.cyl((0.0, 0.0, 1.5), (0.0, 0.0, 1.65), 0.7, seg=10)
    emblem_obj = emblem.link()

    bpy.ops.object.select_all(action="DESELECT")
    for o in (rim_obj, spokes_obj, emblem_obj):
        o.select_set(True)
    bpy.context.view_layer.objects.active = rim_obj
    bpy.ops.object.join()
    wheel = bpy.context.view_layer.objects.active
    wheel.name = "steering_wheel"
    wheel.data.name = "steering_wheel"
    # Local +Z = column axis pointing at the driver; spoke at local +X points to driver's right
    # (-Y) so the spokes sit in a "+" when the wheel is centred.
    z_axis = COLUMN_AXIS
    x_axis = Vector((0.0, -1.0, 0.0))
    y_axis = z_axis.cross(x_axis).normalized()
    rot = Matrix((x_axis, y_axis, z_axis)).transposed().to_4x4()
    wheel.matrix_world = Matrix.Translation(WHEEL_HUB) @ rot


def pedals_and_levers(m) -> None:
    steel = kit.Acc("controls_steel", m["steel"], units_per_tile=16.0)
    pads = kit.Acc("pedal_pads", m["floor"], units_per_tile=8.0)
    pad_n = Vector((-0.8, 0.0, 0.6)).normalized()
    for dy in (22.6, 13.4):  # clutch, brake
        top = Vector((75.0, CY + dy, 58.6))
        steel.prism(Vector((80.5, CY + dy, FLOOR_Z + 1.0)), top, 0.9, 0.55, up=Vector((0, 1, 0)))
        pads.box(tuple(top + pad_n * 0.3), (3.0, 3.8, 0.8), matrix=None, rot=(0.0, -53.0, 0.0))
    # Accelerator: long hinged pedal on the toe board beside the tunnel.
    acc_c = Vector((79.5, CY + 9.4, 55.0))
    pads.box(tuple(acc_c), (7.0, 2.4, 0.7), rot=(0.0, -42.0, 0.0))
    steel.cyl(Vector((76.9, CY + 8.0, 52.4)), Vector((76.9, CY + 10.8, 52.4)), 0.45, seg=6)
    pads.link()

    # Gear lever on the tunnel crown with a rubber boot and ball knob.
    gear_base = Vector((67.0, CY + 3.6, 57.3))
    gear_top = Vector((61.8, CY + 4.4, 74.0))
    steel.cyl(gear_base, gear_top, 0.42, 0.36, seg=8)
    steel.box(tuple(gear_base + Vector((0.0, 0.0, -0.1))), (5.0, 4.4, 0.5))  # gate plate
    # Handbrake: ratchet quadrant + flat lever with a grip.
    hb_base = Vector((66.0, CY - 3.8, 57.3))
    hb_top = Vector((59.6, CY - 3.8, 68.5))
    steel.box(tuple(hb_base + Vector((0.4, 0.0, 1.6))), (6.0, 0.5, 3.4))  # quadrant
    steel.prism(hb_base, hb_top, 0.55, 1.4, up=Vector((0, 1, 0)))
    steel.prism(hb_top + Vector((0.6, 0.0, -0.4)), hb_base + Vector((-0.6, 0.0, 2.2)), 0.28, 0.5)  # pawl rod
    steel.link()

    black = kit.Acc("controls_bakelite", m["bakelite"], units_per_tile=8.0)
    black.cyl(gear_base, gear_base + (gear_top - gear_base).normalized() * 3.0, 2.0, 0.7, seg=8)  # boot
    black.sphere(gear_top + (gear_top - gear_base).normalized() * 0.9, 1.3, seg=10, rings=6)
    black.cyl(hb_top, hb_top + (hb_top - hb_base).normalized() * 3.2, 0.75, seg=8)
    black.link()


def doors_and_walls(m) -> None:
    paint = kit.Acc("door_cards", m["paint"], units_per_tile=64.0)
    trim = kit.Acc("wall_trim", m["trim"], units_per_tile=24.0)
    steel = kit.Acc("door_hardware", m["steel"], units_per_tile=8.0)
    black = kit.Acc("door_knobs", m["bakelite"], units_per_tile=8.0)
    seams = kit.Acc("door_seams", m["bakelite"], units_per_tile=64.0)
    inner = LINER_INSET + LINER_THICK  # liner inner face below the shell

    for side in (1.0, -1.0):

        def at(x: float, z: float, out: float) -> Vector:
            """Point `out` units proud of the liner's inner face at (x, z)."""
            return P(x, side_w(x, z) - inner - out, z, side)

        # Raised door card panel.
        card = []
        for x in (35.0, 74.0):
            for z in (53.5, 78.0):
                card += [at(x, z, -0.3), at(x, z, 0.55)]
        paint.hull([tuple(p) for p in card])
        # Window sill capping rail along the door top.
        sill = []
        for x in (33.0, 77.0):
            for z, o_back, o_front in ((78.2, -0.3, 1.6), (80.4, -0.3, 1.6)):
                sill += [at(x, z, o_back), at(x, z, o_front)]
        trim.hull([tuple(p) for p in sill])
        # Door shut-line seams (thin dark strips) fore and aft of the door.
        for x in (32.6, 77.0):
            strip = []
            for z in (FLOOR_Z, 99.0):
                for dx in (-0.25, 0.25):
                    strip += [at(x + dx, z, -0.2), at(x + dx, z, 0.12)]
            seams.hull([tuple(p) for p in strip])

        # Pull handle (bar on two standoffs).
        for x in (47.0, 55.0):
            steel.prism(at(x, 66.5, 0.5), at(x, 66.5, 2.2), 0.55)
        steel.prism(at(46.4, 66.5, 2.2), at(55.6, 66.5, 2.2), 0.75, 0.55)
        # Window winder: hub, crank arm and knob.
        hub = at(62.0, 71.5, 0.5)
        hub_out = at(62.0, 71.5, 1.3)
        steel.cyl(hub, hub_out, 0.9, seg=8)
        arm_end = at(65.5, 74.2, 1.3)
        steel.prism(hub_out, arm_end, 0.6, 0.35)
        black.cyl(arm_end, at(65.5, 74.2, 3.0), 0.5, seg=6)
        # Door release lever near the front edge.
        lever_base = at(71.0, 72.0, 0.6)
        steel.cyl(at(71.0, 72.0, 0.4), lever_base, 0.7, seg=8)
        steel.prism(lever_base, at(69.0, 76.5, 0.9), 0.5, 0.35)

    # Rear wall stiffener rails above the seat back.
    rear_x = 27.27 + inner
    for z in (93.0, 99.5):
        trim.box_minmax((rear_x - 0.2, CY - 41.5, z - 0.9), (rear_x + 1.0, CY + 41.5, z + 0.9))

    # Roof bows following the roof liner curve.
    for x in (44.0, 63.0):
        prof = [(43.3, 96.5), (42.6, 100.4), (39.4, 104.3), (20.0, 105.3), (0.0, 105.5)]
        pts = []
        for side in (1.0, -1.0):
            for w, z in prof:
                pts.append(P(x, w, z, side))
        pts.sort(key=lambda p: p.y)
        for a, b in zip(pts, pts[1:]):
            if (a - b).length < 1e-3:
                continue
            trim.prism(a + Vector((0, 0, -0.4)), b + Vector((0, 0, -0.4)), 2.2, 1.0, up=Vector((1, 0, 0)))

    for acc in (paint, trim, steel, black, seams):
        acc.link()


def seat(m) -> None:
    leather = kit.Acc("seat_leather", m["leather"], units_per_tile=40.0)
    hw = 43.4
    leather.box_minmax((33.2, CY - hw, 55.4), (56.0, CY + hw, 62.6), bevel=1.4)
    # Backrest leaning back 9 degrees against the rear wall.
    leather.box((35.0, CY, 76.6), (5.6, 2 * hw, 27.0), rot=(0.0, -9.0, 0.0), bevel=1.4)
    obj = leather.link()
    for poly in obj.data.polygons:
        poly.use_smooth = False

    base = kit.Acc("seat_base", m["paint"], units_per_tile=48.0)
    base.box_minmax((30.0, CY - hw, FLOOR_Z - 0.2), (54.8, CY + hw, 55.6))
    base.link()
    frame = kit.Acc("seat_frame", m["steel"], units_per_tile=16.0)
    frame.cyl(P(55.4, hw - 0.6, 56.0, -1.0), P(55.4, hw - 0.6, 56.0, 1.0), 0.55, seg=6)
    for side in (1.0, -1.0):
        frame.cyl(P(55.4, hw - 1.5, 56.0, side), P(55.4, hw - 1.5, FLOOR_Z, side), 0.5, seg=6)
    frame.link()


def window_seals(m) -> None:
    """Black rubber seals framing the liner's window openings, plus a folded-up sun visor."""
    rubber = kit.Acc("window_seals", m["bakelite"], units_per_tile=16.0)
    for side in (1.0, -1.0):
        glass = offset_polygon([P(x, w, z, side) for x, w, z in SIDE_GLASS], 0.9)
        ring = []
        for p in glass:
            w_in = side_w(p.x, p.z) - LINER_INSET - LINER_THICK - 0.35
            ring.append(P(p.x, w_in, p.z, side))
        for a, b in zip(ring, ring[1:] + ring[:1]):
            rubber.prism(a, b, 1.0, 0.8, up=Vector((0.0, side, 0.0)))
        pane = [P(x, w, z, side) for x, w, z in SCREEN_PANE]
        pane = [p + Vector((0.0, side * 1.1, 0.0)) if abs(p.y - CY) < 1e-3 else p for p in pane]
        n_out = (pane[1] - pane[5]).cross(pane[2] - pane[0]).normalized()
        if n_out.x < 0:
            n_out = -n_out
        ring = [p - n_out * 1.9 for p in offset_polygon(pane, 0.9)]
        for a, b in zip(ring, ring[1:] + ring[:1]):
            rubber.prism(a, b, 1.0, 0.8, up=n_out)
    rubber.link()
    visor = kit.Acc("sun_visor", m["leather"], units_per_tile=40.0)
    visor.box((70.5, DRIVER_Y, 103.2), (8.0, 15.0, 0.7), rot=(0.0, 6.0, 0.0), bevel=0.25)
    visor.link()
    clips = kit.Acc("visor_hinge", m["steel"], units_per_tile=8.0)
    clips.cyl(Vector((74.4, DRIVER_Y - 8.5, 103.6)), Vector((74.4, DRIVER_Y + 8.5, 103.6)), 0.35, seg=6)
    clips.link()


def build_interior(m) -> list[bpy.types.Object]:
    build_liner(m)
    floor_and_tunnel(m)
    dashboard(m)
    steering(m)
    pedals_and_levers(m)
    doors_and_walls(m)
    seat(m)
    window_seals(m)
    return [o for o in bpy.context.scene.objects if o.type == "MESH"]


# ---------------------------------------------------------------------------------------------
# Preview (fit check against the stock shell)
# ---------------------------------------------------------------------------------------------


def import_shell(obj_path: str, texture: str | None) -> list[bpy.types.Object]:
    before = set(bpy.data.objects)
    bpy.ops.wm.obj_import(filepath=obj_path, forward_axis="Y", up_axis="Z")
    new = [o for o in bpy.data.objects if o not in before]
    body = bpy.data.materials.new("_shell_body")
    _, bsdf = prop_lib._ensure_principled(body)
    bsdf.inputs["Roughness"].default_value = 0.7
    if texture and Path(texture).is_file():
        nt = body.node_tree
        tex = nt.nodes.new("ShaderNodeTexImage")
        tex.image = bpy.data.images.load(texture)
        nt.links.new(tex.outputs["Color"], bsdf.inputs["Base Color"])
    else:
        bsdf.inputs["Base Color"].default_value = (0.05, 0.055, 0.05, 1.0)
    glass = bpy.data.materials.new("_shell_glass")
    _, gb = prop_lib._ensure_principled(glass)
    gb.inputs["Base Color"].default_value = (0.25, 0.33, 0.36, 1.0)
    gb.inputs["Alpha"].default_value = 0.12
    gb.inputs["Roughness"].default_value = 0.05
    for o in new:
        o.matrix_world = Matrix.Translation((MD3_X_OFFSET, 0.0, 0.0)) @ o.matrix_world
        o["_preview_shell"] = True
        o.data.materials.clear()
        o.data.materials.append(glass if o.name.lower().startswith("windows") else body)
    return new


def cut_copies(objs, planes) -> list[bpy.types.Object]:
    """World-space copies of `objs` with everything on the positive side of each plane removed."""
    out = []
    for o in objs:
        bm = bmesh.new()
        bm.from_mesh(o.data)
        bm.transform(o.matrix_world)
        for co, no in planes:
            geom = list(bm.verts) + list(bm.edges) + list(bm.faces)
            bmesh.ops.bisect_plane(bm, geom=geom, plane_co=co, plane_no=no, clear_outer=True)
        me = bpy.data.meshes.new(o.name + "_cut")
        bm.to_mesh(me)
        bm.free()
        for mat in o.data.materials:
            me.materials.append(mat)
        c = bpy.data.objects.new(o.name + "_cut", me)
        bpy.context.scene.collection.objects.link(c)
        out.append(c)
    return out


def setup_render(samples: int):
    scene = bpy.context.scene
    scene.render.engine = "CYCLES"
    scene.cycles.device = "CPU"
    scene.cycles.samples = samples
    scene.cycles.use_denoising = True
    scene.render.image_settings.file_format = "PNG"
    scene.render.image_settings.color_mode = "RGBA"
    scene.view_settings.view_transform = "Standard"
    world = bpy.data.worlds.new("_w")
    scene.world = world
    if getattr(world, "node_tree", None) is None:
        world.use_nodes = True
    bg = world.node_tree.nodes["Background"]
    bg.inputs["Color"].default_value = (0.55, 0.6, 0.68, 1.0)
    bg.inputs["Strength"].default_value = 1.6
    helpers = []
    sun = bpy.data.objects.new("_sun", bpy.data.lights.new("_sun", "SUN"))
    sun.data.energy = 3.5
    sun.data.angle = math.radians(8)
    sun.rotation_euler = (math.radians(40), math.radians(10), math.radians(-60))
    scene.collection.objects.link(sun)
    helpers.append(sun)
    # Soft interior fill standing in for the engine's lightgrid ambient inside the cab.
    fill = bpy.data.objects.new("_fill", bpy.data.lights.new("_fill", "AREA"))
    fill.data.energy = 7.0e4
    fill.data.size = 40.0
    fill.location = (50.0, CY, 101.0)
    scene.collection.objects.link(fill)
    helpers.append(fill)
    fill2 = bpy.data.objects.new("_fill2", bpy.data.lights.new("_fill2", "POINT"))
    fill2.data.energy = 1.2e4
    fill2.data.shadow_soft_size = 6.0
    fill2.location = (48.0, CY - 24.0, 84.0)
    scene.collection.objects.link(fill2)
    helpers.append(fill2)
    cam = bpy.data.objects.new("_cam", bpy.data.cameras.new("_cam"))
    scene.collection.objects.link(cam)
    scene.camera = cam
    helpers.append(cam)
    return cam, helpers


def look(cam, pos, target, lens=24.0, ortho=None):
    cam.location = Vector(pos)
    d = (Vector(target) - Vector(pos)).normalized()
    cam.rotation_euler = d.to_track_quat("-Z", "Y").to_euler()
    cam.data.lens = lens
    cam.data.clip_start = 0.5
    cam.data.clip_end = 5000.0
    if ortho:
        cam.data.type = "ORTHO"
        cam.data.ortho_scale = ortho
    else:
        cam.data.type = "PERSP"


def render_to_array(path: Path, w: int, h: int) -> np.ndarray:
    scene = bpy.context.scene
    scene.render.resolution_x = w
    scene.render.resolution_y = h
    scene.render.filepath = str(path)
    bpy.ops.render.render(write_still=True)
    img = bpy.data.images.load(str(path))
    arr = np.empty(w * h * 4, dtype=np.float32)
    img.pixels.foreach_get(arr)
    bpy.data.images.remove(img)
    return arr.reshape(h, w, 4)


def save_array(arr: np.ndarray, out_png: Path) -> None:
    h, w = arr.shape[:2]
    img = bpy.data.images.new("_out", w, h, alpha=True)
    img.pixels.foreach_set(arr.ravel())
    img.filepath_raw = str(out_png)
    img.file_format = "PNG"
    img.save()
    bpy.data.images.remove(img)


def render_previews(out_dir: Path, shell: list, panel: int, samples: int) -> None:
    """`preview.png` (2x2: driver eye, 3/4 cutaway, side section, exterior fit) and a wide
    `preview_driver.png` from the driver's eye point."""
    cam, helpers = setup_render(samples)
    interior = [o for o in bpy.context.scene.objects if o.type == "MESH" and o not in shell]
    everything = interior + shell

    def show(objs):
        for o in bpy.context.scene.objects:
            if o.type == "MESH":
                o.hide_render = o not in objs

    driver_target = EYE + Vector((40.0, -7.0, -13.0))
    with tempfile.TemporaryDirectory(prefix="blitzcab_") as td:
        td = Path(td)
        panels = []
        show(everything)
        look(cam, EYE, driver_target, lens=15.0)
        panels.append(render_to_array(td / "a.png", panel, panel))

        # 3/4 cutaway: roof and passenger-side wall removed.
        cut = cut_copies(
            everything,
            [(Vector((0, 0, 100.5)), Vector((0, 0, 1))), (Vector((0, CY - 43.0, 0)), Vector((0, -1, 0)))],
        )
        show(cut)
        look(cam, (22.0, -84.0, 142.0), (62.0, 10.0, 68.0), lens=26.0)
        panels.append(render_to_array(td / "b.png", panel, panel))
        for o in cut:
            bpy.data.objects.remove(o, do_unlink=True)

        # Side section through the cab just right of the centreline (driver half kept).
        cut = cut_copies(everything, [(Vector((0, CY - 3.0, 0)), Vector((0, -1, 0)))])
        show(cut)
        look(cam, (57.0, -300.0, 78.0), (57.0, 0.0, 78.0), ortho=78.0)
        panels.append(render_to_array(td / "c.png", panel, panel))
        for o in cut:
            bpy.data.objects.remove(o, do_unlink=True)

        show(everything)
        look(cam, (150.0, 150.0, 140.0), (55.0, 0.0, 75.0), lens=40.0)
        panels.append(render_to_array(td / "d.png", panel, panel))

        grid = np.zeros((panel * 2, panel * 2, 4), dtype=np.float32)
        grid[panel:, :panel] = panels[0]
        grid[panel:, panel:] = panels[1]
        grid[:panel, :panel] = panels[2]
        grid[:panel, panel:] = panels[3]
        save_array(grid, out_dir / "preview.png")

        # Wide driver view (~90 deg horizontal fov like W:ET's default).
        look(cam, EYE, EYE + Vector((40.0, -4.0, -9.0)), lens=18.0)
        save_array(render_to_array(td / "e.png", panel * 2, int(panel * 1.25)), out_dir / "preview_driver.png")

    for o in helpers:
        bpy.data.objects.remove(o, do_unlink=True)
    bpy.context.scene.world = None
    for o in bpy.context.scene.objects:
        o.hide_render = False


def main() -> None:
    args = parse_args()
    prop_lib.reset_scene()
    manifest = prop_lib.load_preview_manifest(args.preview_manifest)
    m = make_materials(manifest)
    objs = build_interior(m)

    tris = 0
    for o in objs:
        o.data.calc_loop_triangles()
        tris += len(o.data.loop_triangles)
    print(f"[blitz_cab_interior] objects={len(objs)} tris={tris}")

    if not args.skip_preview:
        shell = import_shell(args.shell_obj, args.shell_texture) if args.shell_obj else []
        out_dir = Path(args.preview_dir) if args.preview_dir else PROP_DIR
        render_previews(out_dir, shell, args.panel_size, args.samples)
        for o in shell:
            bpy.data.objects.remove(o, do_unlink=True)

    if args.skip_export:
        return
    OUT_GLB.parent.mkdir(parents=True, exist_ok=True)
    prop_lib.export_glb(OUT_GLB, include_collision=False)
    print("[blitz_cab_interior] exported", OUT_GLB)


if __name__ == "__main__":
    main()
