#!/usr/bin/env python3
"""Procedural Blender Python build script for Iron Valley prop: rock_slab.

Low, wide stratified Central European granite rock slab / tactical infantry cover
outcrop (~300x192x92u in id Tech 3 Z-up, base skirt sunk to Z = -8u, top shelf
peaking at Z = +84u).

Usage:
    blender --background --python maps/iron_valley/props/rock_slab/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/rock_slab/textures.json
"""

from __future__ import annotations

import argparse
import sys
from pathlib import Path
from typing import Sequence

import bmesh
import bpy

PROP_DIR = Path(__file__).resolve().parent
REPO_ROOT = PROP_DIR
for candidate in [PROP_DIR, *PROP_DIR.parents, Path.cwd()]:
    if (candidate / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts").is_dir():
        REPO_ROOT = candidate
        break

sys.path.insert(0, str(REPO_ROOT / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts"))
import blender_prop_lib as prop_lib  # noqa: E402

PROP_NAME = PROP_DIR.name

VFS_ROCK = "models/mapobjects/rocks_sd/rock_temperate2"
ROCK_FALLBACK_SRGB = (0.2485, 0.2299, 0.1898)
BASE_Z = -8.0


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def _poly_centroid(pts_xy: Sequence[tuple[float, float]]) -> tuple[float, float]:
    n = max(1, len(pts_xy))
    return (sum(p[0] for p in pts_xy) / n, sum(p[1] for p in pts_xy) / n)


def _scale_ring(
    pts_xy: Sequence[tuple[float, float]],
    cx: float,
    cy: float,
    scale: float,
    *,
    per_vert_scale: Sequence[float] | None = None,
) -> list[tuple[float, float]]:
    out: list[tuple[float, float]] = []
    for i, (x, y) in enumerate(pts_xy):
        s = scale * (per_vert_scale[i] if per_vert_scale is not None else 1.0)
        out.append((cx + (x - cx) * s, cy + (y - cy) * s))
    return out


def _plane_z(
    x: float,
    y: float,
    cx: float,
    cy: float,
    z_center: float,
    tilt_x: float,
    tilt_y: float,
) -> float:
    return z_center + (x - cx) * tilt_x + (y - cy) * tilt_y


def add_stratum_slab(
    bm: bmesh.BMesh,
    ring_xy: Sequence[tuple[float, float]],
    *,
    z_bot: float,
    z_top: float,
    tilt_x: float = -0.055,
    tilt_y: float = 0.035,
    bot_scale: float = 0.99,
    lip_scale: float = 1.02,
    top_scale: float = 0.94,
    bevel_h: float = 4.2,
    use_bevel: bool = True,
    z_jitter: Sequence[float] | None = None,
    bot_jitter: Sequence[float] | None = None,
    lip_jitter: Sequence[float] | None = None,
    top_ridge_points: Sequence[tuple[float, float, float]] | None = None,
    cap_bottom: bool = False,
) -> None:
    """Append a faceted, tilted-strata granite slab into `bm` (all triangles)."""
    n = len(ring_xy)
    assert n >= 4
    cx, cy = _poly_centroid(ring_xy)

    bot_xy = _scale_ring(ring_xy, cx, cy, bot_scale, per_vert_scale=bot_jitter)
    lip_xy = _scale_ring(ring_xy, cx, cy, lip_scale, per_vert_scale=lip_jitter)
    top_xy = _scale_ring(ring_xy, cx, cy, top_scale)

    def _zj(i: int) -> float:
        return z_jitter[i] if z_jitter is not None else 0.0

    # Bottom ring: anchored flat at BASE_Z if grounded, else follows deeper bedding plane
    bot_verts = []
    for i, (x, y) in enumerate(bot_xy):
        if z_bot <= BASE_Z + 0.01:
            zb = BASE_Z
        else:
            zb = _plane_z(x, y, cx, cy, z_bot, tilt_x * 0.70, tilt_y * 0.70)
        bot_verts.append(bm.verts.new((x, y, zb)))

    top_verts = []
    for i, (x, y) in enumerate(top_xy):
        zt = _plane_z(x, y, cx, cy, z_top, tilt_x, tilt_y) + _zj(i)
        top_verts.append(bm.verts.new((x, y, zt)))

    if use_bevel and bevel_h > 0.5:
        lip_verts = []
        for i, (x, y) in enumerate(lip_xy):
            zt = _plane_z(x, y, cx, cy, z_top, tilt_x, tilt_y) + _zj(i)
            zl = max(bot_verts[i].co.z + 2.0, zt - bevel_h)
            lip_verts.append(bm.verts.new((x, y, zl)))
        rings = [bot_verts, lip_verts, top_verts]
    else:
        rings = [bot_verts, top_verts]

    # Stitch side quads as crisp alternating triangles (faceted fracture planes)
    for r_idx in range(len(rings) - 1):
        r0 = rings[r_idx]
        r1 = rings[r_idx + 1]
        for i in range(n):
            j = (i + 1) % n
            v00, v01 = r0[i], r0[j]
            v10, v11 = r1[i], r1[j]
            if (i + r_idx) % 2 == 0:
                bm.faces.new((v00, v01, v11))
                bm.faces.new((v00, v11, v10))
            else:
                bm.faces.new((v00, v01, v10))
                bm.faces.new((v01, v11, v10))

    # Top cap: fan around 1 center or 2 interior fracture-ridge vertices for weathered top planes
    if top_ridge_points and len(top_ridge_points) == 2:
        p0, p1 = top_ridge_points
        rv0 = bm.verts.new((p0[0], p0[1], _plane_z(p0[0], p0[1], cx, cy, z_top, tilt_x, tilt_y) + p0[2]))
        rv1 = bm.verts.new((p1[0], p1[1], _plane_z(p1[0], p1[1], cx, cy, z_top, tilt_x, tilt_y) + p1[2]))
        mid_x = 0.5 * (p0[0] + p1[0])
        mid_y = 0.5 * (p0[1] + p1[1])
        dx, dy = p1[0] - p0[0], p1[1] - p0[1]
        sides = [((top_xy[k][0] - mid_x) * dx + (top_xy[k][1] - mid_y) * dy) >= 0.0 for k in range(n)]

        transitions = sum(1 for i in range(n) if sides[i] != sides[(i + 1) % n])
        if transitions == 2:
            for i in range(n):
                j = (i + 1) % n
                if sides[i] == sides[j]:
                    hub = rv1 if sides[i] else rv0
                    bm.faces.new((top_verts[i], top_verts[j], hub))
                else:
                    if not sides[i] and sides[j]:
                        bm.faces.new((top_verts[i], top_verts[j], rv1))
                        bm.faces.new((top_verts[i], rv1, rv0))
                    else:
                        bm.faces.new((top_verts[i], top_verts[j], rv0))
                        bm.faces.new((top_verts[i], rv0, rv1))
        else:
            bm.verts.remove(rv1)
            for i in range(n):
                j = (i + 1) % n
                bm.faces.new((top_verts[i], top_verts[j], rv0))
    elif top_ridge_points and len(top_ridge_points) == 1:
        p0 = top_ridge_points[0]
        rv0 = bm.verts.new((p0[0], p0[1], _plane_z(p0[0], p0[1], cx, cy, z_top, tilt_x, tilt_y) + p0[2]))
        for i in range(n):
            j = (i + 1) % n
            bm.faces.new((top_verts[i], top_verts[j], rv0))
    else:
        rv = bm.verts.new((cx, cy, z_top + 1.0))
        for i in range(n):
            j = (i + 1) % n
            bm.faces.new((top_verts[i], top_verts[j], rv))

    if cap_bottom:
        bv = bm.verts.new((cx, cy, BASE_Z if z_bot <= BASE_Z + 0.01 else z_bot))
        for i in range(n):
            j = (i + 1) % n
            bm.faces.new((bot_verts[j], bot_verts[i], bv))


def _clamp_mesh_bounds(bm: bmesh.BMesh, max_x: float, max_y: float, min_z: float, max_z: float) -> None:
    """Keep all vertices cleanly inside target footprint and exact ground skirt / peak height."""
    for v in bm.verts:
        v.co.x = max(-max_x, min(max_x, v.co.x))
        v.co.y = max(-max_y, min(max_y, v.co.y))
        v.co.z = max(min_z, min(max_z, v.co.z))


def _finalize_rock_mesh(
    name: str,
    bm: bmesh.BMesh,
    material: bpy.types.Material,
    *,
    units_per_tile: float = 128.0,
) -> bpy.types.Object:
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    # Crisp flat-shaded fracture facets (authentic 2003 W:ET rock look)
    for f in bm.faces:
        f.smooth = False
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(material)
    prop_lib.apply_box_uv(obj, units_per_tile=units_per_tile)
    return obj


def _build_lod0_bmesh() -> bmesh.BMesh:
    """Build the stratified, interlocking granite rock slab outcrop (~500-580 render tris)."""
    bm = bmesh.new()

    # 1. Grounded base bedrock plinth / skirt (full 300x192u footprint, sunk to Z = -8u)
    base_ring = [
        (-146.0, -54.0),
        (-92.0, -90.0),
        (-14.0, -94.0),
        (22.0, -72.0),   # Prominent front fracture cleft
        (88.0, -84.0),
        (146.0, -36.0),
        (148.0, 26.0),
        (106.0, 78.0),
        (38.0, 92.0),
        (-36.0, 94.0),
        (-108.0, 82.0),
        (-148.0, 24.0),
    ]
    add_stratum_slab(
        bm,
        base_ring,
        z_bot=BASE_Z,
        z_top=24.0,
        tilt_x=-0.045,
        tilt_y=0.032,
        bot_scale=1.02,
        lip_scale=1.00,
        top_scale=0.95,
        bevel_h=4.0,
        use_bevel=True,
        z_jitter=[1.8, -1.6, 0.4, -3.2, -1.2, -2.6, -1.4, 1.4, 2.6, 2.0, 2.4, 1.6],
        lip_jitter=[1.01, 1.02, 1.01, 0.95, 1.02, 1.01, 1.01, 1.01, 1.01, 1.01, 1.01, 1.01],
        top_ridge_points=[(-42.0, 6.0, 1.6), (58.0, -8.0, -0.4)],
        cap_bottom=True,
    )

    # 2. Lower-Mid West/Center Main Stratum (thick tilted granite block on -X massif)
    mid_west_1 = [
        (-142.0, -42.0),
        (-96.0, -80.0),
        (-24.0, -86.0),
        (16.0, -64.0),
        (36.0, -24.0),
        (46.0, 34.0),
        (20.0, 84.0),
        (-44.0, 88.0),
        (-108.0, 74.0),
        (-144.0, 16.0),
    ]
    add_stratum_slab(
        bm,
        mid_west_1,
        z_bot=4.0,
        z_top=43.0,
        tilt_x=-0.058,
        tilt_y=0.042,
        bot_scale=0.98,
        lip_scale=1.022,
        top_scale=0.945,
        bevel_h=4.6,
        use_bevel=True,
        z_jitter=[1.6, -2.0, -1.0, -3.2, -1.6, 0.8, 2.6, 2.2, 2.6, 1.6],
        bot_jitter=[1.01, 0.99, 0.98, 0.96, 1.00, 1.01, 1.02, 1.01, 1.00, 1.01],
        lip_jitter=[1.02, 1.03, 1.01, 0.97, 1.02, 1.01, 1.02, 1.02, 1.01, 1.02],
        top_ridge_points=[(-70.0, 12.0, 2.2), (2.0, -6.0, 0.4)],
    )

    # 3. Lower-Mid East Projecting Terrace (+X shoulder tier 1 across fracture cleft, skewed toward -Y)
    mid_east_1 = [
        (16.0, -72.0),
        (76.0, -76.0),
        (134.0, -40.0),
        (136.0, 14.0),
        (94.0, 62.0),
        (38.0, 68.0),
        (4.0, 40.0),
        (2.0, -26.0),
    ]
    add_stratum_slab(
        bm,
        mid_east_1,
        z_bot=2.0,
        z_top=35.0,
        tilt_x=-0.072,
        tilt_y=0.036,
        bot_scale=0.97,
        lip_scale=1.025,
        top_scale=0.94,
        bevel_h=4.0,
        use_bevel=True,
        z_jitter=[-1.6, -2.6, -3.4, -1.8, 1.2, 2.2, 1.4, -0.6],
        lip_jitter=[0.99, 1.03, 1.02, 1.02, 1.01, 1.01, 1.00, 0.98],
        top_ridge_points=[(44.0, 4.0, 1.6), (102.0, -14.0, -0.8)],
    )

    # 4. Upper-Mid West/Center Main Stratum (bold overhanging cover ledge, skewed slightly north)
    mid_west_2 = [
        (-130.0, -32.0),
        (-84.0, -68.0),
        (-18.0, -74.0),
        (20.0, -50.0),
        (36.0, -10.0),
        (34.0, 40.0),
        (8.0, 78.0),
        (-52.0, 78.0),
        (-104.0, 64.0),
        (-134.0, 14.0),
    ]
    add_stratum_slab(
        bm,
        mid_west_2,
        z_bot=24.0,
        z_top=61.0,
        tilt_x=-0.062,
        tilt_y=0.044,
        bot_scale=0.97,
        lip_scale=1.024,
        top_scale=0.94,
        bevel_h=4.8,
        use_bevel=True,
        z_jitter=[1.6, -1.8, -1.2, -3.2, -1.8, 0.8, 2.6, 2.4, 2.0, 1.4],
        bot_jitter=[1.00, 0.98, 0.98, 0.96, 1.00, 1.01, 1.02, 1.02, 1.00, 1.00],
        lip_jitter=[1.02, 1.03, 1.02, 0.98, 1.02, 1.01, 1.02, 1.02, 1.01, 1.02],
        top_ridge_points=[(-68.0, 16.0, 2.4), (-2.0, -4.0, 0.8)],
    )

    # 5. Mid East Cascading Ledge (+X asymmetric angular shelf stepping toward -Y)
    mid_east_2 = [
        (12.0, -58.0),
        (68.0, -60.0),
        (114.0, -24.0),
        (106.0, 18.0),
        (68.0, 50.0),
        (22.0, 54.0),
        (-4.0, 28.0),
        (-4.0, -20.0),
    ]
    add_stratum_slab(
        bm,
        mid_east_2,
        z_bot=18.0,
        z_top=51.0,
        tilt_x=-0.082,
        tilt_y=0.046,
        bot_scale=0.96,
        lip_scale=1.025,
        top_scale=0.935,
        bevel_h=4.2,
        use_bevel=True,
        z_jitter=[-1.4, -2.4, -3.2, -1.2, 1.6, 2.2, 1.4, -0.4],
        lip_jitter=[0.99, 1.03, 1.02, 1.01, 1.01, 1.01, 1.00, 0.99],
        top_ridge_points=[(38.0, 4.0, 1.8), (84.0, -10.0, -0.6)],
    )

    # 6. Upper East Stepped Shelf (sharp projecting wedge stepping down from crown)
    upper_east = [
        (-4.0, -44.0),
        (46.0, -46.0),
        (82.0, -16.0),
        (72.0, 24.0),
        (40.0, 48.0),
        (-2.0, 46.0),
        (-22.0, 18.0),
        (-20.0, -18.0),
    ]
    add_stratum_slab(
        bm,
        upper_east,
        z_bot=34.0,
        z_top=66.5,
        tilt_x=-0.085,
        tilt_y=0.044,
        bot_scale=0.96,
        lip_scale=1.022,
        top_scale=0.935,
        bevel_h=3.8,
        use_bevel=True,
        z_jitter=[-1.2, -2.4, -2.8, -0.8, 1.8, 2.0, 1.4, -0.4],
        top_ridge_points=[(20.0, 4.0, 1.8), (54.0, -8.0, 0.0)],
    )

    # 7. Hero Crown Table Slab (broad angular weathered granite shelf with crisp (+X, -Y) prow)
    crown_ring = [
        (-112.0, -20.0),
        (-72.0, -52.0),
        (-12.0, -58.0),
        (36.0, -44.0),   # Crisp angular granite prow matching reference.png
        (50.0, -6.0),
        (34.0, 38.0),
        (-10.0, 62.0),
        (-66.0, 62.0),
        (-104.0, 44.0),
        (-118.0, 10.0),
    ]
    add_stratum_slab(
        bm,
        crown_ring,
        z_bot=48.0,
        z_top=79.5,
        tilt_x=-0.048,
        tilt_y=0.036,
        bot_scale=0.97,
        lip_scale=1.02,
        top_scale=0.945,
        bevel_h=4.2,
        use_bevel=True,
        z_jitter=[1.0, -2.0, -1.4, -2.6, -2.0, 0.8, 2.4, 2.8, 2.0, 1.4],
        bot_jitter=[1.00, 0.99, 0.98, 0.97, 0.99, 1.01, 1.02, 1.02, 1.01, 1.00],
        lip_jitter=[1.02, 1.02, 1.02, 1.03, 1.02, 1.01, 1.02, 1.02, 1.01, 1.01],
        top_ridge_points=[(-62.0, 18.0, 2.8), (12.0, -10.0, 1.0)],
    )

    # 8. Front-West Stepped Lower Ledge (-Y foreground waist-low outcrop shelf)
    front_ledge = [
        (-116.0, -80.0),
        (-56.0, -95.0),
        (6.0, -88.0),
        (16.0, -58.0),
        (-14.0, -40.0),
        (-78.0, -38.0),
        (-120.0, -50.0),
    ]
    add_stratum_slab(
        bm,
        front_ledge,
        z_bot=BASE_Z,
        z_top=30.0,
        tilt_x=-0.044,
        tilt_y=0.052,
        bot_scale=1.015,
        lip_scale=1.02,
        top_scale=0.945,
        bevel_h=3.6,
        use_bevel=True,
        z_jitter=[-1.2, -2.0, -1.6, -0.4, 1.4, 1.6, 0.4],
        top_ridge_points=[(-56.0, -68.0, 1.4)],
        cap_bottom=False,
    )

    # 9. Rear-North Steep Fractured Cliff Buttress (+Y rugged vertical-ish face, breaks side-view stairs!)
    rear_buttress = [
        (-98.0, 44.0),
        (-22.0, 38.0),
        (58.0, 34.0),
        (98.0, 56.0),
        (52.0, 88.0),
        (-36.0, 95.0),
        (-102.0, 80.0),
    ]
    add_stratum_slab(
        bm,
        rear_buttress,
        z_bot=BASE_Z,
        z_top=62.0,
        tilt_x=-0.085,
        tilt_y=-0.068,
        bot_scale=1.015,
        lip_scale=1.02,
        top_scale=0.94,
        bevel_h=4.6,
        use_bevel=True,
        z_jitter=[2.0, 1.4, -1.2, -4.5, -2.2, 1.2, 1.6],
        top_ridge_points=[(-18.0, 68.0, 2.4)],
        cap_bottom=False,
    )

    # 10. West Steep Fractured Shoulder (-X broken granite face)
    west_buttress = [
        (-149.0, -28.0),
        (-112.0, -54.0),
        (-82.0, -30.0),
        (-80.0, 36.0),
        (-112.0, 60.0),
        (-149.0, 24.0),
    ]
    add_stratum_slab(
        bm,
        west_buttress,
        z_bot=BASE_Z,
        z_top=55.0,
        tilt_x=0.088,
        tilt_y=0.032,
        bot_scale=1.01,
        lip_scale=1.02,
        top_scale=0.94,
        bevel_h=4.0,
        use_bevel=True,
        z_jitter=[-1.8, 0.4, 2.0, 2.2, 1.0, -1.4],
        top_ridge_points=[(-116.0, 4.0, 2.0)],
        cap_bottom=False,
    )

    # 11. East Cascading Toe Slab (+X low fractured shelf)
    east_toe = [
        (74.0, -60.0),
        (134.0, -42.0),
        (149.0, -4.0),
        (134.0, 38.0),
        (88.0, 58.0),
        (64.0, 24.0),
        (64.0, -26.0),
    ]
    add_stratum_slab(
        bm,
        east_toe,
        z_bot=BASE_Z,
        z_top=18.5,
        tilt_x=-0.068,
        tilt_y=0.025,
        bot_scale=1.01,
        lip_scale=1.015,
        top_scale=0.94,
        bevel_h=3.2,
        use_bevel=True,
        z_jitter=[1.0, -1.6, -2.4, -1.2, 0.8, 1.4, 1.0],
        top_ridge_points=[(106.0, -4.0, 1.0)],
        cap_bottom=False,
    )

    _clamp_mesh_bounds(bm, 150.0, 96.0, BASE_Z, 84.0)
    return bm


def _build_lod1_bmesh() -> bmesh.BMesh:
    """Build the simplified angular granite outcrop shell (~120-140 tris, zero col_*)."""
    bm = bmesh.new()

    # 1. Grounded base rock body (matches full 300x192u silhouette)
    base_ring = [
        (-148.0, -46.0),
        (-86.0, -92.0),
        (10.0, -94.0),
        (102.0, -78.0),
        (150.0, -20.0),
        (144.0, 36.0),
        (82.0, 84.0),
        (-28.0, 96.0),
        (-112.0, 80.0),
        (-150.0, 22.0),
    ]
    add_stratum_slab(
        bm,
        base_ring,
        z_bot=BASE_Z,
        z_top=35.0,
        tilt_x=-0.065,
        tilt_y=0.032,
        bot_scale=1.00,
        lip_scale=1.00,
        top_scale=0.91,
        use_bevel=False,
        z_jitter=[1.4, -1.6, -1.2, -2.8, -3.6, -2.0, 1.4, 2.4, 2.0, 1.6],
        top_ridge_points=[(-35.0, 4.0, 1.6), (65.0, -8.0, -1.2)],
        cap_bottom=True,
    )

    # 2. Mid stepped massif + east shoulder
    mid_ring = [
        (-134.0, -34.0),
        (-78.0, -72.0),
        (14.0, -68.0),
        (104.0, -44.0),
        (114.0, 14.0),
        (66.0, 62.0),
        (-36.0, 80.0),
        (-108.0, 64.0),
        (-138.0, 14.0),
    ]
    add_stratum_slab(
        bm,
        mid_ring,
        z_bot=18.0,
        z_top=59.0,
        tilt_x=-0.078,
        tilt_y=0.038,
        bot_scale=0.96,
        lip_scale=1.00,
        top_scale=0.91,
        use_bevel=False,
        z_jitter=[1.4, -1.6, -2.0, -3.4, -2.4, 1.4, 2.4, 1.8, 1.4],
        top_ridge_points=[(-50.0, 8.0, 2.0), (46.0, -6.0, -0.6)],
        cap_bottom=False,
    )

    # 3. Upper weathered crown plateau (peaking at Z = 84u)
    crown_ring = [
        (-114.0, -20.0),
        (-68.0, -54.0),
        (28.0, -46.0),
        (64.0, -10.0),
        (44.0, 38.0),
        (-16.0, 62.0),
        (-90.0, 52.0),
        (-118.0, 12.0),
    ]
    add_stratum_slab(
        bm,
        crown_ring,
        z_bot=46.0,
        z_top=79.5,
        tilt_x=-0.055,
        tilt_y=0.036,
        bot_scale=0.96,
        lip_scale=1.00,
        top_scale=0.91,
        use_bevel=False,
        z_jitter=[1.0, -1.8, -2.4, -2.6, 0.8, 2.4, 2.0, 1.4],
        top_ridge_points=[(-56.0, 14.0, 2.6), (12.0, -8.0, 0.8)],
        cap_bottom=False,
    )

    # 4. Rear-north angular cliff flank (preserves steep +Y profile at LOD1 distance)
    rear_flank = [
        (-92.0, 46.0),
        (48.0, 42.0),
        (92.0, 60.0),
        (40.0, 88.0),
        (-36.0, 95.0),
        (-96.0, 78.0),
    ]
    add_stratum_slab(
        bm,
        rear_flank,
        z_bot=BASE_Z,
        z_top=60.0,
        tilt_x=-0.080,
        tilt_y=-0.060,
        bot_scale=1.00,
        lip_scale=1.00,
        top_scale=0.92,
        use_bevel=False,
        z_jitter=[1.6, -1.2, -4.0, -2.0, 1.4, 1.6],
        top_ridge_points=[(-18.0, 68.0, 2.0)],
        cap_bottom=False,
    )

    _clamp_mesh_bounds(bm, 150.0, 96.0, BASE_Z, 84.0)
    return bm


def _add_collision_hull() -> None:
    """Create 1 tight convex `col_rubble_slab` hull (22 unique verts <= 28 cap)."""
    pts: list[tuple[float, float, float]] = [
        # Grounded base ring (8 pts at Z = -8u)
        (-148.0, -46.0, BASE_Z),
        (-86.0, -92.0, BASE_Z),
        (16.0, -90.0, BASE_Z),
        (106.0, -72.0, BASE_Z),
        (148.0, -12.0, BASE_Z),
        (110.0, 72.0, BASE_Z),
        (-30.0, 94.0, BASE_Z),
        (-146.0, 36.0, BASE_Z),
        # Mid shoulder ring (8 pts hugging the waist-high ledges & stepped +X slope)
        (-136.0, -34.0, 45.0),
        (-78.0, -74.0, 44.0),
        (18.0, -66.0, 44.0),
        (114.0, -28.0, 34.0),
        (124.0, 18.0, 32.0),
        (78.0, 64.0, 50.0),
        (-36.0, 84.0, 58.0),
        (-136.0, 24.0, 54.0),
        # Upper crown shelf ring (6 pts at Z = 74..84u)
        (-108.0, -16.0, 81.0),
        (-44.0, -52.0, 78.0),
        (40.0, -24.0, 74.0),
        (34.0, 36.0, 76.0),
        (-34.0, 60.0, 84.0),
        (-102.0, 36.0, 83.0),
    ]
    prop_lib.add_col_hull("slab", pts, surface="rubble")


def build_geometry(preview_manifest: dict[str, dict], *, lod1: bool = False) -> None:
    prop_lib.reset_scene()

    m_rock = prop_lib.make_vfs_material(
        VFS_ROCK,
        fallback_srgb=ROCK_FALLBACK_SRGB,
        roughness=0.92,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )

    if not lod1:
        bm = _build_lod0_bmesh()
        _finalize_rock_mesh("rock_slab", bm, m_rock, units_per_tile=128.0)
        _add_collision_hull()
    else:
        bm = _build_lod1_bmesh()
        _finalize_rock_mesh("rock_slab_lod1", bm, m_rock, units_per_tile=128.0)


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # Build LOD0, render verification sheet with preview textures, then export stripped GLB
    build_geometry(preview_manifest, lod1=False)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(PROP_DIR / "preview.png", panel_size=384, samples=16)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    # Build and export LOD1 (no collision)
    build_geometry(preview_manifest, lod1=True)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
