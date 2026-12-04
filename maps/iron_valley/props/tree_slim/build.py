#!/usr/bin/env python3
"""Deterministic Blender build script for Iron Valley prop: tree_slim.

Slender Central European silver birch tree (Betula pendula):
- Target bounds: ~160 x 160 x 440u (id Tech 3 Z-up, 32u = 1m, ground at Z = 0, base sunk to Z = -12u)
- 2 merged render primitives:
    1. `iron_valley_birch_bark` (100% original 512x512 seamless PBR silver birch bark)
    2. `models/mapobjects/tree_temperate_sd/leaves_temperate3` (stock/HD VFS alpha-masked foliage cards)
- Collision (LOD0 only): 1 convex 8-sided prism `col_wood_trunk` (Z = 0..180u, radius ~10u)
- LOD1: simplified slender trunk + main branches + reduced foliage cards (~25-32% tris, zero col_*)
"""

from __future__ import annotations

import argparse
import math
import random
import sys
from pathlib import Path

import bmesh
import bpy
from mathutils import Vector

PROP_DIR = Path(__file__).resolve().parent
REPO_ROOT = PROP_DIR.parents[3]
SCRIPTS_DIR = REPO_ROOT / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts"
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import blender_prop_lib as prop_lib  # noqa: E402


# ---------------------------------------------------------------------------
# Trunk centerline & radius profile (graceful slightly sinuous silver birch)
# ---------------------------------------------------------------------------
def trunk_center(z: float) -> Vector:
    """Return subtle sinuous S-curve trunk centerline in id Tech 3 Z-up units."""
    t = max(0.0, min(1.0, (z + 12.0) / 404.0))
    x = 4.2 * math.sin(t * math.pi * 1.45 - 0.25) * (0.25 + 0.75 * t)
    y = -2.8 * math.sin(t * math.pi * 1.15) * (0.20 + 0.80 * t)
    t0 = 12.0 / 404.0
    x0 = 4.2 * math.sin(t0 * math.pi * 1.45 - 0.25) * (0.25 + 0.75 * t0)
    y0 = -2.8 * math.sin(t0 * math.pi * 1.15) * (0.20 + 0.80 * t0)
    return Vector((x - x0, y - y0, z))


def trunk_radius(z: float) -> float:
    """Radius profile: flared root base -> ~10.4u at ground -> graceful taper to ~1.9u at Z=390u."""
    if z <= 0.0:
        u = (z + 12.0) / 12.0
        return 14.0 * (1.0 - u) + 10.6 * u
    if z <= 28.0:
        u = z / 28.0
        return 10.6 * (1.0 - u) + 9.0 * u
    u = max(0.0, min(1.0, (z - 28.0) / 364.0))
    return 9.0 * ((1.0 - u) ** 0.88) + 1.9 * u


def trunk_v_coord(z: float) -> float:
    """Map trunk Z height into birch bark texture V coordinate.

    - Z in [-12, 58]: sweeps V = 0.00 -> 0.235 (dark vertically-fissured grey-brown base fading into pale bark)
    - Z > 58: ping-pongs gently inside V = [0.24, 0.76] (chalky lenticel-speckled papery birch zone)
    """
    if z <= 58.0:
        u = max(0.0, min(1.0, (z + 12.0) / 70.0))
        return u * 0.235
    dist = z - 58.0
    period = 112.0
    phase = (dist / period) % 2.0
    tri = phase if phase <= 1.0 else (2.0 - phase)
    return 0.24 + tri * 0.52


# ---------------------------------------------------------------------------
# Procedural tube builder (trunk & branches) into shared BMesh
# ---------------------------------------------------------------------------
def _orthonormal_frame(tangent: Vector) -> tuple[Vector, Vector]:
    t = tangent.normalized()
    ref = Vector((0.0, 0.0, 1.0)) if abs(t.z) < 0.92 else Vector((1.0, 0.0, 0.0))
    u = ref.cross(t).normalized()
    v = t.cross(u).normalized()
    return u, v


def add_tube_to_bmesh(
    bm: bmesh.BMesh,
    uv_layer,
    points: list[Vector],
    radii: list[float],
    v_coords: list[float],
    *,
    segments: int = 8,
    root_flare: bool = False,
    u_offset: float = 0.0,
    u_scale: float = 1.0,
    cap_top: bool = True,
) -> None:
    """Build a tapered smooth tube along `points` with seam-clean cylindrical UVs."""
    n_rings = len(points)
    assert n_rings >= 2

    tangents: list[Vector] = []
    for i in range(n_rings):
        if i == 0:
            t = (points[1] - points[0]).normalized()
        elif i == n_rings - 1:
            t = (points[-1] - points[-2]).normalized()
        else:
            t = (points[i + 1] - points[i - 1]).normalized()
        tangents.append(t)

    u0, v0 = _orthonormal_frame(tangents[0])
    frames: list[tuple[Vector, Vector]] = [(u0, v0)]
    for i in range(1, n_rings):
        prev_u, _ = frames[-1]
        t = tangents[i]
        proj = prev_u - t * prev_u.dot(t)
        if proj.length < 1e-5:
            u_vec, v_vec = _orthonormal_frame(t)
        else:
            u_vec = proj.normalized()
            v_vec = t.cross(u_vec).normalized()
        frames.append((u_vec, v_vec))

    rings: list[list[bmesh.types.BMVert]] = []
    for r_idx in range(n_rings):
        c = points[r_idx]
        rad = radii[r_idx]
        u_vec, v_vec = frames[r_idx]
        ring_verts: list[bmesh.types.BMVert] = []
        flare_amt = 0.0
        if root_flare and c.z < 26.0:
            flare_amt = max(0.0, (26.0 - c.z) / 38.0)
        for s in range(segments):
            ang = (2.0 * math.pi * s) / segments
            r_local = rad
            if flare_amt > 0.0:
                lobe = 0.14 * math.cos(4.0 * ang + 0.5) + 0.07 * math.sin(3.0 * ang - 0.3)
                r_local = rad * (1.0 + flare_amt * lobe)
            pos = c + (u_vec * math.cos(ang) + v_vec * math.sin(ang)) * r_local
            ring_verts.append(bm.verts.new(pos))
        rings.append(ring_verts)

    for r_idx in range(n_rings - 1):
        r_a = rings[r_idx]
        r_b = rings[r_idx + 1]
        va = v_coords[r_idx]
        vb = v_coords[r_idx + 1]
        for s in range(segments):
            s_next = (s + 1) % segments
            ua = u_offset + (s / segments) * u_scale
            ub = u_offset + ((s + 1) / segments) * u_scale
            try:
                f = bm.faces.new((r_a[s], r_a[s_next], r_b[s_next], r_b[s]))
            except ValueError:
                continue
            f.smooth = True
            for loop, uv in zip(f.loops, [(ua, va), (ub, va), (ub, vb), (ua, vb)]):
                loop[uv_layer].uv = uv

    if cap_top:
        top_center = points[-1] + tangents[-1] * max(0.5, radii[-1] * 0.65)
        tip_v = bm.verts.new(top_center)
        r_top = rings[-1]
        v_top = v_coords[-1]
        for s in range(segments):
            s_next = (s + 1) % segments
            try:
                f = bm.faces.new((r_top[s], r_top[s_next], tip_v))
            except ValueError:
                continue
            f.smooth = True
            ua = u_offset + (s / segments) * u_scale
            ub = u_offset + ((s + 1) / segments) * u_scale
            for loop, uv in zip(f.loops, [(ua, v_top), (ub, v_top), ((ua + ub) * 0.5, v_top + 0.03)]):
                loop[uv_layer].uv = uv


# ---------------------------------------------------------------------------
# Arched 3D birch foliage card builder (clean geometric normals, no black-shadow artifacts)
# ---------------------------------------------------------------------------
def add_foliage_card(
    bm: bmesh.BMesh,
    uv_layer,
    base_pos: Vector,
    axis_dir: Vector,
    width: float,
    length: float,
    *,
    roll_rad: float = 0.0,
    arch_bend: float = 0.14,
    v_min: float = 0.05,
    v_max: float = 0.835,
    flip_u: bool = False,
    simplified: bool = False,
) -> None:
    """Add a gently arched foliage spray card mapped cleanly to `leaves_temperate3`.

    - LOD0: 2 longitudinal quads (4 tris) with natural graceful birch droop arch.
    - LOD1: 1 quad (2 tris) preserving the crown silhouette at distance.
    """
    fwd = axis_dir.normalized()
    up_ref = Vector((0.0, 0.0, 1.0)) if abs(fwd.z) < 0.92 else Vector((1.0, 0.0, 0.0))
    side = fwd.cross(up_ref).normalized()
    normal = side.cross(fwd).normalized()

    cr = math.cos(roll_rad)
    sr = math.sin(roll_rad)
    side_r = side * cr + normal * sr
    norm_r = -side * sr + normal * cr

    u0, u1 = (0.985, 0.015) if flip_u else (0.015, 0.985)

    if simplified:
        p00 = base_pos - side_r * (width * 0.5)
        p10 = base_pos + side_r * (width * 0.5)
        tip = base_pos + fwd * length + norm_r * (-arch_bend * length * 0.35)
        p01 = tip - side_r * (width * 0.46)
        p11 = tip + side_r * (width * 0.46)
        v00 = bm.verts.new(p00)
        v10 = bm.verts.new(p10)
        v11 = bm.verts.new(p11)
        v01 = bm.verts.new(p01)
        f = bm.faces.new((v00, v10, v11, v01))
        f.smooth = True
        for loop, uv in zip(f.loops, [(u0, v_min), (u1, v_min), (u1, v_max), (u0, v_max)]):
            loop[uv_layer].uv = uv
        return

    # LOD0: 2 stacked quads (3 rows x 2 cols = 4 tris) with smooth outward arch
    rows_t = (0.0, 0.52, 1.0)
    v_vals = (v_min, v_min + 0.52 * (v_max - v_min), v_max)
    row_pairs: list[tuple[bmesh.types.BMVert, bmesh.types.BMVert]] = []
    for t in rows_t:
        arch = math.sin(t * math.pi) * (arch_bend * length * 0.42) - (t * t) * (arch_bend * length * 0.55)
        w_t = width * (1.0 - 0.06 * t)
        center_t = base_pos + fwd * (t * length) + norm_r * arch
        vl = bm.verts.new(center_t - side_r * (w_t * 0.5))
        vr = bm.verts.new(center_t + side_r * (w_t * 0.5))
        row_pairs.append((vl, vr))

    for r in range(2):
        v00, v10 = row_pairs[r]
        v01, v11 = row_pairs[r + 1]
        f = bm.faces.new((v00, v10, v11, v01))
        f.smooth = True
        for loop, uv in zip(
            f.loops,
            [(u0, v_vals[r]), (u1, v_vals[r]), (u1, v_vals[r + 1]), (u0, v_vals[r + 1])],
        ):
            loop[uv_layer].uv = uv


# ---------------------------------------------------------------------------
# Branch layout specification (art-directed to reference.png & concept art 02/05)
# ---------------------------------------------------------------------------
# (z_start, azimuth_deg, horiz_reach, rise_z, base_rad, tip_rad, has_fork)
PRIMARY_BRANCHES = [
    # Lower ascending limbs starting ~Z=120..158u (clear bare pale trunk below Z=118u)
    (120.0, 16.0, 42.0, 68.0, 2.9, 0.85, True),
    (134.0, 146.0, 46.0, 74.0, 3.0, 0.85, True),
    (148.0, 268.0, 44.0, 72.0, 2.9, 0.82, True),
    # Mid-lower crown (broadest airy upright oval around Z=180..290u)
    (168.0, 82.0, 48.0, 72.0, 2.7, 0.78, True),
    (186.0, 208.0, 50.0, 74.0, 2.6, 0.75, True),
    (204.0, 330.0, 46.0, 70.0, 2.5, 0.72, True),
    # Mid-upper crown
    (224.0, 118.0, 44.0, 66.0, 2.3, 0.68, True),
    (244.0, 242.0, 42.0, 64.0, 2.1, 0.65, True),
    (264.0, 38.0, 38.0, 58.0, 1.9, 0.60, False),
    # Upper crown ascending limbs tapering gracefully into the birch spire
    (286.0, 174.0, 32.0, 54.0, 1.65, 0.55, False),
    (308.0, 298.0, 26.0, 48.0, 1.45, 0.50, False),
    (330.0, 88.0, 20.0, 44.0, 1.25, 0.45, False),
    (350.0, 224.0, 14.0, 36.0, 1.05, 0.42, False),
]


def sample_branch_curve(
    z_start: float,
    az_deg: float,
    reach: float,
    rise: float,
    steps: int = 5,
) -> list[Vector]:
    """Compute a graceful ascending, slightly arching birch branch polyline starting inside the trunk."""
    az = math.radians(az_deg)
    rad_dir = Vector((math.cos(az), math.sin(az), 0.0))
    lat_dir = Vector((-math.sin(az), math.cos(az), 0.0))
    origin = trunk_center(z_start)
    pts: list[Vector] = []
    for i in range(steps):
        t = i / (steps - 1)
        r_out = reach * (t ** 0.90)
        z_up = rise * (t ** 0.85) - 5.0 * (t ** 3)
        sway = math.sin(t * math.pi) * (2.8 if (int(az_deg) % 2 == 0) else -2.8)
        pts.append(origin + rad_dir * r_out + lat_dir * sway + Vector((0.0, 0.0, z_up)))
    return pts


def build_tree_geometry(
    bark_mat: bpy.types.Material,
    foliage_mat: bpy.types.Material,
    *,
    is_lod1: bool = False,
) -> tuple[bpy.types.Object, bpy.types.Object]:
    """Construct the merged birch bark object and merged foliage card object."""
    rng = random.Random(19440917)

    # --- 1. Birch Bark BMesh (Trunk + Ascending Branches + Twigs) ---
    bm_bark = bmesh.new()
    uv_bark = bm_bark.loops.layers.uv.verify()

    if not is_lod1:
        trunk_zs = [
            -12.0, -4.0, 0.0, 10.0, 24.0, 42.0, 58.0, 84.0,
            114.0, 146.0, 180.0, 216.0, 252.0, 288.0, 324.0, 358.0, 392.0,
        ]
        trunk_segs = 10
    else:
        trunk_zs = [-12.0, 0.0, 26.0, 58.0, 120.0, 195.0, 275.0, 340.0, 390.0]
        trunk_segs = 6

    trunk_pts = [trunk_center(z) for z in trunk_zs]
    trunk_rads = [trunk_radius(z) for z in trunk_zs]
    trunk_vs = [trunk_v_coord(z) for z in trunk_zs]

    add_tube_to_bmesh(
        bm_bark,
        uv_bark,
        trunk_pts,
        trunk_rads,
        trunk_vs,
        segments=trunk_segs,
        root_flare=not is_lod1,
        u_offset=0.0,
        u_scale=1.0,
        cap_top=True,
    )

    branch_polylines: list[tuple[list[Vector], float, float]] = []
    if is_lod1:
        # Keep 9 simplified branches in LOD1 so LOD1 hits ~24-26% of LOD0 tris cleanly
        branch_list = [PRIMARY_BRANCHES[i] for i in (0, 1, 2, 3, 4, 5, 7, 9, 11)]
    else:
        branch_list = PRIMARY_BRANCHES

    for idx, (z_s, az_deg, reach, rise, r0, r1, has_fork) in enumerate(branch_list):
        steps = 5 if not is_lod1 else 3
        segs = 6 if not is_lod1 else 4
        pts = sample_branch_curve(z_s, az_deg, reach, rise, steps=steps)
        rads = [r0 * (1.0 - (i / (steps - 1)) ** 0.85) + r1 * ((i / (steps - 1)) ** 0.85) for i in range(steps)]
        v_start = 0.28 + (idx % 3) * 0.05
        vs = [v_start + 0.36 * (i / (steps - 1)) for i in range(steps)]
        add_tube_to_bmesh(
            bm_bark,
            uv_bark,
            pts,
            rads,
            vs,
            segments=segs,
            root_flare=False,
            u_offset=(idx * 0.23) % 1.0,
            u_scale=0.65,
            cap_top=True,
        )
        branch_polylines.append((pts, az_deg, z_s))

        if (not is_lod1) and has_fork:
            fork_origin = pts[2]
            parent_dir = (pts[3] - pts[1]).normalized()
            side_sign = 1.0 if (idx % 2 == 0) else -1.0
            fork_az = math.radians(az_deg + side_sign * 36.0)
            fork_rad = Vector((math.cos(fork_az), math.sin(fork_az), 0.0))
            fork_len = reach * 0.48
            fork_rise = rise * 0.42
            f_pts = [
                fork_origin - parent_dir * 1.0,
                fork_origin + fork_rad * (fork_len * 0.52) + Vector((0.0, 0.0, fork_rise * 0.56)),
                fork_origin + fork_rad * fork_len + Vector((0.0, 0.0, fork_rise)),
            ]
            f_rads = [r0 * 0.52, r0 * 0.34, r1 * 0.72]
            f_vs = [0.34, 0.50, 0.66]
            add_tube_to_bmesh(
                bm_bark,
                uv_bark,
                f_pts,
                f_rads,
                f_vs,
                segments=4,
                root_flare=False,
                u_offset=(idx * 0.37) % 1.0,
                u_scale=0.45,
                cap_top=True,
            )
            branch_polylines.append((f_pts, az_deg + side_sign * 36.0, fork_origin.z))

    bmesh.ops.recalc_face_normals(bm_bark, faces=bm_bark.faces)
    bark_mesh = bpy.data.meshes.new("birch_bark_mesh")
    bm_bark.to_mesh(bark_mesh)
    bm_bark.free()
    bark_obj = bpy.data.objects.new("birch_bark", bark_mesh)
    bpy.context.scene.collection.objects.link(bark_obj)
    bark_obj.data.materials.append(bark_mat)

    # --- 2. Airy Birch Foliage Cards BMesh (every single card anchored on a 3D branch or upper trunk) ---
    bm_fol = bmesh.new()
    uv_fol = bm_fol.loops.layers.uv.verify()

    def clamp_card_length(base: Vector, direction: Vector, length: float, max_r: float = 76.0, max_z: float = 438.0) -> float:
        l_out = length
        tip = base + direction * l_out
        if tip.z > max_z and direction.z > 0.05:
            l_out = min(l_out, max(24.0, (max_z - base.z) / direction.z))
        tip = base + direction * l_out
        horiz = math.hypot(tip.x, tip.y)
        if horiz > max_r:
            # Solve along ray roughly
            base_r = math.hypot(base.x, base.y)
            if horiz > base_r + 1e-3:
                frac = max(0.35, (max_r - base_r) / (horiz - base_r))
                l_out *= frac
        return max(24.0, l_out)

    if not is_lod1:
        # Place broad, airy crossed-card sprays directly along all primary branches & forks
        for b_idx, (pts, az_deg, z_s) in enumerate(branch_polylines):
            is_secondary = len(pts) == 3
            az = math.radians(az_deg)
            out_dir = Vector((math.cos(az), math.sin(az), 0.0))
            lat_dir = Vector((-math.sin(az), math.cos(az), 0.0))

            # Anchor on mid-to-outer branch nodes so inner pale birch Y-forks stay crisp and readable
            if is_secondary:
                anchors = [pts[1], pts[2]]
            elif z_s < 210.0:
                # Keep lower ascending white Y-forks slightly more open near the trunk
                anchors = [pts[2].lerp(pts[3], 0.35), pts[3], pts[4]]
            else:
                anchors = [pts[2], pts[3], pts[4]]
            for a_i, anchor in enumerate(anchors):
                h_t = max(0.0, min(1.0, (anchor.z - 120.0) / 300.0))
                # Wider airy leafy sprays so the crown reads as a soft rounded birch oval, not spikes
                base_w = (46.0 if not is_secondary else 38.0) * (1.0 - 0.24 * h_t)
                base_l = (62.0 if not is_secondary else 52.0) * (1.0 - 0.18 * h_t)

                # Ascending + gently spreading spray direction
                spray_dir = (out_dir * (0.48 - 0.18 * h_t) + Vector((0.0, 0.0, 0.88 + 0.10 * h_t))).normalized()

                # Crossed pair (roughly ~75 deg apart in roll) anchored directly at the branch node
                n_cards = 2
                for c_i in range(n_cards):
                    lat_j = (0.32 if c_i == 0 else -0.32) + rng.uniform(-0.14, 0.14)
                    z_j = rng.uniform(-0.12, 0.16)
                    card_dir = (spray_dir + lat_dir * lat_j + Vector((0.0, 0.0, z_j))).normalized()

                    # Anchor stem firmly overlapping the branch point (never detached!)
                    card_base = anchor - card_dir * (base_l * 0.28)
                    cl = clamp_card_length(card_base, card_dir, base_l * rng.uniform(0.92, 1.08))
                    cw = base_w * (cl / base_l) * rng.uniform(0.92, 1.12)

                    # Vary roll so one card faces roughly radially outward and its cross-mate faces tangentially
                    roll = (0.30 if c_i == 0 else 1.55) + rng.uniform(-0.22, 0.22)
                    # Crop into crisp leafy portion (v_min 0.06..0.22, v_max 0.835)
                    v_min_crop = 0.08 if (c_i == 0 and a_i == 0) else rng.uniform(0.14, 0.26)
                    add_foliage_card(
                        bm_fol,
                        uv_fol,
                        card_base,
                        card_dir,
                        cw,
                        cl,
                        roll_rad=roll,
                        arch_bend=rng.uniform(0.10, 0.16),
                        v_min=v_min_crop,
                        v_max=0.835,
                        flip_u=((b_idx + a_i + c_i) % 2 == 1),
                        simplified=False,
                    )

            # Add one gentle outward-drooping fan spray at the tip of each primary branch
            # (classic weeping/arching silver birch outer silhouette!)
            if not is_secondary:
                tip = pts[-1]
                h_t = max(0.0, min(1.0, (tip.z - 120.0) / 300.0))
                fan_dir = (out_dir * (0.72 - 0.25 * h_t) + Vector((0.0, 0.0, 0.68 + 0.18 * h_t))).normalized()
                fan_l = 52.0 * (1.0 - 0.20 * h_t)
                fan_base = tip - fan_dir * (fan_l * 0.25)
                fan_l = clamp_card_length(fan_base, fan_dir, fan_l)
                fan_w = 44.0 * (1.0 - 0.22 * h_t)
                add_foliage_card(
                    bm_fol,
                    uv_fol,
                    fan_base,
                    fan_dir,
                    fan_w,
                    fan_l,
                    roll_rad=rng.uniform(-0.35, 0.35),
                    arch_bend=0.18,
                    v_min=0.16,
                    v_max=0.835,
                    flip_u=(b_idx % 2 == 0),
                    simplified=False,
                )

        # Crown apex plume anchored directly to the upper trunk (Z = 345..392u -> reaching Z = 438u)
        apex_cards = [
            (346.0, 20.0, 6.0, 42.0, 62.0, 0.30),
            (354.0, 140.0, 6.0, 42.0, 62.0, 0.30),
            (360.0, 260.0, 6.0, 40.0, 60.0, 0.28),
            (370.0, 80.0, 4.0, 38.0, 58.0, 0.22),
            (376.0, 200.0, 4.0, 38.0, 58.0, 0.22),
            (380.0, 320.0, 4.0, 36.0, 56.0, 0.20),
            # Top spire trio reaching cleanly to Z ~ 440u
            (386.0, 45.0, 1.5, 34.0, 58.0, 0.10),
            (388.0, 165.0, 1.5, 34.0, 56.0, 0.10),
            (390.0, 285.0, 1.5, 32.0, 54.0, 0.08),
        ]
        for idx, (az_z, a_deg, a_r, cw, cl, tilt) in enumerate(apex_cards):
            ang = math.radians(a_deg)
            od = Vector((math.cos(ang), math.sin(ang), 0.0))
            sdir = (od * tilt + Vector((0.0, 0.0, 1.0))).normalized()
            base = trunk_center(min(az_z, 390.0)) + od * a_r - sdir * 5.0
            cl_c = clamp_card_length(base, sdir, cl, max_r=76.0, max_z=440.0)
            add_foliage_card(
                bm_fol,
                uv_fol,
                base,
                sdir,
                cw,
                cl_c,
                roll_rad=(idx * 0.88) % math.pi - math.pi * 0.45,
                arch_bend=0.11,
                v_min=0.14 if az_z < 380 else 0.22,
                v_max=0.835,
                flip_u=(idx % 2 == 0),
                simplified=False,
            )
    else:
        # LOD1: ~36 larger single-quad crossed foliage cards matching LOD0's exact ~155x155x440u silhouette
        # (~23-26% of LOD0 triangles, zero col_*)
        lod1_clusters = [
            # (z, az_deg, radius, width, length, tilt_out)
            (136.0, 18.0, 28.0, 48.0, 74.0, 0.42),
            (150.0, 146.0, 30.0, 50.0, 76.0, 0.42),
            (164.0, 268.0, 30.0, 48.0, 74.0, 0.40),
            (180.0, 82.0, 34.0, 52.0, 78.0, 0.40),
            (196.0, 208.0, 34.0, 52.0, 78.0, 0.40),
            (212.0, 330.0, 32.0, 50.0, 76.0, 0.38),
            (228.0, 50.0, 30.0, 48.0, 74.0, 0.36),
            (244.0, 118.0, 30.0, 48.0, 74.0, 0.34),
            (260.0, 242.0, 28.0, 48.0, 72.0, 0.32),
            (276.0, 355.0, 26.0, 46.0, 70.0, 0.30),
            (292.0, 165.0, 22.0, 44.0, 68.0, 0.26),
            (310.0, 290.0, 18.0, 44.0, 66.0, 0.22),
            (328.0, 88.0, 15.0, 42.0, 64.0, 0.18),
            (346.0, 210.0, 11.0, 40.0, 64.0, 0.15),
            (364.0, 330.0, 8.0, 38.0, 62.0, 0.12),
            (378.0, 45.0, 3.0, 34.0, 60.0, 0.08),
            (384.0, 185.0, 3.0, 34.0, 58.0, 0.08),
            (388.0, 300.0, 2.0, 32.0, 54.0, 0.06),
        ]
        for idx, (cz, az_deg, cr, cw, cl, tilt) in enumerate(lod1_clusters):
            ang = math.radians(az_deg)
            od = Vector((math.cos(ang), math.sin(ang), 0.0))
            sdir = (od * tilt + Vector((0.0, 0.0, 1.0))).normalized()
            base = trunk_center(min(cz, 388.0)) + od * cr - sdir * 6.0
            cl_c = clamp_card_length(base, sdir, cl, max_r=76.0, max_z=440.0)
            for pair in range(2):
                roll = (0.30 if pair == 0 else 1.85) + (idx % 3) * 0.14
                add_foliage_card(
                    bm_fol,
                    uv_fol,
                    base,
                    sdir,
                    cw,
                    cl_c,
                    roll_rad=roll,
                    arch_bend=0.06,
                    v_min=0.08,
                    v_max=0.835,
                    flip_u=((idx + pair) % 2 == 1),
                    simplified=True,
                )

    bmesh.ops.recalc_face_normals(bm_fol, faces=bm_fol.faces)
    fol_mesh = bpy.data.meshes.new("birch_foliage_mesh")
    bm_fol.to_mesh(fol_mesh)
    bm_fol.free()
    fol_obj = bpy.data.objects.new("birch_foliage", fol_mesh)
    bpy.context.scene.collection.objects.link(fol_obj)
    fol_obj.data.materials.append(foliage_mat)
    return bark_obj, fol_obj


def add_trunk_collision() -> bpy.types.Object:
    """Create 1 slim convex 8-sided prism `col_wood_trunk` (Z=0..180u, radius ~10u)."""
    pts: list[tuple[float, float, float]] = []
    c_bot = trunk_center(0.0)
    c_top = trunk_center(180.0)
    r_bot = 10.2
    r_top = 9.0
    for i in range(8):
        ang = (2.0 * math.pi * i) / 8.0
        ca, sa = math.cos(ang), math.sin(ang)
        pts.append((c_bot.x + r_bot * ca, c_bot.y + r_bot * sa, 0.0))
        pts.append((c_top.x + r_top * ca, c_top.y + r_top * sa, 180.0))
    return prop_lib.add_col_hull("trunk", pts, surface="wood")


def make_materials(preview_manifest: dict[str, dict]) -> tuple[bpy.types.Material, bpy.types.Material]:
    tex_dir = PROP_DIR / "textures"
    bark_mat = prop_lib.make_original_material(
        "iron_valley_birch_bark",
        tex_dir / "birch_bark_albedo.png",
        normal_path=tex_dir / "birch_bark_n.png",
        orm_path=tex_dir / "birch_bark_orm.png",
        roughness=0.88,
        metallic=0.0,
    )
    foliage_mat = prop_lib.make_vfs_material(
        "models/mapobjects/tree_temperate_sd/leaves_temperate3",
        fallback_srgb=(0.1447, 0.1423, 0.0911),
        roughness=0.88,
        metallic=0.0,
        alpha_mode="MASK",
        double_sided=True,
        preview_manifest=preview_manifest,
    )
    return bark_mat, foliage_mat


def parse_args() -> argparse.Namespace:
    argv = sys.argv
    if "--" in argv:
        argv = argv[argv.index("--") + 1 :]
    else:
        argv = []
    parser = argparse.ArgumentParser(description="Build Iron Valley prop: tree_slim")
    parser.add_argument("--preview-manifest", type=str, default=None)
    return parser.parse_args(argv)


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # --- LOD0 Build + Preview + Export ---
    prop_lib.reset_scene()
    # Allow deep alpha-masked foliage card ray traversal in Cycles preview (prevents black overlap artifacts)
    bpy.context.scene.cycles.transparent_max_bounces = 32
    bpy.context.scene.cycles.max_bounces = 12

    bark_mat, foliage_mat = make_materials(preview_manifest)
    _, fol_obj = build_tree_geometry(bark_mat, foliage_mat, is_lod1=False)
    prop_lib.apply_foliage_sway_weights(
        fol_obj,
        z_min=105.0,
        z_max=440.0,
        radius_min=8.0,
        radius_max=80.0,
        power=1.35,
        max_weight=1.0,
    )
    add_trunk_collision()

    prop_lib.render_preview_sheet(
        PROP_DIR / "preview.png",
        panel_size=384,
        samples=16,
        show_collision_panel=True,
    )

    prop_lib.export_glb(PROP_DIR / "tree_slim.glb", include_collision=True)

    # --- LOD1 Build + Export (zero col_* nodes) ---
    prop_lib.reset_scene()
    bark_mat_1, foliage_mat_1 = make_materials(preview_manifest)
    build_tree_geometry(bark_mat_1, foliage_mat_1, is_lod1=True)
    prop_lib.export_glb(PROP_DIR / "tree_slim_lod1.glb", include_collision=False)

    print("Built tree_slim.glb, tree_slim_lod1.glb, and preview.png successfully.")


if __name__ == "__main__":
    main()
