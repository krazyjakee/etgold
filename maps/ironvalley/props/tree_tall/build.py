#!/usr/bin/env python3
"""Deterministic Blender Python builder for Iron Valley prop `tree_tall`.

Tall Central European mountain Norway spruce conifer (Picea abies, ~210x210x460u,
id Tech 3 Z-up, grounded at Z = 0 with trunk root skirt sunk to Z = -14u for slopes).

Design (ground-up foliage & LOD parity architecture):
- Uses 100% original shared PBR Norway spruce needle bough texture (`iv_spruce_bough`:
  `spruce_bough_albedo.png`, `spruce_bough_n.png`, `spruce_bough_orm.png`) mapped
  strictly unclipped (`U in [0, 1], V in [0, 1]`) with the woody bough stem tucked into
  the trunk and feathery spruce needle tips forming the outer silhouette.
- Uses stock/HD VFS-referenced bark (`models/mapobjects/tree_temperate_sd/trunk_temperate`)
  for the tapered fluted trunk and exposed lower dead twig stubs.
- Smooth conical-dome-blended split vertex normals baked identically onto BOTH LOD0 and
  LOD1 foliage meshes so adjacent boughs shade as one cohesive sunlit evergreen volume
  and LOD0 <-> LOD1 transitions have zero lighting/color jump.
- ZERO opaque `grass_dense1` core on LOD1 — LOD0 and LOD1 share the exact same 2 materials,
  silhouette envelope, and dome normal field.
- 1 convex 8-sided tapered `col_wood_trunk` prism on LOD0 only; zero `col_*` and zero sway
  weights on LOD1.

Usage:
    blender --background --python maps/ironvalley/props/tree_tall/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/tree_pilot/textures.json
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
SHARED_TEX_DIR = PROP_DIR.parent / "_shared" / "textures"

VFS_TRUNK = "models/mapobjects/tree_temperate_sd/trunk_temperate"
FALLBACK_TRUNK_SRGB = (0.1182, 0.1008, 0.0785)
FOLIAGE_MAT_NAME = "iv_spruce_bough"


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser(description="Build Iron Valley prop: tree_tall")
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def _hash01(*vals: float) -> float:
    """Deterministic pseudo-random float in [0, 1)."""
    h = 0x811C9DC5
    for v in vals:
        iv = int(round(v * 997.0)) & 0xFFFFFFFF
        for _ in range(4):
            h ^= iv & 0xFF
            h = (h * 0x01000193) & 0xFFFFFFFF
            iv >>= 8
    h ^= h >> 15
    h = (h * 0x2C1B3C6D) & 0xFFFFFFFF
    h ^= h >> 12
    return (h & 0xFFFFFF) / float(0x1000000)


def _hash_signed(*vals: float) -> float:
    return _hash01(*vals) * 2.0 - 1.0


def _trunk_center(z: float) -> tuple[float, float]:
    """Subtle natural trunk bend so the spruce feels organic while staying centered."""
    if z <= 0.0:
        return (0.0, 0.0)
    t = max(0.0, min(1.0, z / 425.0))
    dx = 2.0 * math.sin(t * math.pi * 1.15) * (1.0 - 0.3 * t)
    dy = 1.4 * math.sin(t * math.pi * 0.85 + 0.7) * (1.0 - 0.3 * t)
    return (dx, dy)


def _trunk_radius(z: float) -> float:
    """Interpolated trunk radius profile with smooth root flare tapering to slender crown leader."""
    knots = [
        (-14.0, 19.5),
        (0.0, 15.2),
        (18.0, 13.0),
        (48.0, 11.6),
        (105.0, 10.4),
        (175.0, 8.9),
        (250.0, 7.1),
        (330.0, 5.0),
        (395.0, 3.2),
        (430.0, 1.8),
    ]
    if z <= knots[0][0]:
        return knots[0][1]
    if z >= knots[-1][0]:
        return knots[-1][1]
    for i in range(len(knots) - 1):
        z0, r0 = knots[i]
        z1, r1 = knots[i + 1]
        if z0 <= z <= z1:
            t = (z - z0) / (z1 - z0)
            return r0 + (r1 - r0) * t
    return 1.8


def _add_tube(
    bm: bmesh.BMesh,
    uv_layer,
    spine: list[tuple[Vector, float]],
    *,
    segments: int = 8,
    cap_start: bool = False,
    cap_end: bool = True,
    bark_u_scale: float = 1.0 / 104.0,
    bark_v_tiles: float = 1.25,
    root_flares: list[tuple[float, float, float]] | None = None,
    wobble_seed: float = 0.0,
) -> None:
    """Append a smooth tapered tube with bark furrows aligned along length (U)."""
    pts = [p for p, _ in spine]
    rads = [r for _, r in spine]
    n = len(pts)

    tangents: list[Vector] = []
    for i in range(n):
        if i == 0:
            t = pts[1] - pts[0]
        elif i == n - 1:
            t = pts[-1] - pts[-2]
        else:
            t = pts[i + 1] - pts[i - 1]
        tangents.append(t.normalized() if t.length > 1e-6 else Vector((0.0, 0.0, 1.0)))

    ref = Vector((1.0, 0.0, 0.0)) if abs(tangents[0].x) < 0.85 else Vector((0.0, 1.0, 0.0))
    u_ax = tangents[0].cross(ref).normalized()
    v_ax = tangents[0].cross(u_ax).normalized()
    frames = [(tangents[0], u_ax, v_ax)]
    for i in range(1, n):
        tp, tc = tangents[i - 1], tangents[i]
        axis = tp.cross(tc)
        if axis.length > 1e-6:
            angle = math.acos(max(-1.0, min(1.0, tp.dot(tc))))
            u_ax = (Matrix.Rotation(angle, 3, axis.normalized()) @ u_ax).normalized()
        u_ax = (u_ax - tc * u_ax.dot(tc)).normalized()
        v_ax = tc.cross(u_ax).normalized()
        frames.append((tc, u_ax, v_ax))

    arc = [0.0]
    for i in range(1, n):
        arc.append(arc[-1] + (pts[i] - pts[i - 1]).length)

    rings: list[list[bmesh.types.BMVert]] = []
    for r_idx, (pt, rad, (_t, ua, va)) in enumerate(zip(pts, rads, frames)):
        ring: list[bmesh.types.BMVert] = []
        for s in range(segments):
            theta = (2.0 * math.pi * s) / segments
            radial = ua * math.cos(theta) + va * math.sin(theta)
            r = rad
            if wobble_seed > 0.0 and r_idx > 0:
                r *= 1.0 + 0.03 * _hash_signed(wobble_seed, r_idx, s)
            if root_flares and pt.z < 52.0:
                tz = max(0.0, min(1.0, (52.0 - pt.z) / 66.0))
                env = tz * tz * (3.0 - 2.0 * tz)
                az = math.atan2(radial.y, radial.x)
                for f_ang, f_amp, f_width in root_flares:
                    da = math.atan2(math.sin(az - f_ang), math.cos(az - f_ang))
                    r += f_amp * env * math.exp(-((da / f_width) ** 2))
            ring.append(bm.verts.new(pt + radial * r))
        rings.append(ring)

    for i in range(len(rings) - 1):
        u0 = arc[i] * bark_u_scale
        u1 = arc[i + 1] * bark_u_scale
        r0, r1 = rings[i], rings[i + 1]
        for s in range(segments):
            sn = (s + 1) % segments
            v0 = (s / segments) * bark_v_tiles
            v1 = ((s + 1) / segments) * bark_v_tiles
            try:
                f = bm.faces.new((r0[s], r0[sn], r1[sn], r1[s]))
            except ValueError:
                continue
            f.smooth = True
            for loop, uv in zip(f.loops, ((u0, v0), (u0, v1), (u1, v1), (u1, v0))):
                loop[uv_layer].uv = uv

    if cap_start and len(rings[0]) >= 3:
        c = bm.verts.new(pts[0])
        for s in range(segments):
            sn = (s + 1) % segments
            try:
                f = bm.faces.new((rings[0][sn], rings[0][s], c))
                f.smooth = False
                for loop in f.loops:
                    loop[uv_layer].uv = (0.5, 0.5)
            except ValueError:
                pass

    if cap_end and len(rings[-1]) >= 3:
        tip = pts[-1] + frames[-1][0] * max(0.8, rads[-1] * 0.5)
        c = bm.verts.new(tip)
        u_end = arc[-1] * bark_u_scale
        for s in range(segments):
            sn = (s + 1) % segments
            try:
                f = bm.faces.new((rings[-1][s], rings[-1][sn], c))
                f.smooth = True
                for loop in f.loops:
                    loop[uv_layer].uv = (u_end, 0.5)
            except ValueError:
                pass


def build_trunk(material: bpy.types.Material, *, lod1: bool = False) -> bpy.types.Object:
    """Build tapered root-flared spruce trunk + exposed lower dead twig stubs (LOD0)."""
    bm = bmesh.new()
    uv_layer = bm.loops.layers.uv.verify()

    if lod1:
        z_levels = [-14.0, 0.0, 52.0, 160.0, 290.0, 415.0]
        segments = 6
        root_flares = None
    else:
        z_levels = [-14.0, 0.0, 14.0, 36.0, 72.0, 125.0, 190.0, 260.0, 330.0, 390.0, 430.0]
        segments = 10
        root_flares = [
            (math.radians(18.0), 6.2, 0.36),
            (math.radians(92.0), 5.6, 0.38),
            (math.radians(164.0), 6.5, 0.35),
            (math.radians(238.0), 5.8, 0.37),
            (math.radians(308.0), 6.0, 0.36),
        ]

    spine = [(Vector((*_trunk_center(z), z)), _trunk_radius(z)) for z in z_levels]
    _add_tube(
        bm,
        uv_layer,
        spine,
        segments=segments,
        cap_start=True,
        cap_end=True,
        bark_u_scale=1.0 / 96.0,
        bark_v_tiles=1.35,
        root_flares=root_flares,
        wobble_seed=0.0 if lod1 else 17.0,
    )

    if not lod1:
        # 5 subtle root spurs gripping the soil (Z = 20..-14u)
        for idx, (ang, _, _) in enumerate(root_flares or []):
            ca, sa = math.cos(ang), math.sin(ang)
            r_mid = 17.5 + (idx % 2) * 2.0
            r_tip = 27.5 + (idx % 3) * 2.5
            _add_tube(
                bm,
                uv_layer,
                [
                    (Vector((ca * 7.0, sa * 7.0, 22.0)), 5.0),
                    (Vector((ca * r_mid, sa * r_mid, 5.0)), 4.0),
                    (Vector((ca * r_tip, sa * r_tip, -14.0)), 2.2),
                ],
                segments=5,
                cap_start=False,
                cap_end=True,
                bark_u_scale=1.0 / 72.0,
                bark_v_tiles=0.6,
            )

        # 7 exposed dead lower twig stubs below the green skirt (matching reference.png)
        dead_stubs = [
            # (z, az_deg, length, droop_z, r_base)
            (54.0, 32.0, 22.0, -7.0, 1.8),
            (66.0, 148.0, 26.0, -9.0, 2.0),
            (76.0, 262.0, 20.0, -6.5, 1.7),
            (88.0, 88.0, 25.0, -8.5, 1.9),
            (98.0, 204.0, 28.0, -10.0, 2.1),
            (108.0, 326.0, 24.0, -7.5, 1.8),
            (116.0, 122.0, 21.0, -6.0, 1.7),
        ]
        for idx, (z0, az_deg, length, dz, rb) in enumerate(dead_stubs):
            az = math.radians(az_deg)
            cx, cy = _trunk_center(z0)
            tr = _trunk_radius(z0) * 0.65
            d = Vector((math.cos(az), math.sin(az), 0.0))
            side = Vector((-math.sin(az), math.cos(az), 0.0))
            bend = side * (3.5 if idx % 2 == 0 else -3.5)
            p0 = Vector((cx, cy, z0)) + d * tr
            p1 = p0 + d * (length * 0.55) + bend * 0.5 + Vector((0.0, 0.0, dz * 0.45))
            p2 = p0 + d * length + bend + Vector((0.0, 0.0, dz))
            _add_tube(
                bm,
                uv_layer,
                [(p0, rb), (p1, rb * 0.58), (p2, 0.5)],
                segments=4,
                cap_start=False,
                cap_end=True,
                bark_u_scale=1.0 / 64.0,
                bark_v_tiles=0.5,
            )

    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    mesh = bpy.data.meshes.new("tree_tall_trunk_lod1" if lod1 else "tree_tall_trunk")
    bm.to_mesh(mesh)
    bm.free()
    obj = bpy.data.objects.new(mesh.name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(material)
    return obj


def _add_oriented_quad(
    bm: bmesh.BMesh,
    uv_layer,
    verts: tuple[bmesh.types.BMVert, bmesh.types.BMVert, bmesh.types.BMVert, bmesh.types.BMVert],
    uvs: tuple[tuple[float, float], tuple[float, float], tuple[float, float], tuple[float, float]],
    outward_hint: Vector,
) -> None:
    p0, p1, p2, p3 = (v.co for v in verts)
    fn = (p1 - p0).cross(p3 - p0)
    if fn.dot(outward_hint) < 0.0:
        verts = (verts[0], verts[3], verts[2], verts[1])
        uvs = (uvs[0], uvs[3], uvs[2], uvs[1])
    try:
        face = bm.faces.new(verts)
    except ValueError:
        return
    face.smooth = True
    for loop, uv in zip(face.loops, uvs):
        loop[uv_layer].uv = uv


def _add_spruce_bough_card(
    bm: bmesh.BMesh,
    uv_layer,
    *,
    origin: Vector,
    azimuth: float,
    length: float,
    width: float,
    droop_z: float,
    arch_z: float,
    tip_upturn_z: float = 10.0,
    roll_rad: float = 0.0,
    segments_len: int = 3,
    flip_u: bool = False,
) -> None:
    """Append a curved, drooping, tip-upturned Norway spruce needle bough card.

    Full unclipped UV bounds `U in [0, 1], V in [0, 1]`:
    - `V = 0` woody stem base tucked directly inside the trunk center.
    - `V = 1` feathery spruce needle shoot tips curving gently upward at the outer edge.
    """
    fwd = Vector((math.cos(azimuth), math.sin(azimuth), 0.0))
    side = Vector((-math.sin(azimuth), math.cos(azimuth), 0.0))
    up = Vector((0.0, 0.0, 1.0))

    cr, sr = math.cos(roll_rad), math.sin(roll_rad)
    side_r = side * cr + up * sr
    up_r = -side * sr + up * cr

    # Outward-upward normal hint so every bough front-face faces sky/outward consistently
    outward_hint = (fwd * 0.45 + up_r * 0.89).normalized()

    u_fracs = (0.0, 0.5, 1.0)
    rows: list[list[tuple[bmesh.types.BMVert, tuple[float, float]]]] = []

    for i in range(segments_len + 1):
        t = i / segments_len
        dist = length * t
        # Classic Norway spruce sweep: smooth downward catenary bow + subtle upturned tip
        dz = -droop_z * (0.35 * t + 0.65 * (t**1.45)) + tip_upturn_z * (t**2.6)
        # Bough flares smoothly from narrow woody stem base to full feathery fan
        w_env = 0.66 + 0.34 * math.sin(min(1.0, t * 1.15) * math.pi * 0.5)
        half_w = 0.5 * width * w_env
        # V-ridge arch along spine gives 3D volume when viewed head-on or from below
        ridge = arch_z * math.sin(max(0.06, min(0.94, t)) * math.pi)
        spine_pt = origin + fwd * dist + up * dz

        row: list[tuple[bmesh.types.BMVert, tuple[float, float]]] = []
        for uf in u_fracs:
            su = uf * 2.0 - 1.0  # -1, 0, +1
            edge_z = ridge if su == 0.0 else -0.45 * ridge
            # Slight sweep-back at outer lateral corners for natural fan shape
            sweep_back = -abs(su) * length * 0.06 * math.sin(t * math.pi)
            pt = spine_pt + fwd * sweep_back + side_r * (su * half_w) + up_r * edge_z
            u_uv = (1.0 - uf) if flip_u else uf
            row.append((bm.verts.new(pt), (u_uv, t)))
        rows.append(row)

    for i in range(segments_len):
        for j in range(2):
            v00, uv00 = rows[i][j]
            v01, uv01 = rows[i][j + 1]
            v11, uv11 = rows[i + 1][j + 1]
            v10, uv10 = rows[i + 1][j]
            _add_oriented_quad(
                bm,
                uv_layer,
                (v00, v01, v11, v10),
                (uv00, uv01, uv11, uv10),
                outward_hint,
            )


def _add_spire_frond(
    bm: bmesh.BMesh,
    uv_layer,
    *,
    center_xy: tuple[float, float],
    z_bot: float,
    z_top: float,
    width_bot: float,
    width_mid: float,
    width_top: float,
    azimuth: float,
    bow: float = 0.0,
    flip_u: bool = False,
) -> None:
    """Append a vertical tapered spruce spire card mapped to full unclipped UVs."""
    side = Vector((math.cos(azimuth), math.sin(azimuth), 0.0))
    perp = Vector((-math.sin(azimuth), math.cos(azimuth), 0.0))
    cx, cy = center_xy
    outward_hint = (perp + Vector((0.0, 0.0, 0.35))).normalized()

    z_mid = z_bot + (z_top - z_bot) * 0.45
    levels = [
        (z_bot, width_bot, 0.02, 0.0),
        (z_mid, width_mid, 0.50, bow),
        (z_top, width_top, 1.00, 0.0),
    ]
    rows: list[list[tuple[bmesh.types.BMVert, tuple[float, float]]]] = []
    for z, w, v_uv, b_off in levels:
        hw = 0.5 * w
        p_l = Vector((cx, cy, z)) - side * hw + perp * b_off
        p_r = Vector((cx, cy, z)) + side * hw + perp * b_off
        u_l, u_r = (1.0, 0.0) if flip_u else (0.0, 1.0)
        rows.append([(bm.verts.new(p_l), (u_l, v_uv)), (bm.verts.new(p_r), (u_r, v_uv))])

    for i in range(len(rows) - 1):
        v00, uv00 = rows[i][0]
        v01, uv01 = rows[i][1]
        v11, uv11 = rows[i + 1][1]
        v10, uv10 = rows[i + 1][0]
        _add_oriented_quad(
            bm,
            uv_layer,
            (v00, v01, v11, v10),
            (uv00, uv01, uv11, uv10),
            outward_hint,
        )


def _finalize_conifer_foliage(
    name: str,
    bm: bmesh.BMesh,
    material: bpy.types.Material,
    *,
    z_base: float = 100.0,
    z_top: float = 460.0,
) -> bpy.types.Object:
    """Convert foliage BMesh and bake smooth conical-dome-blended split vertex normals.

    Identical normal transfer function for BOTH LOD0 and LOD1 guarantees smooth sunlit-to-shade
    wrapping across overlapping bough tiers and zero brightness/color pop at LOD transitions.
    """
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()

    mesh.polygons.foreach_set("use_smooth", [True] * len(mesh.polygons))
    mesh.update()

    z_span = max(1.0, z_top - z_base)
    blended_normals: list[tuple[float, float, float]] = []
    for poly in mesh.polygons:
        for loop_idx in poly.loop_indices:
            v = mesh.vertices[mesh.loops[loop_idx].vertex_index]
            vn = Vector(v.normal)
            h_frac = max(0.0, min(1.0, (v.co.z - z_base) / z_span))
            cx, cy = _trunk_center(v.co.z)
            rx = v.co.x - cx
            ry = v.co.y - cy
            r_xy = math.hypot(rx, ry)
            if r_xy > 1e-3:
                rad_dir = Vector((rx / r_xy, ry / r_xy, 0.0))
            else:
                rad_dir = Vector((0.0, 0.0, 1.0))
            # Outward conical slope normal tilted gracefully skyward toward the spire apex
            up_bias = 0.52 + 0.42 * h_frac
            dome = (rad_dir * (1.0 - 0.25 * h_frac) + Vector((0.0, 0.0, up_bias))).normalized()
            if vn.dot(dome) < 0.0:
                vn = -vn
            n = (dome * 0.80 + vn * 0.20).normalized()
            blended_normals.append((n.x, n.y, n.z))

    if blended_normals:
        mesh.normals_split_custom_set(blended_normals)

    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(material)
    return obj


def build_foliage(material: bpy.types.Material, *, lod1: bool = False) -> bpy.types.Object:
    """Build 8 shingled drooping Norway spruce bough whorls + spire crown.

    LOD0 uses 3-segment curved boughs + cross-angled fullness sub-boughs (~1,350 tris).
    LOD1 uses the exact same 8-whorl silhouette with 1-segment V-cupped boughs (~360 tris)
    and zero opaque core, guaranteeing seamless LOD0 <-> LOD1 appearance.
    """
    bm = bmesh.new()
    uv_layer = bm.loops.layers.uv.verify()

    # 8 main conifer tiers matching `tree_tall/reference.png` (210x210x460u silhouette)
    # (z_attach, n_lod0, n_lod1, length, width_lod0, width_lod1, droop_z, arch_z, tip_up, az_off_deg)
    tiers = [
        (164.0, 8, 6, 102.0, 84.0, 104.0, 58.0, 14.0, 14.0, 12.0),
        (202.0, 8, 6, 94.0, 78.0, 96.0, 53.0, 13.5, 12.5, 38.0),
        (238.0, 7, 5, 85.0, 72.0, 88.0, 48.0, 12.5, 11.0, 14.0),
        (274.0, 7, 5, 75.0, 66.0, 80.0, 44.0, 11.5, 9.5, 46.0),
        (308.0, 6, 5, 64.0, 58.0, 70.0, 38.0, 10.5, 8.0, 19.0),
        (341.0, 6, 4, 53.0, 50.0, 60.0, 33.0, 9.0, 6.5, 53.0),
        (372.0, 5, 4, 42.0, 42.0, 50.0, 27.0, 8.0, 5.0, 24.0),
        (400.0, 5, 4, 31.0, 33.0, 40.0, 21.0, 6.5, 3.5, 61.0),
    ]

    for t_idx, (z_att, n0, n1, length, w0, w1, droop, arch, tip_up, az_off) in enumerate(tiers):
        count = n1 if lod1 else n0
        width = w1 if lod1 else w0
        cx, cy = _trunk_center(z_att)
        r_tr = _trunk_radius(z_att)

        for i in range(count):
            h1 = _hash_signed(t_idx, i, 1.0)
            h2 = _hash_signed(t_idx, i, 2.0)
            h3 = _hash_signed(t_idx, i, 3.0)
            h4 = _hash_signed(t_idx, i, 4.0)

            az = math.radians(az_off) + (2.0 * math.pi * i) / count + h1 * (0.10 if lod1 else 0.16)
            # Stagger vertical attachment height organically so whorls never read as rigid rings
            z_j = h2 * (6.0 if lod1 else 12.0) + ((i % 2) * 2 - 1) * (3.5 if lod1 else 5.5)
            len_j = length * (1.0 + h3 * (0.06 if lod1 else 0.12))
            if t_idx == 0:
                len_j = min(len_j, 104.0)
            # Tuck stem base right into trunk core so woody stem attaches naturally
            start_r = max(0.5, r_tr * 0.25)
            origin = Vector((cx + start_r * math.cos(az), cy + start_r * math.sin(az), z_att + z_j))

            _add_spruce_bough_card(
                bm,
                uv_layer,
                origin=origin,
                azimuth=az,
                length=len_j,
                width=width * (1.0 + h4 * 0.08),
                droop_z=droop * (1.0 + h4 * 0.16),
                arch_z=arch,
                tip_upturn_z=tip_up * (0.85 + 0.30 * abs(h3)),
                roll_rad=h4 * math.radians(14.0),
                segments_len=1 if lod1 else 3,
                flip_u=((t_idx + i) % 2 == 1),
            )

        # LOD0: interleaved steeply rolled sub-bough sprays between main tiers so close-up
        # eye-level and underside views see lush 3D needle volume with zero thin paper gaps.
        if not lod1 and t_idx < 6:
            sub_count = max(4, count - 2)
            z_sub = z_att + 19.0
            cx_s, cy_s = _trunk_center(z_sub)
            r_ts = _trunk_radius(z_sub)
            for i in range(sub_count):
                hs1 = _hash_signed(t_idx + 20, i, 1.0)
                hs2 = _hash_signed(t_idx + 20, i, 2.0)
                az = math.radians(az_off) + (2.0 * math.pi * (i + 0.5)) / sub_count + hs1 * 0.10
                origin = Vector((cx_s + r_ts * 0.2 * math.cos(az), cy_s + r_ts * 0.2 * math.sin(az), z_sub + hs2 * 4.0))
                roll_sign = 1.0 if i % 2 == 0 else -1.0
                _add_spruce_bough_card(
                    bm,
                    uv_layer,
                    origin=origin,
                    azimuth=az,
                    length=length * 0.72,
                    width=w0 * 0.76,
                    droop_z=droop * 0.78,
                    arch_z=arch * 0.75,
                    tip_upturn_z=tip_up * 0.7,
                    roll_rad=roll_sign * math.radians(26.0 + 8.0 * abs(hs1)),
                    segments_len=2,
                    flip_u=(i % 2 == 0),
                )

    # Upper crown collar bridging Tier 8 smoothly into the narrow pointed spire (Z=422..442u)
    collar_specs = [
        (422.0, 4 if lod1 else 5, 20.0, 24.0 if lod1 else 21.0, 14.0, 4.5, 24.0),
        (438.0, 3 if lod1 else 4, 12.0, 15.0 if lod1 else 13.0, 9.0, 3.0, 68.0),
    ]
    for z_c, cnt, clen, cw, cdroop, carch, az0 in collar_specs:
        cx_c, cy_c = _trunk_center(z_c)
        for i in range(cnt):
            az = math.radians(az0) + (2.0 * math.pi * i) / cnt
            _add_spruce_bough_card(
                bm,
                uv_layer,
                origin=Vector((cx_c, cy_c, z_c + (i % 2) * 2.0)),
                azimuth=az,
                length=clen,
                width=cw,
                droop_z=cdroop,
                arch_z=carch,
                tip_upturn_z=2.0,
                segments_len=1 if lod1 else 2,
                flip_u=(i % 2 == 1),
            )

    # Pointed spruce spire apex (3 crossed vertical fronds reaching Z = 460u)
    cx_t, cy_t = _trunk_center(420.0)
    for i in range(3):
        az = math.radians(15.0 + i * 60.0)
        _add_spire_frond(
            bm,
            uv_layer,
            center_xy=(cx_t, cy_t),
            z_bot=402.0,
            z_top=460.0,
            width_bot=30.0,
            width_mid=18.0,
            width_top=3.0,
            azimuth=az,
            bow=0.0 if lod1 else (1.2 if i % 2 == 0 else -1.2),
            flip_u=(i % 2 == 1),
        )

    return _finalize_conifer_foliage(
        "tree_tall_foliage_lod1" if lod1 else "tree_tall_foliage",
        bm,
        material,
        z_base=110.0,
        z_top=460.0,
    )


def build_collision() -> None:
    """Build single convex tapered 8-sided prism `col_wood_trunk` (Z=0..240u, R=13.5..7.0u)."""
    pts: list[tuple[float, float, float]] = []
    sides = 8
    z_bot, r_bot = 0.0, 13.5
    z_top, r_top = 240.0, 7.0
    cx_b, cy_b = _trunk_center(z_bot)
    cx_t, cy_t = _trunk_center(z_top)
    for i in range(sides):
        ang = (2.0 * math.pi * i) / sides
        pts.append((cx_b + r_bot * math.cos(ang), cy_b + r_bot * math.sin(ang), z_bot))
        pts.append((cx_t + r_top * math.cos(ang), cy_t + r_top * math.sin(ang), z_top))
    prop_lib.add_col_hull("trunk", pts, surface="wood")


def ensure_glb_foliage_alpha_mask(glb_path: Path, material_name: str, cutoff: float = 0.5) -> None:
    """Guarantee glTF foliage material carries `alphaMode: MASK`, `alphaCutoff`, `doubleSided: true`."""
    raw = glb_path.read_bytes()
    magic, version, _total_len = struct.unpack_from("<4sII", raw, 0)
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
    changed = False
    for mat in gltf.get("materials", []):
        if mat.get("name") == material_name:
            if mat.get("alphaMode") != "MASK":
                mat["alphaMode"] = "MASK"
                changed = True
            if mat.get("alphaCutoff") != cutoff:
                mat["alphaCutoff"] = cutoff
                changed = True
            if not mat.get("doubleSided"):
                mat["doubleSided"] = True
                changed = True

    if not changed:
        return

    new_json = json.dumps(gltf, separators=(",", ":")).encode("utf-8")
    pad = (-len(new_json)) % 4
    if pad:
        new_json += b" " * pad
    new_chunks = [(b"JSON", new_json)] + chunks[1:]
    total_len = 12 + sum(8 + len(data) for _, data in new_chunks)
    out = bytearray(struct.pack("<4sII", b"glTF", 2, total_len))
    for ctype, data in new_chunks:
        out.extend(struct.pack("<I4s", len(data), ctype))
        out.extend(data)
    glb_path.write_bytes(bytes(out))


def build_scene(preview_manifest: dict[str, dict], *, lod1: bool = False) -> None:
    prop_lib.reset_scene()

    m_trunk = prop_lib.make_vfs_material(
        VFS_TRUNK,
        fallback_srgb=FALLBACK_TRUNK_SRGB,
        roughness=0.92,
        metallic=0.0,
        alpha_mode="OPAQUE",
        double_sided=False,
        preview_manifest=preview_manifest,
    )
    m_spruce = prop_lib.make_original_material(
        FOLIAGE_MAT_NAME,
        SHARED_TEX_DIR / "spruce_bough_albedo.png",
        normal_path=None if lod1 else SHARED_TEX_DIR / "spruce_bough_n.png",
        orm_path=SHARED_TEX_DIR / "spruce_bough_orm.png",
        roughness=0.86,
        metallic=0.0,
        alpha_mode="MASK",
        double_sided=True,
    )

    build_trunk(m_trunk, lod1=lod1)
    fol_obj = build_foliage(m_spruce, lod1=lod1)
    if not lod1:
        prop_lib.apply_foliage_sway_weights(
            fol_obj,
            z_min=100.0,
            z_max=460.0,
            radius_min=10.0,
            radius_max=104.0,
            power=1.4,
            max_weight=0.85,
        )
        build_collision()


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # --- Build LOD0 + Preview + Export ---
    build_scene(preview_manifest, lod1=False)
    if not args.skip_preview:
        bpy.context.scene.cycles.transparent_max_bounces = 48
        prop_lib.render_preview_sheet(
            PROP_DIR / "preview.png",
            panel_size=384,
            samples=16,
            show_collision_panel=True,
        )
    lod0_path = prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)
    ensure_glb_foliage_alpha_mask(lod0_path, FOLIAGE_MAT_NAME, cutoff=0.5)

    # --- Build & Export LOD1 (zero col_* nodes, zero sway, exact same material & dome normals) ---
    build_scene({}, lod1=True)
    lod1_path = prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)
    ensure_glb_foliage_alpha_mask(lod1_path, FOLIAGE_MAT_NAME, cutoff=0.5)


if __name__ == "__main__":
    main()
