#!/usr/bin/env python3
"""Deterministic Blender Python builder for `radar_dish_large` (Iron Valley).

Heroic WWII German Wurzburg-Riese (FuMG 65) freestanding giant parabolic radar dish
on a heavy tapered steel lattice pedestal and octagonal chamfered concrete plinth.
Authored in id Tech 3 Z-up coordinates (32 units = 1 m, ground at Z = 0, facing +X).

Usage:
    blender --background --python maps/iron_valley/props/radar_dish_large/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/radar_dish_large/textures.json
"""

from __future__ import annotations

import argparse
import math
import sys
from pathlib import Path
from typing import Sequence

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

# Key geometric constants (id Tech 3 Z-up units, 32u = 1m)
PLINTH_H = 28.0
PLINTH_FLAT_W = 160.0  # flat-to-flat octagon width
TOWER_Z0 = 28.0
TOWER_Z1 = 200.0
TOWER_HALF_BOT = 46.0
TOWER_HALF_TOP = 24.0
TURNTABLE_Z0 = 200.0
TURNTABLE_Z1 = 220.0
CABIN_Z0 = 220.0
CABIN_Z1 = 262.0

DISH_PIVOT = Vector((0.0, 0.0, 294.0))
DISH_TILT_DEG = 25.0
DISH_TILT_RAD = math.radians(DISH_TILT_DEG)
DISH_U_APEX = 12.0  # apex offset forward along optical axis from pivot
DISH_RADIUS = 106.0
DISH_DEPTH = 54.0

# Orthonormal right-handed dish basis:
#   axis_u: forward & tilted upward by 25 deg (+X -> +Z)
#   axis_v: horizontal left (+Y)
#   axis_w: aperture up (perpendicular to axis_u & axis_v)
AXIS_U = Vector((math.cos(DISH_TILT_RAD), 0.0, math.sin(DISH_TILT_RAD)))
AXIS_V = Vector((0.0, 1.0, 0.0))
AXIS_W = Vector((-math.sin(DISH_TILT_RAD), 0.0, math.cos(DISH_TILT_RAD)))


def dish_matrix(local_origin: Sequence[float] = (0.0, 0.0, 0.0)) -> Matrix:
    """4x4 world transform mapping dish-local (u, v, w) to id Tech 3 world (x, y, z)."""
    u0, v0, w0 = local_origin
    origin = DISH_PIVOT + AXIS_U * u0 + AXIS_V * v0 + AXIS_W * w0
    m = Matrix.Identity(4)
    m[0][0], m[1][0], m[2][0] = AXIS_U.x, AXIS_U.y, AXIS_U.z
    m[0][1], m[1][1], m[2][1] = AXIS_V.x, AXIS_V.y, AXIS_V.z
    m[0][2], m[1][2], m[2][2] = AXIS_W.x, AXIS_W.y, AXIS_W.z
    m[0][3], m[1][3], m[2][3] = origin.x, origin.y, origin.z
    return m


def dish_point(u: float, v: float, w: float) -> Vector:
    return DISH_PIVOT + AXIS_U * u + AXIS_V * v + AXIS_W * w


def dish_u(r: float) -> float:
    t = r / DISH_RADIUS
    return DISH_U_APEX + DISH_DEPTH * (t * t)


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


# ---------------------------------------------------------------------------
# BMesh primitive accumulators (keeps render_primitives == 4)
# ---------------------------------------------------------------------------


def _bm_append_transformed(dst: bmesh.BMesh, src: bmesh.BMesh, matrix: Matrix) -> None:
    bmesh.ops.transform(src, matrix=matrix, verts=src.verts)
    vert_map: dict[bmesh.types.BMVert, bmesh.types.BMVert] = {}
    for v in src.verts:
        vert_map[v] = dst.verts.new(v.co)
    for f in src.faces:
        try:
            dst.faces.new([vert_map[v] for v in f.verts])
        except ValueError:
            pass
    src.free()


def bm_add_box(
    bm: bmesh.BMesh,
    center: Sequence[float],
    size: Sequence[float],
    *,
    rotation_deg: Sequence[float] = (0.0, 0.0, 0.0),
    matrix: Matrix | None = None,
    bevel_width: float = 0.0,
    bevel_segments: int = 1,
) -> None:
    tmp = bmesh.new()
    bmesh.ops.create_cube(tmp, size=1.0)
    bmesh.ops.transform(tmp, matrix=Matrix.Diagonal((size[0], size[1], size[2], 1.0)), verts=tmp.verts)
    if bevel_width > 0.0:
        bmesh.ops.bevel(
            tmp,
            geom=list(tmp.edges),
            offset=float(bevel_width),
            segments=int(bevel_segments),
            affect="EDGES",
            clamp_overlap=True,
        )
    if matrix is None:
        rot_m = Euler([math.radians(a) for a in rotation_deg], "XYZ").to_matrix().to_4x4()
        mat = Matrix.Translation(Vector(center)) @ rot_m
    else:
        mat = matrix @ Matrix.Translation(Vector(center))
    _bm_append_transformed(bm, tmp, mat)


def bm_add_prism_between(
    bm: bmesh.BMesh,
    p0: Vector,
    p1: Vector,
    width: float,
    depth: float | None = None,
    *,
    up_hint: Vector | None = None,
) -> None:
    """Create a clean rectangular steel strut running from p0 to p1."""
    if depth is None:
        depth = width
    d = p1 - p0
    length = d.length
    if length < 1e-4:
        return
    z_axis = d.normalized()
    ref = up_hint if up_hint is not None else Vector((0.0, 0.0, 1.0))
    if abs(z_axis.dot(ref)) > 0.96:
        ref = Vector((1.0, 0.0, 0.0))
    x_axis = ref.cross(z_axis).normalized()
    y_axis = z_axis.cross(x_axis).normalized()

    mid = (p0 + p1) * 0.5
    rot = Matrix.Identity(4)
    rot[0][0], rot[1][0], rot[2][0] = x_axis.x, x_axis.y, x_axis.z
    rot[0][1], rot[1][1], rot[2][1] = y_axis.x, y_axis.y, y_axis.z
    rot[0][2], rot[1][2], rot[2][2] = z_axis.x, z_axis.y, z_axis.z
    mat = Matrix.Translation(mid) @ rot

    tmp = bmesh.new()
    bmesh.ops.create_cube(tmp, size=1.0)
    bmesh.ops.transform(tmp, matrix=Matrix.Diagonal((width, depth, length, 1.0)), verts=tmp.verts)
    _bm_append_transformed(bm, tmp, mat)


def bm_add_cylinder_between(
    bm: bmesh.BMesh,
    p0: Vector,
    p1: Vector,
    r0: float,
    r1: float | None = None,
    *,
    segments: int = 8,
) -> None:
    if r1 is None:
        r1 = r0
    d = p1 - p0
    length = d.length
    if length < 1e-4:
        return
    z_axis = d.normalized()
    ref = Vector((0.0, 0.0, 1.0)) if abs(z_axis.z) < 0.96 else Vector((1.0, 0.0, 0.0))
    x_axis = ref.cross(z_axis).normalized()
    y_axis = z_axis.cross(x_axis).normalized()
    mid = (p0 + p1) * 0.5

    rot = Matrix.Identity(4)
    rot[0][0], rot[1][0], rot[2][0] = x_axis.x, x_axis.y, x_axis.z
    rot[0][1], rot[1][1], rot[2][1] = y_axis.x, y_axis.y, y_axis.z
    rot[0][2], rot[1][2], rot[2][2] = z_axis.x, z_axis.y, z_axis.z
    mat = Matrix.Translation(mid) @ rot

    tmp = bmesh.new()
    bmesh.ops.create_cone(
        tmp,
        cap_ends=True,
        cap_tris=False,
        segments=int(segments),
        radius1=float(r0),
        radius2=float(r1),
        depth=float(length),
    )
    _bm_append_transformed(bm, tmp, mat)


def bm_add_cylinder(
    bm: bmesh.BMesh,
    center: Sequence[float],
    radius_bot: float,
    height: float,
    *,
    radius_top: float | None = None,
    segments: int = 16,
    rotation_deg: Sequence[float] = (0.0, 0.0, 0.0),
    matrix: Matrix | None = None,
) -> None:
    tmp = bmesh.new()
    bmesh.ops.create_cone(
        tmp,
        cap_ends=True,
        cap_tris=False,
        segments=int(segments),
        radius1=float(radius_bot),
        radius2=float(radius_bot if radius_top is None else radius_top),
        depth=float(height),
    )
    if matrix is None:
        rot_m = Euler([math.radians(a) for a in rotation_deg], "XYZ").to_matrix().to_4x4()
        mat = Matrix.Translation(Vector(center)) @ rot_m
    else:
        rot_m = Euler([math.radians(a) for a in rotation_deg], "XYZ").to_matrix().to_4x4()
        mat = matrix @ Matrix.Translation(Vector(center)) @ rot_m
    _bm_append_transformed(bm, tmp, mat)


def bm_add_chamfered_octagon(
    bm: bmesh.BMesh,
    flat_width: float,
    z0: float,
    z1: float,
    *,
    chamfer: float = 3.5,
) -> None:
    """Build an octagonal concrete plinth with crisp top edge bevel."""
    r_outer = flat_width / (2.0 * math.cos(math.pi / 8.0))
    angles = [math.radians(22.5 + i * 45.0) for i in range(8)]

    def ring_verts(r: float, z: float) -> list[bmesh.types.BMVert]:
        return [bm.verts.new((r * math.cos(a), r * math.sin(a), z)) for a in angles]

    v_bot = ring_verts(r_outer, z0)
    if chamfer > 0.1 and (z1 - z0) > chamfer * 2.0:
        v_mid = ring_verts(r_outer, z1 - chamfer)
        v_top = ring_verts(r_outer - chamfer, z1)
        bm.faces.new(list(reversed(v_bot)))
        bm.faces.new(v_top)
        for i in range(8):
            j = (i + 1) % 8
            bm.faces.new([v_bot[i], v_bot[j], v_mid[j], v_mid[i]])
            bm.faces.new([v_mid[i], v_mid[j], v_top[j], v_top[i]])
    else:
        v_top = ring_verts(r_outer, z1)
        bm.faces.new(list(reversed(v_bot)))
        bm.faces.new(v_top)
        for i in range(8):
            j = (i + 1) % 8
            bm.faces.new([v_bot[i], v_bot[j], v_top[j], v_top[i]])


def bm_add_loft_quad_rings(bm: bmesh.BMesh, rings: list[list[Vector]], *, closed_u: bool = False) -> None:
    """Loft a tube through a list of 4-point cross-section rings."""
    vert_rings = [[bm.verts.new(p) for p in ring] for ring in rings]
    n_rings = len(vert_rings)
    n_pts = len(vert_rings[0])
    pair_count = n_rings if closed_u else n_rings - 1
    for i in range(pair_count):
        r0 = vert_rings[i]
        r1 = vert_rings[(i + 1) % n_rings]
        for k in range(n_pts):
            kn = (k + 1) % n_pts
            bm.faces.new([r0[k], r0[kn], r1[kn], r1[k]])
    if not closed_u:
        bm.faces.new(list(reversed(vert_rings[0])))
        bm.faces.new(vert_rings[-1])


def bm_add_parabolic_hoop(
    bm: bmesh.BMesh,
    radius: float,
    *,
    radial_thick: float,
    depth_u: float,
    segments: int = 24,
    u_offset: float = 0.0,
) -> None:
    """Add a 3D concentric circular steel hoop following the dish parabola."""
    u_front = dish_u(radius) + u_offset
    u_back = u_front - depth_u
    r_in = radius - radial_thick * 0.5
    r_out = radius + radial_thick * 0.5

    rings: list[list[Vector]] = []
    for i in range(segments):
        ang = 2.0 * math.pi * i / segments
        ca, sa = math.cos(ang), math.sin(ang)
        rings.append(
            [
                dish_point(u_front, r_out * ca, r_out * sa),
                dish_point(u_front, r_in * ca, r_in * sa),
                dish_point(u_back, r_in * ca, r_in * sa),
                dish_point(u_back, r_out * ca, r_out * sa),
            ]
        )
    bm_add_loft_quad_rings(bm, rings, closed_u=True)


def bm_add_parabolic_rib(
    bm: bmesh.BMesh,
    angle_rad: float,
    r_stations: Sequence[float],
    *,
    width_t: float,
    depth_u: float,
    u_offset: float = 0.0,
) -> None:
    """Add a 3D parabolic radial structural rib from inner to outer radius."""
    ca, sa = math.cos(angle_rad), math.sin(angle_rad)
    # Tangential unit vector in (v, w) plane
    tv, tw = -sa, ca
    hw = width_t * 0.5

    rings: list[list[Vector]] = []
    for r in r_stations:
        u_f = dish_u(r) + u_offset
        u_b = u_f - depth_u
        vc, wc = r * ca, r * sa
        rings.append(
            [
                dish_point(u_f, vc - tv * hw, wc - tw * hw),
                dish_point(u_f, vc + tv * hw, wc + tw * hw),
                dish_point(u_b, vc + tv * hw, wc + tw * hw),
                dish_point(u_b, vc - tv * hw, wc - tw * hw),
            ]
        )
    bm_add_loft_quad_rings(bm, rings, closed_u=False)


def bm_add_parabolic_hub_plate(
    bm: bmesh.BMesh,
    r_outer: float,
    *,
    thickness: float = 4.5,
    segments: int = 16,
) -> None:
    """Add the solid dished steel central hub backing plate at the center of the dish."""
    u_c_f = dish_u(0.0) + 0.8
    u_c_b = u_c_f - thickness
    u_o_f = dish_u(r_outer) + 0.4
    u_o_b = u_o_f - thickness

    c_f = bm.verts.new(dish_point(u_c_f, 0.0, 0.0))
    c_b = bm.verts.new(dish_point(u_c_b, 0.0, 0.0))
    ring_f = []
    ring_b = []
    for i in range(segments):
        ang = 2.0 * math.pi * i / segments
        ca, sa = math.cos(ang), math.sin(ang)
        ring_f.append(bm.verts.new(dish_point(u_o_f, r_outer * ca, r_outer * sa)))
        ring_b.append(bm.verts.new(dish_point(u_o_b, r_outer * ca, r_outer * sa)))

    for i in range(segments):
        j = (i + 1) % segments
        bm.faces.new([c_f, ring_f[i], ring_f[j]])
        bm.faces.new([c_b, ring_b[j], ring_b[i]])
        bm.faces.new([ring_f[i], ring_b[i], ring_b[j], ring_f[j]])


def build_parabolic_wire_mesh(
    name: str,
    material: bpy.types.Material,
    r_rings: Sequence[float],
    segments: int,
    *,
    units_per_tile: float = 44.0,
) -> bpy.types.Object:
    """Build the alpha-masked wire-mesh parabolic reflector with distortion-free planar grid UVs."""
    bm = bmesh.new()
    uv_layer = bm.loops.layers.uv.verify()

    vert_rings: list[list[bmesh.types.BMVert]] = []
    vw_rings: list[list[tuple[float, float]]] = []
    for r in r_rings:
        u_m = dish_u(r) + 0.55  # slightly proud of structural ribs to avoid Z-fighting
        v_row = []
        vw_row = []
        for i in range(segments):
            ang = 2.0 * math.pi * i / segments
            vv = r * math.cos(ang)
            ww = r * math.sin(ang)
            v_row.append(bm.verts.new(dish_point(u_m, vv, ww)))
            vw_row.append((vv, ww))
        vert_rings.append(v_row)
        vw_rings.append(vw_row)

    inv = 1.0 / max(1e-4, units_per_tile)
    for ri in range(len(r_rings) - 1):
        for i in range(segments):
            j = (i + 1) % segments
            verts = [
                vert_rings[ri][i],
                vert_rings[ri + 1][i],
                vert_rings[ri + 1][j],
                vert_rings[ri][j],
            ]
            vws = [
                vw_rings[ri][i],
                vw_rings[ri + 1][i],
                vw_rings[ri + 1][j],
                vw_rings[ri][j],
            ]
            face = bm.faces.new(verts)
            for loop, (vv, ww) in zip(face.loops, vws):
                loop[uv_layer].uv = (vv * inv, ww * inv)

    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(material)
    return obj


def finalize_bmesh_object(
    name: str,
    bm: bmesh.BMesh,
    material: bpy.types.Material,
    *,
    units_per_tile: float = 96.0,
) -> bpy.types.Object:
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(material)
    prop_lib.apply_box_uv(obj, units_per_tile=units_per_tile)
    return obj


def tower_corner(z: float, sx: float, sy: float) -> Vector:
    t = (z - TOWER_Z0) / (TOWER_Z1 - TOWER_Z0)
    half = TOWER_HALF_BOT + (TOWER_HALF_TOP - TOWER_HALF_BOT) * t
    return Vector((sx * half, sy * half, z))


# ---------------------------------------------------------------------------
# Sub-assembly builders
# ---------------------------------------------------------------------------


def add_plinth(bm_conc: bmesh.BMesh, bm_frame: bmesh.BMesh, *, lod1: bool) -> None:
    bm_add_chamfered_octagon(
        bm_conc,
        PLINTH_FLAT_W,
        0.0,
        PLINTH_H,
        chamfer=0.0 if lod1 else 3.5,
    )
    if not lod1:
        # 4 bolted steel anchor baseplates under the corner legs
        for sx in (-1.0, 1.0):
            for sy in (-1.0, 1.0):
                p = tower_corner(TOWER_Z0, sx, sy)
                bm_add_box(bm_frame, (p.x, p.y, PLINTH_H + 1.8), (18.0, 18.0, 3.6), bevel_width=0.5)
                # Anchor gusset collar around leg foot
                bm_add_box(bm_frame, (p.x, p.y, PLINTH_H + 5.5), (11.5, 11.5, 4.5))


def add_pedestal_tower(bm_frame: bmesh.BMesh, *, lod1: bool) -> None:
    # 4 tapered main steel corner legs
    leg_w = 7.0 if lod1 else 6.4
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            p0 = tower_corner(TOWER_Z0 + 2.0, sx, sy)
            p1 = tower_corner(TOWER_Z1, sx, sy)
            bm_add_prism_between(bm_frame, p0, p1, leg_w, leg_w)

    # Horizontal perimeter collars
    collar_zs = [114.0, TOWER_Z1 - 2.5] if lod1 else [36.0, 114.0, TOWER_Z1 - 2.5]
    for cz in collar_zs:
        w = 4.8 if cz > 190.0 else 4.2
        c_pp = tower_corner(cz, 1.0, 1.0)
        c_pm = tower_corner(cz, 1.0, -1.0)
        c_mm = tower_corner(cz, -1.0, -1.0)
        c_mp = tower_corner(cz, -1.0, 1.0)
        bm_add_prism_between(bm_frame, c_pp, c_pm, w, w)
        bm_add_prism_between(bm_frame, c_pm, c_mm, w, w)
        bm_add_prism_between(bm_frame, c_mm, c_mp, w, w)
        bm_add_prism_between(bm_frame, c_mp, c_pp, w, w)

    # Diagonal X-bracing on all 4 faces
    bays = [(TOWER_Z0 + 6.0, TOWER_Z1 - 4.0)] if lod1 else [(36.0, 114.0), (114.0, TOWER_Z1 - 4.0)]
    brace_w = 3.8 if lod1 else 3.4
    faces = [
        ((1.0, -1.0), (1.0, 1.0)),
        ((-1.0, 1.0), (-1.0, -1.0)),
        ((1.0, 1.0), (-1.0, 1.0)),
        ((-1.0, -1.0), (1.0, -1.0)),
    ]
    for z_lo, z_hi in bays:
        for (ax, ay), (bx, by) in faces:
            a0 = tower_corner(z_lo, ax, ay)
            b0 = tower_corner(z_lo, bx, by)
            a1 = tower_corner(z_hi, ax, ay)
            b1 = tower_corner(z_hi, bx, by)
            bm_add_prism_between(bm_frame, a0, b1, brace_w, brace_w)
            bm_add_prism_between(bm_frame, b0, a1, brace_w, brace_w)
            if not lod1:
                # Central X-crossing gusset plate
                mid = (a0 + b0 + a1 + b1) * 0.25
                bm_add_box(bm_frame, mid, (7.5, 7.5, 7.5))

    # Top pedestal square deck collar under turntable
    bm_add_box(bm_frame, (0.0, 0.0, TOWER_Z1 + 1.5), (58.0, 58.0, 5.0), bevel_width=0.0 if lod1 else 0.8)

    if not lod1:
        # Maintenance ladder mounted along the -Y face (tapered parallel to tower face)
        rail_half_x = 7.0
        ladder_standoff = 5.5

        def ladder_pt(z: float, sx: float) -> Vector:
            t = (z - TOWER_Z0) / (TOWER_Z1 - TOWER_Z0)
            y_face = -(TOWER_HALF_BOT + (TOWER_HALF_TOP - TOWER_HALF_BOT) * t) - ladder_standoff
            return Vector((sx * rail_half_x, y_face, z))

        for sx in (-1.0, 1.0):
            bm_add_prism_between(bm_frame, ladder_pt(TOWER_Z0, sx), ladder_pt(TOWER_Z1 + 6.0, sx), 2.2, 2.2)

        # 11 ladder rungs (<= 16u vertical spacing)
        for z_rung in range(40, 200, 15):
            p_l = ladder_pt(float(z_rung), -1.0)
            p_r = ladder_pt(float(z_rung), 1.0)
            bm_add_prism_between(bm_frame, p_l, p_r, 1.8, 1.8)

        # Standoff tie brackets tying ladder rails to tower face
        for z_br in (36.0, 114.0, 196.0):
            for sx in (-1.0, 1.0):
                p_rail = ladder_pt(z_br, sx)
                p_wall = Vector((p_rail.x, p_rail.y + ladder_standoff + 2.0, z_br))
                bm_add_prism_between(bm_frame, p_rail, p_wall, 2.2, 2.2)


def add_turntable_and_cabin(bm_frame: bmesh.BMesh, bm_plate: bmesh.BMesh, *, lod1: bool) -> None:
    segs = 12 if lod1 else 18
    # Lower circular turntable base flange
    bm_add_cylinder(bm_frame, (0.0, 0.0, 203.0), 40.0, 6.0, segments=segs)
    # Recessed slewing gear ring core
    bm_add_cylinder(bm_frame, (0.0, 0.0, 211.0), 33.0, 10.0, segments=segs)
    # Upper rotating deck plate
    bm_add_cylinder(bm_frame, (0.0, 0.0, 218.5), 39.0, 5.0, segments=segs)

    if not lod1:
        # 16 vertical gear-ring ribs / bolt lugs around slew ring
        for i in range(16):
            ang = 2.0 * math.pi * i / 16.0
            rx = 34.0 * math.cos(ang)
            ry = 34.0 * math.sin(ang)
            bm_add_box(
                bm_frame,
                (rx, ry, 211.0),
                (3.2, 3.2, 9.0),
                rotation_deg=(0.0, 0.0, math.degrees(ang)),
            )

    # Main armored operator cabin / azimuth gear housing (Z = 221 .. 262u)
    bm_add_box(
        bm_plate,
        (-6.0, 0.0, 241.5),
        (50.0, 50.0, 41.0),
        bevel_width=0.0 if lod1 else 1.2,
    )

    # Sloped armored front operator nose (+X side of cabin)
    # Build as a custom wedge box from X=18..34, Y=-22..22, Z=221..258 sloping down to 240
    tmp = bmesh.new()
    v00 = tmp.verts.new((18.0, -22.0, 221.0))
    v01 = tmp.verts.new((34.0, -22.0, 221.0))
    v02 = tmp.verts.new((34.0, -22.0, 240.0))
    v03 = tmp.verts.new((18.0, -22.0, 258.0))
    v10 = tmp.verts.new((18.0, 22.0, 221.0))
    v11 = tmp.verts.new((34.0, 22.0, 221.0))
    v12 = tmp.verts.new((34.0, 22.0, 240.0))
    v13 = tmp.verts.new((18.0, 22.0, 258.0))
    tmp.faces.new([v00, v01, v02, v03])
    tmp.faces.new([v13, v12, v11, v10])
    tmp.faces.new([v00, v10, v11, v01])
    tmp.faces.new([v01, v11, v12, v02])
    tmp.faces.new([v02, v12, v13, v03])
    tmp.faces.new([v03, v13, v10, v00])
    _bm_append_transformed(bm_plate, tmp, Matrix.Identity(4))

    if not lod1:
        # Corner steel angle-iron framing on cabin
        for sx in (-30.5, 18.5):
            for sy in (-24.5, 24.5):
                bm_add_box(bm_frame, (sx, sy, 241.5), (3.6, 3.6, 42.0))
        # Roof lip trim & central junction vent box
        bm_add_box(bm_frame, (-6.0, 0.0, 262.5), (53.0, 53.0, 2.5))
        bm_add_box(bm_frame, (-14.0, 0.0, 267.0), (16.0, 18.0, 7.0), bevel_width=0.6)
        # Front armored observation visor hood
        bm_add_box(bm_frame, (27.5, 0.0, 249.0), (12.0, 26.0, 4.5), rotation_deg=(0.0, 46.0, 0.0))
        # Rear access hatch door with heavy frame
        bm_add_box(bm_frame, (-31.5, 0.0, 240.0), (2.4, 24.0, 32.0))
        bm_add_box(bm_plate, (-32.4, 0.0, 240.0), (1.4, 19.0, 27.0))


def add_yoke_and_trunnion(bm_frame: bmesh.BMesh, bm_plate: bmesh.BMesh, *, lod1: bool) -> None:
    # Twin symmetrical yoke arms rising from cabin flanks up to the dish elevation pivot (Z = 296)
    segs = 10 if lod1 else 16
    for sy in (-1.0, 1.0):
        # Lower bolted mounting cheek on cabin side
        bm_add_box(
            bm_frame,
            (-1.0, sy * 29.0, 243.0),
            (24.0, 8.5, 32.0),
            bevel_width=0.0 if lod1 else 0.8,
        )
        # Angled/vertical heavy tapered yoke arm from Z=254 to Z=296
        p_bot = Vector((-1.0, sy * 30.0, 252.0))
        p_top = Vector((0.0, sy * 33.0, DISH_PIVOT.z))
        bm_add_prism_between(bm_frame, p_bot, p_top, 10.0, 18.0)

        # Bearing housing cylinder at elevation pivot (aligned along Y)
        bm_add_cylinder(
            bm_plate,
            (0.0, sy * 33.5, DISH_PIVOT.z),
            12.5,
            13.0,
            segments=segs,
            rotation_deg=(90.0, 0.0, 0.0),
        )
        if not lod1:
            # Outer bearing end-cap flange
            bm_add_cylinder(
                bm_frame,
                (0.0, sy * 40.8, DISH_PIVOT.z),
                9.0,
                3.2,
                segments=segs,
                rotation_deg=(90.0, 0.0, 0.0),
            )
            # Diagonal stiffener rib on outer face of yoke arm
            bm_add_prism_between(
                bm_frame,
                Vector((-1.0, sy * 35.5, 254.0)),
                Vector((0.0, sy * 38.5, 286.0)),
                4.2,
                8.0,
            )

    # Central horizontal elevation trunnion axle spanning between yoke bearings
    bm_add_cylinder(
        bm_frame,
        (0.0, 0.0, DISH_PIVOT.z),
        8.5,
        74.0,
        segments=segs,
        rotation_deg=(90.0, 0.0, 0.0),
    )

    # Tilted central cradle / elevation gear drum around pivot
    dm = dish_matrix()
    bm_add_box(bm_frame, (0.0, 0.0, 0.0), (24.0, 44.0, 26.0), matrix=dm, bevel_width=0.0 if lod1 else 1.0)


def add_counterweight(bm_frame: bmesh.BMesh, bm_plate: bmesh.BMesh, *, lod1: bool) -> None:
    dm = dish_matrix()
    # Heavy rear counterweight boom girder extending along -axis_u
    if lod1:
        bm_add_box(bm_frame, (-34.0, 0.0, 0.0), (50.0, 32.0, 18.0), matrix=dm)
    else:
        for sy in (-1.0, 1.0):
            bm_add_box(bm_frame, (-33.0, sy * 15.0, 0.0), (52.0, 7.5, 19.0), matrix=dm, bevel_width=0.6)
        # Web plate between parallel boom beams
        bm_add_box(bm_plate, (-33.0, 0.0, 0.0), (46.0, 24.0, 13.0), matrix=dm)
        # Diagonal brace under boom
        bm_add_prism_between(
            bm_frame,
            dish_point(-10.0, -14.0, -13.0),
            dish_point(-56.0, -14.0, -22.0),
            4.5,
            4.5,
        )
        bm_add_prism_between(
            bm_frame,
            dish_point(-10.0, 14.0, -13.0),
            dish_point(-56.0, 14.0, -22.0),
            4.5,
            4.5,
        )

    # Massive steel counterweight block at rear end of boom (u = -54 .. -94)
    bm_add_box(
        bm_plate,
        (-74.0, 0.0, 0.0),
        (40.0, 56.0, 50.0),
        matrix=dm,
        bevel_width=0.0 if lod1 else 1.4,
    )
    if not lod1:
        # Reinforcing steel corner straps on counterweight box
        for u_off in (-56.0, -92.0):
            bm_add_box(bm_frame, (u_off, 0.0, 0.0), (4.5, 58.2, 52.2), matrix=dm)


def add_parabolic_dish(
    bm_frame: bmesh.BMesh,
    bm_plate: bmesh.BMesh,
    m_mesh: bpy.types.Material,
    *,
    lod1: bool,
) -> None:
    dm = dish_matrix()
    # 1. Central dished steel hub plate + rear mounting drum
    hub_r = 34.0
    bm_add_parabolic_hub_plate(bm_plate, hub_r, thickness=4.8, segments=12 if lod1 else 20)
    bm_add_cylinder(
        bm_frame,
        (7.5, 0.0, 0.0),
        26.0,
        15.0,
        radius_top=28.0,
        segments=12 if lod1 else 16,
        rotation_deg=(0.0, 90.0, 0.0),
        matrix=dm,
    )

    if not lod1:
        # 6 rear diagonal tubular bracing struts from rear hub collar to middle concentric hoop
        for i in range(6):
            ang = math.radians(i * 60.0 + 30.0)
            ca, sa = math.cos(ang), math.sin(ang)
            p_hub = dish_point(1.0, 24.0 * ca, 24.0 * sa)
            r_mid = 70.0
            p_hoop = dish_point(dish_u(r_mid) - 4.0, r_mid * ca, r_mid * sa)
            bm_add_prism_between(bm_frame, p_hub, p_hoop, 3.6, 3.6)

    # 2. Concentric circular steel hoops
    if lod1:
        hoops = [
            (34.0, 3.5, 5.0, 14),
            (70.0, 3.2, 4.5, 14),
            (DISH_RADIUS, 5.0, 6.8, 16),
        ]
    else:
        hoops = [
            (34.0, 3.8, 5.4, 24),
            (52.0, 2.8, 4.4, 24),
            (70.0, 3.0, 4.6, 24),
            (88.0, 3.0, 4.6, 24),
            (DISH_RADIUS, 4.8, 6.8, 28),
        ]
    for radius, r_thk, d_u, segs in hoops:
        bm_add_parabolic_hoop(bm_frame, radius, radial_thick=r_thk, depth_u=d_u, segments=segs)

    # 3. Radial parabolic structural ribs
    n_ribs = 6 if lod1 else 12
    r_stations = [33.0, 70.0, DISH_RADIUS] if lod1 else [33.0, 46.0, 60.0, 75.0, 91.0, DISH_RADIUS]
    for i in range(n_ribs):
        ang = 2.0 * math.pi * i / n_ribs
        bm_add_parabolic_rib(
            bm_frame,
            ang,
            r_stations,
            width_t=3.6 if lod1 else 3.2,
            depth_u=5.2,
        )

    # 4. Wire-mesh parabolic reflector panels (alpha-masked fence_m01, double-sided)
    mesh_rings = [34.0, 70.0, DISH_RADIUS] if lod1 else [34.0, 52.0, 70.0, 88.0, DISH_RADIUS]
    mesh_segs = 14 if lod1 else 28
    build_parabolic_wire_mesh(
        "radar_wire_mesh",
        m_mesh,
        mesh_rings,
        mesh_segs,
        units_per_tile=42.0,
    )

    # 5. Central dipole feed horn & tripod struts
    focus_u = 88.0
    # Central coaxial waveguide shaft
    bm_add_cylinder_between(
        bm_frame,
        dish_point(DISH_U_APEX, 0.0, 0.0),
        dish_point(focus_u - 4.0, 0.0, 0.0),
        2.8,
        2.2,
        segments=6 if lod1 else 10,
    )
    # Cylindrical dipole feed horn housing at focus
    bm_add_cylinder_between(
        bm_plate,
        dish_point(focus_u - 6.0, 0.0, 0.0),
        dish_point(focus_u + 10.0, 0.0, 0.0),
        7.8,
        6.8,
        segments=8 if lod1 else 14,
    )
    if not lod1:
        # Front dipole collar, emitter ring cap & crossed dipole antenna bar
        bm_add_cylinder_between(
            bm_frame,
            dish_point(focus_u + 10.0, 0.0, 0.0),
            dish_point(focus_u + 14.0, 0.0, 0.0),
            8.4,
            5.2,
            segments=14,
        )
        bm_add_cylinder_between(
            bm_frame,
            dish_point(focus_u + 12.0, -11.0, 0.0),
            dish_point(focus_u + 12.0, 11.0, 0.0),
            1.4,
            1.4,
            segments=8,
        )
        # 3 angled tripod support legs anchored on central hub plate (inverted-Y matching reference)
        for deg in (90.0, 215.0, 325.0):
            ang = math.radians(deg)
            p_base = dish_point(dish_u(31.0), 31.0 * math.cos(ang), 31.0 * math.sin(ang))
            p_tip = dish_point(focus_u - 3.0, 5.2 * math.cos(ang), 5.2 * math.sin(ang))
            bm_add_cylinder_between(bm_frame, p_base, p_tip, 2.4, 1.8, segments=8)


# ---------------------------------------------------------------------------
# Collision hulls (LOD0 only, strictly convex, <= 64 unique vertices each)
# ---------------------------------------------------------------------------


def prism_hull_pts(p0: Vector, p1: Vector, width: float, depth: float | None = None) -> list[tuple[float, float, float]]:
    """The 8 corners `bm_add_prism_between` builds for a strut from p0 to p1 (same frame)."""
    if depth is None:
        depth = width
    z_axis = (p1 - p0).normalized()
    ref = Vector((0.0, 0.0, 1.0))
    if abs(z_axis.dot(ref)) > 0.96:
        ref = Vector((1.0, 0.0, 0.0))
    x_axis = ref.cross(z_axis).normalized()
    y_axis = z_axis.cross(x_axis).normalized()
    return [
        tuple(p + x_axis * sx * width * 0.5 + y_axis * sy * depth * 0.5)
        for p in (p0, p1)
        for sx in (-1.0, 1.0)
        for sy in (-1.0, 1.0)
    ]


def pedestal_leg_hulls(z_top: float = TOWER_Z1) -> list[tuple[str, list[tuple[float, float, float]]]]:
    """Solid hulls on the 4 tapered pedestal corner legs (LOD0 leg width), cut at `z_top`."""
    out = []
    for i, (sx, sy) in enumerate(((-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0))):
        p0 = tower_corner(TOWER_Z0 + 2.0, sx, sy)
        p1 = tower_corner(TOWER_Z1, sx, sy)
        top = p0.lerp(p1, (z_top - p0.z) / (p1.z - p0.z))
        out.append((f"pedestal_leg_{i}", prism_hull_pts(p0, top, 6.4)))
    return out


def dish_shell_hulls(*, front: float = 1.0, back: float = 5.5) -> list[tuple[str, list[Vector]]]:
    """Convex pieces hugging the concave parabolic reflector (dish-local pose, world coords).

    A single hull of the bowl would fill its concave front with solid "air"; instead the hub and
    8 sectors x 2 radial bands of a thin shell `front` in front of / `back` behind the paraboloid
    cover the wire mesh, ribs and hoops (sampled every 22.5 deg / 18u so the chord sag stays ~2u).
    """
    pieces: list[tuple[str, list[Vector]]] = []
    k8 = 1.0 / math.cos(math.pi / 8.0)
    hub = []
    for i in range(8):
        a = math.pi / 8.0 + i * math.pi / 4.0
        ca, sa = math.cos(a), math.sin(a)
        hub.append(dish_point(dish_u(34.0) + front, 34.0 * k8 * ca, 34.0 * k8 * sa))
        hub.append(dish_point(0.0, 28.0 * k8 * ca, 28.0 * k8 * sa))
    pieces.append(("dish_hub", hub))
    bands = ((34.0, 52.0, 70.0), (70.0, 88.0, DISH_RADIUS + 2.5))
    for bi, radii in enumerate(bands):
        for si in range(8):
            pts = []
            for r in radii:
                u_r = dish_u(min(r, DISH_RADIUS))
                for k in range(3):
                    a = (si * 2 + k) * math.pi / 8.0
                    for du in (front, -back):
                        pts.append(dish_point(u_r + du, r * math.cos(a), r * math.sin(a)))
            pieces.append((f"dish_{bi}_{si}", pts))
    return pieces


def add_collision_hulls() -> None:
    # 1. col_plinth: octagonal convex concrete base (16 verts)
    r_oct = PLINTH_FLAT_W / (2.0 * math.cos(math.pi / 8.0))
    plinth_pts = []
    for z in (0.0, PLINTH_H):
        for i in range(8):
            a = math.radians(22.5 + i * 45.0)
            plinth_pts.append((r_oct * math.cos(a), r_oct * math.sin(a), z))
    prop_lib.add_col_hull("plinth", plinth_pts, surface="")

    # 2. col_clip_metal_pedestal: tapered 4-leg pedestal core frustum (8 verts). The pedestal is an
    #    open X-braced lattice, so the frustum is movement-only; the legs and top deck are solid.
    ped_pts = []
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            ped_pts.append((sx * (TOWER_HALF_BOT + 3.0), sy * (TOWER_HALF_BOT + 3.0), PLINTH_H))
            ped_pts.append((sx * (TOWER_HALF_TOP + 3.0), sy * (TOWER_HALF_TOP + 3.0), TURNTABLE_Z0))
    prop_lib.add_col_hull("pedestal", ped_pts, surface="metal", clip=True)
    for label, pts in pedestal_leg_hulls():
        prop_lib.add_col_hull(label, pts, surface="metal")
    prop_lib.add_col_box("pedestal_deck", center=(0.0, 0.0, TOWER_Z1 + 1.5), size=(58.0, 58.0, 5.0), surface="metal")

    # 3. col_metal_cabin: turntable + operator cabin + yoke cradle (8 verts)
    prop_lib.add_col_box(
        "cabin",
        center=(1.0, 0.0, 236.0),
        size=(68.0, 76.0, 72.0),
        surface="metal",
    )

    # 4. col_metal_dish_*: thin convex shell pieces following the tilted parabolic reflector
    for label, pts in dish_shell_hulls():
        prop_lib.add_col_hull(label, [tuple(p) for p in pts], surface="metal")

    # 5. col_metal_counterweight: tilted rear counterweight block (8 verts)
    cw_pts = []
    for u_val in (-94.0, -54.0):
        for v_val in (-28.0, 28.0):
            for w_val in (-25.0, 25.0):
                p = dish_point(u_val, v_val, w_val)
                cw_pts.append((p.x, p.y, p.z))
    prop_lib.add_col_hull("counterweight", cw_pts, surface="metal")


# ---------------------------------------------------------------------------
# Main build pipeline
# ---------------------------------------------------------------------------


def build_geometry(preview_manifest: dict[str, dict], *, lod1: bool = False) -> None:
    prop_lib.reset_scene()

    # Stock/HD VFS-referenced materials ONLY (zero embedded images in exported GLBs)
    m_concrete = prop_lib.make_vfs_material(
        "textures/miltary_wall/concrete_m01",
        fallback_srgb=(0.1904, 0.1924, 0.2054),
        roughness=0.92,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_frame = prop_lib.make_vfs_material(
        "textures/metals_sd/detail_b",
        fallback_srgb=(0.1316, 0.1345, 0.1054),
        roughness=0.62,
        metallic=0.45,
        preview_manifest=preview_manifest,
    )
    m_plate = prop_lib.make_vfs_material(
        "textures/factory_sd/metal_wall1",
        fallback_srgb=(0.1570, 0.1573, 0.1757),
        roughness=0.68,
        metallic=0.35,
        preview_manifest=preview_manifest,
    )
    m_mesh = prop_lib.make_vfs_material(
        "textures/alpha/fence_m01",
        fallback_srgb=(0.0279, 0.0152, 0.0108),
        roughness=0.58,
        metallic=0.45,
        alpha_mode="MASK",
        double_sided=True,
        preview_manifest=preview_manifest,
    )

    bm_conc = bmesh.new()
    bm_frame = bmesh.new()
    bm_plate = bmesh.new()

    add_plinth(bm_conc, bm_frame, lod1=lod1)
    add_pedestal_tower(bm_frame, lod1=lod1)
    add_turntable_and_cabin(bm_frame, bm_plate, lod1=lod1)
    add_yoke_and_trunnion(bm_frame, bm_plate, lod1=lod1)
    add_counterweight(bm_frame, bm_plate, lod1=lod1)
    add_parabolic_dish(bm_frame, bm_plate, m_mesh, lod1=lod1)

    finalize_bmesh_object("radar_concrete", bm_conc, m_concrete, units_per_tile=96.0)
    finalize_bmesh_object("radar_steel_frame", bm_frame, m_frame, units_per_tile=64.0)
    finalize_bmesh_object("radar_steel_plate", bm_plate, m_plate, units_per_tile=96.0)

    if not lod1:
        add_collision_hulls()


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # Build LOD0, render 2x2 verification sheet with preview textures, then export stripped GLB
    build_geometry(preview_manifest, lod1=False)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(PROP_DIR / "preview.png", panel_size=384, samples=16)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    # Build and export LOD1 (no collision)
    build_geometry(preview_manifest, lod1=True)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
