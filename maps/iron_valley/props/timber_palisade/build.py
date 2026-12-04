#!/usr/bin/env python3
"""Blender Python build script for Iron Valley prop `timber_palisade`.

Tall vertical-plank WWII wooden Rail Depot perimeter palisade wall segment:
- Target dimensions: 192x20x112u (id Tech 3 Z-up, 32u = 1m, ground origin Z = 0, forward +X)
- Tiles seamlessly end-to-end along X from -96.0 to +96.0u (exact 64u post pitch)
- 16 closely-fitted weathered vertical timber planks (height 106.0..112.0u) with subtle
  per-plank thickness stagger, chamfered top edges, and vertical side bevels
- 2 continuous heavy horizontal timber stringer rails along the rear (+Y) face (-96..+96u)
- 3 heavy vertical square timber support posts at X = -64, 0, +64u with chamfered tops
- 3 angled rear timber buttress braces with grounded anchor blocks inside the 20u footprint
- Bolted dark iron T-brackets, buttress collar plates, and forged carriage bolt heads
- Single convex `col_wood_wall` collision box (192x18x110u) in LOD0; zero col_* in LOD1
- 100% VFS-referenced stock/HD materials (zero embedded images in exported GLBs)

Usage:
    blender --background --python maps/iron_valley/props/timber_palisade/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/timber_palisade/textures.json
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


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def _link_bmesh(name: str, bm: bmesh.BMesh, material: bpy.types.Material) -> bpy.types.Object:
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(material)
    return obj


def _append_box(
    bm: bmesh.BMesh,
    center: Sequence[float],
    size: Sequence[float],
    *,
    rotation_deg: Sequence[float] = (0.0, 0.0, 0.0),
    bevel_width: float = 0.0,
    bevel_segments: int = 1,
) -> list[bmesh.types.BMFace]:
    """Append a (possibly beveled) box into an existing BMesh and return its new faces."""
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
    rot_mat = Euler([math.radians(a) for a in rotation_deg], "XYZ").to_matrix().to_4x4()
    trans_mat = Matrix.Translation(Vector(center))
    bmesh.ops.transform(tmp, matrix=trans_mat @ rot_mat, verts=tmp.verts)

    vert_map = [bm.verts.new(v.co) for v in tmp.verts]
    new_faces = [bm.faces.new([vert_map[v.index] for v in f.verts]) for f in tmp.faces]
    tmp.free()
    return new_faces


def _append_chamfered_plank(
    bm: bmesh.BMesh,
    x0: float,
    x1: float,
    y_front: float,
    y_back: float,
    z_top: float,
    *,
    side_bevel: float = 0.35,
    top_chamfer_x: float = 1.35,
    top_chamfer_y: float = 0.70,
    top_chamfer_z: float = 1.75,
) -> list[bmesh.types.BMFace]:
    """Create a vertical wooden plank grounded at Z=0 with crisp vertical bevels and chamfered top."""
    # Bottom ring (Z = 0) and shoulder ring (Z = z_top - top_chamfer_z) share an 8-point chamfered XY profile
    sb = min(side_bevel, (x1 - x0) * 0.15, (y_back - y_front) * 0.25)

    def oct_ring(z: float, ix: float, iy: float, cx0: float, cx1: float, cy0: float, cy1: float) -> list[bmesh.types.BMVert]:
        pts = [
            (cx0 + ix, cy0, z),
            (cx1 - ix, cy0, z),
            (cx1, cy0 + iy, z),
            (cx1, cy1 - iy, z),
            (cx1 - ix, cy1, z),
            (cx0 + ix, cy1, z),
            (cx0, cy1 - iy, z),
            (cx0, cy0 + iy, z),
        ]
        return [bm.verts.new(p) for p in pts]

    z_sh = z_top - top_chamfer_z
    r_bot = oct_ring(0.0, sb, sb, x0, x1, y_front, y_back)
    r_sh = oct_ring(z_sh, sb, sb, x0, x1, y_front, y_back)
    # Inset top cap creates a crisp WWII axe-trimmed / weathered chamfered plank top
    tx = min(top_chamfer_x, (x1 - x0) * 0.24)
    ty = min(top_chamfer_y, (y_back - y_front) * 0.28)
    r_top = oct_ring(z_top, sb * 0.6, sb * 0.5, x0 + tx, x1 - tx, y_front + ty, y_back - ty)

    faces: list[bmesh.types.BMFace] = []
    n = 8
    for i in range(n):
        j = (i + 1) % n
        faces.append(bm.faces.new((r_bot[i], r_bot[j], r_sh[j], r_sh[i])))
        faces.append(bm.faces.new((r_sh[i], r_sh[j], r_top[j], r_top[i])))
    faces.append(bm.faces.new(list(reversed(r_bot))))
    faces.append(bm.faces.new(r_top))
    return faces


def _append_chamfered_beam_x(
    bm: bmesh.BMesh,
    x0: float,
    x1: float,
    y0: float,
    y1: float,
    z0: float,
    z1: float,
    *,
    chamfer: float = 0.45,
) -> list[bmesh.types.BMFace]:
    """Create a horizontal timber beam running along X with beveled long edges and flush end planes.

    Keeping X = x0 and X = x1 completely planar ensures seamless zero-gap tiling along X.
    """
    c = min(chamfer, (y1 - y0) * 0.22, (z1 - z0) * 0.22)
    prof = [
        (y0 + c, z0),
        (y1 - c, z0),
        (y1, z0 + c),
        (y1, z1 - c),
        (y1 - c, z1),
        (y0 + c, z1),
        (y0, z1 - c),
        (y0, z0 + c),
    ]
    r0 = [bm.verts.new((x0, py, pz)) for (py, pz) in prof]
    r1 = [bm.verts.new((x1, py, pz)) for (py, pz) in prof]
    faces: list[bmesh.types.BMFace] = []
    n = len(prof)
    for i in range(n):
        j = (i + 1) % n
        faces.append(bm.faces.new((r0[i], r0[j], r1[j], r1[i])))
    faces.append(bm.faces.new(list(reversed(r0))))
    faces.append(bm.faces.new(r1))
    return faces


def _append_vertical_post(
    bm: bmesh.BMesh,
    cx: float,
    y0: float,
    y1: float,
    width_x: float,
    height_z: float,
    *,
    bevel: float = 0.48,
    cap_drop: float = 1.6,
    cap_inset: float = 1.1,
) -> list[bmesh.types.BMFace]:
    """Create a heavy square vertical support post grounded at Z=0 with chamfered edges and sloped cap."""
    x0 = cx - width_x * 0.5
    x1 = cx + width_x * 0.5
    b = min(bevel, width_x * 0.15, (y1 - y0) * 0.15)

    def ring(z: float, ax0: float, ax1: float, ay0: float, ay1: float, bv: float) -> list[bmesh.types.BMVert]:
        pts = [
            (ax0 + bv, ay0, z),
            (ax1 - bv, ay0, z),
            (ax1, ay0 + bv, z),
            (ax1, ay1 - bv, z),
            (ax1 - bv, ay1, z),
            (ax0 + bv, ay1, z),
            (ax0, ay1 - bv, z),
            (ax0, ay0 + bv, z),
        ]
        return [bm.verts.new(p) for p in pts]

    r_bot = ring(0.0, x0, x1, y0, y1, b)
    r_sh = ring(height_z - cap_drop, x0, x1, y0, y1, b)
    r_top = ring(height_z, x0 + cap_inset, x1 - cap_inset, y0 + cap_inset, y1 - cap_inset, b * 0.5)

    faces: list[bmesh.types.BMFace] = []
    for i in range(8):
        j = (i + 1) % 8
        faces.append(bm.faces.new((r_bot[i], r_bot[j], r_sh[j], r_sh[i])))
        faces.append(bm.faces.new((r_sh[i], r_sh[j], r_top[j], r_top[i])))
    faces.append(bm.faces.new(list(reversed(r_bot))))
    faces.append(bm.faces.new(r_top))
    return faces


def _append_extruded_polygon_x(
    bm: bmesh.BMesh,
    profile_yz: Sequence[tuple[float, float]],
    x_center: float,
    width_x: float,
    *,
    bevel_width: float = 0.0,
) -> list[bmesh.types.BMFace]:
    """Extrude a 2D polygon in the YZ plane along X centered at x_center (optionally beveled)."""
    tmp = bmesh.new()
    hx = width_x * 0.5
    v_neg = [tmp.verts.new((x_center - hx, py, pz)) for (py, pz) in profile_yz]
    v_pos = [tmp.verts.new((x_center + hx, py, pz)) for (py, pz) in profile_yz]
    tmp.faces.new(list(reversed(v_neg)))
    tmp.faces.new(v_pos)
    n = len(profile_yz)
    for i in range(n):
        j = (i + 1) % n
        tmp.faces.new((v_neg[i], v_neg[j], v_pos[j], v_pos[i]))
    bmesh.ops.recalc_face_normals(tmp, faces=tmp.faces)
    if bevel_width > 0.0:
        bmesh.ops.bevel(
            tmp,
            geom=list(tmp.edges),
            offset=float(bevel_width),
            segments=1,
            affect="EDGES",
            clamp_overlap=True,
        )
    vert_map = [bm.verts.new(v.co) for v in tmp.verts]
    faces = [bm.faces.new([vert_map[v.index] for v in f.verts]) for f in tmp.faces]
    tmp.free()
    return faces


def _append_bolt_head(
    bm: bmesh.BMesh,
    center: Sequence[float],
    width: float,
    height: float,
    *,
    normal_axis: Sequence[float],
) -> list[bmesh.types.BMFace]:
    """Append a low-poly WWII forged tapered square bolt head protruding along normal_axis."""
    hw = width * 0.5
    tw = hw * 0.66
    hh = height * 0.5
    base = [
        Vector((-hw, -hw, -hh)),
        Vector((hw, -hw, -hh)),
        Vector((hw, hw, -hh)),
        Vector((-hw, hw, -hh)),
    ]
    top = [
        Vector((-tw, -tw, hh)),
        Vector((tw, -tw, hh)),
        Vector((tw, tw, hh)),
        Vector((-tw, tw, hh)),
    ]
    n = Vector(normal_axis).normalized()
    quat = Vector((0.0, 0.0, 1.0)).rotation_difference(n)
    xform = Matrix.Translation(Vector(center)) @ quat.to_matrix().to_4x4()
    bv = [bm.verts.new(xform @ p) for p in base]
    tv = [bm.verts.new(xform @ p) for p in top]
    faces: list[bmesh.types.BMFace] = []
    for i in range(4):
        j = (i + 1) % 4
        faces.append(bm.faces.new((bv[i], bv[j], tv[j], tv[i])))
    faces.append(bm.faces.new(tv))
    return faces


def _apply_plank_uv(
    bm: bmesh.BMesh,
    faces: list[bmesh.types.BMFace],
    *,
    x0: float,
    x1: float,
    u_slice: tuple[float, float],
    v_top_max: float = 0.89,
    v_shift: float = 0.0,
) -> None:
    """Map vertical weathered timber planks (`textures/wood/wood_c01`, 1024x2048).

    Keeps V in [0.0, v_top_max] so each plank gets the weathered ground-splash base at Z=0
    and clean vertical wood grain up to Z=112u without ever sampling the horizontal header
    strip near the top edge (v > 0.925) of `wood_c01`.
    """
    uv_layer = bm.loops.layers.uv.verify()
    bmesh.ops.recalc_face_normals(bm, faces=faces)
    u0, u1 = u_slice
    u_span = u1 - u0
    x_span = max(1e-4, x1 - x0)
    for face in faces:
        n = face.normal
        ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
        for loop in face.loops:
            co = loop.vert.co
            vz = max(0.0, min(v_top_max, (co.z / 112.0) * v_top_max + v_shift))
            if az >= ax and az >= ay:
                tx = max(0.0, min(1.0, (co.x - x0) / x_span))
                u = u0 + tx * u_span
                v = 0.78 + ((co.y + 10.0) / 32.0) * 0.08
            elif ax >= ay:
                u = u0 + ((co.y + 10.0) / 10.0) * (u_span * 0.35)
                v = vz
            else:
                tx = max(0.0, min(1.0, (co.x - x0) / x_span))
                u = u0 + tx * u_span
                v = vz
            loop[uv_layer].uv = (u, v)


def _apply_timber_uv_axis(
    bm: bmesh.BMesh,
    faces: list[bmesh.types.BMFace],
    *,
    axis: Vector,
    origin: Vector,
    length: float,
    u_range: tuple[float, float] = (0.04, 0.43),
    v_scale: float = 34.0,
    v_offset: float = 0.0,
) -> None:
    """Map dark creosote wood grain (`textures/wood/wood_m06a`) lengthwise along `axis`.

    Constrains U strictly within [0.04, 0.43] or [0.57, 0.96] so the texture's vertical
    center seam at u=0.5 never cuts awkwardly across posts, stringers, or buttress braces.
    """
    uv_layer = bm.loops.layers.uv.verify()
    bmesh.ops.recalc_face_normals(bm, faces=faces)
    t_dir = axis.normalized()
    ref = Vector((0.0, 0.0, 1.0)) if abs(t_dir.z) < 0.9 else Vector((1.0, 0.0, 0.0))
    b1 = t_dir.cross(ref).normalized()
    b2 = t_dir.cross(b1).normalized()
    u0, u1 = u_range
    u_span = u1 - u0
    inv_len = 1.0 / max(1e-4, length)

    for face in faces:
        n = face.normal
        dn1 = abs(n.dot(b1))
        dn2 = abs(n.dot(b2))
        dnt = abs(n.dot(t_dir))
        for loop in face.loops:
            rel = loop.vert.co - origin
            along = max(0.0, min(1.0, rel.dot(t_dir) * inv_len))
            c1 = rel.dot(b1)
            c2 = rel.dot(b2)
            if dnt >= dn1 and dnt >= dn2:
                u = u0 + (0.5 + c1 / max(1e-4, v_scale * 0.5)) * u_span * 0.4
                v = c2 / v_scale + v_offset
            elif dn1 >= dn2:
                u = u0 + along * u_span
                v = c2 / v_scale + v_offset
            else:
                u = u0 + along * u_span
                v = c1 / v_scale + v_offset
            loop[uv_layer].uv = (u, v)


def _apply_metal_box_uv(
    bm: bmesh.BMesh,
    faces: list[bmesh.types.BMFace],
    *,
    units_u: float = 28.0,
    units_v: float = 56.0,
    uv_offset: tuple[float, float] = (0.18, 0.16),
) -> None:
    """Apply clean world-space tri-planar UVs for `textures/metals_sd/detail_b` (256x512)."""
    uv_layer = bm.loops.layers.uv.verify()
    inv_u = 1.0 / max(1e-4, units_u)
    inv_v = 1.0 / max(1e-4, units_v)
    ou, ov = uv_offset
    bmesh.ops.recalc_face_normals(bm, faces=faces)
    for face in faces:
        n = face.normal
        ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
        for loop in face.loops:
            co = loop.vert.co
            if az >= ax and az >= ay:
                u, v = co.x * inv_u + ou, co.y * inv_v + ov
            elif ax >= ay:
                u, v = co.y * inv_u + ou, co.z * inv_v + ov
            else:
                u, v = co.x * inv_u + ou, co.z * inv_v + ov
            loop[uv_layer].uv = (u, v)


def build_geometry(preview_manifest: dict[str, dict], *, lod1: bool = False) -> None:
    prop_lib.reset_scene()

    # Verified stock/HD VFS-referenced materials (zero copyrighted bytes exported in .glb)
    m_planks = prop_lib.make_vfs_material(
        "textures/wood/wood_c01",
        fallback_srgb=(0.22, 0.2109, 0.1958),
        roughness=0.90,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_timber = prop_lib.make_vfs_material(
        "textures/wood/wood_m06a",
        fallback_srgb=(0.1479, 0.101, 0.0719),
        roughness=0.88,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_iron = prop_lib.make_vfs_material(
        "textures/metals_sd/detail_b",
        fallback_srgb=(0.1316, 0.1345, 0.1054),
        roughness=0.52,
        metallic=0.48,
        preview_manifest=preview_manifest,
    )

    # Accumulate one BMesh per material -> only 3 render primitives in LOD0 (2 in LOD1)
    bm_planks = bmesh.new()
    bm_timber = bmesh.new()
    bm_iron = bmesh.new()

    # =========================================================================
    # SHARED STRUCTURAL LAYOUT (id Tech 3 Z-up, 192x20x112u, tiles along X)
    # =========================================================================
    # X: -96.0 .. +96.0u (192.0u exact; 16 vertical planks of 12.0u each)
    # Y: -10.0 .. +10.0u (20.0u exact):
    #    - Vertical planks:     Y = -10.0 .. -7.0  (front faces staggered -10.0 .. -9.55)
    #    - Horizontal stringers:Y = -7.0  .. -3.6  (3.4u thick x 7.6u tall, X = -96..+96)
    #    - Heavy rear posts:    Y = -7.0  .. +0.4  (7.4u deep x 8.0u wide, X = -64, 0, +64)
    #    - Angled buttresses:   Y = +0.4  .. +10.0 (angled rear struts + grounded heel block)
    # Z: 0.0 .. 112.0u (grounded at Z = 0, tallest planks hit exact Z = 112.0u)

    plank_count = 16
    plank_w = 192.0 / plank_count  # 12.0u exact
    y_plank_back = -7.0

    # Deterministic authentic weathered plank heights (106.0 .. 112.0u) with balanced end tiling
    plank_heights = [
        111.0, 108.5, 107.0, 109.5,
        106.5, 112.0, 110.5, 108.0,
        107.5, 111.5, 110.0, 106.0,
        109.0, 112.0, 108.5, 109.5,
    ]
    # Subtle front-face depth variation (-10.0 .. -9.55) so vertical seams catch crisp directional light
    plank_front_y = [
        -9.85, -9.60, -9.90, -9.70,
        -9.95, -9.65, -9.85, -9.60,
        -9.90, -9.70, -10.00, -9.65,
        -9.85, -9.75, -9.60, -9.90,
    ]
    # Non-repeating horizontal U bands across `wood_c01` (each ~1 plank wide on the 1024x2048 sheet)
    plank_u_bands = [
        (0.02, 0.14), (0.28, 0.40), (0.56, 0.68), (0.15, 0.27),
        (0.70, 0.82), (0.41, 0.53), (0.83, 0.95), (0.10, 0.22),
        (0.48, 0.60), (0.22, 0.34), (0.74, 0.86), (0.04, 0.16),
        (0.60, 0.72), (0.32, 0.44), (0.80, 0.92), (0.18, 0.30),
    ]

    # Exact 64u post pitch -> when tiled at +192u, posts sit at ..., -64, 0, +64, +128, +192, ...
    post_xs = (-64.0, 0.0, 64.0)
    post_w = 8.0
    post_y0 = y_plank_back  # -7.0 (notches cleanly around stringers)
    post_y1 = 0.4           # 7.4u deep square-ish timber post
    post_h = 104.5

    stringer_zs = (21.5, 81.5)  # Lower and upper horizontal stringer rail centers
    stringer_h = 7.6
    stringer_y0 = y_plank_back  # -7.0
    stringer_y1 = -3.4          # 3.6u thick along Y

    # =========================================================================
    # 1. VERTICAL WEATHERED TIMBER PLANKS (`textures/wood/wood_c01`)
    # =========================================================================
    if not lod1:
        for i in range(plank_count):
            x0 = -96.0 + i * plank_w
            x1 = x0 + plank_w
            # Tiny 0.12u seam inset on interior plank borders gives sharp light-catching groove;
            # outer edges x=-96 and x=+96 stay flush so tiled segments join cleanly with no daylight gap.
            inset_l = 0.0 if i == 0 else 0.08
            inset_r = 0.0 if i == plank_count - 1 else 0.08
            faces = _append_chamfered_plank(
                bm_planks,
                x0 + inset_l,
                x1 - inset_r,
                plank_front_y[i],
                y_plank_back,
                plank_heights[i],
                side_bevel=0.38,
                top_chamfer_x=1.40,
                top_chamfer_y=0.65,
                top_chamfer_z=1.90,
            )
            _apply_plank_uv(
                bm_planks,
                faces,
                x0=x0,
                x1=x1,
                u_slice=plank_u_bands[i],
                v_top_max=0.89,
                v_shift=(i % 3) * 0.008,
            )
    else:
        # LOD1: 16 un-beveled flat plank slabs matching exact LOD0 roofline silhouette (~20% tris)
        for i in range(plank_count):
            x0 = -96.0 + i * plank_w
            x1 = x0 + plank_w
            hz = plank_heights[i]
            faces = _append_box(
                bm_planks,
                center=((x0 + x1) * 0.5, -8.5, hz * 0.5),
                size=(plank_w, 3.0, hz),
                bevel_width=0.0,
            )
            _apply_plank_uv(
                bm_planks,
                faces,
                x0=x0,
                x1=x1,
                u_slice=plank_u_bands[i],
                v_top_max=0.89,
            )

    # =========================================================================
    # 2. TWO HORIZONTAL TIMBER STRINGER RAILS (`textures/wood/wood_m06a`)
    # =========================================================================
    for idx, sz in enumerate(stringer_zs):
        z0 = sz - stringer_h * 0.5
        z1 = sz + stringer_h * 0.5
        u_rng = (0.04, 0.43) if idx == 0 else (0.57, 0.96)
        if not lod1:
            faces = _append_chamfered_beam_x(
                bm_timber,
                -96.0,
                96.0,
                stringer_y0,
                stringer_y1,
                z0,
                z1,
                chamfer=0.45,
            )
        else:
            faces = _append_box(
                bm_timber,
                center=(0.0, (stringer_y0 + stringer_y1) * 0.5, sz),
                size=(192.0, stringer_y1 - stringer_y0, stringer_h),
                bevel_width=0.0,
            )
        _apply_timber_uv_axis(
            bm_timber,
            faces,
            axis=Vector((1.0, 0.0, 0.0)),
            origin=Vector((-96.0, 0.0, sz)),
            length=192.0,
            u_range=u_rng,
            v_scale=28.0,
            v_offset=0.18 + idx * 0.37,
        )

    # =========================================================================
    # 3. THREE HEAVY VERTICAL SQUARE POSTS + ANGLED REAR BUTTRESS BRACES
    # =========================================================================
    for p_idx, px in enumerate(post_xs):
        u_post = (0.57, 0.96) if (p_idx % 2 == 0) else (0.04, 0.43)
        u_brace = (0.04, 0.43) if (p_idx % 2 == 0) else (0.57, 0.96)

        # 3a. Heavy vertical square support post
        if not lod1:
            p_faces = _append_vertical_post(
                bm_timber,
                px,
                post_y0,
                post_y1,
                post_w,
                post_h,
                bevel=0.48,
                cap_drop=1.8,
                cap_inset=1.15,
            )
        else:
            p_faces = _append_box(
                bm_timber,
                center=(px, (post_y0 + post_y1) * 0.5, post_h * 0.5),
                size=(post_w, post_y1 - post_y0, post_h),
                bevel_width=0.0,
            )
        _apply_timber_uv_axis(
            bm_timber,
            p_faces,
            axis=Vector((0.0, 0.0, 1.0)),
            origin=Vector((px, (post_y0 + post_y1) * 0.5, 0.0)),
            length=post_h,
            u_range=u_post,
            v_scale=30.0,
            v_offset=0.12 + p_idx * 0.29,
        )

        # 3b. Angled rear timber buttress brace (cleanly grounded at Z=0, exact Y=+10.0 toe)
        # Slopes from post rear face (Y=0.4, Z=34..46u) down to grounded timber toe (Y=6.0..10.0, Z=0.0)
        brace_profile_yz = [
            (0.0, 34.0),   # Lower inner seat into post rear face
            (0.0, 46.0),   # Upper inner seat into post rear face
            (1.4, 46.0),   # Top bevel shoulder against post
            (10.0, 1.8),   # Realistic blunt timber toe cut (keeps max_y = 10.00 exact after bevel)
            (10.0, 0.0),   # Outer foot toe grounded cleanly at Y=+10.0, Z=0.0
            (6.0, 0.0),    # Inner foot heel grounded cleanly at Y=+6.0, Z=0.0
        ]
        b_faces = _append_extruded_polygon_x(
            bm_timber,
            brace_profile_yz,
            x_center=px,
            width_x=4.6,
            bevel_width=0.0 if lod1 else 0.28,
        )
        brace_axis = Vector((0.0, 8.0, -40.0)).normalized()
        _apply_timber_uv_axis(
            bm_timber,
            b_faces,
            axis=brace_axis,
            origin=Vector((px, 0.6, 46.0)),
            length=47.0,
            u_range=u_brace,
            v_scale=24.0,
            v_offset=0.31 + p_idx * 0.23,
        )

        # 3c. Grounded horizontal base anchor sill block tying post heel to buttress foot
        sill_faces = _append_box(
            bm_timber,
            center=(px, 4.7, 1.65),
            size=(6.2, 9.2, 3.3),
            bevel_width=0.0,
        )
        _apply_timber_uv_axis(
            bm_timber,
            sill_faces,
            axis=Vector((0.0, 1.0, 0.0)),
            origin=Vector((px, 0.1, 1.65)),
            length=9.2,
            u_range=u_post,
            v_scale=22.0,
            v_offset=0.55 + p_idx * 0.17,
        )

    # =========================================================================
    # 4. BOLTED IRON BRACKETS, COLLAR PLATES & FORGED BOLTS (`detail_b`)
    # =========================================================================
    if not lod1:
        iron_faces: list[bmesh.types.BMFace] = []

        for px in post_xs:
            # 4a. Post-to-stringer iron strap brackets & bolted tie plates at both rail heights
            for sz in stringer_zs:
                # Two side-wing tie plates on the stringer rear face flanking each post
                for side in (-1.0, 1.0):
                    iron_faces.extend(
                        _append_box(
                            bm_iron,
                            center=(px + side * 6.5, stringer_y1 + 0.35, sz),
                            size=(5.0, 0.7, 6.4),
                        )
                    )
                    # Side flange wrapping forward-to-back along the vertical post cheek
                    iron_faces.extend(
                        _append_box(
                            bm_iron,
                            center=(px + side * (post_w * 0.5 + 0.32), -1.65, sz),
                            size=(0.65, 4.1, 6.4),
                        )
                    )
                    # Bold forged bolt head on each stringer tie plate
                    iron_faces.extend(
                        _append_bolt_head(
                            bm_iron,
                            center=(px + side * 7.0, stringer_y1 + 0.96, sz),
                            width=1.45,
                            height=0.62,
                            normal_axis=(0.0, 1.0, 0.0),
                        )
                    )

                # Rear horizontal iron backing plate + central carriage bolt on the back of the post
                iron_faces.extend(
                    _append_box(
                        bm_iron,
                        center=(px, post_y1 + 0.32, sz),
                        size=(6.8, 0.65, 5.8),
                    )
                )
                iron_faces.extend(
                    _append_bolt_head(
                        bm_iron,
                        center=(px, post_y1 + 0.92, sz),
                        width=1.55,
                        height=0.65,
                        normal_axis=(0.0, 1.0, 0.0),
                    )
                )

            # 4b. Iron collar / gusset bracket strapping the angled buttress top to the post
            iron_faces.extend(
                _append_box(
                    bm_iron,
                    center=(px, post_y1 + 0.45, 46.8),
                    size=(7.0, 0.85, 5.6),
                )
            )
            for bx in (-2.0, 2.0):
                iron_faces.extend(
                    _append_bolt_head(
                        bm_iron,
                        center=(px + bx, post_y1 + 1.15, 47.4),
                        width=1.35,
                        height=0.58,
                        normal_axis=(0.0, 1.0, 0.0),
                    )
                )
            # Side cheek straps locking the top of the diagonal buttress to the post
            for side in (-1.0, 1.0):
                iron_faces.extend(
                    _append_box(
                        bm_iron,
                        center=(px + side * 2.55, 1.55, 42.5),
                        size=(0.65, 3.4, 6.2),
                    )
                )

            # 4c. Small iron anchor pin plate on rear buttress foot (kept inside Y <= +10.0)
            iron_faces.extend(
                _append_box(
                    bm_iron,
                    center=(px, 6.4, 3.6),
                    size=(5.4, 1.6, 0.7),
                )
            )

        # 4d. Subtle forged iron carriage bolts on the front plank face along both stringer lines
        # Keeps bolt fronts >= -10.0 so total Y depth stays exact 20.0u
        for i in range(plank_count):
            if i % 2 == 0:
                cx = -96.0 + (i + 0.5) * plank_w
                fy = max(-9.82, plank_front_y[i] - 0.14)
                for sz in stringer_zs:
                    iron_faces.extend(
                        _append_bolt_head(
                            bm_iron,
                            center=(cx, fy, sz),
                            width=1.35,
                            height=0.36,
                            normal_axis=(0.0, -1.0, 0.0),
                        )
                    )

        _apply_metal_box_uv(bm_iron, iron_faces, units_u=24.0, units_v=48.0, uv_offset=(0.18, 0.16))

    # =========================================================================
    # 5. LINK RENDER MESHES (<= 3 primitives total!) & ADD LOD0 COLLISION HULL
    # =========================================================================
    _link_bmesh("palisade_planks", bm_planks, m_planks)
    _link_bmesh("palisade_framing", bm_timber, m_timber)
    if len(bm_iron.verts) > 0:
        _link_bmesh("palisade_hardware", bm_iron, m_iron)
    else:
        bm_iron.free()

    if not lod1:
        # 1 clean convex col_wood_wall box (192x18x110u, grounded at Z=0)
        prop_lib.add_col_box(
            "wall",
            center=(0.0, -1.0, 55.0),
            size=(192.0, 18.0, 110.0),
            surface="wood",
        )


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # Build LOD0, render 2x2 verification sheet with preview textures, then export stripped GLB
    build_geometry(preview_manifest, lod1=False)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(PROP_DIR / "preview.png", panel_size=384, samples=16)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    # Build and export LOD1 (zero col_* nodes)
    build_geometry(preview_manifest, lod1=True)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
