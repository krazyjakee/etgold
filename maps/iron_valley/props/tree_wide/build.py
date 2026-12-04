#!/usr/bin/env python3
"""Procedural Blender build script for ETGold Iron Valley prop `tree_wide`.

Wide spreading European pine conifer (~240x240x380u, ground origin Z=0, root skirt sunk
to Z=-12u) matching `props.rs` `TreeWide`, Iron Valley concept art, and `reference.png`.

Features:
- Sturdy tapered furrowed bark trunk (`models/mapobjects/tree_temperate_sd/trunk_temperate`)
  with 5 fluted root buttresses sunk to Z=-12u, subtle organic bend, exposed lower dead stub
  branches with short forks (Z=38..84u), and dark inner bough limbs supporting lower canopy tiers.
- Five broad overlapping drooping conifer bough tiers from Z=70u to Z=380u built from arched,
  V-cupped, alpha-masked foliage cards (`models/mapobjects/tree_temperate_sd/leaves_temperate2`,
  `alpha_mode="MASK"`, `double_sided=True`) with UVs surgically aligned to the painted stem
  (`u≈0.505, v=0.05` at trunk root) and feathery foliage fan (`u∈[0.02,0.96], v∈[0.05,0.95]`).
- Merged into exactly 2 render primitives (`trunk_bark` + `canopy_foliage`) in both LOD0 and LOD1.
- Collision (LOD0 only): ONLY 1 convex `col_wood_trunk` 8-sided tapered prism (`Z=0..220u`,
  zero canopy collision).
- LOD1: simplified 6-sided trunk + reduced tier/cross foliage cards (~25% of LOD0 tris, zero `col_*`).

Usage:
    blender --background --python maps/iron_valley/props/tree_wide/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/tree_wide/textures.json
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

# Exact alpha bounds measured on models/mapobjects/tree_temperate_sd/leaves_temperate2:
#   u in [0.017, 0.956], bottom stem centered at u=0.505, v in [0.001, 0.947] (Blender bottom=0)
#   v in [0.16..0.80] is the dense 55-69% opaque foliage fan; starting at v=0.14 anchors
#   foliage densely right into the trunk with zero thin stem gap.
LEAF_U_MIN = 0.02
LEAF_U_MID = 0.505
LEAF_U_MAX = 0.96
LEAF_V_BASE = 0.14
LEAF_V_TIP = 0.95


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def _trunk_center(z: float) -> Vector:
    """Subtle organic trunk centerline offset staying well inside the trunk collision prism."""
    t = max(0.0, min(1.0, z / 380.0))
    dx = 2.4 * math.sin(t * math.pi * 1.15)
    dy = 1.8 * math.sin(t * math.pi * 1.6 - 0.4)
    return Vector((dx, dy, z))


def _add_trunk_mesh(bm: bmesh.BMesh, uv_layer, *, lod1: bool) -> None:
    """Build tapered pine trunk with fluted root buttress flare sunk to Z=-12u."""
    if not lod1:
        segments = 10
        # (z, base_radius, root_flare_amp) — monotonic outward root buttress flare down to Z=-12u
        ring_specs = [
            (-12.0, 19.5, 6.2),
            (-2.0, 17.6, 5.2),
            (6.0, 16.0, 3.6),
            (18.0, 14.5, 1.4),
            (42.0, 13.6, 0.35),
            (84.0, 12.6, 0.2),
            (132.0, 11.0, 0.15),
            (188.0, 8.8, 0.1),
            (248.0, 6.2, 0.0),
            (305.0, 3.5, 0.0),
            (358.0, 1.0, 0.0),
        ]
    else:
        segments = 6
        ring_specs = [
            (-12.0, 20.5, 3.0),
            (16.0, 14.8, 0.8),
            (95.0, 12.4, 0.0),
            (215.0, 7.8, 0.0),
            (348.0, 1.2, 0.0),
        ]

    rings: list[list[bmesh.types.BMVert]] = []
    # 5 root lobes around base circumference
    n_roots = 5
    root_phase = 0.35

    for r_idx, (z, base_r, flare_amp) in enumerate(ring_specs):
        c = _trunk_center(z)
        ring_verts: list[bmesh.types.BMVert] = []
        for i in range(segments):
            theta = (2.0 * math.pi * i) / segments
            # Fluted buttress roots near base
            lobe = 0.5 + 0.5 * math.cos(n_roots * theta + root_phase)
            flare = flare_amp * (lobe ** 1.6)
            # Subtle organic bark irregularity
            bark_n = 0.35 * math.sin(3.0 * theta + z * 0.03) if not lod1 else 0.0
            rad = max(0.6, base_r + flare + bark_n)
            p = Vector((c.x + rad * math.cos(theta), c.y + rad * math.sin(theta), z))
            ring_verts.append(bm.verts.new(p))
        rings.append(ring_verts)

    # Connect side quads with clean vertical-bark cylindrical UVs
    # Note: trunk_temperate.png has rich dark fissures; 2 horizontal repeats x 96u vertical tile
    u_repeats = 2.0
    v_units_per_tile = 96.0
    for r_idx in range(len(rings) - 1):
        r0 = rings[r_idx]
        r1 = rings[r_idx + 1]
        z0 = ring_specs[r_idx][0]
        z1 = ring_specs[r_idx + 1][0]
        v0 = z0 / v_units_per_tile
        v1 = z1 / v_units_per_tile
        for i in range(segments):
            j = (i + 1) % segments
            u0 = (i / segments) * u_repeats
            u1 = ((i + 1) / segments) * u_repeats
            face = bm.faces.new((r0[i], r0[j], r1[j], r1[i]))
            face.smooth = True
            uvs = [(u0, v0), (u1, v0), (u1, v1), (u0, v1)]
            for loop, uv in zip(face.loops, uvs):
                loop[uv_layer].uv = uv

    # Cap bottom at Z=-12u and top at Z=356u
    c_bot = _trunk_center(ring_specs[0][0])
    v_bot = bm.verts.new(c_bot)
    for i in range(segments):
        j = (i + 1) % segments
        f = bm.faces.new((rings[0][j], rings[0][i], v_bot))
        f.smooth = False
        for loop in f.loops:
            loop[uv_layer].uv = (loop.vert.co.x / 64.0, loop.vert.co.y / 64.0)

    c_top = _trunk_center(ring_specs[-1][0]) + Vector((0.0, 0.0, 2.0))
    v_top = bm.verts.new(c_top)
    for i in range(segments):
        j = (i + 1) % segments
        f = bm.faces.new((rings[-1][i], rings[-1][j], v_top))
        f.smooth = True
        for loop in f.loops:
            loop[uv_layer].uv = (0.5, 1.0)


def _add_branch_tube(
    bm: bmesh.BMesh,
    uv_layer,
    points: Sequence[Vector],
    radii: Sequence[float],
    segments: int = 5,
) -> None:
    """Build a tapered crooked branch tube along `points` with bark UVs."""
    rings: list[list[bmesh.types.BMVert]] = []
    cum_len = [0.0]
    for k in range(1, len(points)):
        cum_len.append(cum_len[-1] + (points[k] - points[k - 1]).length)

    up_ref = Vector((0.0, 0.0, 1.0))
    for k, (pt, rad) in enumerate(zip(points, radii)):
        if k == 0:
            tangent = (points[1] - points[0]).normalized()
        elif k == len(points) - 1:
            tangent = (points[-1] - points[-2]).normalized()
        else:
            tangent = (points[k + 1] - points[k - 1]).normalized()

        side = tangent.cross(up_ref)
        if side.length < 1e-4:
            side = Vector((1.0, 0.0, 0.0))
        else:
            side.normalize()
        binorm = side.cross(tangent).normalized()

        ring: list[bmesh.types.BMVert] = []
        for i in range(segments):
            ang = (2.0 * math.pi * i) / segments
            offset = (side * math.cos(ang) + binorm * math.sin(ang)) * rad
            ring.append(bm.verts.new(pt + offset))
        rings.append(ring)

    for k in range(len(rings) - 1):
        r0 = rings[k]
        r1 = rings[k + 1]
        v0 = cum_len[k] / 48.0
        v1 = cum_len[k + 1] / 48.0
        for i in range(segments):
            j = (i + 1) % segments
            f = bm.faces.new((r0[i], r0[j], r1[j], r1[i]))
            f.smooth = True
            u0 = i / segments
            u1 = (i + 1) / segments
            for loop, uv in zip(f.loops, [(u0, v0), (u1, v0), (u1, v1), (u0, v1)]):
                loop[uv_layer].uv = uv

    # Cap broken tip
    tip_dir = (points[-1] - points[-2]).normalized()
    v_tip = bm.verts.new(points[-1] + tip_dir * (radii[-1] * 0.6))
    for i in range(segments):
        j = (i + 1) % segments
        f = bm.faces.new((rings[-1][i], rings[-1][j], v_tip))
        f.smooth = False
        for loop in f.loops:
            loop[uv_layer].uv = (0.5, 0.5)


def _add_lower_stubs_and_limbs(bm: bmesh.BMesh, uv_layer) -> None:
    """Add authentic exposed lower dead stub branches (Z=36..82u) and inner supporting bough limbs."""
    # Exposed dead stub branches below the lower foliage skirt (matching reference.png)
    # (z_attach, yaw_deg, length, droop_mid, droop_tip, r_base, has_fork, fork_side)
    stub_specs = [
        (38.0, -24.0, 38.0, -5.5, -10.0, 3.1, True, 1.0),
        (46.0, 156.0, 40.0, -6.5, -11.5, 3.2, True, -1.0),
        (56.0, 68.0, 33.0, -4.0, -6.5, 2.8, True, 1.0),
        (63.0, -118.0, 35.0, -4.5, -8.5, 2.9, True, -1.0),
        (73.0, 16.0, 28.0, -3.5, -6.0, 2.5, False, -1.0),
        (79.0, -162.0, 26.0, -3.0, -5.0, 2.4, False, 1.0),
    ]

    for z_att, yaw_deg, length, d_mid, d_tip, r_base, has_fork, fork_side in stub_specs:
        c = _trunk_center(z_att)
        yaw = math.radians(yaw_deg)
        rad_dir = Vector((math.cos(yaw), math.sin(yaw), 0.0))
        tan_dir = Vector((-math.sin(yaw), math.cos(yaw), 0.0))

        # Anchor slightly inside trunk bark for solid seamless join
        p0 = c + rad_dir * 9.0
        p1 = c + rad_dir * (11.0 + length * 0.45) + tan_dir * (fork_side * 2.2) + Vector((0.0, 0.0, d_mid))
        p2 = c + rad_dir * (11.0 + length) + tan_dir * (-fork_side * 1.5) + Vector((0.0, 0.0, d_tip))
        _add_branch_tube(bm, uv_layer, [p0, p1, p2], [r_base, r_base * 0.62, 0.85], segments=5)

        if has_fork:
            # Secondary broken twig forking off mid-stub
            f_dir = (rad_dir * 0.72 + tan_dir * (fork_side * 0.68)).normalized()
            fp0 = p1 - f_dir * 0.8
            fp1 = p1 + f_dir * 13.0 + Vector((0.0, 0.0, -4.0))
            _add_branch_tube(bm, uv_layer, [fp0, fp1], [r_base * 0.45, 0.65], segments=4)

    # Subtle dark woody support limbs inside Tiers 1 & 2 (visible when looking up from beneath)
    inner_limbs = [
        (106.0, 0.0, 62.0, -14.0, 3.2),
        (108.0, 92.0, 60.0, -15.0, 3.1),
        (105.0, 184.0, 62.0, -14.5, 3.2),
        (109.0, 274.0, 58.0, -13.5, 3.0),
        (160.0, 46.0, 48.0, -11.0, 2.5),
        (162.0, 166.0, 48.0, -11.5, 2.5),
        (159.0, 286.0, 46.0, -10.5, 2.5),
    ]
    for z_att, yaw_deg, length, droop, r_base in inner_limbs:
        c = _trunk_center(z_att)
        yaw = math.radians(yaw_deg)
        rad_dir = Vector((math.cos(yaw), math.sin(yaw), 0.0))
        p0 = c + rad_dir * 7.5
        p1 = c + rad_dir * (7.5 + length * 0.55) + Vector((0.0, 0.0, droop * 0.35))
        p2 = c + rad_dir * (7.5 + length) + Vector((0.0, 0.0, droop))
        _add_branch_tube(bm, uv_layer, [p0, p1, p2], [r_base, r_base * 0.55, 0.9], segments=4)


def _add_bough_card(
    bm: bmesh.BMesh,
    uv_layer,
    *,
    attach_z: float,
    yaw_deg: float,
    length: float,
    width: float,
    droop_mid: float,
    droop_tip: float,
    cup_height: float,
    roll_deg: float = 0.0,
    start_r: float = 4.0,
    tip_taper: float = 0.58,
    flip_u: bool = False,
    lod1: bool = False,
) -> None:
    """Create a 3D arched & V-cupped conifer bough card anchored at the trunk and fanning outward.

    UV mapping aligns the painted stem of `leaves_temperate2` (u≈0.505, v=0.05) into the trunk
    and sweeps the lush dark green foliage fan radially outward to feathery leaf tips (v=0.95).
    Vertex winding guarantees outward/upward face normals for clean top-down sun lighting.
    """
    c = _trunk_center(attach_z)
    yaw = math.radians(yaw_deg)
    rad_dir = Vector((math.cos(yaw), math.sin(yaw), 0.0))
    tan_dir = Vector((-math.sin(yaw), math.cos(yaw), 0.0))
    up_dir = Vector((0.0, 0.0, 1.0))

    roll = math.radians(roll_deg)
    cos_r, sin_r = math.cos(roll), math.sin(roll)
    side_axis = tan_dir * cos_r + up_dir * sin_r
    up_axis = (-tan_dir * sin_r + up_dir * cos_r).normalized()

    u_cols = [LEAF_U_MIN, LEAF_U_MID, LEAF_U_MAX]
    if flip_u:
        u_cols = [LEAF_U_MAX, LEAF_U_MID, LEAF_U_MIN]

    if not lod1:
        # 3 lengthwise stations x 3 width stations = 4 quads (8 tris) per bough
        # Rich parabolic droop + central midrib arch + pointed outer taper
        t_rows = [
            (0.00, 0.42, 0.0, 0.25, LEAF_V_BASE),
            (0.48, 1.00, droop_mid, 1.00, 0.50),
            (1.00, tip_taper, droop_tip, 0.35, LEAF_V_TIP),
        ]
        s_cols = [(-0.5, 0.0), (0.0, 1.0), (0.5, 0.0)]
    else:
        # Lean 2 lengthwise stations x 3 width stations = 2 quads (4 tris) per bough
        t_rows = [
            (0.00, 0.55, 0.0, 0.40, LEAF_V_BASE),
            (1.00, tip_taper, droop_tip, 0.75, LEAF_V_TIP),
        ]
        s_cols = [(-0.5, 0.0), (0.0, 1.0), (0.5, 0.0)]

    grid_v: list[list[bmesh.types.BMVert]] = []
    grid_uv: list[list[tuple[float, float]]] = []

    for t_len, w_scale, dz, cup_scale, v_coord in t_rows:
        row_v: list[bmesh.types.BMVert] = []
        row_uv: list[tuple[float, float]] = []
        r_dist = start_r + t_len * length
        w_here = width * w_scale
        for col_idx, (s_frac, mid_w) in enumerate(s_cols):
            # Side edges droop slightly lower than central midrib to form a natural 3D conifer V-cup
            local_cup = cup_height * cup_scale * (mid_w - 0.35)
            # Outer side corners sweep slightly backward along radial axis for arrowhead conifer shape
            sweep_back = -abs(s_frac) * width * 0.14 * (0.35 + 0.65 * t_len)
            p = (
                c
                + rad_dir * (r_dist + sweep_back)
                + side_axis * (s_frac * w_here)
                + up_axis * (dz + local_cup)
            )
            row_v.append(bm.verts.new(p))
            row_uv.append((u_cols[col_idx], v_coord))
        grid_v.append(row_v)
        grid_uv.append(row_uv)

    # Create quads with guaranteed upward/outward normals:
    # rad_dir x side_axis ≈ rad_dir x tan_dir = +Z!
    # So winding (v00, v10, v11, v01) where row increases along rad_dir and col along side_axis gives +Z normal.
    for r_i in range(len(grid_v) - 1):
        for c_i in range(len(grid_v[0]) - 1):
            v00 = grid_v[r_i][c_i]
            v10 = grid_v[r_i + 1][c_i]
            v11 = grid_v[r_i + 1][c_i + 1]
            v01 = grid_v[r_i][c_i + 1]
            uv00 = grid_uv[r_i][c_i]
            uv10 = grid_uv[r_i + 1][c_i]
            uv11 = grid_uv[r_i + 1][c_i + 1]
            uv01 = grid_uv[r_i][c_i + 1]
            f = bm.faces.new((v00, v10, v11, v01))
            f.smooth = True
            for loop, uv in zip(f.loops, (uv00, uv10, uv11, uv01)):
                loop[uv_layer].uv = uv


def _add_vertical_spire_card(
    bm: bmesh.BMesh,
    uv_layer,
    *,
    z_bot: float,
    z_top: float,
    width_bot: float,
    width_mid: float,
    yaw_deg: float,
    flip_u: bool = False,
) -> None:
    """Create a tapered vertical spire/core foliage card reaching cleanly to the conifer apex."""
    yaw = math.radians(yaw_deg)
    side = Vector((math.cos(yaw), math.sin(yaw), 0.0))
    n_dir = Vector((-math.sin(yaw), math.cos(yaw), 0.0))
    z_mid = z_bot + (z_top - z_bot) * 0.45
    c_bot = _trunk_center(z_bot)
    c_mid = _trunk_center(z_mid)
    c_top = _trunk_center(z_top)

    u0, u1 = (LEAF_U_MAX, LEAF_U_MIN) if flip_u else (LEAF_U_MIN, LEAF_U_MAX)

    # Bottom quad (slightly bowed for volume) + pointed apex triangle
    vb_l = bm.verts.new(c_bot - side * (width_bot * 0.5))
    vb_r = bm.verts.new(c_bot + side * (width_bot * 0.5))
    vm_l = bm.verts.new(c_mid - side * (width_mid * 0.5) + n_dir * 2.5)
    vm_r = bm.verts.new(c_mid + side * (width_mid * 0.5) + n_dir * 2.5)
    vt = bm.verts.new(c_top)

    f0 = bm.faces.new((vb_l, vb_r, vm_r, vm_l))
    f0.smooth = True
    for loop, uv in zip(f0.loops, [(u0, 0.14), (u1, 0.14), (u1, 0.58), (u0, 0.58)]):
        loop[uv_layer].uv = uv

    f1 = bm.faces.new((vm_l, vm_r, vt))
    f1.smooth = True
    for loop, uv in zip(f1.loops, [(u0, 0.58), (u1, 0.58), (LEAF_U_MID, LEAF_V_TIP)]):
        loop[uv_layer].uv = uv


def _add_canopy_mesh(bm: bmesh.BMesh, uv_layer, *, lod1: bool) -> None:
    """Build 5 broad overlapping drooping conifer bough tiers from Z=70u to Z=380u."""
    if not lod1:
        # 5 primary broad drooping conifer tiers + staggered sub-skirt fill rings
        # Wider lower-to-mid shoulders matching `tree_wide` & `reference.png`, seamless taper to spire
        # (attach_z, count, base_yaw, length, width, droop_mid, droop_tip, cup, start_r)
        tier_rings = [
            # Tier 1: Broadest lush lower skirt (tips droop to Z=72..84u, radial reach ~120u -> 240u wide)
            (118.0, 9, 10.0, 118.0, 98.0, -13.0, -38.0, 10.5, 4.0),
            (136.0, 6, 30.0, 108.0, 88.0, -11.0, -33.0, 9.5, 3.5),
            # Tier 2: Full broad mid-lower boughs (tips droop to Z=130..144u, radial reach ~108u)
            (170.0, 8, 22.0, 106.0, 88.0, -12.0, -35.0, 9.5, 3.0),
            (188.0, 5, 48.0, 94.0, 78.0, -10.0, -30.0, 8.5, 2.5),
            # Tier 3: Wide mid canopy boughs (tips droop to Z=184..198u, radial reach ~90u)
            (220.0, 8, 8.0, 88.0, 74.0, -10.0, -31.0, 8.0, 2.0),
            (238.0, 5, 32.0, 76.0, 64.0, -8.5, -26.0, 7.0, 1.8),
            # Tier 4: Full upper-mid conifer boughs (tips droop to Z=236..250u, radial reach ~68u)
            (268.0, 7, 19.0, 67.0, 58.0, -8.0, -26.0, 6.5, 1.5),
            (286.0, 5, 44.0, 55.0, 48.0, -7.0, -22.0, 5.5, 1.2),
            # Tier 5: Lush continuous upper crown tapering cleanly into spire (Z=284..364u)
            (312.0, 7, 10.0, 46.0, 42.0, -6.5, -22.0, 5.0, 0.8),
            (334.0, 6, 34.0, 34.0, 34.0, -5.5, -19.0, 4.0, 0.4),
            (352.0, 5, 16.0, 23.0, 26.0, -4.0, -15.0, 3.0, 0.0),
            (364.0, 4, 42.0, 14.0, 18.0, -3.0, -11.0, 2.0, 0.0),
        ]

        for ring_idx, (az, count, base_yaw, length, width, d_mid, d_tip, cup, sr) in enumerate(tier_rings):
            for i in range(count):
                # Deterministic organic azimuth, length, and droop jitter
                h = math.sin(ring_idx * 17.3 + i * 7.13)
                h2 = math.cos(ring_idx * 11.7 - i * 5.41)
                yaw = base_yaw + (360.0 * i) / count + h * 7.0
                loc_z = az + h2 * 3.4
                loc_len = length * (1.0 + 0.06 * h)
                loc_w = width * (1.0 + 0.055 * h2)
                loc_d_mid = d_mid * (1.0 + 0.11 * h2)
                loc_d_tip = d_tip * (1.0 + 0.09 * h)
                roll = h2 * 9.0

                _add_bough_card(
                    bm,
                    uv_layer,
                    attach_z=loc_z,
                    yaw_deg=yaw,
                    length=loc_len,
                    width=loc_w,
                    droop_mid=loc_d_mid,
                    droop_tip=loc_d_tip,
                    cup_height=cup,
                    roll_deg=roll,
                    start_r=sr,
                    tip_taper=0.58,
                    flip_u=((ring_idx + i) % 2 == 1),
                    lod1=False,
                )

        # Inner dark core cross-cards inside Tiers 1-5 so the canopy reads dense from every angle
        core_specs = [
            (114.0, 212.0, 96.0, 76.0, 18.0),
            (118.0, 216.0, 96.0, 76.0, 108.0),
            (196.0, 304.0, 72.0, 52.0, 63.0),
            (200.0, 308.0, 72.0, 52.0, 153.0),
            (278.0, 358.0, 48.0, 30.0, 35.0),
            (282.0, 360.0, 48.0, 30.0, 125.0),
        ]
        for k, (zb, zt, wb, wm, yaw) in enumerate(core_specs):
            _add_vertical_spire_card(
                bm,
                uv_layer,
                z_bot=zb,
                z_top=zt,
                width_bot=wb,
                width_mid=wm,
                yaw_deg=yaw,
                flip_u=(k % 2 == 1),
            )

        # Crisp 3-vane vertical spire apex reaching smoothly to Z=380u (overlaps deeply into Tier 5)
        for k in range(3):
            _add_vertical_spire_card(
                bm,
                uv_layer,
                z_bot=312.0,
                z_top=380.0,
                width_bot=44.0,
                width_mid=28.0,
                yaw_deg=k * 60.0 + 12.0,
                flip_u=(k % 2 == 1),
            )
    else:
        # Lean LOD1: 5 simplified drooping tiers + sub-skirt & sub-apex fill + crossed core/spire (~25% LOD0 tris)
        lod1_tiers = [
            (118.0, 9, 10.0, 118.0, 106.0, -38.0, 10.0, 3.5),
            (142.0, 6, 30.0, 108.0, 94.0, -34.0, 9.0, 3.0),
            (174.0, 8, 20.0, 102.0, 92.0, -34.0, 9.0, 3.0),
            (222.0, 8, 12.0, 86.0, 80.0, -30.0, 7.5, 2.0),
            (272.0, 7, 40.0, 65.0, 64.0, -25.0, 6.0, 1.2),
            (316.0, 6, 18.0, 44.0, 46.0, -20.0, 4.5, 0.5),
            (348.0, 5, 36.0, 24.0, 28.0, -14.0, 3.0, 0.0),
        ]
        for ring_idx, (az, count, base_yaw, length, width, d_tip, cup, sr) in enumerate(lod1_tiers):
            for i in range(count):
                yaw = base_yaw + (360.0 * i) / count
                _add_bough_card(
                    bm,
                    uv_layer,
                    attach_z=az,
                    yaw_deg=yaw,
                    length=length,
                    width=width,
                    droop_mid=d_tip * 0.4,
                    droop_tip=d_tip,
                    cup_height=cup,
                    roll_deg=0.0,
                    start_r=sr,
                    tip_taper=0.58,
                    flip_u=((ring_idx + i) % 2 == 1),
                    lod1=True,
                )

        # 3 crossed core + spire cards to keep silhouette lush and continuous up to Z=380u
        for k, yaw in enumerate((15.0, 75.0, 135.0)):
            _add_vertical_spire_card(
                bm,
                uv_layer,
                z_bot=260.0,
                z_top=380.0,
                width_bot=64.0,
                width_mid=36.0,
                yaw_deg=yaw,
                flip_u=(k % 2 == 1),
            )
        for k, yaw in enumerate((45.0, 135.0)):
            _add_vertical_spire_card(
                bm,
                uv_layer,
                z_bot=120.0,
                z_top=275.0,
                width_bot=94.0,
                width_mid=66.0,
                yaw_deg=yaw,
                flip_u=(k == 1),
            )


def _finalize_bmesh(
    name: str,
    bm: bmesh.BMesh,
    material: bpy.types.Material,
    *,
    recalc_normals: bool,
) -> bpy.types.Object:
    bmesh.ops.triangulate(bm, faces=list(bm.faces))
    if recalc_normals:
        bmesh.ops.recalc_face_normals(bm, faces=list(bm.faces))
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(material)
    return obj


def _normalize_canopy_xy_and_top(
    trunk_obj: bpy.types.Object,
    canopy_obj: bpy.types.Object,
    *,
    target_xy: float = 240.0,
    target_top_z: float = 380.0,
) -> None:
    """Scale canopy XY gently to hit the exact 240x240u spread while preserving trunk radius & Z=-12..380u."""
    xs = [v.co.x for v in canopy_obj.data.vertices]
    ys = [v.co.y for v in canopy_obj.data.vertices]
    zs = [v.co.z for v in canopy_obj.data.vertices]
    span_x = max(xs) - min(xs)
    span_y = max(ys) - min(ys)
    max_z = max(zs)

    cx = 0.5 * (max(xs) + min(xs))
    cy = 0.5 * (max(ys) + min(ys))
    sx = target_xy / max(1e-3, span_x)
    sy = target_xy / max(1e-3, span_y)
    # Uniformly adjust canopy Z above Z=70u only if apex deviates noticeably from 380u
    z_anchor = 70.0
    sz = (target_top_z - z_anchor) / max(1e-3, max_z - z_anchor)

    for v in canopy_obj.data.vertices:
        v.co.x = (v.co.x - cx) * sx
        v.co.y = (v.co.y - cy) * sy
        if v.co.z > z_anchor:
            v.co.z = z_anchor + (v.co.z - z_anchor) * sz
    canopy_obj.data.update()


def _add_trunk_collision() -> None:
    """Create ONLY 1 convex 8-sided tapered prism `col_wood_trunk` (Z=0..220u, zero canopy collision)."""
    pts: list[tuple[float, float, float]] = []
    segs = 8
    r_bot = 16.0
    r_top = 9.0
    z_bot = 0.0
    z_top = 220.0
    c_bot = _trunk_center(z_bot)
    c_top = _trunk_center(z_top)
    for i in range(segs):
        ang = (2.0 * math.pi * i) / segs
        pts.append((c_bot.x + r_bot * math.cos(ang), c_bot.y + r_bot * math.sin(ang), z_bot))
        pts.append((c_top.x + r_top * math.cos(ang), c_top.y + r_top * math.sin(ang), z_top))
    prop_lib.add_col_hull("trunk", pts, surface="wood")


def build_geometry(preview_manifest: dict[str, dict], *, lod1: bool = False) -> None:
    prop_lib.reset_scene()

    # Stock/HD VFS-referenced materials ONLY (zero embedded images in exported GLBs)
    m_trunk = prop_lib.make_vfs_material(
        "models/mapobjects/tree_temperate_sd/trunk_temperate",
        fallback_srgb=(0.1179, 0.0993, 0.0761),
        roughness=0.92,
        metallic=0.0,
        alpha_mode="OPAQUE",
        double_sided=False,
        preview_manifest=preview_manifest,
    )
    m_leaves = prop_lib.make_vfs_material(
        "models/mapobjects/tree_temperate_sd/leaves_temperate2",
        fallback_srgb=(0.0999, 0.1085, 0.0693),
        roughness=0.88,
        metallic=0.0,
        alpha_mode="MASK",
        double_sided=True,
        preview_manifest=preview_manifest,
    )

    # 1. Trunk + exposed stub branches + inner support limbs (1 merged primitive)
    bm_trunk = bmesh.new()
    uv_trunk = bm_trunk.loops.layers.uv.verify()
    _add_trunk_mesh(bm_trunk, uv_trunk, lod1=lod1)
    if not lod1:
        _add_lower_stubs_and_limbs(bm_trunk, uv_trunk)
    trunk_obj = _finalize_bmesh(
        "trunk_bark" if not lod1 else "trunk_bark_lod1",
        bm_trunk,
        m_trunk,
        recalc_normals=True,
    )

    # 2. Five broad drooping conifer bough tiers + spire apex (1 merged primitive)
    bm_leaves = bmesh.new()
    uv_leaves = bm_leaves.loops.layers.uv.verify()
    _add_canopy_mesh(bm_leaves, uv_leaves, lod1=lod1)
    canopy_obj = _finalize_bmesh(
        "canopy_foliage" if not lod1 else "canopy_foliage_lod1",
        bm_leaves,
        m_leaves,
        recalc_normals=False,  # preserve explicit upward/outward card normals
    )

    _normalize_canopy_xy_and_top(trunk_obj, canopy_obj, target_xy=240.0, target_top_z=380.0)

    if not lod1:
        prop_lib.apply_foliage_sway_weights(
            canopy_obj,
            z_min=65.0,
            z_max=380.0,
            radius_min=12.0,
            radius_max=120.0,
            power=1.4,
            max_weight=0.95,
        )
        _add_trunk_collision()


def _add_lod1_core() -> None:
    """Dense far silhouette: an opaque dark conifer core cone inside the LOD1 bough tiers, so
    distant spruces read as solid tapered crowns instead of sparse flat whorls."""
    import blender_mesh_kit as kit

    mat = prop_lib.make_vfs_material(
        "textures/temperate_sd/grass_dense1", fallback_srgb=(0.123, 0.133, 0.045), roughness=0.95
    )
    core = kit.Acc("tree_wide_core_lod1", mat, units_per_tile=96.0)
    core.cyl((0.0, 0.0, 112.0), (0.0, 0.0, 352.0), 54.0, 8.0, seg=7)
    core.link()


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # Build LOD0, render 2x2 verification sheet while preview textures are attached, then export GLB
    build_geometry(preview_manifest, lod1=False)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(PROP_DIR / "preview.png", panel_size=384, samples=16)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    # Build and export LOD1 (zero collision nodes)
    build_geometry(preview_manifest, lod1=True)
    _add_lod1_core()
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
