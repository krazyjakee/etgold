#!/usr/bin/env python3
"""Blender Python build script for Iron Valley prop `road_signpost`.

Weathered WWII Central European wooden crossroads signpost (Millford town square):
- Target dimensions: ~48x16x128u (id Tech 3 Z-up, 32u = 1m, ground origin Z = 0, forward +X)
- Stout beveled square cut-stone base plinth on Z = 0
- Stop-chamfered square timber post (8x8u) with pyramidal cap
- Sleek wrought-iron collar band, mounting wrap brackets, clamp plates, and forged square bolts
- Two angled pointed wooden directional sign blades near the top (+X and -X/+Y)
  with dark timber perimeter trim frames and recessed horizontal plank boards
- Single convex `col_wood_post` collision box (12x12x128u) in LOD0; zero col_* in LOD1
- 100% VFS-referenced stock/HD materials (zero embedded images in exported GLBs)

Usage:
    blender --background --python maps/iron_valley/props/road_signpost/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/road_signpost/textures.json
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


def _add_chamfered_ring(
    bm: bmesh.BMesh,
    half_x: float,
    half_y: float,
    z: float,
    chamfer: float,
) -> list[bmesh.types.BMVert]:
    """Create an 8-vertex CCW chamfered rectangle ring at height z."""
    c = max(0.05, min(chamfer, min(half_x, half_y) * 0.48))
    pts = [
        (half_x - c, -half_y, z),
        (half_x, -half_y + c, z),
        (half_x, half_y - c, z),
        (half_x - c, half_y, z),
        (-half_x + c, half_y, z),
        (-half_x, half_y - c, z),
        (-half_x, -half_y + c, z),
        (-half_x + c, -half_y, z),
    ]
    return [bm.verts.new(p) for p in pts]


def _bridge_rings(
    bm: bmesh.BMesh,
    rings: list[list[bmesh.types.BMVert]],
    cap_bottom: bool = True,
    cap_top: bool = True,
) -> None:
    """Connect sequential vertex rings of equal length into a watertight lofted mesh."""
    n = len(rings[0])
    for r0, r1 in zip(rings, rings[1:]):
        for i in range(n):
            j = (i + 1) % n
            bm.faces.new((r0[i], r0[j], r1[j], r1[i]))
    if cap_bottom:
        bm.faces.new(list(reversed(rings[0])))
    if cap_top:
        bm.faces.new(list(rings[-1]))


def _append_box_to_bm(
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
    scale_mat = Matrix.Diagonal((size[0], size[1], size[2], 1.0))
    bmesh.ops.transform(tmp, matrix=scale_mat, verts=tmp.verts)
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
    new_faces: list[bmesh.types.BMFace] = []
    for f in tmp.faces:
        new_faces.append(bm.faces.new([vert_map[v.index] for v in f.verts]))
    tmp.free()
    return new_faces


def _append_forged_bolt(
    bm: bmesh.BMesh,
    center: Sequence[float],
    width: float,
    depth: float,
    *,
    normal_axis: Sequence[float],
    yaw_deg: float = 0.0,
) -> None:
    """Append a low-poly WWII forged tapered square iron bolt head (10 tris, crisp highlights)."""
    hw = width * 0.5
    tw = hw * 0.62
    hd = depth * 0.5
    # Build centered along local +Y protruding outward
    base = [
        Vector((-hw, -hd, -hw)),
        Vector((hw, -hd, -hw)),
        Vector((hw, -hd, hw)),
        Vector((-hw, -hd, hw)),
    ]
    top = [
        Vector((-tw, hd, -tw)),
        Vector((tw, hd, -tw)),
        Vector((tw, hd, tw)),
        Vector((-tw, hd, tw)),
    ]
    n = Vector(normal_axis).normalized()
    quat = Vector((0.0, 1.0, 0.0)).rotation_difference(n)
    xform = Matrix.Translation(Vector(center)) @ quat.to_matrix().to_4x4()
    if yaw_deg != 0.0:
        xform = xform @ Matrix.Rotation(math.radians(yaw_deg), 4, "Y")

    bv = [bm.verts.new(xform @ p) for p in base]
    tv = [bm.verts.new(xform @ p) for p in top]
    for i in range(4):
        j = (i + 1) % 4
        bm.faces.new((bv[i], bv[j], tv[j], tv[i]))
    bm.faces.new(tv)


def _apply_bm_box_uv(
    bm: bmesh.BMesh,
    faces: list[bmesh.types.BMFace] | None = None,
    *,
    units_u: float = 64.0,
    units_v: float = 64.0,
    uv_offset: tuple[float, float] = (0.0, 0.0),
) -> None:
    """Apply tri-planar world-space box UVs directly on a BMesh (supports non-square textures)."""
    uv_layer = bm.loops.layers.uv.verify()
    inv_u = 1.0 / max(1e-4, float(units_u))
    inv_v = 1.0 / max(1e-4, float(units_v))
    ou, ov = uv_offset
    target_faces = faces if faces is not None else list(bm.faces)
    bmesh.ops.recalc_face_normals(bm, faces=target_faces)
    for face in target_faces:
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


def _create_arrow_prism(
    bm: bmesh.BMesh,
    *,
    origin: Vector,
    yaw_deg: float,
    x_start: float,
    rect_len: float,
    tip_len: float,
    height: float,
    thickness: float,
    z_center: float,
) -> tuple[list[bmesh.types.BMFace], Matrix]:
    """Create a pointed pentagonal arrow prism in blade-local coords transformed into world space."""
    hh = height * 0.5
    ht = thickness * 0.5
    x0 = x_start
    x1 = x_start + rect_len
    x2 = x1 + tip_len

    profile = [
        (x0, -hh),
        (x1, -hh),
        (x2, 0.0),
        (x1, hh),
        (x0, hh),
    ]

    rot = Matrix.Rotation(math.radians(yaw_deg), 4, "Z")
    xform = Matrix.Translation(Vector((origin.x, origin.y, z_center))) @ rot

    front_verts = [bm.verts.new(xform @ Vector((px, -ht, pz))) for (px, pz) in profile]
    back_verts = [bm.verts.new(xform @ Vector((px, ht, pz))) for (px, pz) in profile]

    new_faces: list[bmesh.types.BMFace] = []
    new_faces.append(bm.faces.new(front_verts))
    new_faces.append(bm.faces.new(list(reversed(back_verts))))

    n = len(profile)
    for i in range(n):
        j = (i + 1) % n
        new_faces.append(bm.faces.new((front_verts[j], front_verts[i], back_verts[i], back_verts[j])))

    return new_faces, xform


def _create_arrow_trim_frame(
    bm: bmesh.BMesh,
    *,
    origin: Vector,
    yaw_deg: float,
    x_start: float,
    rect_len: float,
    tip_len: float,
    height: float,
    frame_width: float,
    frame_thickness: float,
    z_center: float,
) -> tuple[list[bmesh.types.BMFace], Matrix]:
    """Create a hollow mitered pentagonal perimeter trim frame around a sign blade."""
    hh = height * 0.5
    ht = frame_thickness * 0.5
    x0 = x_start
    x1 = x_start + rect_len
    x2 = x1 + tip_len

    outer = [
        (x0, -hh),
        (x1, -hh),
        (x2, 0.0),
        (x1, hh),
        (x0, hh),
    ]

    tip_edge_len = math.hypot(tip_len, hh)
    apex_inset = frame_width * tip_edge_len / max(1e-4, hh)
    inner_hh = hh - frame_width
    shoulder_x = (x2 - apex_inset) - inner_hh * (tip_len / max(1e-4, hh))

    inner = [
        (x0 + frame_width, -inner_hh),
        (shoulder_x, -inner_hh),
        (x2 - apex_inset, 0.0),
        (shoulder_x, inner_hh),
        (x0 + frame_width, inner_hh),
    ]

    rot = Matrix.Rotation(math.radians(yaw_deg), 4, "Z")
    xform = Matrix.Translation(Vector((origin.x, origin.y, z_center))) @ rot

    of_v = [bm.verts.new(xform @ Vector((px, -ht, pz))) for (px, pz) in outer]
    ob_v = [bm.verts.new(xform @ Vector((px, ht, pz))) for (px, pz) in outer]
    if_v = [bm.verts.new(xform @ Vector((px, -ht, pz))) for (px, pz) in inner]
    ib_v = [bm.verts.new(xform @ Vector((px, ht, pz))) for (px, pz) in inner]

    new_faces: list[bmesh.types.BMFace] = []
    n = 5
    for i in range(n):
        j = (i + 1) % n
        new_faces.append(bm.faces.new((of_v[i], of_v[j], if_v[j], if_v[i])))
        new_faces.append(bm.faces.new((ob_v[j], ob_v[i], ib_v[i], ib_v[j])))
        new_faces.append(bm.faces.new((of_v[j], of_v[i], ob_v[i], ob_v[j])))
        new_faces.append(bm.faces.new((if_v[i], if_v[j], ib_v[j], ib_v[i])))

    return new_faces, xform


def _apply_blade_panel_uv(
    bm: bmesh.BMesh,
    faces: list[bmesh.types.BMFace],
    xform: Matrix,
    *,
    u_min: float,
    u_max: float,
    x_start: float,
    total_len: float,
    height: float,
    v_offset: float = 0.0,
) -> None:
    """Map horizontal wood plank texture cleanly along a sign blade's local length & height.

    Avoids the vertical center seam at u=0.5 in textures/wood/wood_m06a by constraining
    u to [u_min, u_max] (e.g. [0.04, 0.44] or [0.56, 0.96]).
    """
    uv_layer = bm.loops.layers.uv.verify()
    inv_xform = xform.inverted()
    u_span = u_max - u_min
    for face in faces:
        for loop in face.loops:
            local = inv_xform @ loop.vert.co
            tx = (local.x - x_start) / max(1e-4, total_len)
            u = u_min + tx * u_span
            v = (local.z + height * 0.5) / 26.0 + v_offset
            loop[uv_layer].uv = (u, v)


def _apply_blade_trim_uv(
    bm: bmesh.BMesh,
    faces: list[bmesh.types.BMFace],
    xform: Matrix,
) -> None:
    """Map dark vertical-grain wood_c01 along blade trim frames cleanly."""
    uv_layer = bm.loops.layers.uv.verify()
    inv_xform = xform.inverted()
    for face in faces:
        for loop in face.loops:
            local = inv_xform @ loop.vert.co
            u = (local.z + local.y) / 36.0
            v = local.x / 54.0
            loop[uv_layer].uv = (u, v)


def _add_bracket_assembly(
    bm_iron: bmesh.BMesh,
    *,
    z_center: float,
    blade_height: float,
    yaw_deg: float,
    post_half: float,
    blade_thickness: float,
    lod1: bool,
) -> None:
    """Build slim wrought-iron post wrap strap, side clamping ears, and forged bolts for a sign blade."""
    # Snug post wrap band hugging the 8x8u post (clean, sleek silhouette matching reference.png)
    strap_h = blade_height + 0.4
    strap_size = post_half * 2.0 + 0.55
    _append_box_to_bm(
        bm_iron,
        center=(0.0, 0.0, z_center),
        size=(strap_size, strap_size, strap_h),
        bevel_width=0.0,
    )

    if lod1:
        # Simplified single clamp collar spanning both faces of the blade heel
        rot = Matrix.Rotation(math.radians(yaw_deg), 4, "Z")
        ear_len = 3.2
        ear_cx = post_half - 0.3 + ear_len * 0.5
        world_pos = Vector((0.0, 0.0, z_center)) + (rot @ Vector((ear_cx, 0.0, 0.0)))
        _append_box_to_bm(
            bm_iron,
            center=(world_pos.x, world_pos.y, world_pos.z),
            size=(ear_len, blade_thickness + 0.7, blade_height - 0.5),
            rotation_deg=(0.0, 0.0, yaw_deg),
        )
        return

    # Slim blade clamping ears extending 3.2u onto the blade heel (front and back faces)
    rot = Matrix.Rotation(math.radians(yaw_deg), 4, "Z")
    ear_len = 3.4
    ear_start_x = post_half - 0.3
    ear_cx = ear_start_x + ear_len * 0.5
    ear_thick = 0.45
    ear_y_off = blade_thickness * 0.5 + ear_thick * 0.45

    for side in (-1.0, 1.0):
        local_pos = Vector((ear_cx, side * ear_y_off, 0.0))
        world_pos = Vector((0.0, 0.0, z_center)) + (rot @ local_pos)
        _append_box_to_bm(
            bm_iron,
            center=(world_pos.x, world_pos.y, world_pos.z),
            size=(ear_len, ear_thick, blade_height - 0.6),
            rotation_deg=(0.0, 0.0, yaw_deg),
            bevel_width=0.0,
        )

        # Two forged square bolts clamping each blade ear
        ear_normal = rot @ Vector((0.0, side, 0.0))
        for bz in (-blade_height * 0.27, blade_height * 0.27):
            bolt_local = Vector((ear_start_x + ear_len * 0.56, side * (ear_y_off + ear_thick * 0.55), bz))
            bolt_world = Vector((0.0, 0.0, z_center)) + (rot @ bolt_local)
            _append_forged_bolt(
                bm_iron,
                center=(bolt_world.x, bolt_world.y, bolt_world.z),
                width=0.95,
                depth=0.45,
                normal_axis=ear_normal,
            )

        # Two forged square bolts on the post wrap face
        for bz in (-blade_height * 0.27, blade_height * 0.27):
            bolt_local = Vector((0.0, side * (strap_size * 0.5 + 0.18), bz))
            bolt_world = Vector((0.0, 0.0, z_center)) + (rot @ bolt_local)
            _append_forged_bolt(
                bm_iron,
                center=(bolt_world.x, bolt_world.y, bolt_world.z),
                width=1.05,
                depth=0.48,
                normal_axis=ear_normal,
            )


def build_geometry(preview_manifest: dict[str, dict], *, lod1: bool = False) -> None:
    prop_lib.reset_scene()

    # Verified stock/HD VFS-referenced materials (zero copyrighted pixels exported in .glb)
    m_timber = prop_lib.make_vfs_material(
        "textures/town_wood/wood_c01",
        fallback_srgb=(0.1924, 0.1764, 0.1767),
        roughness=0.88,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_boards = prop_lib.make_vfs_material(
        "textures/wood/wood_m06a",
        fallback_srgb=(0.1479, 0.101, 0.0719),
        roughness=0.84,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_stone = prop_lib.make_vfs_material(
        "textures/castle_wall/castle_c17",
        fallback_srgb=(0.3113, 0.3117, 0.2991),
        roughness=0.92,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_iron = prop_lib.make_vfs_material(
        "textures/metals_sd/detail_b",
        fallback_srgb=(0.1316, 0.1345, 0.1054),
        roughness=0.52,
        metallic=0.82,
        preview_manifest=preview_manifest,
    )

    # Accumulate one BMesh per material so render_primitives stays at 4 (far below 256 cap)
    bm_stone = bmesh.new()
    bm_timber = bmesh.new()
    bm_boards = bmesh.new()
    bm_iron = bmesh.new()

    # =========================================================================
    # 1. STOUT BEVELED CUT-STONE BASE PLINTH (Z = 0.0 .. 22.8u, footprint 16x16u)
    # =========================================================================
    if not lod1:
        # Multi-tiered chamfered stone pedestal matching reference.png:
        # Wide footing pad (16x16u) -> stout pedestal (14.6x14.6u) -> beveled coping -> collar neck (10.2x10.2u)
        stone_profile = [
            (8.0, 8.0, 0.0, 0.55),
            (8.0, 8.0, 2.2, 0.55),
            (7.3, 7.3, 3.0, 0.78),
            (7.3, 7.3, 17.0, 0.78),
            (5.4, 5.4, 20.2, 0.65),
            (5.1, 5.1, 20.6, 0.55),
            (5.1, 5.1, 22.3, 0.55),
            (4.5, 4.5, 22.8, 0.45),
        ]
        rings = [_add_chamfered_ring(bm_stone, hx, hy, z, ch) for (hx, hy, z, ch) in stone_profile]
        _bridge_rings(bm_stone, rings, cap_bottom=True, cap_top=True)
        _apply_bm_box_uv(bm_stone, units_u=64.0, units_v=64.0, uv_offset=(0.15, 0.12))
    else:
        # Simplified LOD1 stepped stone plinth (4 rings = 4-sided profile matching silhouette)
        s_pts = [
            (8.0, 0.0),
            (7.4, 17.2),
            (5.2, 20.5),
            (5.0, 22.8),
        ]
        s_rings = []
        for hs, z in s_pts:
            s_rings.append(
                [
                    bm_stone.verts.new((hs, -hs, z)),
                    bm_stone.verts.new((hs, hs, z)),
                    bm_stone.verts.new((-hs, hs, z)),
                    bm_stone.verts.new((-hs, -hs, z)),
                ]
            )
        _bridge_rings(bm_stone, s_rings, cap_bottom=True, cap_top=True)
        _apply_bm_box_uv(bm_stone, units_u=64.0, units_v=64.0, uv_offset=(0.15, 0.12))

    # =========================================================================
    # 2. TALL STOP-CHAMFERED SQUARE TIMBER POST & PYRAMIDAL CAP (Z = 22.3 .. 128.0u)
    # =========================================================================
    post_half = 4.0  # 8x8u post
    if not lod1:
        # Stop-chamfered European timber post matching reference.png
        post_profile = [
            (post_half, post_half, 22.3, 0.25),   # Seated cleanly into stone collar neck
            (post_half, post_half, 32.5, 0.25),   # Square lower foot
            (post_half, post_half, 35.0, 1.05),   # Crisp stop-chamfer transition
            (post_half, post_half, 111.0, 1.05),  # Long chamfered timber shaft
            (post_half, post_half, 113.5, 0.25),  # Stop-chamfer back to square head
            (post_half, post_half, 121.8, 0.25),  # Full square upper head
            (4.2, 4.2, 122.4, 0.32),              # Crisp cap eaves overhang
            (0.65, 0.65, 128.0, 0.15),            # Pyramidal wooden cap apex at Z = 128.0u
        ]
        p_rings = [_add_chamfered_ring(bm_timber, hx, hy, z, ch) for (hx, hy, z, ch) in post_profile]
        _bridge_rings(bm_timber, p_rings, cap_bottom=True, cap_top=True)
        _apply_bm_box_uv(bm_timber, units_u=48.0, units_v=96.0)
    else:
        # Simple square post + pyramidal cap for LOD1
        p_pts = [
            (post_half, 22.3),
            (post_half, 122.0),
            (0.6, 128.0),
        ]
        p_rings = []
        for hs, z in p_pts:
            p_rings.append(
                [
                    bm_timber.verts.new((hs, -hs, z)),
                    bm_timber.verts.new((hs, hs, z)),
                    bm_timber.verts.new((-hs, hs, z)),
                    bm_timber.verts.new((-hs, -hs, z)),
                ]
            )
        _bridge_rings(bm_timber, p_rings, cap_bottom=True, cap_top=True)
        _apply_bm_box_uv(bm_timber, units_u=48.0, units_v=96.0)

    # =========================================================================
    # 3. TWO ANGLED POINTED DIRECTIONAL SIGN BLADES (+X and -X/+Y)
    # =========================================================================
    # Upper blade: pointing +X (yaw = 0 deg), Z = 105.0u, tip reaches X = +27.5u
    # Lower blade: pointing -X/+Y (yaw = 162 deg, 18 deg toward +Y from -X),
    #              Z = 91.5u, tip reaches X = -20.6u, Y = +6.7u -> bounds ~48.1x16.0x128.0u!
    blade_specs = [
        {
            "yaw_deg": 0.0,
            "z_center": 105.0,
            "x_start": 3.8,
            "rect_len": 18.0,
            "tip_len": 5.7,
            "height": 9.8,
            "frame_w": 1.05,
            "frame_t": 2.3,
            "panel_t": 1.4,
            "u_range": (0.04, 0.44),
            "v_offset": 0.08,
        },
        {
            "yaw_deg": 162.0,
            "z_center": 91.5,
            "x_start": 3.8,
            "rect_len": 12.6,
            "tip_len": 5.2,
            "height": 9.0,
            "frame_w": 1.0,
            "frame_t": 2.2,
            "panel_t": 1.35,
            "u_range": (0.56, 0.96),
            "v_offset": 0.42,
        },
    ]

    for spec in blade_specs:
        total_len = spec["rect_len"] + spec["tip_len"]
        if not lod1:
            # Recessed inner plank board panel (textures/wood/wood_m06a)
            panel_faces, panel_xf = _create_arrow_prism(
                bm_boards,
                origin=Vector((0.0, 0.0, 0.0)),
                yaw_deg=spec["yaw_deg"],
                x_start=spec["x_start"] + 0.5,
                rect_len=spec["rect_len"] - 0.35,
                tip_len=spec["tip_len"] - 0.75,
                height=spec["height"] - spec["frame_w"] * 1.4,
                thickness=spec["panel_t"],
                z_center=spec["z_center"],
            )
            _apply_blade_panel_uv(
                bm_boards,
                panel_faces,
                panel_xf,
                u_min=spec["u_range"][0],
                u_max=spec["u_range"][1],
                x_start=spec["x_start"],
                total_len=total_len,
                height=spec["height"],
                v_offset=spec["v_offset"],
            )

            # Raised dark timber perimeter trim frame (textures/town_wood/wood_c01)
            trim_faces, trim_xf = _create_arrow_trim_frame(
                bm_timber,
                origin=Vector((0.0, 0.0, 0.0)),
                yaw_deg=spec["yaw_deg"],
                x_start=spec["x_start"],
                rect_len=spec["rect_len"],
                tip_len=spec["tip_len"],
                height=spec["height"],
                frame_width=spec["frame_w"],
                frame_thickness=spec["frame_t"],
                z_center=spec["z_center"],
            )
            _apply_blade_trim_uv(bm_timber, trim_faces, trim_xf)
        else:
            # LOD1: single clean pointed arrow prism per blade
            panel_faces, panel_xf = _create_arrow_prism(
                bm_boards,
                origin=Vector((0.0, 0.0, 0.0)),
                yaw_deg=spec["yaw_deg"],
                x_start=spec["x_start"],
                rect_len=spec["rect_len"],
                tip_len=spec["tip_len"],
                height=spec["height"],
                thickness=spec["frame_t"],
                z_center=spec["z_center"],
            )
            _apply_blade_panel_uv(
                bm_boards,
                panel_faces,
                panel_xf,
                u_min=spec["u_range"][0],
                u_max=spec["u_range"][1],
                x_start=spec["x_start"],
                total_len=total_len,
                height=spec["height"],
                v_offset=spec["v_offset"],
            )

    # =========================================================================
    # 4. WROUGHT-IRON COLLAR & MOUNTING BRACKETS (textures/metals_sd/detail_b)
    # =========================================================================
    if not lod1:
        # Sleek upper iron strap collar below pyramidal cap (matches reference.png)
        _append_box_to_bm(
            bm_iron,
            center=(0.0, 0.0, 118.4),
            size=(8.55, 8.55, 2.6),
            bevel_width=0.0,
        )
        # 4 forged square rivet heads centered on each face of the top collar
        for rot_z in (0.0, 90.0, 180.0, 270.0):
            r = Matrix.Rotation(math.radians(rot_z), 4, "Z")
            pos = r @ Vector((4.42, 0.0, 118.4))
            normal = r @ Vector((1.0, 0.0, 0.0))
            _append_forged_bolt(
                bm_iron,
                center=(pos.x, pos.y, pos.z),
                width=0.9,
                depth=0.4,
                normal_axis=normal,
            )

        # Wrought-iron wrap brackets + blade clamp ears for both blades
        for spec in blade_specs:
            _add_bracket_assembly(
                bm_iron,
                z_center=spec["z_center"],
                blade_height=spec["height"],
                yaw_deg=spec["yaw_deg"],
                post_half=post_half,
                blade_thickness=spec["frame_t"],
                lod1=False,
            )

        _apply_bm_box_uv(bm_iron, units_u=24.0, units_v=48.0)
    else:
        # Simple iron collar bands in LOD1 (keeps crisp dark horizontal bands at distance)
        _append_box_to_bm(bm_iron, center=(0.0, 0.0, 118.4), size=(8.55, 8.55, 2.6))
        for spec in blade_specs:
            _add_bracket_assembly(
                bm_iron,
                z_center=spec["z_center"],
                blade_height=spec["height"],
                yaw_deg=spec["yaw_deg"],
                post_half=post_half,
                blade_thickness=spec["frame_t"],
                lod1=True,
            )
        _apply_bm_box_uv(bm_iron, units_u=24.0, units_v=48.0)

    # =========================================================================
    # 5. LINK MERGED PER-MATERIAL MESH OBJECTS (4 render primitives total)
    # =========================================================================
    prop_lib._link_mesh_object("signpost_stone", bm_stone, m_stone)
    prop_lib._link_mesh_object("signpost_timber", bm_timber, m_timber)
    prop_lib._link_mesh_object("signpost_boards", bm_boards, m_boards)
    prop_lib._link_mesh_object("signpost_iron", bm_iron, m_iron)

    # =========================================================================
    # 6. CONVEX COLLISION HULL (LOD0 ONLY)
    # =========================================================================
    if not lod1:
        # Single convex collision box around the main post & base (12x12x128u)
        prop_lib.add_col_box(
            "post",
            center=(0.0, 0.0, 64.0),
            size=(12.0, 12.0, 128.0),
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

    # Build and export LOD1 (zero collision nodes)
    build_geometry(preview_manifest, lod1=True)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
