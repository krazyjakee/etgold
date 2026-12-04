#!/usr/bin/env python3
"""Procedural Blender Python build script for Iron Valley prop `tree_round`.

Compact rounded European broadleaf / orchard tree (210x210x300u in id Tech 3 Z-up):
- Grounded flared root buttresses and sturdy slightly curved bark trunk (sunk to Z = -12u)
  splitting around Z = 86..96u into 5 angled primary limbs and secondary upper branches.
- Organic rounded crown of 24 overlapping scooped, outward-facing alpha-masked foliage cards
  mapped strictly to the upper leafy canopy region (v in [0.44, 0.96]) of `leaves_temperate1`
  so every card renders dense natural leaves with zero stray floating trunk bars.
- Merged into 2 render primitives (trunk + foliage) with 1 convex `col_wood_trunk` prism
  around the lower trunk (Z = 0..110u).
- Simplified LOD1 (~25% tris, simplified trunk + 6 tangential/crossed crown cards, zero `col_*`).

Usage:
    blender --background --python maps/iron_valley/props/tree_round/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/tree_round/textures.json
"""

from __future__ import annotations

import argparse
import math
import sys
from pathlib import Path
from typing import Sequence

import bmesh
import bpy
from mathutils import Matrix, Vector

PROP_DIR = Path(__file__).resolve().parent
REPO_ROOT = PROP_DIR
for candidate in [PROP_DIR, *PROP_DIR.parents, Path.cwd()]:
    if (candidate / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts").is_dir():
        REPO_ROOT = candidate
        break

sys.path.insert(0, str(REPO_ROOT / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts"))
import blender_prop_lib as prop_lib  # noqa: E402

PROP_NAME = PROP_DIR.name

# Exact fallback sRGB averages from HD/stock VFS extraction manifest
TRUNK_VFS = "models/mapobjects/tree_temperate_sd/trunk_temperate"
TRUNK_FALLBACK_SRGB = (0.1179, 0.0993, 0.0761)
LEAVES_VFS = "models/mapobjects/tree_temperate_sd/leaves_temperate1"
LEAVES_FALLBACK_SRGB = (0.1696, 0.1659, 0.1065)

# `leaves_temperate1` has a thick vertical trunk stem across v in [0.00, 0.42] and dense
# olive-green leaf sprays with natural transparent leaf tips across v in [0.44, 0.97].
LEAF_V_MIN = 0.44
LEAF_V_MAX = 0.97


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def _parallel_transport_frames(points: Sequence[Vector]) -> list[tuple[Vector, Vector, Vector]]:
    """Compute twist-free (tangent, normal, binormal) orthonormal frames along a 3D spine."""
    n_pts = len(points)
    tangents: list[Vector] = []
    for i in range(n_pts):
        if i == 0:
            t = points[1] - points[0]
        elif i == n_pts - 1:
            t = points[-1] - points[-2]
        else:
            t = points[i + 1] - points[i - 1]
        if t.length < 1e-6:
            t = Vector((0.0, 0.0, 1.0))
        else:
            t = t.normalized()
        tangents.append(t)

    t0 = tangents[0]
    ref = Vector((1.0, 0.0, 0.0)) if abs(t0.x) < 0.85 else Vector((0.0, 1.0, 0.0))
    n0 = (ref - t0 * ref.dot(t0)).normalized()
    b0 = t0.cross(n0).normalized()

    frames: list[tuple[Vector, Vector, Vector]] = [(t0, n0, b0)]
    prev_t, prev_n = t0, n0
    for i in range(1, n_pts):
        t = tangents[i]
        axis = prev_t.cross(t)
        if axis.length > 1e-6:
            angle = prev_t.angle(t)
            rot = Matrix.Rotation(angle, 3, axis.normalized())
            n = (rot @ prev_n).normalized()
        else:
            n = prev_n.copy()
        n = (n - t * n.dot(t)).normalized()
        b = t.cross(n).normalized()
        frames.append((t, n, b))
        prev_t, prev_n = t, n
    return frames


def add_tube_to_bmesh(
    bm: bmesh.BMesh,
    uv_layer,
    spine: Sequence[tuple[Vector, float]],
    *,
    segments: int = 8,
    uv_len_tile: float = 96.0,
    uv_circ_tiles: float = 1.0,
    cap_start: bool = False,
    cap_end: bool = True,
    flute_amp: float = 0.0,
    flute_lobes: int = 5,
    flute_phase: float = 0.0,
    flute_fade_rings: int = 2,
    v_offset: float = 0.0,
) -> None:
    """Append a smooth tapered cylindrical limb/trunk to `bm` with bark-aligned cylindrical UVs.

    `trunk_temperate` bark furrows run horizontally along U in texture space, so we map:
      u = arc_length / uv_len_tile   (furrows follow trunk/limb length)
      v = (seg / segments) * uv_circ_tiles
    """
    pts = [p for p, _ in spine]
    radii = [r for _, r in spine]
    frames = _parallel_transport_frames(pts)

    arc_lens = [0.0]
    for i in range(1, len(pts)):
        arc_lens.append(arc_lens[-1] + (pts[i] - pts[i - 1]).length)

    rings: list[list[bmesh.types.BMVert]] = []
    for r_idx, (pt, rad, (_, n_vec, b_vec)) in enumerate(zip(pts, radii, frames)):
        flute_weight = 0.0
        if flute_amp > 0.0 and r_idx < flute_fade_rings:
            flute_weight = 1.0 - (r_idx / float(max(1, flute_fade_rings)))
        ring: list[bmesh.types.BMVert] = []
        for s in range(segments):
            theta = (2.0 * math.pi * s) / segments
            r_local = rad * (1.0 + flute_amp * flute_weight * math.cos(flute_lobes * theta + flute_phase))
            co = pt + (n_vec * math.cos(theta) + b_vec * math.sin(theta)) * r_local
            ring.append(bm.verts.new(co))
        rings.append(ring)

    for i in range(len(rings) - 1):
        u0 = arc_lens[i] / uv_len_tile
        u1 = arc_lens[i + 1] / uv_len_tile
        r0 = rings[i]
        r1 = rings[i + 1]
        for s in range(segments):
            sn = (s + 1) % segments
            v0 = v_offset + (s / float(segments)) * uv_circ_tiles
            v1 = v_offset + ((s + 1) / float(segments)) * uv_circ_tiles
            verts = (r0[s], r0[sn], r1[sn], r1[s])
            try:
                f = bm.faces.new(verts)
            except ValueError:
                continue
            f.smooth = True
            uvs = ((u0, v0), (u0, v1), (u1, v1), (u1, v0))
            for loop, uv in zip(f.loops, uvs):
                loop[uv_layer].uv = uv

    if cap_start and len(rings[0]) >= 3:
        center_v = bm.verts.new(pts[0])
        r0 = rings[0]
        for s in range(segments):
            sn = (s + 1) % segments
            try:
                f = bm.faces.new((center_v, r0[sn], r0[s]))
                f.smooth = False
                for loop in f.loops:
                    loop[uv_layer].uv = (0.0, 0.5)
            except ValueError:
                pass

    if cap_end and len(rings[-1]) >= 3:
        center_v = bm.verts.new(pts[-1])
        rn = rings[-1]
        u_end = arc_lens[-1] / uv_len_tile
        for s in range(segments):
            sn = (s + 1) % segments
            try:
                f = bm.faces.new((center_v, rn[s], rn[sn]))
                f.smooth = True
                for loop in f.loops:
                    loop[uv_layer].uv = (u_end, 0.5)
            except ValueError:
                pass


def add_tangential_bough_card(
    bm: bmesh.BMesh,
    uv_layer,
    *,
    center: Vector,
    azimuth_deg: float,
    elev_deg: float,
    spin_deg: float,
    width: float,
    height: float,
    dome_bulge: float = 16.0,
    base_tuck: float = 18.0,
    flip_u: bool = False,
    v_min: float = LEAF_V_MIN,
    v_max: float = LEAF_V_MAX,
    grid_u: int = 2,
    grid_v: int = 2,
) -> None:
    """Append a curved, outward-facing foliage bough card tangent to the rounded crown shell.

    - The card's outward normal points along `(azimuth_deg, elev_deg)` so horizontal Front/Side
      and 3/4 cameras see full, lush leafy faces rather than thin edge-on shelves.
    - The bottom edge (`v = v_min`) tucks INWARD by `base_tuck` into the crown interior so the
      cropped bottom UV edge is hidden inside the canopy, while the belly (`v ~ 0.65`) bulges
      outward onto the rounded crown shell and the upper/side margins (`v = v_max, u = 0/1`)
      form natural feathery leaf-tip silhouettes.
    """
    az = math.radians(azimuth_deg)
    el = math.radians(elev_deg)
    sp = math.radians(spin_deg)

    # Outward surface normal on the crown sphere
    normal = Vector((math.cos(az) * math.cos(el), math.sin(az) * math.cos(el), math.sin(el))).normalized()
    # Horizontal tangent (right) and meridian tangent (up along crown shell)
    right = Vector((-math.sin(az), math.cos(az), 0.0)).normalized()
    up = right.cross(normal).normalized()

    # Optional slight organic roll around normal
    if abs(sp) > 1e-5:
        c, s = math.cos(sp), math.sin(sp)
        r_new = right * c + up * s
        u_new = -right * s + up * c
        right, up = r_new.normalized(), u_new.normalized()

    verts_grid: list[list[bmesh.types.BMVert]] = []
    uvs_grid: list[list[tuple[float, float]]] = []

    for iv in range(grid_v + 1):
        vt = iv / float(grid_v)  # 0 = tucked base, 1 = outer/upper leaf tips
        y_norm = (vt - 0.5) * 2.0  # -1 .. +1
        # Slightly narrower at tucked bottom edge, full lush width across belly and upper leaves
        w_scale = 0.72 + 0.28 * math.sin(vt * math.pi * 0.75)
        if vt > 0.65:
            w_scale = max(w_scale, 0.96)
        # Base tucks inward toward crown center; belly curves outward onto crown shell
        base_curve = -base_tuck * ((1.0 - vt) ** 2)
        vert_dome = dome_bulge * (1.0 - 0.75 * (y_norm * y_norm))

        row_v: list[bmesh.types.BMVert] = []
        row_uv: list[tuple[float, float]] = []
        for iu in range(grid_u + 1):
            ut = iu / float(grid_u)
            x_norm = (ut - 0.5) * 2.0  # -1 .. +1
            # Curve side edges smoothly back around the rounded crown
            horiz_curve = -(x_norm * x_norm) * (dome_bulge * 0.72)
            pos = (
                center
                + right * (x_norm * width * 0.5 * w_scale)
                + up * (y_norm * height * 0.5)
                + normal * (vert_dome + horiz_curve + base_curve)
            )
            row_v.append(bm.verts.new(pos))
            u_coord = (1.0 - ut) if flip_u else ut
            v_coord = v_min + vt * (v_max - v_min)
            row_uv.append((u_coord, v_coord))
        verts_grid.append(row_v)
        uvs_grid.append(row_uv)

    for iv in range(grid_v):
        for iu in range(grid_u):
            v00 = verts_grid[iv][iu]
            v10 = verts_grid[iv][iu + 1]
            v11 = verts_grid[iv + 1][iu + 1]
            v01 = verts_grid[iv + 1][iu]
            try:
                f = bm.faces.new((v00, v10, v11, v01))
            except ValueError:
                continue
            f.smooth = True
            uvs = (
                uvs_grid[iv][iu],
                uvs_grid[iv][iu + 1],
                uvs_grid[iv + 1][iu + 1],
                uvs_grid[iv + 1][iu],
            )
            for loop, uv in zip(f.loops, uvs):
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


def _trunk_center_at_z(z: float) -> Vector:
    """Gentle organic S-bend trunk centerline matching reference turnaround."""
    t = max(0.0, min(1.0, (z + 12.0) / 200.0))
    dx = 3.0 * math.sin(t * math.pi * 1.15) - 1.2 * t
    dy = -2.0 * math.sin(t * math.pi * 1.25) + 1.0 * t
    return Vector((dx, dy, z))


def build_wood_lod0(m_trunk: bpy.types.Material) -> bpy.types.Object:
    """Build merged LOD0 bark geometry: flared roots + curved trunk + 5 primary + upper limbs."""
    bm = bmesh.new()
    uv_layer = bm.loops.layers.uv.verify()

    # 1. Main trunk from sunk base (Z=-12) up to central crown leader (Z=186)
    trunk_specs = [
        (-12.0, 16.5),
        (0.0, 13.4),
        (22.0, 11.4),
        (54.0, 10.3),
        (86.0, 9.5),
        (118.0, 7.2),
        (150.0, 4.8),
        (186.0, 2.2),
    ]
    trunk_spine = [(_trunk_center_at_z(z), r) for z, r in trunk_specs]
    add_tube_to_bmesh(
        bm,
        uv_layer,
        trunk_spine,
        segments=10,
        uv_len_tile=92.0,
        uv_circ_tiles=1.5,
        cap_start=True,
        cap_end=True,
        flute_amp=0.14,
        flute_lobes=5,
        flute_phase=0.30,
        flute_fade_rings=3,
    )

    # 2. Five grounded root buttresses emerging smoothly from lower trunk and flaring to ground
    root_configs = [
        (16.0, 26.0, 27.0, 6.2),
        (88.0, 22.0, 24.5, 5.6),
        (160.0, 25.0, 26.5, 6.0),
        (234.0, 23.0, 25.5, 5.7),
        (306.0, 24.0, 26.0, 5.9),
    ]
    for idx, (az_deg, z_start, reach, r_base) in enumerate(root_configs):
        az = math.radians(az_deg)
        dir_xy = Vector((math.cos(az), math.sin(az), 0.0))
        c_top = _trunk_center_at_z(z_start)
        c_gnd = _trunk_center_at_z(0.0)
        spine = [
            (c_top + dir_xy * 2.5, r_base),
            (c_gnd + dir_xy * (reach * 0.44) + Vector((0.0, 0.0, 7.5)), r_base * 0.84),
            (c_gnd + dir_xy * (reach * 0.78) + Vector((0.0, 0.0, 1.0)), r_base * 0.56),
            (c_gnd + dir_xy * reach + Vector((0.0, 0.0, -3.5)), r_base * 0.24),
        ]
        add_tube_to_bmesh(
            bm,
            uv_layer,
            spine,
            segments=5,
            uv_len_tile=68.0,
            uv_circ_tiles=1.0,
            cap_start=False,
            cap_end=True,
            v_offset=idx * 0.19,
        )

    # 3. Five angled primary limbs splitting around Z = 86..96u, visible in V-fork under crown
    #    and terminating cleanly inside the mid-crown so bare sticks don't poke outside leaves.
    limb_configs = [
        # (az_deg, z_fork, reach_xy, z_end, r_base, curve_sway_deg)
        (18.0, 88.0, 50.0, 174.0, 5.8, 6.0),
        (92.0, 94.0, 48.0, 180.0, 5.5, -5.0),
        (164.0, 86.0, 52.0, 172.0, 6.0, 5.0),
        (236.0, 95.0, 49.0, 182.0, 5.5, -6.0),
        (308.0, 90.0, 50.0, 176.0, 5.6, 4.0),
    ]
    for idx, (az_deg, z_fork, reach, z_end, r_base, sway_deg) in enumerate(limb_configs):
        az0 = math.radians(az_deg)
        az1 = math.radians(az_deg + sway_deg)
        d0 = Vector((math.cos(az0), math.sin(az0), 0.0))
        d1 = Vector((math.cos(az1), math.sin(az1), 0.0))
        origin = _trunk_center_at_z(z_fork)
        dz = z_end - z_fork
        spine = [
            (origin + d0 * 2.0, r_base),
            (origin + d0 * (reach * 0.36) + Vector((0.0, 0.0, dz * 0.30)), r_base * 0.80),
            (origin + d0 * (reach * 0.72) + Vector((0.0, 0.0, dz * 0.66)), r_base * 0.58),
            (origin + d1 * reach + Vector((0.0, 0.0, dz)), r_base * 0.28),
        ]
        add_tube_to_bmesh(
            bm,
            uv_layer,
            spine,
            segments=6,
            uv_len_tile=78.0,
            uv_circ_tiles=1.0,
            cap_start=False,
            cap_end=True,
            v_offset=idx * 0.23,
        )

        # Fork a short visible secondary twig on alternating limbs under the crown edge
        if idx in (0, 2, 4):
            sub_az = math.radians(az_deg + (28.0 if idx != 2 else -28.0))
            ds = Vector((math.cos(sub_az), math.sin(sub_az), 0.0))
            sub_start = origin + d0 * (reach * 0.48) + Vector((0.0, 0.0, dz * 0.44))
            sub_spine = [
                (sub_start, r_base * 0.48),
                (sub_start + ds * 15.0 + Vector((0.0, 0.0, 18.0)), r_base * 0.32),
                (sub_start + ds * 26.0 + Vector((0.0, 0.0, 34.0)), r_base * 0.16),
            ]
            add_tube_to_bmesh(
                bm,
                uv_layer,
                sub_spine,
                segments=5,
                uv_len_tile=64.0,
                uv_circ_tiles=0.8,
                cap_start=False,
                cap_end=True,
                v_offset=0.41 + idx * 0.13,
            )

    # 4. Three upper secondary branches radiating from the central leader inside upper crown
    upper_configs = [
        (54.0, 134.0, 38.0, 212.0, 4.0),
        (188.0, 140.0, 36.0, 218.0, 3.8),
        (296.0, 136.0, 37.0, 216.0, 3.9),
    ]
    for idx, (az_deg, z_fork, reach, z_end, r_base) in enumerate(upper_configs):
        az = math.radians(az_deg)
        d = Vector((math.cos(az), math.sin(az), 0.0))
        origin = _trunk_center_at_z(z_fork)
        dz = z_end - z_fork
        spine = [
            (origin, r_base),
            (origin + d * (reach * 0.52) + Vector((0.0, 0.0, dz * 0.52)), r_base * 0.64),
            (origin + d * reach + Vector((0.0, 0.0, dz)), r_base * 0.26),
        ]
        add_tube_to_bmesh(
            bm,
            uv_layer,
            spine,
            segments=5,
            uv_len_tile=68.0,
            uv_circ_tiles=0.9,
            cap_start=False,
            cap_end=True,
            v_offset=0.17 * idx,
        )

    return _finalize_bmesh_object(f"{PROP_NAME}_trunk", bm, m_trunk)


def build_foliage_lod0(m_leaves: bpy.types.Material) -> bpy.types.Object:
    """Build merged LOD0 foliage crown: 24 curved outward-facing bough cards forming a lush
    compact rounded European orchard crown (diameter ~210u, height Z ~120..300u).
    """
    bm = bmesh.new()
    uv_layer = bm.loops.layers.uv.verify()

    crown_cx, crown_cy = 0.0, 0.0

    # Tier 1: Lower-Mid Equatorial Crown Ring (8 curved outward-facing cards)
    # Faces radially outward (+12..+18 deg elevation) so Front/Side/3/4 views see lush full
    # foliage walls wrapping smoothly around the rounded orchard crown (~210u diameter).
    tier1_specs = [
        # (az_deg, radius, z_center, elev_deg, spin_deg, width, height)
        (8.0, 80.0, 174.0, 13.0, 6.0, 114.0, 106.0),
        (53.0, 78.0, 178.0, 15.0, -7.0, 112.0, 104.0),
        (98.0, 81.0, 172.0, 11.0, 5.0, 114.0, 106.0),
        (143.0, 79.0, 176.0, 14.0, -6.0, 112.0, 104.0),
        (188.0, 81.0, 173.0, 12.0, 7.0, 114.0, 106.0),
        (233.0, 78.0, 177.0, 15.0, -5.0, 112.0, 104.0),
        (278.0, 80.0, 174.0, 13.0, 6.0, 114.0, 106.0),
        (323.0, 79.0, 176.0, 14.0, -7.0, 112.0, 104.0),
    ]
    for i, (az, r, zc, elev, spin, w, h) in enumerate(tier1_specs):
        rad = math.radians(az)
        center = Vector((crown_cx + math.cos(rad) * r, crown_cy + math.sin(rad) * r, zc))
        add_tangential_bough_card(
            bm,
            uv_layer,
            center=center,
            azimuth_deg=az,
            elev_deg=elev,
            spin_deg=spin,
            width=w,
            height=h,
            dome_bulge=19.0,
            base_tuck=18.0,
            flip_u=(i % 2 == 1),
        )

    # Tier 2: Upper-Mid Rounded Shoulder Ring (7 cards, staggered azimuths)
    # Curves continuously into the upper dome without any pinch seam (Z ~190..280u).
    tier2_specs = [
        (30.0, 64.0, 224.0, 34.0, -8.0, 110.0, 100.0),
        (82.0, 62.0, 228.0, 36.0, 7.0, 108.0, 98.0),
        (134.0, 65.0, 222.0, 32.0, -6.0, 110.0, 100.0),
        (186.0, 63.0, 226.0, 35.0, 8.0, 108.0, 99.0),
        (238.0, 64.0, 224.0, 33.0, -7.0, 110.0, 100.0),
        (290.0, 62.0, 228.0, 36.0, 6.0, 108.0, 98.0),
        (340.0, 64.0, 223.0, 34.0, -6.0, 110.0, 100.0),
    ]
    for i, (az, r, zc, elev, spin, w, h) in enumerate(tier2_specs):
        rad = math.radians(az)
        center = Vector((crown_cx + math.cos(rad) * r, crown_cy + math.sin(rad) * r, zc))
        add_tangential_bough_card(
            bm,
            uv_layer,
            center=center,
            azimuth_deg=az,
            elev_deg=elev,
            spin_deg=spin,
            width=w,
            height=h,
            dome_bulge=18.0,
            base_tuck=16.0,
            flip_u=(i % 2 == 0),
        )

    # Tier 3: Rounded Upper Crown Dome (5 steeply arched cards blending cleanly up to Z ~298u)
    tier3_specs = [
        (18.0, 34.0, 264.0, 52.0, 9.0, 102.0, 98.0),
        (90.0, 32.0, 267.0, 54.0, -8.0, 100.0, 96.0),
        (162.0, 34.0, 263.0, 51.0, 7.0, 102.0, 98.0),
        (234.0, 33.0, 266.0, 53.0, -9.0, 101.0, 97.0),
        (306.0, 32.0, 265.0, 52.0, 8.0, 100.0, 96.0),
    ]
    for i, (az, r, zc, elev, spin, w, h) in enumerate(tier3_specs):
        rad = math.radians(az)
        center = Vector((crown_cx + math.cos(rad) * r, crown_cy + math.sin(rad) * r, zc))
        add_tangential_bough_card(
            bm,
            uv_layer,
            center=center,
            azimuth_deg=az,
            elev_deg=elev,
            spin_deg=spin,
            width=w,
            height=h,
            dome_bulge=17.0,
            base_tuck=14.0,
            flip_u=(i % 2 == 1),
        )

    # Tier 4: Crown Apex Crest + Interior Volume & Underside Fill (4 cards)
    # Two crossed upright-arched inner crown cards fill the upper dome smoothly without poking out,
    # while two lower-underside clusters close the belly around the limb forks.
    core_specs = [
        # (az_deg, radius, z_center, elev_deg, spin_deg, width, height, bulge, tuck, flip_u)
        (40.0, 8.0, 238.0, 24.0, 10.0, 114.0, 96.0, 12.0, 10.0, False),
        (130.0, 8.0, 240.0, 24.0, -10.0, 114.0, 96.0, 12.0, 10.0, True),
        (20.0, 34.0, 156.0, -30.0, 8.0, 114.0, 96.0, 12.0, 14.0, True),
        (200.0, 34.0, 156.0, -30.0, -8.0, 114.0, 96.0, 12.0, 14.0, False),
    ]
    for az, r, zc, elev, spin, w, h, bulge, tuck, flip_u in core_specs:
        rad = math.radians(az)
        center = Vector((crown_cx + math.cos(rad) * r, crown_cy + math.sin(rad) * r, zc))
        add_tangential_bough_card(
            bm,
            uv_layer,
            center=center,
            azimuth_deg=az,
            elev_deg=elev,
            spin_deg=spin,
            width=w,
            height=h,
            dome_bulge=bulge,
            base_tuck=tuck,
            flip_u=flip_u,
        )

    return _finalize_bmesh_object(f"{PROP_NAME}_foliage", bm, m_leaves)


def build_collision_lod0() -> bpy.types.Object:
    """Create 1 convex octagonal `col_wood_trunk` prism around lower trunk (Z = 0..110u)."""
    pts: list[tuple[float, float, float]] = []
    segs = 8
    c_bot = _trunk_center_at_z(0.0)
    c_top = _trunk_center_at_z(110.0)
    r_bot = 13.5
    r_top = 10.0
    for i in range(segs):
        theta = (2.0 * math.pi * i) / segs
        cx, cy = math.cos(theta), math.sin(theta)
        pts.append((c_bot.x + cx * r_bot, c_bot.y + cy * r_bot, 0.0))
        pts.append((c_top.x + cx * r_top, c_top.y + cy * r_top, 110.0))
    return prop_lib.add_col_hull("trunk", pts, surface="wood")


def build_lod1(m_trunk: bpy.types.Material, m_leaves: bpy.types.Material) -> None:
    """Build simplified LOD1 (~22-25% tris): simplified trunk + 6 crown cards, zero col_*."""
    bm_wood = bmesh.new()
    uv_wood = bm_wood.loops.layers.uv.verify()

    trunk_specs = [
        (-12.0, 15.5),
        (16.0, 11.8),
        (88.0, 9.2),
        (180.0, 3.0),
    ]
    add_tube_to_bmesh(
        bm_wood,
        uv_wood,
        [(_trunk_center_at_z(z), r) for z, r in trunk_specs],
        segments=6,
        uv_len_tile=92.0,
        uv_circ_tiles=1.5,
        cap_start=True,
        cap_end=True,
    )

    for idx, az_deg in enumerate((25.0, 115.0, 205.0, 295.0)):
        az = math.radians(az_deg)
        d = Vector((math.cos(az), math.sin(az), 0.0))
        origin = _trunk_center_at_z(90.0)
        spine = [
            (origin + d * 2.0, 5.2),
            (origin + d * 28.0 + Vector((0.0, 0.0, 42.0)), 3.2),
            (origin + d * 48.0 + Vector((0.0, 0.0, 78.0)), 1.6),
        ]
        add_tube_to_bmesh(
            bm_wood,
            uv_wood,
            spine,
            segments=4,
            uv_len_tile=78.0,
            uv_circ_tiles=1.0,
            cap_start=False,
            cap_end=True,
            v_offset=idx * 0.25,
        )

    _finalize_bmesh_object(f"{PROP_NAME}_trunk_lod1", bm_wood, m_trunk)

    # 6 outward-facing tangential/domed crown cards (4 wrap-around sides + 2 upper dome caps)
    bm_leaf = bmesh.new()
    uv_leaf = bm_leaf.loops.layers.uv.verify()

    lod1_cards = [
        # (az_deg, radius, z_center, elev_deg, spin_deg, width, height, bulge, tuck, flip_u)
        (0.0, 74.0, 192.0, 20.0, 5.0, 156.0, 148.0, 24.0, 16.0, False),
        (90.0, 74.0, 194.0, 20.0, -5.0, 156.0, 148.0, 24.0, 16.0, True),
        (180.0, 74.0, 192.0, 20.0, 5.0, 156.0, 148.0, 24.0, 16.0, False),
        (270.0, 74.0, 194.0, 20.0, -5.0, 156.0, 148.0, 24.0, 16.0, True),
        (45.0, 22.0, 254.0, 48.0, 8.0, 138.0, 126.0, 20.0, 12.0, False),
        (225.0, 22.0, 254.0, 48.0, -8.0, 138.0, 126.0, 20.0, 12.0, True),
    ]
    for az, r, zc, elev, spin, w, h, bulge, tuck, flip_u in lod1_cards:
        rad = math.radians(az)
        center = Vector((math.cos(rad) * r, math.sin(rad) * r, zc))
        add_tangential_bough_card(
            bm_leaf,
            uv_leaf,
            center=center,
            azimuth_deg=az,
            elev_deg=elev,
            spin_deg=spin,
            width=w,
            height=h,
            dome_bulge=bulge,
            base_tuck=tuck,
            flip_u=flip_u,
            grid_u=2,
            grid_v=2,
        )

    _finalize_bmesh_object(f"{PROP_NAME}_foliage_lod1", bm_leaf, m_leaves)


def make_materials(preview_manifest: dict[str, dict]) -> tuple[bpy.types.Material, bpy.types.Material]:
    m_trunk = prop_lib.make_vfs_material(
        TRUNK_VFS,
        fallback_srgb=TRUNK_FALLBACK_SRGB,
        roughness=0.92,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_leaves = prop_lib.make_vfs_material(
        LEAVES_VFS,
        fallback_srgb=LEAVES_FALLBACK_SRGB,
        roughness=0.86,
        metallic=0.0,
        alpha_mode="MASK",
        double_sided=True,
        preview_manifest=preview_manifest,
    )
    return m_trunk, m_leaves


def build_geometry(preview_manifest: dict[str, dict], *, lod1: bool = False) -> None:
    prop_lib.reset_scene()
    m_trunk, m_leaves = make_materials(preview_manifest)
    if not lod1:
        build_wood_lod0(m_trunk)
        fol_obj = build_foliage_lod0(m_leaves)
        prop_lib.apply_foliage_sway_weights(
            fol_obj,
            z_min=90.0,
            z_max=300.0,
            radius_min=12.0,
            radius_max=105.0,
            power=1.4,
            max_weight=0.90,
        )
        build_collision_lod0()
    else:
        build_lod1(m_trunk, m_leaves)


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
