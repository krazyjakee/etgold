#!/usr/bin/env python3
"""Blender Python build script for Iron Valley prop `rail_buffer_stop`.

Heavy WWII European steel-and-timber end-of-line railway buffer stop / track bumper:
- Target dimensions: ~96x96x52u (id Tech 3 Z-up, 32u = 1m, ground origin Z = 0, forward +X)
- Aligned with standard 48u rail gauge along X (rail centerlines at Y = +/-24u)
- Five weathered creosote timber sleepers on Z = 0 (extra-heavy rear anchor end sleeper)
- Profiled Vignoles steel rail clamp runners spanning X = -48..+48u with bolted tie-plates
- Heavy riveted olive-gunmetal steel I-beam A-frame front struts and diagonal rear anchor
  braces with trapezoidal cheek gusset plates, rail clamp shoes, X-bracing, and forged bolts
- Thick two-course beveled horizontal timber buffer beam (Z = 34.0..48.5u) with iron
  top/bottom clamping saddle straps and end reinforcing bands reaching Z = 52.0u
- Paired circular bolted steel buffer discs and stout cast plunger housings facing -X
- LOD0 collision: movement-only `col_clip_metal_bumper` wedge hull plus solid boxes/hulls on the
  sleepers, timber beam, struts, braces and buffers; zero col_* in LOD1
- 100% VFS-referenced stock/HD materials (zero embedded images in exported GLBs)

Usage:
    blender --background --python maps/iron_valley/props/rail_buffer_stop/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/rail_buffer_stop/textures.json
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
    new_faces: list[bmesh.types.BMFace] = []
    for f in tmp.faces:
        new_faces.append(bm.faces.new([vert_map[v.index] for v in f.verts]))
    tmp.free()
    return new_faces


def _append_extruded_polygon_y(
    bm: bmesh.BMesh,
    profile_xz: Sequence[tuple[float, float]],
    y_center: float,
    thickness_y: float,
) -> list[bmesh.types.BMFace]:
    """Extrude a 2D CCW polygon in the XZ plane along Y centered at y_center."""
    hy = thickness_y * 0.5
    v_neg = [bm.verts.new((px, y_center - hy, pz)) for (px, pz) in profile_xz]
    v_pos = [bm.verts.new((px, y_center + hy, pz)) for (px, pz) in profile_xz]

    faces: list[bmesh.types.BMFace] = []
    faces.append(bm.faces.new(v_neg))
    faces.append(bm.faces.new(list(reversed(v_pos))))
    n = len(profile_xz)
    for i in range(n):
        j = (i + 1) % n
        faces.append(bm.faces.new((v_neg[j], v_neg[i], v_pos[i], v_pos[j])))
    return faces


def _append_extruded_profile_along_segment(
    bm: bmesh.BMesh,
    p0: Vector,
    p1: Vector,
    profile_uv: Sequence[tuple[float, float]],
    *,
    u_axis: Vector,
) -> tuple[list[bmesh.types.BMFace], Matrix]:
    """Extrude a 2D cross-section (u, v) cleanly from p0 to p1 in 3D space.

    Returns (new_faces, local_to_world_matrix) where local +X is along the segment
    (length L), local +Y is u_axis, and local +Z is v_axis.
    """
    seg = p1 - p0
    length = seg.length
    t_axis = seg.normalized()
    u_vec = u_axis.normalized()
    v_vec = t_axis.cross(u_vec).normalized()
    u_vec = v_vec.cross(t_axis).normalized()

    xform = Matrix(
        (
            (t_axis.x, u_vec.x, v_vec.x, p0.x),
            (t_axis.y, u_vec.y, v_vec.y, p0.y),
            (t_axis.z, u_vec.z, v_vec.z, p0.z),
            (0.0, 0.0, 0.0, 1.0),
        )
    )

    ring0 = [bm.verts.new(xform @ Vector((0.0, pu, pv))) for (pu, pv) in profile_uv]
    ring1 = [bm.verts.new(xform @ Vector((length, pu, pv))) for (pu, pv) in profile_uv]

    faces: list[bmesh.types.BMFace] = []
    n = len(profile_uv)
    for i in range(n):
        j = (i + 1) % n
        faces.append(bm.faces.new((ring0[i], ring0[j], ring1[j], ring1[i])))
    faces.append(bm.faces.new(list(reversed(ring0))))
    faces.append(bm.faces.new(ring1))
    return faces, xform


def _i_beam_profile(width_y: float, depth_z: float, flange_t: float, web_t: float) -> list[tuple[float, float]]:
    """Return a 12-vertex CCW I-beam cross-section centered at (0, 0) in (u=Y, v=depth)."""
    hw = width_y * 0.5
    hd = depth_z * 0.5
    hwt = web_t * 0.5
    id_ = hd - flange_t
    return [
        (-hw, -hd),
        (hw, -hd),
        (hw, -id_),
        (hwt, -id_),
        (hwt, id_),
        (hw, id_),
        (hw, hd),
        (-hw, hd),
        (-hw, id_),
        (-hwt, id_),
        (-hwt, -id_),
        (-hw, -id_),
    ]


def _rail_profile() -> list[tuple[float, float]]:
    """Return a 12-vertex CCW Vignoles railway rail cross-section in (u=Y, v=Z relative to foot=0)."""
    return [
        (-2.8, 0.0),   # bottom left foot
        (2.8, 0.0),    # bottom right foot
        (2.8, 0.9),    # right foot edge
        (0.9, 1.3),    # right web bottom
        (0.9, 3.3),    # right web top
        (1.7, 3.7),    # right head underside
        (1.7, 4.9),    # right head shoulder
        (1.15, 5.3),   # right crown chamfer
        (-1.15, 5.3),  # left crown chamfer
        (-1.7, 4.9),   # left head shoulder
        (-1.7, 3.7),   # left head underside
        (-0.9, 3.3),   # left web top
        (-0.9, 1.3),   # left web bottom
        (-2.8, 0.9),   # left foot edge
    ]


def _append_bolt_head(
    bm: bmesh.BMesh,
    center: Sequence[float],
    width: float,
    height: float,
    *,
    normal_axis: Sequence[float],
) -> list[bmesh.types.BMFace]:
    """Append a low-poly WWII forged tapered square bolt head / rivet protruding along normal_axis."""
    hw = width * 0.5
    tw = hw * 0.68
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


def _append_lathe_x(
    bm: bmesh.BMesh,
    center_yz: tuple[float, float],
    rings_xr: Sequence[tuple[float, float]],
    *,
    segments: int = 14,
) -> list[bmesh.types.BMFace]:
    """Create a watertight rotational solid around an X-parallel axis at (y, z)."""
    cy, cz = center_yz
    vert_rings: list[list[bmesh.types.BMVert]] = []
    for x, r in rings_xr:
        ring = []
        for s in range(segments):
            ang = 2.0 * math.pi * s / segments
            ring.append(bm.verts.new((x, cy + r * math.cos(ang), cz + r * math.sin(ang))))
        vert_rings.append(ring)

    faces: list[bmesh.types.BMFace] = []
    for r0, r1 in zip(vert_rings, vert_rings[1:]):
        for i in range(segments):
            j = (i + 1) % segments
            faces.append(bm.faces.new((r0[i], r0[j], r1[j], r1[i])))
    faces.append(bm.faces.new(list(reversed(vert_rings[0]))))
    faces.append(bm.faces.new(vert_rings[-1]))
    return faces


def _apply_rail_strip_uv(
    bm: bmesh.BMesh,
    faces: list[bmesh.types.BMFace],
    xform: Matrix,
    *,
    u_tile_len: float = 96.0,
    v_scale: float = 8.0,
    u_offset: float = 0.0,
) -> None:
    """Map 16:1 horizontal rail strip (`textures/props/rail_side_wils`) cleanly along beam length."""
    uv_layer = bm.loops.layers.uv.verify()
    inv_xf = xform.inverted()
    bmesh.ops.recalc_face_normals(bm, faces=faces)
    for face in faces:
        n_local = (inv_xf.to_3x3() @ face.normal).normalized()
        for loop in face.loops:
            local = inv_xf @ loop.vert.co
            u = local.x / max(1e-4, u_tile_len) + u_offset
            if abs(n_local.z) > abs(n_local.y):
                v = 0.5 + (local.y / max(1e-4, v_scale))
            else:
                v = 0.5 + (local.z / max(1e-4, v_scale))
            v = max(0.06, min(0.94, v))
            loop[uv_layer].uv = (u, v)


def _apply_metal_beam_uv(
    bm: bmesh.BMesh,
    faces: list[bmesh.types.BMFace],
    xform: Matrix,
    *,
    u_scale: float = 22.0,
    v_scale: float = 52.0,
    u_offset: float = 0.16,
    v_offset: float = 0.08,
) -> None:
    """Map weathered olive-gunmetal `textures/metals_sd/detail_b` cleanly along I-beam struts."""
    uv_layer = bm.loops.layers.uv.verify()
    inv_xf = xform.inverted()
    bmesh.ops.recalc_face_normals(bm, faces=faces)
    for face in faces:
        n_local = (inv_xf.to_3x3() @ face.normal).normalized()
        for loop in face.loops:
            local = inv_xf @ loop.vert.co
            v = local.x / max(1e-4, v_scale) + v_offset
            if abs(n_local.z) > abs(n_local.y):
                u = (local.y / max(1e-4, u_scale)) + u_offset
            else:
                u = (local.z / max(1e-4, u_scale)) + u_offset
            loop[uv_layer].uv = (u, v)


def _apply_timber_y_uv(
    bm: bmesh.BMesh,
    faces: list[bmesh.types.BMFace],
    *,
    y_min: float,
    y_max: float,
    u_range: tuple[float, float] = (0.04, 0.43),
    v_scale: float = 34.0,
    v_offset: float = 0.0,
) -> None:
    """Map horizontal creosote wood grain (`textures/wood/wood_m06a`) lengthwise along Y.

    Constrains U strictly within one plank half ([0.04, 0.43] or [0.57, 0.96]) so the
    texture's vertical center divider at u=0.5 never cuts awkwardly across a timber beam.
    """
    uv_layer = bm.loops.layers.uv.verify()
    bmesh.ops.recalc_face_normals(bm, faces=faces)
    span_y = max(1e-4, y_max - y_min)
    u0, u1 = u_range
    u_span = u1 - u0
    for face in faces:
        n = face.normal
        ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
        for loop in face.loops:
            co = loop.vert.co
            if ay >= ax and ay >= az:
                u = u0 + ((co.x * 0.015) % 1.0) * u_span * 0.45
                v = co.z / v_scale + v_offset
            elif az >= ax:
                t = max(0.0, min(1.0, (co.y - y_min) / span_y))
                u = u0 + t * u_span
                v = co.x / v_scale + v_offset
            else:
                t = max(0.0, min(1.0, (co.y - y_min) / span_y))
                u = u0 + t * u_span
                v = co.z / v_scale + v_offset
            loop[uv_layer].uv = (u, v)


def _apply_metal_box_uv(
    bm: bmesh.BMesh,
    faces: list[bmesh.types.BMFace],
    *,
    units_u: float = 32.0,
    units_v: float = 64.0,
    uv_offset: tuple[float, float] = (0.14, 0.16),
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
    # Moderated metallic (0.52-0.55) keeps weathered wartime painted/rusted steel readable
    # under both Blender Cycles and ETGold Bevy lighting while preserving metallic highlights.
    m_rail = prop_lib.make_vfs_material(
        "textures/props/rail_side_wils",
        fallback_srgb=(0.092, 0.0659, 0.0592),
        roughness=0.60,
        metallic=0.55,
        preview_manifest=preview_manifest,
    )
    m_metal = prop_lib.make_vfs_material(
        "textures/metals_sd/detail_b",
        fallback_srgb=(0.1316, 0.1345, 0.1054),
        roughness=0.54,
        metallic=0.52,
        preview_manifest=preview_manifest,
    )
    m_wood = prop_lib.make_vfs_material(
        "textures/wood/wood_m06a",
        fallback_srgb=(0.1479, 0.101, 0.0719),
        roughness=0.86,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )

    # Accumulate one BMesh per material -> only 3 render primitives total!
    bm_rail = bmesh.new()
    bm_metal = bmesh.new()
    bm_wood = bmesh.new()
    metal_box_uv_faces: list[bmesh.types.BMFace] = []

    rail_y_positions = (-24.0, 24.0)  # Exact 48u rail gauge center-to-center
    sleeper_z_top = 4.5
    rail_len_half = 48.0  # X = -48 .. +48 (96.0u)
    sleeper_half_y = 48.0  # Y = -48 .. +48 (96.0u)

    # =========================================================================
    # 1. TIMBER END SLEEPERS ON Z = 0 (textures/wood/wood_m06a)
    # =========================================================================
    # 4 standard sleepers + 1 extra-wide heavy rear anchor timber end sleeper
    sleepers = [
        (-40.5, 8.0, 4.5, (0.04, 0.43), 0.05),
        (-21.0, 8.8, 4.5, (0.57, 0.96), 0.24),
        (-1.5, 8.0, 4.5, (0.04, 0.43), 0.48),
        (17.5, 8.0, 4.5, (0.57, 0.96), 0.67),
        (38.5, 14.2, 4.5, (0.04, 0.43), 0.82),  # Heavy rear anchor end sleeper
    ]
    for sx, wx, hz, u_rng, v_off in sleepers:
        faces = _append_box(
            bm_wood,
            center=(sx, 0.0, hz * 0.5),
            size=(wx, sleeper_half_y * 2.0, hz),
            bevel_width=0.0 if lod1 else 0.42,
            bevel_segments=1,
        )
        _apply_timber_y_uv(
            bm_wood,
            faces,
            y_min=-sleeper_half_y,
            y_max=sleeper_half_y,
            u_range=u_rng,
            v_scale=32.0,
            v_offset=v_off,
        )

    # =========================================================================
    # 2. THICK HORIZONTAL TIMBER BUFFER BEAM (Z = 34.0 .. 48.5u)
    # =========================================================================
    # Two bolted heavy oak baulks (center Z = 41.25u, matching railcar buffer height)
    beam_cx = -14.0
    beam_depth_x = 11.2  # X = -19.6 .. -8.4u
    beam_half_y = 42.0   # Y = -42.0 .. +42.0u (84.0u wide)
    buf_z = 41.25
    if not lod1:
        beam_courses = [
            (37.55, 7.1, (0.03, 0.44), 0.14),  # Lower timber baulk: Z = 34.0 .. 41.1u
            (44.95, 7.1, (0.56, 0.97), 0.56),  # Upper timber baulk: Z = 41.4 .. 48.5u
        ]
        for bz, bh, u_rng, v_off in beam_courses:
            faces = _append_box(
                bm_wood,
                center=(beam_cx, 0.0, bz),
                size=(beam_depth_x, beam_half_y * 2.0, bh),
                bevel_width=0.5,
                bevel_segments=1,
            )
            _apply_timber_y_uv(
                bm_wood,
                faces,
                y_min=-beam_half_y,
                y_max=beam_half_y,
                u_range=u_rng,
                v_scale=34.0,
                v_offset=v_off,
            )
    else:
        faces = _append_box(
            bm_wood,
            center=(beam_cx, 0.0, buf_z),
            size=(beam_depth_x, beam_half_y * 2.0, 14.5),
            bevel_width=0.0,
        )
        _apply_timber_y_uv(
            bm_wood,
            faces,
            y_min=-beam_half_y,
            y_max=beam_half_y,
            u_range=(0.03, 0.44),
            v_scale=34.0,
            v_offset=0.14,
        )

    # =========================================================================
    # 3. LOWER STEEL RAIL CLAMP RUNNERS & CROSS-BRACING (rail_side_wils)
    # =========================================================================
    rail_prof = _rail_profile()
    for r_idx, ry in enumerate(rail_y_positions):
        if not lod1:
            r_faces, r_xf = _append_extruded_profile_along_segment(
                bm_rail,
                Vector((-rail_len_half, ry, sleeper_z_top)),
                Vector((rail_len_half, ry, sleeper_z_top)),
                rail_prof,
                u_axis=Vector((0.0, 1.0, 0.0)),
            )
            _apply_rail_strip_uv(bm_rail, r_faces, r_xf, u_tile_len=96.0, v_scale=6.0, u_offset=0.1 * r_idx)
        else:
            r_faces, r_xf = _append_extruded_profile_along_segment(
                bm_rail,
                Vector((-rail_len_half, ry, sleeper_z_top + 2.6)),
                Vector((rail_len_half, ry, sleeper_z_top + 2.6)),
                [(-2.3, -2.6), (2.3, -2.6), (2.3, 2.6), (-2.3, 2.6)],
                u_axis=Vector((0.0, 1.0, 0.0)),
            )
            _apply_rail_strip_uv(bm_rail, r_faces, r_xf, u_tile_len=96.0, v_scale=6.0)

    # Upper structural steel cross-beam directly behind the timber buffer beam
    cross_prof = _i_beam_profile(width_y=3.4, depth_z=4.2, flange_t=0.85, web_t=1.1)
    c1_faces, c1_xf = _append_extruded_profile_along_segment(
        bm_rail,
        Vector((-6.6, -24.0, 41.0)),
        Vector((-6.6, 24.0, 41.0)),
        cross_prof if not lod1 else [(-1.7, -2.1), (1.7, -2.1), (1.7, 2.1), (-1.7, 2.1)],
        u_axis=Vector((0.0, 0.0, 1.0)),
    )
    _apply_rail_strip_uv(bm_rail, c1_faces, c1_xf, u_tile_len=64.0, v_scale=5.0)

    # Sturdy diagonal X-bracing bars between the two rear diagonal thrust struts
    diag_prof = [(-1.5, -0.65), (1.5, -0.65), (1.5, 0.65), (-1.5, 0.65)]
    for sy in (-1.0, 1.0):
        d_faces, d_xf = _append_extruded_profile_along_segment(
            bm_rail,
            Vector((-2.5, -sy * 23.0, 41.0)),
            Vector((27.5, sy * 23.0, 14.0)),
            diag_prof,
            u_axis=Vector((0.0, 0.0, 1.0)),
        )
        _apply_rail_strip_uv(bm_rail, d_faces, d_xf, u_tile_len=72.0, v_scale=3.8)

    if not lod1:
        # Bolted center steel junction plate where the rear X-brace bars cross
        j_faces = _append_box(
            bm_metal,
            center=(12.5, 0.0, 27.5),
            size=(4.6, 5.2, 4.6),
            rotation_deg=(0.0, 42.0, 0.0),
        )
        metal_box_uv_faces.extend(j_faces)

    # =========================================================================
    # 4. OLIVE-GUNMETAL STEEL I-BEAM A-FRAMES, GUSSETS, CLAMP SHOES & BUFFERS (detail_b)
    # =========================================================================
    # Using `textures/metals_sd/detail_b` on the A-frame I-beams & gussets gives crisp visual
    # separation against the darker rusty `rail_side_wils` track rails (matching reference.png!).
    front_strut_prof = _i_beam_profile(width_y=5.6, depth_z=6.6, flange_t=1.25, web_t=1.55)
    rear_brace_prof = _i_beam_profile(width_y=5.2, depth_z=6.0, flange_t=1.15, web_t=1.45)

    for r_idx, ry in enumerate(rail_y_positions):
        # 4a. Front steeply-angled I-beam A-frame strut
        p_front_bot = Vector((-24.5, ry, 7.8))
        p_front_top = Vector((-10.8, ry, 48.0))
        f_faces, f_xf = _append_extruded_profile_along_segment(
            bm_metal,
            p_front_bot,
            p_front_top,
            front_strut_prof if not lod1 else [(-2.8, -3.3), (2.8, -3.3), (2.8, 3.3), (-2.8, 3.3)],
            u_axis=Vector((0.0, 1.0, 0.0)),
        )
        _apply_metal_beam_uv(bm_metal, f_faces, f_xf, u_scale=18.0, v_scale=46.0, u_offset=0.22 + 0.08 * r_idx)

        # 4b. Diagonal rear steel anchor brace (43-deg thrust strut from beam top corner to rear end sleeper)
        p_rear_top = Vector((-6.2, ry, 47.4))
        p_rear_bot = Vector((35.0, ry, 8.2))
        b_faces, b_xf = _append_extruded_profile_along_segment(
            bm_metal,
            p_rear_top,
            p_rear_bot,
            rear_brace_prof if not lod1 else [(-2.6, -3.0), (2.6, -3.0), (2.6, 3.0), (-2.6, 3.0)],
            u_axis=Vector((0.0, 1.0, 0.0)),
        )
        _apply_metal_beam_uv(bm_metal, b_faces, b_xf, u_scale=18.0, v_scale=52.0, u_offset=0.35 + 0.08 * r_idx)

        # 4c. Paired round steel buffer discs & stout cast plunger housings facing -X
        if not lod1:
            # Square bolted steel backing plate on the -X face of the timber buffer beam
            metal_box_uv_faces.extend(
                _append_box(
                    bm_metal,
                    center=(-20.2, ry, buf_z),
                    size=(1.4, 15.6, 14.0),
                    bevel_width=0.2,
                )
            )
            # 4 forged mounting bolts on the square buffer backing plate
            for by in (-5.7, 5.7):
                for bz in (-4.9, 4.9):
                    metal_box_uv_faces.extend(
                        _append_bolt_head(
                            bm_metal,
                            center=(-21.15, ry + by, buf_z + bz),
                            width=1.65,
                            height=0.9,
                            normal_axis=(-1.0, 0.0, 0.0),
                        )
                    )
            # Stout European railway buffer housing + convex chamfered circular disc facing -X
            # Disc front reaches X = -33.0u, radius = 8.4u (16.8u diameter, Z = 32.85..49.65u)
            buffer_rings = [
                (-33.0, 5.4),  # Slight convex crown center face
                (-32.2, 8.4),  # Outer disc rim front
                (-30.0, 8.4),  # Outer disc rim back
                (-29.3, 4.5),  # Step down to plunger shaft
                (-26.3, 4.5),  # Inner plunger shaft
                (-26.1, 5.3),  # Cast housing collar lip
                (-24.7, 5.1),  # Tapered cast-iron housing sleeve
                (-20.4, 5.9),  # Flared base flange seated into mounting plate
            ]
            metal_box_uv_faces.extend(_append_lathe_x(bm_metal, (ry, buf_z), buffer_rings, segments=12))
        else:
            # LOD1: 10-sided buffer disc + stepped housing + backing plate (crisp silhouette at distance)
            metal_box_uv_faces.extend(
                _append_box(
                    bm_metal,
                    center=(-20.2, ry, buf_z),
                    size=(1.4, 15.6, 14.0),
                )
            )
            buffer_rings_lod1 = [
                (-32.8, 8.4),
                (-30.0, 8.4),
                (-30.0, 4.6),
                (-25.4, 5.2),
                (-20.0, 5.8),
            ]
            metal_box_uv_faces.extend(_append_lathe_x(bm_metal, (ry, buf_z), buffer_rings_lod1, segments=10))

        # 4d. Front rail clamp shoe gussets (present in LOD0 as twin plates + bolts; single solid block in LOD1)
        front_shoe_xz = [
            (-32.0, 5.0),
            (-16.0, 5.0),
            (-16.0, 12.0),
            (-19.5, 19.2),
            (-26.8, 19.2),
            (-32.0, 11.2),
        ]
        if not lod1:
            for side in (-1.0, 1.0):
                gy = ry + side * 3.25
                metal_box_uv_faces.extend(
                    _append_extruded_polygon_y(bm_metal, front_shoe_xz, y_center=gy, thickness_y=1.15)
                )
                # Visible forged bolt rows on the outer cheek face (plus key clamp bolts inside)
                outer_face = (side * ry) > 0
                bolt_pts = (
                    [(-29.2, 9.2), (-24.0, 9.2), (-18.8, 9.2), (-25.0, 15.8), (-21.0, 15.8)]
                    if outer_face
                    else [(-27.5, 9.5), (-20.5, 9.5)]
                )
                for bx, bz in bolt_pts:
                    metal_box_uv_faces.extend(
                        _append_bolt_head(
                            bm_metal,
                            center=(bx, gy + side * 0.78, bz),
                            width=1.5,
                            height=0.68,
                            normal_axis=(0.0, side, 0.0),
                        )
                    )
                # Horizontal rail-clamp flange bolted into sleeper
                metal_box_uv_faces.extend(
                    _append_box(
                        bm_metal,
                        center=(-24.0, ry + side * 4.6, 5.15),
                        size=(16.5, 2.7, 1.3),
                    )
                )
                for bx in (-29.0, -19.0):
                    metal_box_uv_faces.extend(
                        _append_bolt_head(
                            bm_metal,
                            center=(bx, ry + side * 4.9, 6.15),
                            width=1.4,
                            height=0.75,
                            normal_axis=(0.0, 0.0, 1.0),
                        )
                    )
        else:
            metal_box_uv_faces.extend(
                _append_extruded_polygon_y(bm_metal, front_shoe_xz, y_center=ry, thickness_y=7.2)
            )

        # 4e. Rear anchor shoe gussets (bolting diagonal rear brace to rail & heavy rear end sleeper)
        rear_shoe_xz = [
            (26.5, 5.0),
            (43.0, 5.0),
            (43.0, 11.8),
            (35.2, 19.0),
            (28.0, 19.0),
            (26.5, 12.2),
        ]
        if not lod1:
            for side in (-1.0, 1.0):
                gy = ry + side * 3.15
                metal_box_uv_faces.extend(
                    _append_extruded_polygon_y(bm_metal, rear_shoe_xz, y_center=gy, thickness_y=1.15)
                )
                outer_face = (side * ry) > 0
                bolt_pts = (
                    [(29.5, 9.2), (35.0, 9.2), (40.2, 9.2), (30.8, 15.5), (34.5, 15.5)]
                    if outer_face
                    else [(30.5, 9.5), (38.8, 9.5)]
                )
                for bx, bz in bolt_pts:
                    metal_box_uv_faces.extend(
                        _append_bolt_head(
                            bm_metal,
                            center=(bx, gy + side * 0.78, bz),
                            width=1.5,
                            height=0.68,
                            normal_axis=(0.0, side, 0.0),
                        )
                    )
                # Heavy anchor foot plate bolted into the thick rear end sleeper
                metal_box_uv_faces.extend(
                    _append_box(
                        bm_metal,
                        center=(36.0, ry + side * 4.6, 5.2),
                        size=(16.0, 2.9, 1.4),
                    )
                )
                for bx in (30.5, 41.2):
                    metal_box_uv_faces.extend(
                        _append_bolt_head(
                            bm_metal,
                            center=(bx, ry + side * 4.9, 6.25),
                            width=1.45,
                            height=0.8,
                            normal_axis=(0.0, 0.0, 1.0),
                        )
                    )
        else:
            metal_box_uv_faces.extend(
                _append_extruded_polygon_y(bm_metal, rear_shoe_xz, y_center=ry, thickness_y=7.0)
            )

        # 4f. Upper A-frame apex triangular gusset plates & top clamping saddle (peaks cleanly at Z = 52.0u)
        apex_gusset_xz = [
            (-16.5, 31.2),
            (6.5, 31.2),
            (-5.8, 49.4),
            (-16.5, 49.4),
        ]
        if not lod1:
            for side in (-1.0, 1.0):
                gy = ry + side * 3.25
                metal_box_uv_faces.extend(
                    _append_extruded_polygon_y(bm_metal, apex_gusset_xz, y_center=gy, thickness_y=1.1)
                )
                outer_face = (side * ry) > 0
                bolt_pts = (
                    [(-13.8, 34.4), (-8.5, 34.4), (-2.5, 34.4), (-13.8, 45.8), (-7.2, 45.8), (-4.0, 40.0)]
                    if outer_face
                    else [(-12.5, 34.4), (-1.0, 34.4)]
                )
                for bx, bz in bolt_pts:
                    metal_box_uv_faces.extend(
                        _append_bolt_head(
                            bm_metal,
                            center=(bx, gy + side * 0.72, bz),
                            width=1.4,
                            height=0.62,
                            normal_axis=(0.0, side, 0.0),
                        )
                    )

            # Heavy bolted steel U-saddle wrap straps clamping the timber buffer beam to each A-frame
            # Top flange plate + forged clamp nuts define peak height Z = 52.00u
            metal_box_uv_faces.extend(
                _append_box(
                    bm_metal,
                    center=(-13.2, ry, 49.85),
                    size=(14.4, 7.8, 2.7),
                    bevel_width=0.25,
                )
            )
            for bx in (-17.2, -9.6):
                for by in (-2.2, 2.2):
                    metal_box_uv_faces.extend(
                        _append_bolt_head(
                            bm_metal,
                            center=(bx, ry + by, 51.60),
                            width=1.55,
                            height=0.80,  # Top surface lands right at Z = 52.00u!
                            normal_axis=(0.0, 0.0, 1.0),
                        )
                    )
            # Bottom timber support flange plate under the buffer beam
            metal_box_uv_faces.extend(
                _append_box(
                    bm_metal,
                    center=(-13.8, ry, 33.3),
                    size=(12.8, 7.6, 1.5),
                )
            )
            # Rear vertical steel backing plate behind the timber beam
            metal_box_uv_faces.extend(
                _append_box(
                    bm_metal,
                    center=(-7.8, ry, buf_z),
                    size=(1.4, 7.8, 15.8),
                )
            )

            # 4g. Rail tie-plates and square rail clips on the non-shoe sleepers
            for sx, _, _, _, _ in sleepers:
                if abs(sx - (-21.0)) < 5.0 or abs(sx - 38.5) < 5.0:
                    continue
                metal_box_uv_faces.extend(
                    _append_box(
                        bm_metal,
                        center=(sx, ry, sleeper_z_top + 0.35),
                        size=(7.0, 9.6, 0.8),
                    )
                )
                for side in (-1.0, 1.0):
                    metal_box_uv_faces.extend(
                        _append_bolt_head(
                            bm_metal,
                            center=(sx, ry + side * 3.7, sleeper_z_top + 1.1),
                            width=1.45,
                            height=0.7,
                            normal_axis=(0.0, 0.0, 1.0),
                        )
                    )
        else:
            # LOD1: solid apex gusset + simplified top saddle block reaching Z = 52.0u
            metal_box_uv_faces.extend(
                _append_extruded_polygon_y(bm_metal, apex_gusset_xz, y_center=ry, thickness_y=7.0)
            )
            metal_box_uv_faces.extend(
                _append_box(
                    bm_metal,
                    center=(-13.2, ry, 50.25),
                    size=(14.4, 7.8, 3.5),
                )
            )

    # 4h. Timber buffer beam end-cap reinforcing steel straps & corner bolts (LOD0 only)
    if not lod1:
        for side_y in (-1.0, 1.0):
            ey = side_y * (beam_half_y - 1.6)
            metal_box_uv_faces.extend(
                _append_box(
                    bm_metal,
                    center=(beam_cx, ey, buf_z),
                    size=(beam_depth_x + 1.1, 2.3, 15.3),
                )
            )
            for bz in (37.2, 45.3):
                metal_box_uv_faces.extend(
                    _append_bolt_head(
                        bm_metal,
                        center=(beam_cx - beam_depth_x * 0.5 - 0.78, ey, bz),
                        width=1.4,
                        height=0.6,
                        normal_axis=(-1.0, 0.0, 0.0),
                    )
                )
                metal_box_uv_faces.extend(
                    _append_bolt_head(
                        bm_metal,
                        center=(beam_cx + beam_depth_x * 0.5 + 0.78, ey, bz),
                        width=1.4,
                        height=0.6,
                        normal_axis=(1.0, 0.0, 0.0),
                    )
                )

    _apply_metal_box_uv(bm_metal, metal_box_uv_faces, units_u=32.0, units_v=64.0, uv_offset=(0.14, 0.16))

    # =========================================================================
    # 5. LINK MERGED PER-MATERIAL MESH OBJECTS (3 render primitives total)
    # =========================================================================
    prop_lib._link_mesh_object("buffer_stop_rails_struts", bm_rail, m_rail)
    prop_lib._link_mesh_object("buffer_stop_metal_hardware", bm_metal, m_metal)
    prop_lib._link_mesh_object("buffer_stop_timber", bm_wood, m_wood)

    # =========================================================================
    # 6. CONVEX COLLISION HULL (LOD0 ONLY)
    # =========================================================================
    if not lod1:
        # The wedge (`col_clip_metal_bumper`, 10 unique verts) enclosing the buffer discs, timber
        # beam, front A-frame struts and diagonal rear anchor braces is movement-only clip: shots
        # and line of sight pass through the open A-frames. The visible members are solid.
        col_y = 42.0
        col_profile_xz = [
            (-33.5, 0.0),   # Front base beneath buffer discs
            (44.0, 0.0),    # Rear base at heavy anchor end sleeper
            (44.0, 12.0),   # Rear anchor shoe shoulder
            (-5.0, 52.0),   # Top rear crest behind buffer beam
            (-33.5, 52.0),  # Top front enclosing buffer discs & beam
        ]
        col_pts = [(x, y, z) for (x, z) in col_profile_xz for y in (-col_y, col_y)]
        prop_lib.add_col_hull("bumper", col_pts, surface="metal", clip=True)

        for i, (sx, wx, hz, _, _) in enumerate(sleepers):
            prop_lib.add_col_box(
                f"sleeper_{i}", center=(sx, 0.0, hz * 0.5), size=(wx, sleeper_half_y * 2.0, hz),
                surface="wood",
            )
        prop_lib.add_col_box(
            "buffer_beam", center=(beam_cx, 0.0, 41.25), size=(beam_depth_x, beam_half_y * 2.0, 14.5),
            surface="wood",
        )
        for r_idx, ry in enumerate(rail_y_positions):
            prop_lib.add_col_hull(
                f"strut_front_{r_idx}",
                _segment_box_pts(Vector((-24.5, ry, 7.8)), Vector((-10.8, ry, 48.0)), 2.8, 3.3),
                surface="metal",
            )
            prop_lib.add_col_hull(
                f"brace_rear_{r_idx}",
                _segment_box_pts(Vector((-6.2, ry, 47.4)), Vector((35.0, ry, 8.2)), 2.6, 3.0),
                surface="metal",
            )
            # Top clamping saddle over the beam, buffer backing plate, disc and plunger housing
            prop_lib.add_col_box(
                f"saddle_{r_idx}", center=(-13.2, ry, 50.25), size=(14.4, 7.8, 3.5), surface="metal"
            )
            prop_lib.add_col_box(
                f"buffer_plate_{r_idx}", center=(-20.2, ry, buf_z), size=(1.4, 15.6, 14.0),
                surface="metal",
            )
            for label, rings in (
                (f"buffer_disc_{r_idx}", ((-33.0, 8.4), (-30.0, 8.4))),
                (f"buffer_housing_{r_idx}", ((-30.0, 5.9), (-20.4, 5.9))),
            ):
                pts = []
                for x, r in rings:
                    for k in range(12):
                        a = k * math.tau / 12.0
                        pts.append((x, ry + r * math.cos(a), buf_z + r * math.sin(a)))
                prop_lib.add_col_hull(label, pts, surface="metal")


def _segment_box_pts(p0: Vector, p1: Vector, hu: float, hv: float) -> list[tuple[float, float, float]]:
    """Corners of the rectangular envelope of `_append_extruded_profile_along_segment` (u = +Y)."""
    t_axis = (p1 - p0).normalized()
    v_vec = t_axis.cross(Vector((0.0, 1.0, 0.0))).normalized()
    u_vec = v_vec.cross(t_axis).normalized()
    return [
        tuple(p + u_vec * su * hu + v_vec * sv * hv)
        for p in (p0, p1)
        for su in (-1.0, 1.0)
        for sv in (-1.0, 1.0)
    ]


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
