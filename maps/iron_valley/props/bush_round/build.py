#!/usr/bin/env python3
"""Deterministic Blender Python build script for Iron Valley prop `bush_round`.

Dense rounded temperate woodland shrub / cover bush (~128x128x96u, Z=0 grounded,
non-solid with ZERO `col_*` collision nodes). Uses 100% stock/HD VFS-referenced
materials (`leaves_temperate2` + `trunk_temperate`) so zero copyrighted pixels
are embedded in the exported `.glb` files.

Usage:
    blender --background --python maps/iron_valley/props/bush_round/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/bush_round/textures.json
"""

from __future__ import annotations

import argparse
import json
import math
import struct
import sys
from pathlib import Path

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

VFS_LEAVES = "models/mapobjects/tree_temperate_sd/leaves_temperate2"
VFS_TRUNK = "models/mapobjects/tree_temperate_sd/trunk_temperate"

# Fallback sRGB values from `et_textures.py extract` manifest
FALLBACK_LEAVES_SRGB = (0.0999, 0.1085, 0.0693)
FALLBACK_TRUNK_SRGB = (0.1179, 0.0993, 0.0761)


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def _ground_point(p: Vector) -> Vector:
    """Keep all vertices cleanly grounded at Z >= 0 without slicing outer/top curves flat."""
    return Vector((p.x, p.y, max(0.0, p.z)))


def add_foliage_cluster_card(
    bm: bmesh.BMesh,
    uv_layer,
    *,
    azimuth_deg: float,
    elev_deg: float,
    dome_rx: float = 46.0,
    dome_ry: float = 46.0,
    dome_rz: float = 62.0,
    dome_z0: float = 16.0,
    radial_offset: float = 0.0,
    roll_deg: float = 0.0,
    pitch_over_deg: float = 14.0,
    yaw_offset_deg: float = 0.0,
    width: float = 66.0,
    height: float = 62.0,
    cup_u: float = 9.0,
    cup_v: float = 8.0,
    base_tuck: float = 5.5,
    twist_deg: float = 0.0,
    uv_rect: tuple[float, float, float, float] = (0.02, 0.96, 0.16, 0.96),
    flip_u: bool = False,
) -> None:
    """Append a 2x2-quad (8-tri) organically curved broadleaf spray card over the bush dome.

    `pitch_over_deg > 0` pitches the card gently OVER the dome (tilting its upper normal
    MORE upward toward the sky so sunlight warms every bough cluster, and letting the lower
    skirts cascade organically outward rather than curling up like tulip petals).

    UVs map exclusively onto the dense leafy spray of `leaves_temperate2` (`v >= 0.16`),
    completely avoiding the bare lower trunk stem (`v in [0.0, 0.14]`).
    """
    az = math.radians(azimuth_deg)
    el = math.radians(elev_deg)
    roll = math.radians(roll_deg)
    pitch = math.radians(pitch_over_deg)
    yaw_off = math.radians(yaw_offset_deg)
    twist = math.radians(twist_deg)

    ca, sa = math.cos(az), math.sin(az)
    ce, se = math.cos(el), math.sin(el)

    center = Vector(
        (
            (dome_rx + radial_offset) * ce * ca,
            (dome_ry + radial_offset) * ce * sa,
            dome_z0 + (dome_rz + radial_offset * 0.65) * se,
        )
    )

    # Outward-upward ellipsoid normal with small yaw perturbation for organic irregular lobes
    ca2, sa2 = math.cos(az + yaw_off), math.sin(az + yaw_off)
    n0 = Vector((ce * ca2 / dome_rx, ce * sa2 / dome_ry, se / dome_rz)).normalized()
    t0 = Vector((-sa2, ca2, 0.0))
    m0 = n0.cross(t0).normalized()
    if m0.z < 0.0:
        m0 = -m0

    # Pitch OVER the dome (+pitch leans top inward -n0 and raises normal toward +Z sun!)
    cp, sp = math.cos(pitch), math.sin(pitch)
    m_pitched = (m0 * cp - n0 * sp).normalized()
    n_pitched = (n0 * cp + m0 * sp).normalized()

    # Roll around the card normal so leafy sprays interlock organically at varied angles
    cr, sr = math.cos(roll), math.sin(roll)
    axis_u = (t0 * cr + m_pitched * sr).normalized()
    axis_v = (-t0 * sr + m_pitched * cr).normalized()
    axis_n = axis_u.cross(axis_v).normalized()
    if axis_n.dot(n_pitched) < 0.0:
        axis_n = -axis_n

    u0, u1, v0, v1 = uv_rect
    if flip_u:
        u0, u1 = u1, u0

    coords = (-1.0, 0.0, 1.0)
    grid: list[list[bmesh.types.BMVert]] = []
    uv_grid: list[list[tuple[float, float]]] = []

    for sv in coords:
        row_v: list[bmesh.types.BMVert] = []
        row_uv: list[tuple[float, float]] = []
        ang = twist * sv
        ct, st = math.cos(ang), math.sin(ang)
        u_vec = axis_u * ct + axis_n * st
        n_vec = -axis_u * st + axis_n * ct
        for su in coords:
            # Tuck dense base edge (sv=-1, v=0.16) inside the bush and let feathery tips (sv=+1)
            # project softly outward so zero straight crop seams ever show on the silhouette.
            n_off = -cup_u * (su * su) - cup_v * (sv * sv) + base_tuck * sv
            pos = center + u_vec * (su * width * 0.5) + axis_v * (sv * height * 0.5) + n_vec * n_off
            pos = _ground_point(pos)
            row_v.append(bm.verts.new(pos))

            u = u0 + (u1 - u0) * (0.5 * (su + 1.0))
            v = v0 + (v1 - v0) * (0.5 * (sv + 1.0))
            row_uv.append((u, v))
        grid.append(row_v)
        uv_grid.append(row_uv)

    for ti in range(2):
        for si in range(2):
            v_bl = grid[ti][si]
            v_br = grid[ti][si + 1]
            v_tr = grid[ti + 1][si + 1]
            v_tl = grid[ti + 1][si]
            face = bm.faces.new((v_bl, v_br, v_tr, v_tl))
            face.smooth = True
            uvs = (
                uv_grid[ti][si],
                uv_grid[ti][si + 1],
                uv_grid[ti + 1][si + 1],
                uv_grid[ti + 1][si],
            )
            for loop, uv in zip(face.loops, uvs):
                loop[uv_layer].uv = uv


def add_dome_core_card(
    bm: bmesh.BMesh,
    uv_layer,
    *,
    anchor: tuple[float, float, float],
    azimuth_deg: float,
    tilt_in_deg: float = 0.0,
    width: float = 104.0,
    height: float = 84.0,
    cup_depth: float = 10.0,
    arch_depth: float = 8.0,
    top_taper: float = 0.62,
    uv_rect: tuple[float, float, float, float] = (0.02, 0.96, 0.16, 0.96),
    flip_u: bool = False,
) -> None:
    """Append a 2x2-quad (8-tri) dome-profiled interior cross-card for solid sightline cover."""
    az = math.radians(azimuth_deg)
    ti_rad = math.radians(tilt_in_deg)

    radial = Vector((math.cos(az), math.sin(az), 0.0))
    tangent = Vector((-math.sin(az), math.cos(az), 0.0))
    up = Vector((0.0, 0.0, 1.0))

    growth = (up * math.cos(ti_rad) - radial * math.sin(ti_rad)).normalized()
    normal = (radial * math.cos(ti_rad) + up * math.sin(ti_rad)).normalized()

    origin = Vector(anchor)
    u0, u1, v0, v1 = uv_rect
    if flip_u:
        u0, u1 = u1, u0

    s_vals = (-1.0, 0.0, 1.0)
    t_vals = (0.0, 0.5, 1.0)
    grid: list[list[bmesh.types.BMVert]] = []
    uv_grid: list[list[tuple[float, float]]] = []

    for t in t_vals:
        row_v: list[bmesh.types.BMVert] = []
        row_uv: list[tuple[float, float]] = []
        w_scale = 1.0 - (1.0 - top_taper) * (t * t)
        for s in s_vals:
            n_off = -cup_depth * (s * s) + arch_depth * (4.0 * t * (1.0 - t))
            h_round = -height * 0.18 * (s * s) * (t * t)
            pos = origin + tangent * (s * width * 0.5 * w_scale) + growth * (t * height + h_round) + normal * n_off
            pos = _ground_point(pos)
            row_v.append(bm.verts.new(pos))
            u = u0 + (u1 - u0) * (0.5 * (s + 1.0))
            v = v0 + (v1 - v0) * t
            row_uv.append((u, v))
        grid.append(row_v)
        uv_grid.append(row_uv)

    for ti in range(2):
        for si in range(2):
            face = bm.faces.new((grid[ti][si], grid[ti][si + 1], grid[ti + 1][si + 1], grid[ti + 1][si]))
            face.smooth = True
            uvs = (
                uv_grid[ti][si],
                uv_grid[ti][si + 1],
                uv_grid[ti + 1][si + 1],
                uv_grid[ti + 1][si],
            )
            for loop, uv in zip(face.loops, uvs):
                loop[uv_layer].uv = uv


def _ring_frame(direction: Vector) -> tuple[Vector, Vector]:
    d = direction.normalized()
    ref = Vector((0.0, 0.0, 1.0)) if abs(d.z) < 0.92 else Vector((1.0, 0.0, 0.0))
    u = d.cross(ref).normalized()
    v = d.cross(u).normalized()
    return u, v


def add_tapered_twig(
    bm: bmesh.BMesh,
    uv_layer,
    points: list[Vector],
    radii: list[float],
    *,
    sides: int = 4,
    uv_scale: float = 0.03,
) -> None:
    """Append a multi-segment tapered woody stem/twig ending in a pointed tip into `bm`."""
    rings: list[list[bmesh.types.BMVert]] = []
    cum_len = [0.0]
    for i in range(1, len(points)):
        cum_len.append(cum_len[-1] + (points[i] - points[i - 1]).length)

    for idx, (pt, rad) in enumerate(zip(points, radii)):
        if idx == len(points) - 1 and rad <= 1e-4:
            rings.append([bm.verts.new(_ground_point(pt))])
            continue
        if idx == 0:
            tangent = points[1] - points[0]
        elif idx == len(points) - 1:
            tangent = points[-1] - points[-2]
        else:
            tangent = points[idx + 1] - points[idx - 1]
        u_ax, v_ax = _ring_frame(tangent)
        ring: list[bmesh.types.BMVert] = []
        for s in range(sides):
            a = 2.0 * math.pi * s / sides + 0.35 * idx
            offset = (u_ax * math.cos(a) + v_ax * math.sin(a)) * rad
            ring.append(bm.verts.new(_ground_point(pt + offset)))
        rings.append(ring)

    for i in range(len(rings) - 1):
        r0 = rings[i]
        r1 = rings[i + 1]
        v_lo = cum_len[i] * uv_scale
        v_hi = cum_len[i + 1] * uv_scale
        if len(r1) == 1:
            tip = r1[0]
            for s in range(sides):
                s_next = (s + 1) % sides
                face = bm.faces.new((r0[s], r0[s_next], tip))
                face.smooth = True
                u0 = s / sides
                u1 = (s + 1) / sides
                for loop, uv in zip(face.loops, ((u0, v_lo), (u1, v_lo), (0.5 * (u0 + u1), v_hi))):
                    loop[uv_layer].uv = uv
        else:
            for s in range(sides):
                s_next = (s + 1) % sides
                face = bm.faces.new((r0[s], r0[s_next], r1[s_next], r1[s]))
                face.smooth = True
                u0 = s / sides
                u1 = (s + 1) / sides
                for loop, uv in zip(face.loops, ((u0, v_lo), (u1, v_lo), (u1, v_hi), (u0, v_hi))):
                    loop[uv_layer].uv = uv


def _finalize_bmesh_object(name: str, bm: bmesh.BMesh, material: bpy.types.Material) -> bpy.types.Object:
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

    m_leaves = prop_lib.make_vfs_material(
        VFS_LEAVES,
        fallback_srgb=FALLBACK_LEAVES_SRGB,
        roughness=0.88,
        metallic=0.0,
        alpha_mode="MASK",
        double_sided=True,
        preview_manifest=preview_manifest,
    )
    m_trunk = prop_lib.make_vfs_material(
        VFS_TRUNK,
        fallback_srgb=FALLBACK_TRUNK_SRGB,
        roughness=0.92,
        metallic=0.0,
        alpha_mode="OPAQUE",
        double_sided=False,
        preview_manifest=preview_manifest,
    )

    # ------------------------------------------------------------------
    # Primitive 1: Foliage dome (20 organically ruffled intersecting cards = 160 tris)
    # Natural plump semi-ellipsoidal woodland bush (~128x128x96u) with upward-tilted
    # sunlit bough lobes cascading outward around a rounded dome — zero flat haircut,
    # zero tulip upward curl, and zero pagoda tiers.
    # ------------------------------------------------------------------
    bm_fol = bmesh.new()
    uv_fol = bm_fol.loops.layers.uv.verify()

    # Layer A: 8 staggered lower-dome billowing bough clusters wrapping Z=0..56u, r ~ 58..64u.
    # Positive pitch_over tilts tops gently inward over the dome so normals catch sunlight
    # while lower outer leafy tips cascade organically to ground level.
    lower_lobes = [
        # (az, elev, r_off, roll, pitch_over, yaw_off, width, height, cup_u, cup_v, twist, flip)
        (8.0, 14.0, 4.0, -24.0, 14.0, 16.0, 62.0, 58.0, 8.0, 6.0, 10.0, False),
        (52.0, 20.0, 0.0, 28.0, 18.0, -18.0, 60.0, 56.0, 8.0, 6.0, -9.0, True),
        (98.0, 13.0, 4.5, -20.0, 12.0, 14.0, 64.0, 59.0, 8.0, 6.0, 11.0, False),
        (144.0, 21.0, -0.5, 26.0, 19.0, -16.0, 60.0, 56.0, 8.0, 6.0, -8.0, True),
        (190.0, 15.0, 4.0, -25.0, 13.0, 18.0, 63.0, 58.0, 8.0, 6.0, 9.0, False),
        (236.0, 19.0, 0.5, 22.0, 17.0, -14.0, 61.0, 57.0, 8.0, 6.0, -10.0, True),
        (280.0, 14.0, 4.5, -22.0, 14.0, 16.0, 64.0, 59.0, 8.0, 6.0, 10.0, False),
        (326.0, 20.0, 0.0, 25.0, 18.0, -18.0, 61.0, 57.0, 8.0, 6.0, -9.0, True),
    ]
    for az, el, ro, rl, po, yo, w, h, cu, cv, tw, flip in lower_lobes:
        add_foliage_cluster_card(
            bm_fol,
            uv_fol,
            azimuth_deg=az,
            elev_deg=el,
            dome_rx=42.5,
            dome_ry=42.5,
            dome_rz=65.0,
            dome_z0=16.0,
            radial_offset=ro,
            roll_deg=rl,
            pitch_over_deg=po,
            yaw_offset_deg=yo,
            width=w,
            height=h,
            cup_u=cu,
            cup_v=cv,
            base_tuck=5.5,
            twist_deg=tw,
            uv_rect=(0.02, 0.96, 0.16, 0.96),
            flip_u=flip,
        )

    # Layer B: 6 plump mid-shoulder broadleaf lobes (el = 40..50 deg) with varied radial depth
    # and oblique roll so the dome breaks into natural leafy clumps instead of a smooth ball.
    mid_lobes = [
        (30.0, 42.0, 3.5, 28.0, 12.0, -16.0, 62.0, 58.0, 8.0, 7.0, -10.0, True),
        (88.0, 48.0, -1.5, -30.0, 16.0, 18.0, 60.0, 56.0, 8.0, 7.0, 9.0, False),
        (150.0, 40.0, 4.0, 24.0, 11.0, -14.0, 63.0, 59.0, 8.0, 7.0, -11.0, True),
        (212.0, 49.0, -1.0, -26.0, 15.0, 16.0, 60.0, 56.0, 8.0, 7.0, 8.0, False),
        (270.0, 43.0, 3.5, 29.0, 13.0, -18.0, 62.0, 58.0, 8.0, 7.0, -9.0, True),
        (332.0, 46.0, -0.5, -24.0, 14.0, 14.0, 61.0, 57.0, 8.0, 7.0, 10.0, False),
    ]
    for az, el, ro, rl, po, yo, w, h, cu, cv, tw, flip in mid_lobes:
        add_foliage_cluster_card(
            bm_fol,
            uv_fol,
            azimuth_deg=az,
            elev_deg=el,
            dome_rx=42.5,
            dome_ry=42.5,
            dome_rz=66.0,
            dome_z0=16.0,
            radial_offset=ro,
            roll_deg=rl,
            pitch_over_deg=po,
            yaw_offset_deg=yo,
            width=w,
            height=h,
            cup_u=cu,
            cup_v=cv,
            base_tuck=6.0,
            twist_deg=tw,
            uv_rect=(0.02, 0.96, 0.16, 0.96),
            flip_u=flip,
        )

    # Layer C: 4 organically staggered crown sprays arching softly to Z ~ 95..96u (no flat cut)
    crown_lobes = [
        (18.0, 70.0, 2.5, -26.0, 8.0, 14.0, 60.0, 56.0, 9.0, 8.0, 8.0, False),
        (110.0, 76.0, 1.0, 24.0, 6.0, -16.0, 58.0, 54.0, 9.0, 8.0, -9.0, True),
        (198.0, 68.0, 3.0, -22.0, 9.0, 15.0, 60.0, 56.0, 9.0, 8.0, 8.0, False),
        (288.0, 74.0, 1.5, 28.0, 7.0, -14.0, 58.0, 55.0, 9.0, 8.0, -8.0, True),
    ]
    for az, el, ro, rl, po, yo, w, h, cu, cv, tw, flip in crown_lobes:
        add_foliage_cluster_card(
            bm_fol,
            uv_fol,
            azimuth_deg=az,
            elev_deg=el,
            dome_rx=41.5,
            dome_ry=41.5,
            dome_rz=68.5,
            dome_z0=16.0,
            radial_offset=ro,
            roll_deg=rl,
            pitch_over_deg=po,
            yaw_offset_deg=yo,
            width=w,
            height=h,
            cup_u=cu,
            cup_v=cv,
            base_tuck=5.0,
            twist_deg=tw,
            uv_rect=(0.02, 0.96, 0.16, 0.96),
            flip_u=flip,
        )

    # Layer D: 2 crossed interior dome-profiled core cards filling the center for solid cover
    add_dome_core_card(
        bm_fol,
        uv_fol,
        anchor=(0.0, 0.0, 8.0),
        azimuth_deg=36.0,
        tilt_in_deg=6.0,
        width=96.0,
        height=84.0,
        cup_depth=10.0,
        arch_depth=9.0,
        top_taper=0.58,
        uv_rect=(0.03, 0.96, 0.16, 0.96),
        flip_u=False,
    )
    add_dome_core_card(
        bm_fol,
        uv_fol,
        anchor=(0.0, 0.0, 8.0),
        azimuth_deg=128.0,
        tilt_in_deg=6.0,
        width=94.0,
        height=82.0,
        cup_depth=10.0,
        arch_depth=9.0,
        top_taper=0.58,
        uv_rect=(0.03, 0.96, 0.16, 0.96),
        flip_u=True,
    )

    fol_obj = _finalize_bmesh_object("bush_foliage", bm_fol, m_leaves)
    prop_lib.apply_foliage_sway_weights(
        fol_obj,
        z_min=2.0,
        z_max=92.0,
        radius_min=6.0,
        radius_max=62.0,
        power=1.4,
        max_weight=0.85,
    )

    # ------------------------------------------------------------------
    # Primitive 2: Low hidden dark-brown woody interior twigs (72 tris)
    # ------------------------------------------------------------------
    bm_twig = bmesh.new()
    uv_twig = bm_twig.loops.layers.uv.verify()

    # 5 main crooked woody stems fanning out from a tight root cluster at Z=0
    stem_specs = [
        # (az_deg, base_r, mid_r, mid_z, tip_r, tip_z, bend_az_deg, r0, r1)
        (18.0, 2.2, 18.0, 15.0, 38.0, 38.0, 10.0, 3.0, 1.5),
        (90.0, 2.5, 20.0, 14.0, 40.0, 35.0, -12.0, 2.8, 1.4),
        (164.0, 2.1, 17.0, 16.0, 37.0, 40.0, 9.0, 3.1, 1.5),
        (234.0, 2.4, 19.0, 14.0, 39.0, 36.0, -10.0, 2.9, 1.4),
        (306.0, 2.3, 18.0, 15.0, 38.0, 38.0, 11.0, 2.8, 1.4),
    ]
    elbows: list[tuple[Vector, float]] = []
    for az_deg, br, mr, mz, tr, tz, bend_deg, r0, r1 in stem_specs:
        a0 = math.radians(az_deg)
        a1 = math.radians(az_deg + bend_deg * 0.5)
        a2 = math.radians(az_deg + bend_deg)
        p0 = Vector((br * math.cos(a0), br * math.sin(a0), 0.0))
        p1 = Vector((mr * math.cos(a1), mr * math.sin(a1), mz))
        p2 = Vector((tr * math.cos(a2), tr * math.sin(a2), tz))
        add_tapered_twig(bm_twig, uv_twig, [p0, p1, p2], [r0, r1, 0.0], sides=4)
        elbows.append((p1, az_deg))

    # 3 short forked twigs branching from elbows inside the lower canopy
    for idx, fork_az_off, fork_len, fork_dz in (
        (0, -34.0, 18.0, 16.0),
        (2, 32.0, 19.0, 15.0),
        (4, -30.0, 17.0, 17.0),
    ):
        elbow_pt, base_az = elbows[idx]
        fa = math.radians(base_az + fork_az_off)
        tip_pt = elbow_pt + Vector((fork_len * math.cos(fa), fork_len * math.sin(fa), fork_dz))
        add_tapered_twig(bm_twig, uv_twig, [elbow_pt, tip_pt], [1.2, 0.0], sides=4)

    _finalize_bmesh_object("bush_twigs", bm_twig, m_trunk)

    # NON-SOLID PROP: intentionally ZERO `col_*` collision nodes!


def build_lod1(preview_manifest: dict[str, dict]) -> None:
    prop_lib.reset_scene()

    m_leaves = prop_lib.make_vfs_material(
        VFS_LEAVES,
        fallback_srgb=FALLBACK_LEAVES_SRGB,
        roughness=0.88,
        metallic=0.0,
        alpha_mode="MASK",
        double_sided=True,
        preview_manifest=preview_manifest,
    )

    # LOD1: 6 crossed curved foliage cards (48 tris = 20.7% of LOD0, ZERO col_* nodes)
    bm_lod1 = bmesh.new()
    uv_lod1 = bm_lod1.loops.layers.uv.verify()

    # 3 broad dome-profiled star-crossed cards matching LOD0 rounded silhouette from eye level
    for az, flip in ((12.0, False), (72.0, True), (132.0, False)):
        add_dome_core_card(
            bm_lod1,
            uv_lod1,
            anchor=(0.0, 0.0, 0.0),
            azimuth_deg=az,
            tilt_in_deg=5.0,
            width=124.0,
            height=94.0,
            cup_depth=11.0,
            arch_depth=9.0,
            top_taper=0.58,
            uv_rect=(0.02, 0.96, 0.16, 0.96),
            flip_u=flip,
        )

    # 3 ruffled upper-dome shoulder/cap cards so elevated/3/4 views stay plump and sunlit
    for az, flip in ((42.0, True), (162.0, False), (282.0, True)):
        add_foliage_cluster_card(
            bm_lod1,
            uv_lod1,
            azimuth_deg=az,
            elev_deg=56.0,
            dome_rx=43.0,
            dome_ry=43.0,
            dome_rz=67.0,
            dome_z0=16.0,
            radial_offset=2.0,
            roll_deg=24.0 if not flip else -24.0,
            pitch_over_deg=12.0,
            yaw_offset_deg=12.0 if not flip else -12.0,
            width=76.0,
            height=72.0,
            cup_u=10.0,
            cup_v=9.0,
            base_tuck=5.0,
            twist_deg=6.0 if not flip else -6.0,
            uv_rect=(0.02, 0.96, 0.16, 0.96),
            flip_u=flip,
        )

    _finalize_bmesh_object("bush_foliage_lod1", bm_lod1, m_leaves)


def ensure_glb_foliage_alpha_mask(glb_path: Path) -> None:
    """Ensure the VFS foliage material retains `alphaMode: MASK`, `alphaCutoff: 0.5`, `doubleSided: true`.

    Blender 4.2+/5.x omits `alphaMode: MASK` when `strip_preview_only_textures()` disconnects
    the temporary preview texture's Alpha socket prior to export. Patching the JSON chunk keeps
    the glTF binary 100% spec-compliant with zero embedded images.
    """
    raw = glb_path.read_bytes()
    magic, version, _length = struct.unpack_from("<4sII", raw, 0)
    if magic != b"glTF" or version != 2:
        return

    chunks: list[tuple[bytes, bytes]] = []
    offset = 12
    while offset + 8 <= len(raw):
        clen, ctype = struct.unpack_from("<I4s", raw, offset)
        offset += 8
        chunks.append((ctype, raw[offset : offset + clen]))
        offset += clen

    if not chunks or chunks[0][0] != b"JSON":
        return

    gltf = json.loads(chunks[0][1].decode("utf-8"))
    modified = False
    for mat in gltf.get("materials", []):
        mname = (mat.get("name") or "").lower()
        extras = mat.get("extras") or {}
        if mname == VFS_LEAVES or extras.get("etgold_vfs_texture") == VFS_LEAVES:
            if mat.get("alphaMode") != "MASK":
                mat["alphaMode"] = "MASK"
                mat["alphaCutoff"] = 0.5
                modified = True
            if not mat.get("doubleSided", False):
                mat["doubleSided"] = True
                modified = True

    if not modified:
        return

    json_bytes = json.dumps(gltf, separators=(",", ":")).encode("utf-8")
    pad = (-len(json_bytes)) % 4
    if pad:
        json_bytes += b" " * pad

    new_chunks = [(b"JSON", json_bytes)] + chunks[1:]
    total_len = 12 + sum(8 + len(data) for _, data in new_chunks)
    out = bytearray(struct.pack("<4sII", b"glTF", 2, total_len))
    for ctype, data in new_chunks:
        out.extend(struct.pack("<I4s", len(data), ctype))
        out.extend(data)
    glb_path.write_bytes(bytes(out))


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # Build LOD0, render 2x2 verification sheet with preview textures, then export stripped GLB
    build_lod0(preview_manifest)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(
            PROP_DIR / "preview.png",
            panel_size=384,
            samples=16,
            show_collision_panel=False,
        )
    lod0_path = prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)
    ensure_glb_foliage_alpha_mask(lod0_path)

    # Build and export LOD1 (6 crossed foliage cards, zero col_* nodes)
    build_lod1(preview_manifest)
    lod1_path = prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)
    ensure_glb_foliage_alpha_mask(lod1_path)


if __name__ == "__main__":
    main()
