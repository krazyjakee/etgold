#!/usr/bin/env python3
"""Deterministic Blender Python builder for Iron Valley prop: rail_gondola.

WWII European open-top timber-sided railway freight gondola wagon (DRB Omm/Om style).
Dimensions (id Tech 3 Z-up, 32u = 1m): 360 x 112 x 92u, ground origin at Z = 0, forward +X.
Uses 100% stock/HD VFS-referenced materials (zero copyrighted pixels embedded in .glb).

Usage:
    blender --background --python maps/iron_valley/props/rail_gondola/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/rail_gondola/textures.json
"""

from __future__ import annotations

import argparse
import math
import sys
from pathlib import Path

import bmesh
import bpy
from mathutils import Euler, Matrix, Vector

PROP_DIR = Path(__file__).resolve().parent
REPO_ROOT = PROP_DIR
for candidate in [PROP_DIR, *PROP_DIR.parents, Path.cwd()]:
    if (candidate / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts").is_dir():
        REPO_ROOT = candidate
        break

sys.path.insert(0, str(REPO_ROOT / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts"))
import blender_prop_lib as prop_lib  # noqa: E402

PROP_NAME = PROP_DIR.name

# Exact target dimensions in id Tech 3 Z-up units (32u = 1m)
LX = 360.0  # X in [-180.0, +180.0] (buffers at +/-180.0)
LY = 112.0  # Y in [-56.0, +56.0]  (outer stanchions at +/-56.0)
LZ = 92.0   # Z in [0.0, 92.0]     (wheels at 0.0, top steel coping at 92.0)

# Primary structural coordinates
BODY_HX = 160.0       # Main wagon body X in [-160.0, +160.0] (320u long)
WALL_OUTER_Y = 53.2   # Outer face of side timber walls
WALL_INNER_Y = 48.2   # Inner face of side timber walls (96.4u clear interior width)
WALL_OUTER_X = 159.5  # Outer face of end timber walls
WALL_INNER_X = 154.5  # Inner face of end timber walls (309u clear interior length)

CHASSIS_Z0 = 25.5     # Bottom of chassis side sill (leaves full wheel/spring silhouette readable)
CHASSIS_Z1 = 36.0
FLOOR_Z0 = 35.5
FLOOR_Z1 = 38.0       # Walkable interior plank deck at Z = 38.0u
WALL_WOOD_TOP = 89.5  # Top of timber wall boards
RIM_TOP_Z = 92.0      # Top of steel perimeter coping channel

AXLE_X = 96.0         # Wheelbase = 192u (~6.0m, classic WWII 2-axle gondola)
AXLE_Z = 15.0         # Wheel radius 15.0u (Ø30u), bottom strictly at Z = 0.0
WHEEL_CENTER_Y = 27.5 # Standard-gauge wheelsets clearly visible from 3/4, end & side views
BUFFER_Y = 28.0       # European buffer spacing 56u (1.75m)
BUFFER_Z = 34.0       # Buffer & drawbar centerline on headstock


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


# ---------------------------------------------------------------------------
# BMesh accumulation & custom UV helpers (keeps render_primitives == 4)
# ---------------------------------------------------------------------------

def _append_part(
    target_bm: bmesh.BMesh,
    part_bm: bmesh.BMesh,
    uv_fn,
    *,
    smooth: bool = False,
) -> None:
    bmesh.ops.recalc_face_normals(part_bm, faces=part_bm.faces)
    part_bm.normal_update()
    uv_layer = target_bm.loops.layers.uv.verify()

    vmap: dict[bmesh.types.BMVert, bmesh.types.BMVert] = {}
    for v in part_bm.verts:
        vmap[v] = target_bm.verts.new(v.co)

    for f in part_bm.faces:
        n = f.normal.copy()
        try:
            nf = target_bm.faces.new([vmap[v] for v in f.verts])
        except ValueError:
            continue
        nf.smooth = smooth
        for loop in nf.loops:
            loop[uv_layer].uv = uv_fn(loop.vert.co, n)


def _add_box(
    target_bm: bmesh.BMesh,
    center: tuple[float, float, float],
    size: tuple[float, float, float],
    *,
    uv_fn,
    rotation_deg: tuple[float, float, float] = (0.0, 0.0, 0.0),
    bevel_width: float = 0.0,
) -> None:
    bm = bmesh.new()
    bmesh.ops.create_cube(bm, size=1.0)
    bmesh.ops.transform(bm, matrix=Matrix.Diagonal((size[0], size[1], size[2], 1.0)), verts=bm.verts)
    if bevel_width > 0.0:
        bmesh.ops.bevel(
            bm,
            geom=list(bm.edges),
            offset=float(bevel_width),
            segments=1,
            affect="EDGES",
            clamp_overlap=True,
        )
    rot_m = Euler([math.radians(a) for a in rotation_deg], "XYZ").to_matrix().to_4x4()
    trans_m = Matrix.Translation(Vector(center))
    bmesh.ops.transform(bm, matrix=trans_m @ rot_m, verts=bm.verts)
    _append_part(target_bm, bm, uv_fn)
    bm.free()


def _add_cyl(
    target_bm: bmesh.BMesh,
    center: tuple[float, float, float],
    radius1: float,
    radius2: float,
    depth: float,
    *,
    segments: int = 12,
    rotation_deg: tuple[float, float, float] = (0.0, 0.0, 0.0),
    uv_fn,
    smooth: bool = False,
) -> None:
    bm = bmesh.new()
    bmesh.ops.create_cone(
        bm,
        cap_ends=True,
        cap_tris=False,
        segments=int(segments),
        radius1=float(radius1),
        radius2=float(radius2),
        depth=float(depth),
    )
    rot_m = Euler([math.radians(a) for a in rotation_deg], "XYZ").to_matrix().to_4x4()
    trans_m = Matrix.Translation(Vector(center))
    bmesh.ops.transform(bm, matrix=trans_m @ rot_m, verts=bm.verts)
    _append_part(target_bm, bm, uv_fn, smooth=smooth)
    bm.free()


def _add_bar(
    target_bm: bmesh.BMesh,
    p0: Vector,
    p1: Vector,
    width: float,
    thickness: float,
    *,
    up_hint: Vector = Vector((0.0, 1.0, 0.0)),
    uv_fn,
) -> None:
    """Add a rectangular structural bar aligned from p0 to p1."""
    d = p1 - p0
    length = d.length
    if length < 1e-4:
        return
    ax_x = d.normalized()
    ax_y = up_hint.normalized()
    ax_z = ax_x.cross(ax_y)
    if ax_z.length < 1e-4:
        ax_z = ax_x.cross(Vector((0.0, 0.0, 1.0)))
    ax_z.normalize()
    ax_y = ax_z.cross(ax_x).normalized()

    rot = Matrix((
        (ax_x.x, ax_y.x, ax_z.x, 0.0),
        (ax_x.y, ax_y.y, ax_z.y, 0.0),
        (ax_x.z, ax_y.z, ax_z.z, 0.0),
        (0.0, 0.0, 0.0, 1.0),
    ))
    mid = (p0 + p1) * 0.5
    bm = bmesh.new()
    bmesh.ops.create_cube(bm, size=1.0)
    bmesh.ops.transform(bm, matrix=Matrix.Diagonal((length, thickness, width, 1.0)), verts=bm.verts)
    bmesh.ops.transform(bm, matrix=Matrix.Translation(mid) @ rot, verts=bm.verts)
    _append_part(target_bm, bm, uv_fn)
    bm.free()


def _link_bmesh_object(name: str, bm: bmesh.BMesh, material: bpy.types.Material) -> bpy.types.Object:
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(material)
    return obj


# ---------------------------------------------------------------------------
# Tailored UV projections matching stock/HD texture layouts
# ---------------------------------------------------------------------------

def uv_wood_m02_walls(co: Vector, n: Vector) -> tuple[float, float]:
    """Horizontal planked walls (textures/wood/wood_m02 is 2:1, horizontal planks along U)."""
    ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
    if az >= ax and az >= ay:
        return (co.x / 192.0, co.y / 96.0)
    if ax >= ay:
        return (co.y / 160.0 + 0.25, (co.z - FLOOR_Z1) / 80.0)
    return (co.x / 192.0, (co.z - FLOOR_Z1) / 80.0)


def uv_wood_m06a_deck(co: Vector, n: Vector) -> tuple[float, float]:
    """Interior floor deck using wood_m06a (keeps away from center vertical seam at u=0.5)."""
    ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
    if az >= ax and az >= ay:
        u_local = 0.04 + ((co.y + WALL_INNER_Y) / (2.0 * WALL_INNER_Y)) * 0.40
        v_local = (co.x + BODY_HX) / 96.0
        return (u_local, v_local)
    return (0.06 + (co.x / 128.0) * 0.38, co.z / 96.0)


def uv_wood_m06a_door(co: Vector, n: Vector) -> tuple[float, float]:
    """Center double drop-door panels: aligns wood_m06a center stile seam right at X=0."""
    ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
    if ay >= ax and ay >= az:
        u = 0.5 + (co.x / 92.0)
        v = 0.08 + ((co.z - 40.0) / 52.0) * 0.84
        return (u, v)
    return (0.12 + (co.x / 128.0) * 0.30, (co.z - 40.0) / 64.0)


def uv_steel_frame(co: Vector, n: Vector) -> tuple[float, float]:
    """Weathered industrial steel plate from factory_sd/metal_wall1."""
    ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
    if az >= ax and az >= ay:
        a, b = co.x, co.y
    elif ax >= ay:
        a, b = co.y, co.z
    else:
        a, b = co.x, co.z
    # Sample clean weathered steel bay + subtle edge highlight for crisp 3D read
    u = 0.12 + ((a * 0.008 + 0.5) % 1.0) * 0.11
    v = b / 96.0
    return (u, v)


def uv_steel_bright_rim(co: Vector, n: Vector) -> tuple[float, float]:
    """Lighter worn steel flange zone of factory_sd/metal_wall1 for wheel treads & spring tops."""
    ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
    a = co.x if ay >= ax else co.y
    u = 0.112 + ((a * 0.01 + 0.5) % 1.0) * 0.018
    v = co.z / 48.0
    return (u, v)


def uv_steel_hardware(co: Vector, n: Vector) -> tuple[float, float]:
    """Dark forged iron from metals_sd/detail_b (avoids lower-left paint fleck)."""
    ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
    if az >= ax and az >= ay:
        a, b = co.x, co.y
    elif ax >= ay:
        a, b = co.y, co.z
    else:
        a, b = co.x, co.z
    u = 0.22 + ((a * 0.025 + 0.5) % 1.0) * 0.58
    v = 0.56 + ((b * 0.025 + 0.5) % 1.0) * 0.36
    return (u, v)


def uv_steel_latch(co: Vector, n: Vector) -> tuple[float, float]:
    """Mechanical latch/hinge detail zone of metals_sd/detail_b."""
    a = co.x if abs(n.y) >= abs(n.x) else co.y
    u = 0.20 + ((a * 0.06 + 0.5) % 1.0) * 0.60
    v = 0.42 + (((co.z - 42.0) * 0.04) % 1.0) * 0.24
    return (u, v)


def _create_materials(preview_manifest: dict[str, dict]):
    m_wood_walls = prop_lib.make_vfs_material(
        "textures/wood/wood_m02",
        fallback_srgb=(0.1927, 0.1549, 0.1237),
        roughness=0.88,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_wood_dark = prop_lib.make_vfs_material(
        "textures/wood/wood_m06a",
        fallback_srgb=(0.1479, 0.1010, 0.0719),
        roughness=0.90,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_steel_frame = prop_lib.make_vfs_material(
        "textures/factory_sd/metal_wall1",
        fallback_srgb=(0.1570, 0.1573, 0.1757),
        roughness=0.62,
        metallic=0.35,
        preview_manifest=preview_manifest,
    )
    m_steel_hw = prop_lib.make_vfs_material(
        "textures/metals_sd/detail_b",
        fallback_srgb=(0.1316, 0.1345, 0.1054),
        roughness=0.45,
        metallic=0.65,
        preview_manifest=preview_manifest,
    )
    return m_wood_walls, m_wood_dark, m_steel_frame, m_steel_hw


# ---------------------------------------------------------------------------
# LOD0 Builder: Full WWII DRB Omm/Om Rail Gondola + 6 Convex Collision Boxes
# ---------------------------------------------------------------------------

def build_lod0(preview_manifest: dict[str, dict]) -> None:
    prop_lib.reset_scene()
    m_wood_walls, m_wood_dark, m_steel_frame, m_steel_hw = _create_materials(preview_manifest)

    bm_walls = bmesh.new()
    bm_dark = bmesh.new()
    bm_frame = bmesh.new()
    bm_hw = bmesh.new()

    # =======================================================================
    # 1. STEEL UNDERFRAME CHASSIS (Z = 25.5 .. 36.0u)
    # =======================================================================
    # Outer longitudinal I-beam side sills (top flange, recessed web, bottom flange)
    for sy in (-1.0, 1.0):
        sill_y = sy * 51.0
        _add_box(bm_frame, (0.0, sill_y - sy * 0.8, 30.75), (316.0, 2.2, 7.6), uv_fn=uv_steel_frame)
        _add_box(bm_frame, (0.0, sill_y, 35.2), (320.0, 5.4, 1.6), uv_fn=uv_steel_frame)
        _add_box(bm_frame, (0.0, sill_y, 26.3), (318.0, 5.2, 1.6), uv_fn=uv_steel_frame)

    # Inner longitudinal center sills (carry drawbar loads & floor deck)
    for sy in (-1.0, 1.0):
        _add_box(bm_frame, (0.0, sy * 17.5, 31.0), (312.0, 3.6, 9.6), uv_fn=uv_steel_frame)

    # Heavy end headstocks / buffer beams at +/-X (Z = 25.5 .. 38.0u)
    for sx in (-1.0, 1.0):
        _add_box(bm_frame, (sx * 158.0, 0.0, 31.75), (4.2, 109.0, 12.5), bevel_width=0.3, uv_fn=uv_steel_frame)
        for sy in (-1.0, 1.0):
            _add_box(bm_hw, (sx * 159.8, sy * 49.0, 32.0), (1.4, 10.0, 10.5), uv_fn=uv_steel_hardware)

    # Transverse cross-bearers tying the sills together
    for cx in (-130.0, -96.0, -44.0, 0.0, 44.0, 96.0, 130.0):
        _add_box(bm_frame, (cx, 0.0, 31.2), (4.2, 98.0, 8.8), uv_fn=uv_steel_frame)

    # Central underfloor brake cylinder & air reservoir tank
    _add_cyl(
        bm_hw, (16.0, 0.0, 22.0), 4.6, 4.6, 32.0,
        segments=8, rotation_deg=(0.0, 90.0, 0.0), uv_fn=uv_steel_hardware,
    )
    _add_cyl(
        bm_hw, (-20.0, 6.0, 22.5), 3.4, 3.4, 24.0,
        segments=8, rotation_deg=(0.0, 90.0, 0.0), uv_fn=uv_steel_hardware,
    )

    # =======================================================================
    # 2. WHEELSETS, AXLE BOXES, W-IRON HORNPLATES, LEAF SPRINGS & BRAKE SHOES
    # =======================================================================
    for sx in (-1.0, 1.0):
        ax_x = sx * AXLE_X

        # Solid steel axle shaft connecting left & right wheels
        _add_cyl(
            bm_frame, (ax_x, 0.0, AXLE_Z), 2.3, 2.3, 86.0,
            segments=8, rotation_deg=(90.0, 0.0, 0.0), uv_fn=uv_steel_frame,
        )

        # Cross brake beam bars flanking the wheelset
        for bx_off in (-16.8, 16.8):
            _add_box(bm_frame, (ax_x + bx_off, 0.0, 14.5), (2.2, 60.0, 2.2), uv_fn=uv_steel_frame)

        for sy in (-1.0, 1.0):
            wy = sy * WHEEL_CENTER_Y

            # --- Flanged steel wheel (Ø30.0u, lowest Z = 0.0 exact) ---
            # Inner flange disc (R = 15.0u -> touches Z = 0.0 exact!)
            _add_cyl(
                bm_frame, (ax_x, wy - sy * 2.2, AXLE_Z), 15.0, 15.0, 1.4,
                segments=14, rotation_deg=(90.0, 0.0, 0.0), uv_fn=uv_steel_bright_rim,
            )
            # Main outer steel wheel tire / tread (R = 14.4u, worn bright steel rim)
            _add_cyl(
                bm_frame, (ax_x, wy + sy * 0.4, AXLE_Z), 14.4, 14.4, 3.8,
                segments=14, rotation_deg=(90.0, 0.0, 0.0), uv_fn=uv_steel_bright_rim,
            )
            # Slightly recessed inner wheel disc web (dark iron contrast)
            _add_cyl(
                bm_hw, (ax_x, wy + sy * 0.2, AXLE_Z), 11.4, 11.4, 4.3,
                segments=12, rotation_deg=(90.0, 0.0, 0.0), uv_fn=uv_steel_hardware,
            )
            # Wheel center hub boss
            _add_cyl(
                bm_frame, (ax_x, wy + sy * 1.4, AXLE_Z), 4.4, 4.0, 4.2,
                segments=10, rotation_deg=(90.0, 0.0, 0.0), uv_fn=uv_steel_bright_rim,
            )

            # --- Brake shoes hugging front & rear of wheel tread ---
            for bdir in (-1.0, 1.0):
                _add_box(
                    bm_hw,
                    (ax_x + bdir * 15.3, wy + sy * 0.3, 14.5),
                    (2.8, 4.0, 9.0),
                    rotation_deg=(0.0, -bdir * 12.0, 0.0),
                    uv_fn=uv_steel_hardware,
                )
                _add_box(
                    bm_frame,
                    (ax_x + bdir * 15.8, wy + sy * 0.3, 21.0),
                    (1.4, 1.6, 9.5),
                    uv_fn=uv_steel_frame,
                )

            # --- Axle box, W-iron hornplate (axle guard), and leaf spring ---
            box_y = sy * 43.0
            # Cast-iron journal axle box housing
            _add_box(bm_hw, (ax_x, box_y, AXLE_Z), (10.5, 8.2, 10.0), uv_fn=uv_steel_hardware)
            # Front circular grease cap & bolt boss on outer face of axle box
            _add_cyl(
                bm_frame, (ax_x, box_y + sy * 4.4, AXLE_Z), 3.1, 2.8, 1.8,
                segments=8, rotation_deg=(90.0, 0.0, 0.0), uv_fn=uv_steel_bright_rim,
            )

            # W-iron hornplate (pedestal guard legs + bottom tie bar)
            hp_y = sy * 46.8
            for leg_dir in (-1.0, 1.0):
                _add_box(bm_frame, (ax_x + leg_dir * 6.4, hp_y, 18.0), (2.4, 2.2, 14.8), uv_fn=uv_steel_frame)
                _add_bar(
                    bm_frame,
                    Vector((ax_x + leg_dir * 6.5, hp_y, 11.2)),
                    Vector((ax_x + leg_dir * 20.5, hp_y, 25.8)),
                    width=2.6,
                    thickness=2.0,
                    up_hint=Vector((0.0, 1.0, 0.0)),
                    uv_fn=uv_steel_frame,
                )
            _add_box(bm_frame, (ax_x, hp_y, 10.2), (16.0, 2.2, 1.8), uv_fn=uv_steel_frame)

            # Laminated elliptical leaf spring pack directly above axle box
            sp_y = sy * 44.5
            _add_box(bm_hw, (ax_x, sp_y, 22.0), (5.2, 5.4, 4.4), uv_fn=uv_steel_hardware)
            _add_box(bm_frame, (ax_x, sp_y, 20.8), (18.0, 3.8, 1.4), uv_fn=uv_steel_bright_rim)
            _add_box(bm_frame, (ax_x, sp_y, 22.0), (28.0, 4.0, 1.5), uv_fn=uv_steel_bright_rim)
            for arm_dir in (-1.0, 1.0):
                _add_bar(
                    bm_frame,
                    Vector((ax_x, sp_y, 22.0)),
                    Vector((ax_x + arm_dir * 21.5, sp_y, 25.4)),
                    width=2.2,
                    thickness=4.0,
                    up_hint=Vector((0.0, 1.0, 0.0)),
                    uv_fn=uv_steel_bright_rim,
                )
                _add_box(bm_hw, (ax_x + arm_dir * 21.8, sp_y, 25.0), (3.4, 4.4, 4.0), uv_fn=uv_steel_hardware)

    # =======================================================================
    # 3. TWIN BUFFERS, HOOK-AND-SCREW COUPLERS & SHUNTER CORNER STIRRUPS
    # =======================================================================
    for sx in (-1.0, 1.0):
        # Twin round European buffers (outer disc faces reach exact X = +/-180.0!)
        for sy in (-1.0, 1.0):
            by = sy * BUFFER_Y
            _add_box(bm_hw, (sx * 161.2, by, BUFFER_Z), (2.2, 11.0, 11.0), uv_fn=uv_steel_hardware)
            _add_cyl(
                bm_hw, (sx * 166.0, by, BUFFER_Z), 4.6 if sx > 0 else 3.4, 3.4 if sx > 0 else 4.6, 8.4,
                segments=10, rotation_deg=(0.0, 90.0, 0.0), uv_fn=uv_steel_hardware,
            )
            _add_cyl(
                bm_frame, (sx * 173.5, by, BUFFER_Z), 2.5, 2.5, 8.6,
                segments=10, rotation_deg=(0.0, 90.0, 0.0), uv_fn=uv_steel_bright_rim,
            )
            _add_cyl(
                bm_hw, (sx * 178.75, by, BUFFER_Z), 6.8, 6.8, 2.5,
                segments=12, rotation_deg=(0.0, 90.0, 0.0), uv_fn=uv_steel_hardware,
            )

            # Compact shunter's corner step stirrup tucked cleanly under buffer beam
            step_x = sx * 155.5
            step_y = sy * 44.5
            _add_box(bm_hw, (step_x, step_y, 20.5), (1.6, 1.6, 10.5), uv_fn=uv_steel_hardware)
            _add_box(bm_hw, (step_x - sx * 7.5, step_y, 20.5), (1.6, 1.6, 10.5), uv_fn=uv_steel_hardware)
            _add_box(bm_hw, (step_x - sx * 3.75, step_y + sy * 1.4, 15.6), (9.5, 4.4, 1.4), uv_fn=uv_steel_hardware)

        # Central drawbar plate + hook + hanging screw-coupler loop (Y = 0)
        _add_box(bm_hw, (sx * 161.2, 0.0, BUFFER_Z), (2.4, 10.5, 9.5), uv_fn=uv_steel_hardware)
        _add_box(bm_hw, (sx * 165.8, 0.0, BUFFER_Z), (7.5, 3.2, 3.8), uv_fn=uv_steel_hardware)
        _add_box(
            bm_hw, (sx * 170.0, 0.0, BUFFER_Z + 1.8), (3.2, 2.8, 6.2),
            rotation_deg=(0.0, -sx * 24.0, 0.0), uv_fn=uv_steel_hardware,
        )
        for ly in (-2.0, 2.0):
            _add_box(bm_hw, (sx * 168.5, ly, BUFFER_Z - 7.0), (1.5, 1.3, 12.0), uv_fn=uv_steel_hardware)
        _add_box(bm_hw, (sx * 168.5, 0.0, BUFFER_Z - 13.0), (1.8, 5.4, 1.8), uv_fn=uv_steel_hardware)
        _add_box(bm_hw, (sx * 168.5, 0.0, BUFFER_Z - 6.0), (2.4, 5.8, 2.2), uv_fn=uv_steel_hardware)

    # =======================================================================
    # 4. PLANKED WOODEN INTERIOR FLOOR DECK (Z = 35.5 .. 38.0u)
    # =======================================================================
    _add_box(
        bm_dark,
        (0.0, 0.0, 36.45),
        (BODY_HX * 2.0 - 2.0, WALL_OUTER_Y * 2.0 - 1.0, 1.9),
        uv_fn=uv_wood_m06a_deck,
    )
    # 14 distinct heavy oak floor deck planks (top surface exact Z = 38.0u)
    n_deck_planks = 14
    deck_span = WALL_INNER_X * 2.0
    plank_step_x = deck_span / n_deck_planks
    for i in range(n_deck_planks):
        px = -WALL_INNER_X + (i + 0.5) * plank_step_x
        _add_box(
            bm_dark,
            (px, 0.0, 37.70),
            (plank_step_x - 0.6, WALL_INNER_Y * 2.0 + 0.8, 0.60),
            uv_fn=uv_wood_m06a_deck,
        )

    # =======================================================================
    # 5. WAIST-HIGH HORIZONTAL-PLANKED TIMBER SIDE & END WALLS (Z = 38..89.5u)
    # =======================================================================
    n_courses = 5
    course_h = (WALL_WOOD_TOP - FLOOR_Z1) / n_courses  # 10.3u per plank course

    wall_mid_y = 0.5 * (WALL_OUTER_Y + WALL_INNER_Y)  # 50.7
    wall_t = WALL_OUTER_Y - WALL_INNER_Y              # 5.0
    for sy in (-1.0, 1.0):
        _add_box(
            bm_walls,
            (0.0, sy * wall_mid_y, 0.5 * (FLOOR_Z1 + WALL_WOOD_TOP)),
            (BODY_HX * 2.0 - 2.0, wall_t - 0.8, WALL_WOOD_TOP - FLOOR_Z1),
            uv_fn=uv_wood_m02_walls,
        )
        for ci in range(n_courses):
            cz = FLOOR_Z1 + (ci + 0.5) * course_h
            for bay_x0, bay_x1 in ((-WALL_OUTER_X, -42.5), (42.5, WALL_OUTER_X)):
                bx_c = 0.5 * (bay_x0 + bay_x1)
                bx_len = bay_x1 - bay_x0
                _add_box(
                    bm_walls,
                    (bx_c, sy * (WALL_OUTER_Y - 0.5), cz),
                    (bx_len, 1.0, course_h - 0.45),
                    uv_fn=uv_wood_m02_walls,
                )
            _add_box(
                bm_walls,
                (0.0, sy * (WALL_INNER_Y + 0.45), cz),
                (WALL_INNER_X * 2.0, 0.9, course_h - 0.45),
                uv_fn=uv_wood_m02_walls,
            )

    end_mid_x = 0.5 * (WALL_OUTER_X + WALL_INNER_X)  # 157.0
    end_t = WALL_OUTER_X - WALL_INNER_X              # 5.0
    for sx in (-1.0, 1.0):
        _add_box(
            bm_walls,
            (sx * end_mid_x, 0.0, 0.5 * (FLOOR_Z1 + WALL_WOOD_TOP)),
            (end_t - 0.8, WALL_OUTER_Y * 2.0 - 1.2, WALL_WOOD_TOP - FLOOR_Z1),
            uv_fn=uv_wood_m02_walls,
        )
        for ci in range(n_courses):
            cz = FLOOR_Z1 + (ci + 0.5) * course_h
            _add_box(
                bm_walls,
                (sx * (WALL_OUTER_X - 0.5), 0.0, cz),
                (1.0, WALL_OUTER_Y * 2.0 - 1.0, course_h - 0.45),
                uv_fn=uv_wood_m02_walls,
            )
            _add_box(
                bm_walls,
                (sx * (WALL_INNER_X + 0.45), 0.0, cz),
                (0.9, WALL_INNER_Y * 2.0 + 0.4, course_h - 0.45),
                uv_fn=uv_wood_m02_walls,
            )

    # =======================================================================
    # 6. STEEL TOP RIM CAPPING, EXTERIOR STANCHIONS & DIAGONAL CORNER BRACES
    # =======================================================================
    rim_z_c = 0.5 * (WALL_WOOD_TOP + RIM_TOP_Z)  # 90.75
    rim_h = RIM_TOP_Z - WALL_WOOD_TOP            # 2.5
    for sy in (-1.0, 1.0):
        _add_box(
            bm_frame,
            (0.0, sy * wall_mid_y, rim_z_c),
            (BODY_HX * 2.0, wall_t + 1.8, rim_h),
            bevel_width=0.25,
            uv_fn=uv_steel_frame,
        )
    for sx in (-1.0, 1.0):
        _add_box(
            bm_frame,
            (sx * end_mid_x, 0.0, rim_z_c),
            (end_t + 1.8, WALL_OUTER_Y * 2.0 + 1.8, rim_h),
            bevel_width=0.25,
            uv_fn=uv_steel_frame,
        )

    # Heavy corner steel L-angle stanchions wrapping all 4 corners (exact Y = +/-56.0!)
    stanchion_z0 = CHASSIS_Z0
    stanchion_z1 = RIM_TOP_Z
    stanchion_h = stanchion_z1 - stanchion_z0
    stanchion_zc = 0.5 * (stanchion_z0 + stanchion_z1)

    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            _add_box(
                bm_frame,
                (sx * 157.5, sy * 54.6, stanchion_zc),
                (6.0, 2.8, stanchion_h),
                uv_fn=uv_steel_frame,
            )
            _add_box(
                bm_frame,
                (sx * 159.4, sy * 52.8, stanchion_zc),
                (2.8, 6.4, stanchion_h),
                uv_fn=uv_steel_frame,
            )
            _add_box(
                bm_hw,
                (sx * 153.5, sy * 54.5, 87.2),
                (8.0, 2.0, 5.2),
                uv_fn=uv_steel_hardware,
            )
            _add_box(
                bm_frame,
                (sx * (WALL_INNER_X - 0.9), sy * (WALL_INNER_Y - 0.9), 0.5 * (FLOOR_Z1 + WALL_WOOD_TOP)),
                (2.2, 2.2, WALL_WOOD_TOP - FLOOR_Z1),
                uv_fn=uv_steel_frame,
            )

    # Side wall intermediate vertical steel T/C-channel stanchions (+/-Y, exact Y = +/-56.0!)
    for sy in (-1.0, 1.0):
        for st_x in (-96.0, -43.5, 43.5, 96.0):
            _add_box(bm_frame, (st_x, sy * 53.9, stanchion_zc), (5.2, 1.4, stanchion_h), uv_fn=uv_steel_frame)
            _add_box(bm_frame, (st_x, sy * 55.1, stanchion_zc), (2.4, 1.8, stanchion_h - 0.4), uv_fn=uv_steel_frame)
            _add_box(bm_hw, (st_x, sy * 54.4, 31.2), (6.6, 2.4, 8.8), uv_fn=uv_steel_hardware)

        # Diagonal steel corner tension braces in the two end bays
        for sx in (-1.0, 1.0):
            p_bot = Vector((sx * 97.5, sy * 54.4, 37.5))
            p_top = Vector((sx * 155.5, sy * 54.4, 88.5))
            _add_bar(
                bm_frame, p_bot, p_top,
                width=3.6, thickness=2.0,
                up_hint=Vector((0.0, 1.0, 0.0)),
                uv_fn=uv_steel_frame,
            )
            _add_box(bm_hw, (sx * 100.5, sy * 54.5, 39.2), (7.0, 1.8, 4.6), uv_fn=uv_steel_hardware)

    # End wall vertical steel stanchions (+/-X) at Y = +/-19.5
    for sx in (-1.0, 1.0):
        for st_y in (-19.5, 19.5):
            _add_box(bm_frame, (sx * 160.1, st_y, 64.5), (1.4, 4.8, 54.5), uv_fn=uv_steel_frame)
            _add_box(bm_frame, (sx * 161.2, st_y, 64.5), (1.8, 2.2, 54.2), uv_fn=uv_steel_frame)
            _add_box(bm_hw, (sx * 160.5, st_y, 35.5), (2.2, 6.2, 6.8), uv_fn=uv_steel_hardware)

    # =======================================================================
    # 7. HINGED CENTER DOUBLE DROP-DOOR FRAMES & LATCHES (strictly |Y| <= 56.0)
    # =======================================================================
    door_z0 = 40.0
    door_z1 = 88.5
    door_zc = 0.5 * (door_z0 + door_z1)  # 64.25
    door_h = door_z1 - door_z0           # 48.5

    for sy in (-1.0, 1.0):
        # Slightly proud darker planked double-door timber leaves (textures/wood/wood_m06a)
        for leaf_sx in (-1.0, 1.0):
            lx_c = leaf_sx * 20.8
            _add_box(bm_dark, (lx_c, sy * 53.5, door_zc), (39.6, 1.3, door_h - 3.0), uv_fn=uv_wood_m06a_door)
            for di in range(4):
                dz = (door_z0 + 2.5) + (di + 0.5) * ((door_h - 5.0) / 4.0)
                _add_box(
                    bm_dark,
                    (lx_c, sy * 54.1, dz),
                    (36.0, 0.9, ((door_h - 5.0) / 4.0) - 0.5),
                    uv_fn=uv_wood_m06a_door,
                )

        # Steel perimeter framing around each door leaf
        for leaf_sx in (-1.0, 1.0):
            lx_c = leaf_sx * 20.8
            _add_box(bm_frame, (lx_c, sy * 54.45, door_z1 - 1.2), (40.4, 1.7, 2.6), uv_fn=uv_steel_frame)
            _add_box(bm_frame, (lx_c, sy * 54.45, door_z0 + 1.2), (40.4, 1.7, 2.6), uv_fn=uv_steel_frame)
            _add_box(bm_frame, (leaf_sx * 39.8, sy * 54.45, door_zc), (2.4, 1.7, door_h), uv_fn=uv_steel_frame)
            _add_box(bm_frame, (leaf_sx * 1.7, sy * 54.45, door_zc), (2.2, 1.8, door_h), uv_fn=uv_steel_frame)

            # Heavy side hinge straps (tucked strictly inside |Y| <= 56.0!)
            for hz in (47.5, 81.0):
                _add_box(bm_hw, (leaf_sx * 41.2, sy * 54.95, hz), (5.0, 1.5, 3.6), uv_fn=uv_steel_latch)
                _add_cyl(
                    bm_hw, (leaf_sx * 41.6, sy * 55.1, hz), 0.85, 0.85, 4.6,
                    segments=6, rotation_deg=(0.0, 0.0, 0.0), uv_fn=uv_steel_hardware,
                )

            # Bottom drop-door sill hinge brackets
            _add_box(bm_hw, (leaf_sx * 16.0, sy * 54.6, 37.8), (4.6, 2.0, 3.2), uv_fn=uv_steel_latch)

        # Central door locking hardware (strictly |Y| <= 55.95)
        _add_box(bm_hw, (0.0, sy * 55.1, 76.5), (10.5, 1.2, 3.8), uv_fn=uv_steel_latch)
        _add_box(bm_hw, (2.2, sy * 55.45, 76.5), (12.0, 0.9, 1.4), uv_fn=uv_steel_hardware)
        _add_box(bm_hw, (0.0, sy * 55.1, 47.0), (8.2, 1.2, 4.6), uv_fn=uv_steel_latch)
        _add_box(bm_hw, (0.0, sy * 55.45, 44.5), (1.8, 0.8, 9.5), uv_fn=uv_steel_hardware)
        _add_box(bm_hw, (3.2, sy * 55.45, 40.5), (6.4, 0.8, 1.6), uv_fn=uv_steel_hardware)

    # Link the 4 merged render meshes (total render_primitives == 4)
    _link_bmesh_object("gondola_wood_walls", bm_walls, m_wood_walls)
    _link_bmesh_object("gondola_wood_deck_doors", bm_dark, m_wood_dark)
    _link_bmesh_object("gondola_steel_frame", bm_frame, m_steel_frame)
    _link_bmesh_object("gondola_steel_hardware", bm_hw, m_steel_hw)

    # =======================================================================
    # 8. COLLISION HULLS (6 non-overlapping convex boxes; hollow playable bed!)
    # =======================================================================
    prop_lib.add_col_box("chassis", center=(0.0, 0.0, 17.75), size=(320.0, 106.0, 35.5), surface="metal")
    prop_lib.add_col_box("floor", center=(0.0, 0.0, 36.75), size=(320.0, 106.0, 2.5), surface="wood")
    prop_lib.add_col_box("wall_left", center=(0.0, 51.85, 65.0), size=(320.0, 7.3, 54.0), surface="wood")
    prop_lib.add_col_box("wall_right", center=(0.0, -51.85, 65.0), size=(320.0, 7.3, 54.0), surface="wood")
    prop_lib.add_col_box("wall_front", center=(157.25, 0.0, 65.0), size=(5.5, 96.4, 54.0), surface="wood")
    prop_lib.add_col_box("wall_back", center=(-157.25, 0.0, 65.0), size=(5.5, 96.4, 54.0), surface="wood")


# ---------------------------------------------------------------------------
# LOD1 Builder: Closed Simplified Gondola Shell (~20-40% of LOD0 tris, ZERO col_*)
# ---------------------------------------------------------------------------

def build_lod1(preview_manifest: dict[str, dict]) -> None:
    """Closed simplified gondola silhouette (~25% of LOD0 tris, zero col_* nodes)."""
    prop_lib.reset_scene()
    m_wood_walls, m_wood_dark, m_steel_frame, m_steel_hw = _create_materials(preview_manifest)

    bm_walls = bmesh.new()
    bm_dark = bmesh.new()
    bm_frame = bmesh.new()
    bm_hw = bmesh.new()

    # Closed simplified timber gondola hull (Z = 36.0 .. 90.0)
    _add_box(bm_walls, (0.0, 0.0, 63.0), (319.0, 106.4, 54.0), uv_fn=uv_wood_m02_walls)
    # Dark interior-toned top cap slab inside steel top rim
    _add_box(bm_dark, (0.0, 0.0, 90.0), (308.0, 96.0, 1.2), uv_fn=uv_wood_m06a_deck)
    # Center double drop-door dark timber panels + steel center vertical split
    for sy in (-1.0, 1.0):
        _add_box(bm_dark, (0.0, sy * 53.7, 64.25), (81.0, 1.2, 48.0), uv_fn=uv_wood_m06a_door)
        _add_box(bm_frame, (0.0, sy * 54.5, 64.25), (3.4, 1.6, 48.5), uv_fn=uv_steel_frame)

    # Steel top rim perimeter bar (exact Z = 92.0)
    for sy in (-1.0, 1.0):
        _add_box(bm_frame, (0.0, sy * 51.0, 90.75), (320.0, 6.2, 2.5), uv_fn=uv_steel_frame)
    for sx in (-1.0, 1.0):
        _add_box(bm_frame, (sx * 157.0, 0.0, 90.75), (6.2, 108.0, 2.5), uv_fn=uv_steel_frame)

    # Simplified closed steel underframe chassis block (Z = 25.5 .. 36.0)
    _add_box(bm_frame, (0.0, 0.0, 30.75), (320.0, 107.0, 10.5), uv_fn=uv_steel_frame)

    # Key exterior vertical steel stanchions (reach exact Y = +/-56.0) + end diagonal braces
    for sy in (-1.0, 1.0):
        for st_x in (-158.0, -96.0, -43.5, 43.5, 96.0, 158.0):
            _add_box(bm_frame, (st_x, sy * 54.6, 58.75), (4.2, 2.8, 66.5), uv_fn=uv_steel_frame)
        for sx in (-1.0, 1.0):
            _add_bar(
                bm_frame,
                Vector((sx * 97.5, sy * 54.4, 37.5)),
                Vector((sx * 155.5, sy * 54.4, 88.5)),
                width=3.6, thickness=2.0,
                up_hint=Vector((0.0, 1.0, 0.0)),
                uv_fn=uv_steel_frame,
            )

    # End wall vertical steel stanchions
    for sx in (-1.0, 1.0):
        for st_y in (-19.5, 19.5):
            _add_box(bm_frame, (sx * 160.3, st_y, 64.5), (2.2, 4.2, 54.5), uv_fn=uv_steel_frame)

    # 4 simplified 12-sided steel wheels + axles + axle boxes + leaf spring bars (bottom exact Z = 0.0)
    for sx in (-1.0, 1.0):
        ax_x = sx * AXLE_X
        _add_box(bm_frame, (ax_x, 0.0, AXLE_Z), (4.4, 84.0, 4.4), uv_fn=uv_steel_frame)
        for sy in (-1.0, 1.0):
            _add_cyl(
                bm_frame, (ax_x, sy * WHEEL_CENTER_Y, AXLE_Z), 15.0, 15.0, 5.2,
                segments=12, rotation_deg=(90.0, 0.0, 0.0), uv_fn=uv_steel_bright_rim,
            )
            _add_box(bm_hw, (ax_x, sy * 43.0, 16.5), (12.0, 8.0, 11.5), uv_fn=uv_steel_hardware)
            _add_box(bm_frame, (ax_x, sy * 44.5, 22.8), (36.0, 4.2, 3.4), uv_fn=uv_steel_bright_rim)

    # 4 simplified twin end buffers (reach exact X = +/-180.0) + simplified central coupler blocks
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            _add_cyl(
                bm_hw, (sx * 169.0, sy * BUFFER_Y, BUFFER_Z), 3.6, 3.6, 18.0,
                segments=10, rotation_deg=(0.0, 90.0, 0.0), uv_fn=uv_steel_hardware,
            )
            _add_cyl(
                bm_hw, (sx * 178.75, sy * BUFFER_Y, BUFFER_Z), 6.8, 6.8, 2.5,
                segments=12, rotation_deg=(0.0, 90.0, 0.0), uv_fn=uv_steel_hardware,
            )
        _add_box(bm_hw, (sx * 165.5, 0.0, 30.5), (11.0, 7.0, 14.0), uv_fn=uv_steel_hardware)

    _link_bmesh_object("gondola_lod1_walls", bm_walls, m_wood_walls)
    _link_bmesh_object("gondola_lod1_dark", bm_dark, m_wood_dark)
    _link_bmesh_object("gondola_lod1_frame", bm_frame, m_steel_frame)
    _link_bmesh_object("gondola_lod1_hw", bm_hw, m_steel_hw)


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # Build LOD0, render 2x2 verification sheet with preview textures, then export stripped GLB
    build_lod0(preview_manifest)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(PROP_DIR / "preview.png", panel_size=384, samples=16)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    # Build and export LOD1 (zero collision nodes)
    build_lod1(preview_manifest)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
