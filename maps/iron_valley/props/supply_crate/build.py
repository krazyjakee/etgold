#!/usr/bin/env python3
"""Deterministic Blender Python builder for Iron Valley prop: supply_crate.

Dimensions (id Tech 3 Z-up, 32u = 1m): 48 x 36 x 36u, ground origin at Z = 0, forward +X.
Uses 100% stock/HD VFS-referenced materials (zero copyrighted pixels embedded in .glb).

Usage:
    blender --background --python maps/iron_valley/props/supply_crate/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/supply_crate/textures.json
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

# Exact target dimensions in id Tech 3 Z-up units
LX = 48.0
LY = 36.0
LZ = 36.0
HX = LX * 0.5  # 24.0
HY = LY * 0.5  # 18.0


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def _append_part_to_bmesh(
    target_bm: bmesh.BMesh,
    part_bm: bmesh.BMesh,
    uv_fn,
) -> None:
    """Copy a local part BMesh into target_bm, computing per-loop UVs via uv_fn(co, normal)."""
    bmesh.ops.recalc_face_normals(part_bm, faces=part_bm.faces)
    part_bm.normal_update()
    uv_layer = target_bm.loops.layers.uv.verify()

    vert_map: dict[bmesh.types.BMVert, bmesh.types.BMVert] = {}
    for v in part_bm.verts:
        vert_map[v] = target_bm.verts.new(v.co)

    for f in part_bm.faces:
        n = f.normal.copy()
        new_verts = [vert_map[v] for v in f.verts]
        try:
            nf = target_bm.faces.new(new_verts)
        except ValueError:
            continue
        nf.smooth = False
        for loop in nf.loops:
            loop[uv_layer].uv = uv_fn(loop.vert.co, n)


def _add_local_box(
    target_bm: bmesh.BMesh,
    center: tuple[float, float, float],
    size: tuple[float, float, float],
    *,
    uv_fn,
    rotation_deg: tuple[float, float, float] = (0.0, 0.0, 0.0),
    bevel_width: float = 0.0,
    bevel_segments: int = 1,
) -> None:
    """Create a box (optionally chamfered) and append it to target_bm with custom UVs."""
    bm = bmesh.new()
    bmesh.ops.create_cube(bm, size=1.0)
    bmesh.ops.transform(bm, matrix=Matrix.Diagonal((size[0], size[1], size[2], 1.0)), verts=bm.verts)
    if bevel_width > 0.0:
        bmesh.ops.bevel(
            bm,
            geom=list(bm.edges),
            offset=float(bevel_width),
            segments=int(bevel_segments),
            affect="EDGES",
            clamp_overlap=True,
        )
    rot_m = Euler([math.radians(a) for a in rotation_deg], "XYZ").to_matrix().to_4x4()
    trans_m = Matrix.Translation(Vector(center))
    bmesh.ops.transform(bm, matrix=trans_m @ rot_m, verts=bm.verts)
    _append_part_to_bmesh(target_bm, bm, uv_fn)
    bm.free()


def _add_bolt_stud(
    target_bm: bmesh.BMesh,
    base_pos: tuple[float, float, float],
    normal_axis: str,
    normal_sign: float,
    *,
    half_w: float = 0.36,
    height: float = 0.28,
    uv_fn,
) -> None:
    """Add a 4-triangle low-poly pyramidal bolt stud (no hidden backface)."""
    bx, by, bz = base_pos
    bm = bmesh.new()
    if normal_axis == "Y":
        s = normal_sign
        v0 = bm.verts.new((bx - half_w, by, bz - half_w))
        v1 = bm.verts.new((bx + half_w, by, bz - half_w))
        v2 = bm.verts.new((bx + half_w, by, bz + half_w))
        v3 = bm.verts.new((bx - half_w, by, bz + half_w))
        vt = bm.verts.new((bx, by + s * height, bz))
    else:  # "X"
        s = normal_sign
        v0 = bm.verts.new((bx, by - half_w, bz - half_w))
        v1 = bm.verts.new((bx, by + half_w, bz - half_w))
        v2 = bm.verts.new((bx, by + half_w, bz + half_w))
        v3 = bm.verts.new((bx, by - half_w, bz + half_w))
        vt = bm.verts.new((bx + s * height, by, bz))
    bm.faces.new([v0, v1, vt])
    bm.faces.new([v1, v2, vt])
    bm.faces.new([v2, v3, vt])
    bm.faces.new([v3, v0, vt])
    _append_part_to_bmesh(target_bm, bm, uv_fn)
    bm.free()


def _clip_polygon_2d(
    poly: list[tuple[float, float]],
    u_min: float,
    u_max: float,
    v_min: float,
    v_max: float,
) -> list[tuple[float, float]]:
    """Sutherland-Hodgman clip of a 2D polygon against an axis-aligned rectangle."""

    def clip_edge(pts, inside_fn, intersect_fn):
        if not pts:
            return []
        out = []
        prev = pts[-1]
        prev_in = inside_fn(prev)
        for cur in pts:
            cur_in = inside_fn(cur)
            if cur_in:
                if not prev_in:
                    out.append(intersect_fn(prev, cur))
                out.append(cur)
            elif prev_in:
                out.append(intersect_fn(prev, cur))
            prev, prev_in = cur, cur_in
        return out

    def lerp_u(p0, p1, u_val):
        t = (u_val - p0[0]) / (p1[0] - p0[0])
        return (u_val, p0[1] + t * (p1[1] - p0[1]))

    def lerp_v(p0, p1, v_val):
        t = (v_val - p0[1]) / (p1[1] - p0[1])
        return (p0[0] + t * (p1[0] - p0[0]), v_val)

    pts = clip_edge(poly, lambda p: p[0] >= u_min, lambda a, b: lerp_u(a, b, u_min))
    pts = clip_edge(pts, lambda p: p[0] <= u_max, lambda a, b: lerp_u(a, b, u_max))
    pts = clip_edge(pts, lambda p: p[1] >= v_min, lambda a, b: lerp_v(a, b, v_min))
    pts = clip_edge(pts, lambda p: p[1] <= v_max, lambda a, b: lerp_v(a, b, v_max))
    return pts


def _add_mitered_diagonal_brace(
    target_bm: bmesh.BMesh,
    *,
    axis: str,
    face_sign: float,
    d_inner: float,
    d_outer: float,
    u_min: float,
    u_max: float,
    v_min: float,
    v_max: float,
    half_width: float,
    slope_sign: float,
    uv_band_v: tuple[float, float],
) -> None:
    """Create a cleanly mitered diagonal timber brace clipped inside a rectangular bay."""
    du = u_max - u_min
    dv = (v_max - v_min) * slope_sign
    length = math.hypot(du, dv)
    tx, ty = du / length, dv / length
    nx, ny = -ty * half_width, tx * half_width

    pad = length * 0.25
    u0 = u_min - tx * pad
    v0 = (v_min if slope_sign > 0 else v_max) - ty * pad
    u1 = u_max + tx * pad
    v1 = (v_max if slope_sign > 0 else v_min) + ty * pad

    strip = [
        (u0 - nx, v0 - ny),
        (u1 - nx, v1 - ny),
        (u1 + nx, v1 + ny),
        (u0 + nx, v0 + ny),
    ]
    clipped = _clip_polygon_2d(strip, u_min, u_max, v_min, v_max)
    if len(clipped) < 3:
        return

    bm = bmesh.new()

    def to_3d(u_val: float, v_val: float, depth_val: float) -> Vector:
        if axis == "Y":
            return Vector((u_val, face_sign * depth_val, v_val))
        return Vector((face_sign * depth_val, u_val, v_val))

    v_in = [bm.verts.new(to_3d(u, v, d_inner)) for u, v in clipped]
    v_out = [bm.verts.new(to_3d(u, v, d_outer)) for u, v in clipped]

    bm.faces.new(v_out)
    bm.faces.new(list(reversed(v_in)))
    n_pts = len(clipped)
    for i in range(n_pts):
        j = (i + 1) % n_pts
        bm.faces.new([v_in[i], v_in[j], v_out[j], v_out[i]])

    u_mid = 0.5 * (u_min + u_max)
    v_mid = 0.5 * (v_min + v_max)
    va, vb = uv_band_v

    def brace_uv(co: Vector, _n: Vector) -> tuple[float, float]:
        cu = co.x if axis == "Y" else co.y
        cv = co.z
        along = (cu - u_mid) * tx + (cv - v_mid) * ty
        across = -(cu - u_mid) * ty + (cv - v_mid) * tx
        u_tex = 0.5 + (along / max(1.0, length)) * 0.72
        v_frac = max(0.0, min(1.0, 0.5 + across / max(0.1, half_width * 2.4)))
        v_tex = va + v_frac * (vb - va)
        return (u_tex, v_tex)

    _append_part_to_bmesh(target_bm, bm, brace_uv)
    bm.free()


def _add_tube_segment(
    target_bm: bmesh.BMesh,
    p0: Vector,
    p1: Vector,
    radius: float,
    *,
    segments: int = 4,
    uv_fn,
) -> None:
    """Add a compact forged-iron bar segment between p0 and p1."""
    vec = p1 - p0
    length = vec.length
    if length < 1e-4:
        return
    bm = bmesh.new()
    bmesh.ops.create_cone(
        bm,
        cap_ends=True,
        cap_tris=False,
        segments=segments,
        radius1=radius,
        radius2=radius,
        depth=length,
    )
    rot_q = Vector((0.0, 0.0, 1.0)).rotation_difference(vec.normalized())
    mat = Matrix.Translation((p0 + p1) * 0.5) @ rot_q.to_matrix().to_4x4()
    bmesh.ops.transform(bm, matrix=mat, verts=bm.verts)
    _append_part_to_bmesh(target_bm, bm, uv_fn)
    bm.free()


# --- UV projection helpers tailored to exact stock/HD texture layouts ---

def uv_box_m04_recessed(co: Vector, n: Vector) -> tuple[float, float]:
    """Map box_m04 inner recessed horizontal plank panel [0.11..0.89] with centered stencil."""
    ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
    if az >= ax and az >= ay:
        u = 0.11 + ((co.x + HX) / LX) * 0.78
        v = 0.12 + ((co.y + HY) / LY) * 0.36
        return (u, v)
    if ax >= ay:
        u = 0.12 + ((co.y + 15.0) / 30.0) * 0.76
        v = 0.11 + ((co.z - 2.0) / 31.0) * 0.78
        return (u, v)
    u = 0.11 + ((co.x + 21.0) / 42.0) * 0.78
    v = 0.11 + ((co.z - 2.0) / 31.0) * 0.78
    return (u, v)


def make_wood_rail_uv(long_axis: str, span: float, band: int = 0):
    """Map box_m01 clean weathered wood rail strip along a timber's primary grain axis."""
    va, vb = (0.81, 0.97) if band % 2 == 0 else (0.03, 0.19)
    inv_span = 0.76 / max(4.0, span)

    def _uv(co: Vector, n: Vector) -> tuple[float, float]:
        if long_axis == "X":
            u = 0.50 + co.x * inv_span
            t = (co.z if abs(n.y) >= abs(n.z) else co.y) * 0.08
        elif long_axis == "Y":
            u = 0.50 + co.y * inv_span
            t = (co.z if abs(n.x) >= abs(n.z) else co.x) * 0.08
        else:
            u = 0.12 + (co.z / LZ) * 0.76
            t = (co.x + co.y) * 0.07
        v = va + (abs(t) % 1.0) * (vb - va)
        return (max(0.11, min(0.89, u)), v)

    return _uv


def uv_metal_strap(co: Vector, n: Vector) -> tuple[float, float]:
    """Map dark weathered iron region of textures/metals_sd/detail_b (avoids paint fleck)."""
    ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
    if az >= ax and az >= ay:
        a, b = co.x, co.y
    elif ax >= ay:
        a, b = co.y, co.z
    else:
        a, b = co.x, co.z
    u = 0.20 + ((a * 0.032 + 0.5) % 1.0) * 0.62
    v = 0.58 + ((b * 0.028 + 0.5) % 1.0) * 0.34
    return (u, v)


def uv_metal_clasp(co: Vector, n: Vector) -> tuple[float, float]:
    """Map latch/hinge mechanical zone of textures/metals_sd/detail_b."""
    a = co.x if abs(n.y) >= abs(n.x) else co.y
    u = 0.25 + ((a * 0.08 + 0.5) % 1.0) * 0.50
    v = 0.44 + (((co.z - 28.0) / 8.5) % 1.0) * 0.20
    return (u, v)


def _link_bmesh_object(name: str, bm: bmesh.BMesh, material: bpy.types.Material) -> bpy.types.Object:
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(material)
    return obj


def build_lod0(preview_manifest: dict[str, dict]) -> None:
    prop_lib.reset_scene()

    # 100% stock/HD VFS-referenced materials (fallback sRGB from textures.json)
    m_panels = prop_lib.make_vfs_material(
        "textures/props/box_m04",
        fallback_srgb=(0.1001, 0.0846, 0.0546),
        roughness=0.88,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_frame = prop_lib.make_vfs_material(
        "textures/props/box_m01",
        fallback_srgb=(0.1033, 0.0879, 0.0604),
        roughness=0.85,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_metal = prop_lib.make_vfs_material(
        "textures/metals_sd/detail_b",
        fallback_srgb=(0.1316, 0.1345, 0.1054),
        roughness=0.45,
        metallic=0.85,
        preview_manifest=preview_manifest,
    )

    bm_panels = bmesh.new()
    bm_frame = bmesh.new()
    bm_metal = bmesh.new()

    # ------------------------------------------------------------------
    # 1. BOTTOM FLOOR SKIDS (Z = 0.0 .. 1.4, grounds crate cleanly at Z=0)
    # ------------------------------------------------------------------
    skid_h = 1.4
    for sx in (-1.0, 1.0):
        _add_local_box(
            bm_frame,
            center=(sx * 14.5, 0.0, skid_h * 0.5),
            size=(4.2, 33.4, skid_h),
            uv_fn=make_wood_rail_uv("Y", 33.4, band=1),
        )

    # ------------------------------------------------------------------
    # 2. RECESSED HORIZONTAL PLANK CORE (box_m04)
    # ------------------------------------------------------------------
    body_z0 = skid_h  # 1.4
    body_z1 = 33.5    # tight lid seam at Z = 33.5..33.75
    _add_local_box(
        bm_panels,
        center=(0.0, 0.0, 0.5 * (body_z0 + body_z1)),
        size=(40.8, 28.8, body_z1 - body_z0),
        uv_fn=uv_box_m04_recessed,
    )
    # 5 real 3D horizontal plank bands stepping proud of the dark seam core
    n_planks = 5
    plank_span_z0 = 5.0
    plank_span_z1 = 29.9
    plank_step = (plank_span_z1 - plank_span_z0) / n_planks
    plank_h = plank_step - 0.36
    for i in range(n_planks):
        cz = plank_span_z0 + (i + 0.5) * plank_step
        _add_local_box(
            bm_panels,
            center=(0.0, 0.0, cz),
            size=(42.2, 30.2, plank_h),
            uv_fn=uv_box_m04_recessed,
        )

    # ------------------------------------------------------------------
    # 3. CHUNKY BEVELED CORNER POSTS (box_m01)
    # Outer timber faces sit at +/-23.46 (X) and +/-17.46 (Y) so iron
    # corner straps + bolt studs reach exact +/-24.0 (X) and +/-18.0 (Y).
    # ------------------------------------------------------------------
    post_w = 4.3
    post_x_outer = HX - 0.54  # 23.46
    post_y_outer = HY - 0.54  # 17.46
    post_cx = post_x_outer - post_w * 0.5  # 21.31
    post_cy = post_y_outer - post_w * 0.5  # 15.31
    post_h = body_z1 - body_z0  # 32.1

    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            _add_local_box(
                bm_frame,
                center=(sx * post_cx, sy * post_cy, body_z0 + post_h * 0.5),
                size=(post_w, post_w, post_h),
                bevel_width=0.45,
                uv_fn=make_wood_rail_uv("Z", post_h, band=0),
            )

    # ------------------------------------------------------------------
    # 4. TOP & BOTTOM PERIMETER RAILS (stepped behind corner posts)
    # ------------------------------------------------------------------
    rail_h = 3.6
    rail_depth = 2.4
    rail_z_bot = body_z0 + 0.2 + rail_h * 0.5   # 3.4
    rail_z_top = body_z1 - 0.1 - rail_h * 0.5   # 31.6

    # Long face rails (+/-Y): recessed behind corner posts so front clasps stay <= +/-18.0
    long_bay_half_x = post_x_outer - post_w  # 19.16
    long_rail_len = long_bay_half_x * 2.0 + 0.5
    long_rail_y_outer = post_y_outer - 0.60  # 16.86
    for sy in (-1.0, 1.0):
        cy = sy * (long_rail_y_outer - rail_depth * 0.5)
        for idx, rz in enumerate((rail_z_bot, rail_z_top)):
            _add_local_box(
                bm_frame,
                center=(0.0, cy, rz),
                size=(long_rail_len, rail_depth, rail_h),
                uv_fn=make_wood_rail_uv("X", long_rail_len, band=idx),
            )

    # Short end face rails (+/-X)
    short_bay_half_y = post_y_outer - post_w  # 13.16
    short_rail_len = short_bay_half_y * 2.0 + 0.5
    short_rail_x_outer = post_x_outer - 0.56  # 22.90
    for sx in (-1.0, 1.0):
        cx = sx * (short_rail_x_outer - rail_depth * 0.5)
        for idx, rz in enumerate((rail_z_bot, rail_z_top)):
            _add_local_box(
                bm_frame,
                center=(cx, 0.0, rz),
                size=(rail_depth, short_rail_len, rail_h),
                uv_fn=make_wood_rail_uv("Y", short_rail_len, band=idx),
            )

    # ------------------------------------------------------------------
    # 5. DIAGONAL WOODEN CROSS-BRACES (exact match to reference.png)
    # ------------------------------------------------------------------
    bay_z_min = body_z0 + 0.2 + rail_h - 0.15  # 5.05
    bay_z_max = body_z1 - 0.1 - rail_h + 0.15  # 29.85

    # Long face single diagonal braces (+/-Y)
    for sy in (-1.0, 1.0):
        slope = 1.0 if sy < 0 else -1.0
        _add_mitered_diagonal_brace(
            bm_frame,
            axis="Y",
            face_sign=sy,
            d_inner=14.8,
            d_outer=16.45,
            u_min=-long_bay_half_x - 0.1,
            u_max=long_bay_half_x + 0.1,
            v_min=bay_z_min,
            v_max=bay_z_max,
            half_width=1.65,
            slope_sign=slope,
            uv_band_v=(0.81, 0.97),
        )

    # Short end X-braces (+/-X)
    for sx in (-1.0, 1.0):
        _add_mitered_diagonal_brace(
            bm_frame,
            axis="X",
            face_sign=sx,
            d_inner=20.8,
            d_outer=22.42,
            u_min=-short_bay_half_y - 0.1,
            u_max=short_bay_half_y + 0.1,
            v_min=bay_z_min,
            v_max=bay_z_max,
            half_width=1.55,
            slope_sign=1.0,
            uv_band_v=(0.81, 0.97),
        )
        _add_mitered_diagonal_brace(
            bm_frame,
            axis="X",
            face_sign=sx,
            d_inner=20.85,
            d_outer=22.52,
            u_min=-short_bay_half_y - 0.1,
            u_max=short_bay_half_y + 0.1,
            v_min=bay_z_min,
            v_max=bay_z_max,
            half_width=1.55,
            slope_sign=-1.0,
            uv_band_v=(0.03, 0.19),
        )

    # ------------------------------------------------------------------
    # 6. REMOVABLE TOP LID ASSEMBLY (tight reveal seam, exact Z = 36.0)
    # ------------------------------------------------------------------
    # Crisp dark seam lip sitting right between body (33.5) and lid (33.75)
    _add_local_box(
        bm_panels,
        center=(0.0, 0.0, 33.62),
        size=(45.8, 33.8, 0.45),
        uv_fn=uv_box_m04_recessed,
    )
    # Lid base rim slab (flush with beveled top of corner posts)
    lid_z0 = 33.72
    lid_z1 = 35.12
    _add_local_box(
        bm_frame,
        center=(0.0, 0.0, 0.5 * (lid_z0 + lid_z1)),
        size=(46.8, 34.8, lid_z1 - lid_z0),
        uv_fn=make_wood_rail_uv("X", 46.8, band=0),
    )
    # 5 longitudinal top lid plank boards (box_m04)
    n_top_planks = 5
    top_y_span = 33.8
    top_step = top_y_span / n_top_planks
    top_w = top_step - 0.28
    for i in range(n_top_planks):
        cy = -top_y_span * 0.5 + (i + 0.5) * top_step
        _add_local_box(
            bm_panels,
            center=(0.0, cy, 35.28),
            size=(45.8, top_w, 0.36),
            uv_fn=uv_box_m04_recessed,
        )

    # 4 transverse lid cleats running across Y (2 outer end cleats + 2 inner latch cleats)
    cleat_z0 = 35.12
    cleat_z1 = 35.86  # top iron latch bands sit at Z = 36.0 exact
    cleat_specs = [
        (-21.6, 3.6, 0),
        (-10.5, 3.2, 1),
        (10.5, 3.2, 1),
        (21.6, 3.6, 0),
    ]
    for cx, cw, band in cleat_specs:
        _add_local_box(
            bm_frame,
            center=(cx, 0.0, 0.5 * (cleat_z0 + cleat_z1)),
            size=(cw, 34.8, cleat_z1 - cleat_z0),
            uv_fn=make_wood_rail_uv("Y", 34.8, band=band),
        )

    # ------------------------------------------------------------------
    # 7. RUSTED IRON CORNER L-BRACKETS (exact +/-24.0 x +/-18.0 outer bounds)
    # ------------------------------------------------------------------
    strap_t = 0.32
    bolt_h = 0.22
    strap_h = 2.6
    strap_z_bands = (
        (rail_z_bot, 1.0),   # bottom corner L-bracket (vertical return points UP)
        (rail_z_top, -1.0),  # top corner L-bracket (vertical return points DOWN)
    )
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            for zc, z_dir in strap_z_bands:
                # Corner post outer wraps (outer face at 23.78 / 17.78; bolt tips hit exact 24.0 / 18.0!)
                _add_local_box(
                    bm_metal,
                    center=(sx * (post_x_outer + strap_t * 0.5), sy * (post_y_outer - 2.05), zc),
                    size=(strap_t, 4.6, strap_h),
                    uv_fn=uv_metal_strap,
                )
                _add_local_box(
                    bm_metal,
                    center=(sx * (post_x_outer - 2.05), sy * (post_y_outer + strap_t * 0.5), zc),
                    size=(4.6, strap_t, strap_h),
                    uv_fn=uv_metal_strap,
                )

                # Long face (+/-Y): horizontal rail extension + vertical post-edge L-return tab
                long_arm_len = 4.6
                long_arm_cx = sx * (long_bay_half_x - long_arm_len * 0.5 + 0.3)
                _add_local_box(
                    bm_metal,
                    center=(long_arm_cx, sy * (long_rail_y_outer + strap_t * 0.5), zc),
                    size=(long_arm_len, strap_t, strap_h * 0.88),
                    uv_fn=uv_metal_strap,
                )
                vtab_h = 4.4
                vtab_cz = zc + z_dir * (vtab_h * 0.5 - strap_h * 0.1)
                _add_local_box(
                    bm_metal,
                    center=(sx * (long_bay_half_x + 0.95), sy * (post_y_outer + strap_t * 0.5), vtab_cz),
                    size=(2.1, strap_t, vtab_h),
                    uv_fn=uv_metal_strap,
                )
                _add_bolt_stud(
                    bm_metal,
                    (sx * (long_bay_half_x + 0.95), sy * (post_y_outer + strap_t), zc + z_dir * 3.1),
                    "Y", sy, half_w=0.35, height=bolt_h, uv_fn=uv_metal_strap,
                )

                # Short end face (+/-X): horizontal rail extension + vertical post-edge L-return tab
                short_arm_len = 4.0
                short_arm_cy = sy * (short_bay_half_y - short_arm_len * 0.5 + 0.3)
                _add_local_box(
                    bm_metal,
                    center=(sx * (short_rail_x_outer + strap_t * 0.5), short_arm_cy, zc),
                    size=(strap_t, short_arm_len, strap_h * 0.88),
                    uv_fn=uv_metal_strap,
                )
                _add_local_box(
                    bm_metal,
                    center=(sx * (post_x_outer + strap_t * 0.5), sy * (short_bay_half_y + 0.95), vtab_cz),
                    size=(strap_t, 2.1, vtab_h),
                    uv_fn=uv_metal_strap,
                )
                _add_bolt_stud(
                    bm_metal,
                    (sx * (post_x_outer + strap_t), sy * (short_bay_half_y + 0.95), zc + z_dir * 3.1),
                    "X", sx, half_w=0.35, height=bolt_h, uv_fn=uv_metal_strap,
                )

    # ------------------------------------------------------------------
    # 8. TOP LID IRON LATCHES / CLASPS (x = +/-10.5, strictly inside |y| <= 18.0)
    # ------------------------------------------------------------------
    for sx_latch in (-10.5, 10.5):
        for sy in (-1.0, 1.0):
            # Top cleat iron strap cap (reaches exact Z = 36.0)
            _add_local_box(
                bm_metal,
                center=(sx_latch, sy * 15.0, 35.86),
                size=(2.1, 4.8, 0.28),
                uv_fn=uv_metal_strap,
            )
            # Vertical latch backplate straddling lid seam onto top rail
            _add_local_box(
                bm_metal,
                center=(sx_latch, sy * (long_rail_y_outer + 0.35), 32.8),
                size=(2.2, 0.55, 6.2),
                uv_fn=uv_metal_clasp,
            )
            # Raised toggle clasp buckle block (max |y| = 16.86 + 0.72 + 0.35 = 17.93 <= 18.0)
            _add_local_box(
                bm_metal,
                center=(sx_latch, sy * (long_rail_y_outer + 0.72), 33.4),
                size=(2.6, 0.70, 3.2),
                uv_fn=uv_metal_clasp,
            )

    # ------------------------------------------------------------------
    # 9. HEAVY IRON SIDE CARRY HANDLES (centered on +/-X end faces)
    # ------------------------------------------------------------------
    hz = 19.6
    for sx in (-1.0, 1.0):
        hx_base = 22.54
        # Bolted horizontal iron mounting backplate
        _add_local_box(
            bm_metal,
            center=(sx * (hx_base + 0.35), 0.0, hz),
            size=(0.7, 10.4, 3.0),
            uv_fn=uv_metal_strap,
        )
        for by in (-4.0, 4.0):
            _add_bolt_stud(
                bm_metal,
                (sx * (hx_base + 0.70), by, hz + 0.45),
                "X", sx, half_w=0.38, height=0.28, uv_fn=uv_metal_strap,
            )
        # Rolled lower hinge barrel holding the bail
        _add_local_box(
            bm_metal,
            center=(sx * (hx_base + 0.72), 0.0, hz - 1.2),
            size=(1.05, 8.6, 0.95),
            uv_fn=uv_metal_strap,
        )
        # Forged U-shaped iron bail/handle loop (3 crisp bar segments, |x| <= 23.88)
        bail_x = sx * (hx_base + 0.85)
        for by in (-3.6, 3.6):
            _add_local_box(
                bm_metal,
                center=(bail_x, by, hz - 3.25),
                size=(0.78, 0.78, 4.2),
                uv_fn=uv_metal_strap,
            )
        _add_local_box(
            bm_metal,
            center=(bail_x, 0.0, hz - 5.15),
            size=(0.82, 8.0, 0.82),
            uv_fn=uv_metal_strap,
        )

    # Link the 3 merged render meshes (total render_primitives == 3)
    _link_bmesh_object("crate_panels", bm_panels, m_panels)
    _link_bmesh_object("crate_frame", bm_frame, m_frame)
    _link_bmesh_object("crate_hardware", bm_metal, m_metal)

    # 1 clean convex collision box (48 x 36 x 36u, exact ground Z=0..36)
    prop_lib.add_col_box("body", center=(0.0, 0.0, LZ * 0.5), size=(LX, LY, LZ), surface="wood")


def build_lod1(preview_manifest: dict[str, dict]) -> None:
    """Simplified beveled crate silhouette (44 triangles <= 60 tris, zero col_* nodes)."""
    prop_lib.reset_scene()

    m_panels = prop_lib.make_vfs_material(
        "textures/props/box_m04",
        fallback_srgb=(0.1001, 0.0846, 0.0546),
        roughness=0.88,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )

    bm = bmesh.new()
    bmesh.ops.create_cube(bm, size=1.0)
    bmesh.ops.transform(bm, matrix=Matrix.Diagonal((LX, LY, LZ, 1.0)), verts=bm.verts)
    bmesh.ops.bevel(
        bm,
        geom=list(bm.edges),
        offset=1.2,
        segments=1,
        affect="EDGES",
        clamp_overlap=True,
    )
    bmesh.ops.transform(bm, matrix=Matrix.Translation((0.0, 0.0, LZ * 0.5)), verts=bm.verts)
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    bm.normal_update()

    # Full-face crate UVs [0..1] on box_m04 so painted border + planks + stencil read cleanly at distance
    uv_layer = bm.loops.layers.uv.verify()
    for face in bm.faces:
        n = face.normal
        ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
        for loop in face.loops:
            co = loop.vert.co
            if az >= ax and az >= ay:
                u = (co.x + HX) / LX
                v = (co.y + HY) / LY
            elif ax >= ay:
                u = (co.y + HY) / LY
                v = co.z / LZ
            else:
                u = (co.x + HX) / LX
                v = co.z / LZ
            loop[uv_layer].uv = (u, v)

    _link_bmesh_object("supply_crate_lod1", bm, m_panels)


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # Build LOD0, render 2x2 preview sheet with preview textures, then export stripped GLB
    build_lod0(preview_manifest)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(PROP_DIR / "preview.png", panel_size=384, samples=16)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    # Build and export LOD1 (zero collision nodes)
    build_lod1(preview_manifest)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
