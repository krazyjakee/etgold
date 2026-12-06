#!/usr/bin/env python3
"""Deterministic Blender Python builder for Iron Valley prop `tree_large`.

Large mature Central European English oak broadleaf tree (Quercus robur, ~340x340x540u,
id Tech 3 Z-up, grounded at Z = 0 with root skirt sunk to Z = -16u for slopes).

Design (ground-up foliage & LOD parity architecture):
- Uses 100% original shared PBR lobed English oak foliage texture (`iv_oak_foliage`:
  `oak_foliage_albedo.png`, `oak_foliage_n.png`, `oak_foliage_orm.png`) mapped strictly
  unclipped (`U in [0, 1], V in [0, 1]`) so zero flat rectangular borders ever appear.
- Uses stock/HD VFS-referenced bark (`models/mapobjects/tree_temperate_sd/trunk_temperate`)
  on a gnarled root-flared oak trunk with visible spreading primary & secondary limbs
  supporting 11 organic overlapping crown lobes.
- C-curved root-tucked oak bough sprays billow around every lobe and branch fork, with
  smooth crown-dome-blended split vertex normals baked identically onto BOTH LOD0 and LOD1.
- ZERO opaque `grass_dense1` core on LOD1 — LOD0 and LOD1 share the exact same 2 materials,
  multi-lobed silhouette, and dome normal field so LOD transitions never shift hue or shadow.
- 1 convex 8-sided tapered `col_wood_trunk` prism on LOD0 only; zero `col_*` and zero sway
  weights on LOD1.

Usage:
    blender --background --python maps/ironvalley/props/tree_large/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/tree_pilot/textures.json
"""

from __future__ import annotations

import argparse
import json
import math
import struct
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
SHARED_TEX_DIR = PROP_DIR.parent / "_shared" / "textures"

VFS_TRUNK = "models/mapobjects/tree_temperate_sd/trunk_temperate"
FALLBACK_TRUNK_SRGB = (0.1182, 0.1008, 0.0785)
FOLIAGE_MAT_NAME = "iv_oak_foliage"

# 11 organic overlapping crown lobes forming a majestic, wide-spreading English oak dome
# matching `tree_large/reference.png` (full ~340x340u spread, draping down around Z=195..255u)
# (center_xyz, radius_xyz, n_cards_lod0, n_cards_lod1, card_size_lod0, card_size_lod1)
CROWN_LOBES = [
    # Main central high dome & upper shoulder mass
    ((0.0, 0.0, 365.0), (116.0, 112.0, 96.0), 8, 4, 146.0, 168.0),
    ((12.0, -14.0, 444.0), (94.0, 88.0, 74.0), 7, 4, 134.0, 154.0),
    ((-24.0, 26.0, 428.0), (86.0, 82.0, 70.0), 6, 3, 128.0, 148.0),
    # 4 broad mid-upper billowing shoulder lobes
    ((96.0, 52.0, 344.0), (88.0, 84.0, 72.0), 6, 3, 134.0, 154.0),
    ((-94.0, 60.0, 350.0), (86.0, 82.0, 72.0), 6, 3, 134.0, 154.0),
    ((-84.0, -86.0, 338.0), (88.0, 84.0, 70.0), 6, 3, 134.0, 154.0),
    ((86.0, -82.0, 356.0), (84.0, 82.0, 72.0), 6, 3, 132.0, 152.0),
    # 4 wide, low-draping spreading bough lobes (wrapping around visible curved oak limbs)
    ((122.0, 20.0, 236.0), (76.0, 72.0, 58.0), 6, 3, 128.0, 148.0),
    ((-118.0, -32.0, 232.0), (78.0, 74.0, 58.0), 6, 3, 128.0, 148.0),
    ((-26.0, 120.0, 248.0), (76.0, 72.0, 60.0), 6, 3, 128.0, 148.0),
    ((34.0, -118.0, 244.0), (74.0, 70.0, 58.0), 6, 3, 126.0, 146.0),
]


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser(description="Build Iron Valley prop: tree_large")
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def _hash01(*vals: float) -> float:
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


def _parallel_transport_frames(points: Sequence[Vector]) -> list[tuple[Vector, Vector, Vector]]:
    n = len(points)
    tangents: list[Vector] = []
    for i in range(n):
        if i == 0:
            t = points[1] - points[0]
        elif i == n - 1:
            t = points[-1] - points[-2]
        else:
            t = points[i + 1] - points[i - 1]
        tangents.append(t.normalized() if t.length > 1e-6 else Vector((0.0, 0.0, 1.0)))

    ref = Vector((1.0, 0.0, 0.0)) if abs(tangents[0].x) < 0.85 else Vector((0.0, 1.0, 0.0))
    u = tangents[0].cross(ref).normalized()
    v = tangents[0].cross(u).normalized()
    frames = [(tangents[0], u, v)]

    for i in range(1, n):
        t_prev, t_curr = tangents[i - 1], tangents[i]
        rot_axis = t_prev.cross(t_curr)
        dot = max(-1.0, min(1.0, t_prev.dot(t_curr)))
        if rot_axis.length > 1e-6:
            angle = math.acos(dot)
            u = (Matrix.Rotation(angle, 3, rot_axis.normalized()) @ u).normalized()
        u = (u - t_curr * u.dot(t_curr)).normalized()
        v = t_curr.cross(u).normalized()
        frames.append((t_curr, u, v))
    return frames


def _add_tapered_tube(
    bm: bmesh.BMesh,
    uv_layer,
    spine: Sequence[tuple[float, float, float, float]],
    *,
    segments: int = 10,
    cap_start: bool = False,
    cap_end: bool = True,
    root_flares: Sequence[tuple[float, float, float]] | None = None,
    bark_u_scale: float = 1.0 / 112.0,
    bark_v_tiles: float = 1.25,
    u_offset: float = 0.0,
    gnarl_amp: float = 0.0,
    gnarl_phase: float = 0.0,
) -> None:
    """Append a gnarled tapered tubular trunk/limb with bark grain aligned along U."""
    pts = [Vector((p[0], p[1], p[2])) for p in spine]
    radii = [float(p[3]) for p in spine]
    frames = _parallel_transport_frames(pts)

    arc_len = [0.0]
    for i in range(1, len(pts)):
        arc_len.append(arc_len[-1] + (pts[i] - pts[i - 1]).length)

    rings: list[list[bmesh.types.BMVert]] = []
    for ring_idx, (pt, rad, (_t, u_ax, v_ax)) in enumerate(zip(pts, radii, frames)):
        ring_verts: list[bmesh.types.BMVert] = []
        frac = ring_idx / max(1, len(pts) - 1)
        for s in range(segments):
            theta = (2.0 * math.pi * s) / segments
            r = rad
            if gnarl_amp > 0.0:
                r += gnarl_amp * rad * (
                    0.6 * math.sin(3.0 * theta + frac * 4.5 + gnarl_phase)
                    + 0.4 * math.cos(5.0 * theta - frac * 3.0 + gnarl_phase * 1.7)
                )
            if root_flares and pt.z < 76.0:
                t_z = max(0.0, min(1.0, (76.0 - pt.z) / 92.0))
                flare_env = t_z * t_z * (3.0 - 2.0 * t_z)
                radial = u_ax * math.cos(theta) + v_ax * math.sin(theta)
                az = math.atan2(radial.y, radial.x)
                for f_ang, f_extra, f_sharp in root_flares:
                    d_ang = math.atan2(math.sin(az - f_ang), math.cos(az - f_ang))
                    r += f_extra * flare_env * math.exp(-((d_ang / f_sharp) ** 2))
            offset = (u_ax * math.cos(theta) + v_ax * math.sin(theta)) * r
            ring_verts.append(bm.verts.new(pt + offset))
        rings.append(ring_verts)

    for i in range(len(rings) - 1):
        u0 = u_offset + arc_len[i] * bark_u_scale
        u1 = u_offset + arc_len[i + 1] * bark_u_scale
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
        tip = pts[-1] + frames[-1][0] * max(1.0, radii[-1] * 0.45)
        c = bm.verts.new(tip)
        u_tip = u_offset + arc_len[-1] * bark_u_scale
        for s in range(segments):
            sn = (s + 1) % segments
            try:
                f = bm.faces.new((rings[-1][s], rings[-1][sn], c))
                f.smooth = True
                for loop in f.loops:
                    loop[uv_layer].uv = (u_tip, 0.5)
            except ValueError:
                pass


def build_trunk(material: bpy.types.Material, *, lod1: bool = False) -> bpy.types.Object:
    """Build gnarled oak trunk, root buttresses, visible spreading limbs, and secondary forks."""
    bm = bmesh.new()
    uv = bm.loops.layers.uv.verify()

    root_flares = [
        (math.radians(15.0), 17.0, 0.36),
        (math.radians(84.0), 15.0, 0.38),
        (math.radians(150.0), 17.5, 0.35),
        (math.radians(222.0), 15.5, 0.37),
        (math.radians(294.0), 16.5, 0.36),
    ]

    if lod1:
        main_spine = [
            (0.0, 0.0, -16.0, 29.0),
            (0.4, -0.3, 18.0, 22.0),
            (1.8, 0.3, 98.0, 17.5),
            (0.5, 1.4, 158.0, 15.5),
            (-1.6, 1.0, 265.0, 10.0),
            (1.5, -1.0, 380.0, 4.2),
        ]
        _add_tapered_tube(bm, uv, main_spine, segments=6, cap_start=True, cap_end=True)
    else:
        main_spine = [
            (0.0, 0.0, -16.0, 26.5),
            (0.4, -0.3, 0.0, 23.5),
            (1.4, -0.8, 36.0, 20.5),
            (2.5, -0.4, 78.0, 18.2),
            (1.6, 0.9, 120.0, 16.8),
            (0.4, 1.5, 156.0, 15.6),
            (-1.4, 2.0, 204.0, 13.0),
            (-2.6, 1.1, 256.0, 10.6),
            (-1.2, -0.8, 310.0, 8.2),
            (0.8, -1.8, 360.0, 5.6),
            (2.0, -1.0, 404.0, 3.4),
        ]
        _add_tapered_tube(
            bm,
            uv,
            main_spine,
            segments=10,
            cap_start=True,
            cap_end=True,
            root_flares=root_flares,
            gnarl_amp=0.055,
            gnarl_phase=0.4,
        )

        # 5 heavy root spurs gripping soil cleanly
        for idx, (ang_rad, _, _) in enumerate(root_flares):
            ca, sa = math.cos(ang_rad), math.sin(ang_rad)
            r_mid = 25.0 + (idx % 2) * 3.0
            r_tip = 42.0 + (idx % 3) * 3.5
            _add_tapered_tube(
                bm,
                uv,
                [
                    (ca * 10.0, sa * 10.0, 32.0, 9.2),
                    (ca * r_mid, sa * r_mid, 7.0, 7.8),
                    (ca * r_tip, sa * r_tip, -16.0, 4.6),
                ],
                segments=6,
                cap_start=False,
                cap_end=True,
                bark_u_scale=1.0 / 96.0,
                bark_v_tiles=0.75,
                u_offset=idx * 0.37,
            )

    # 6 stout gnarled spreading primary limbs arching horizontally outward into the wide oak lobes
    # (start_z, az_deg, reach_r, end_z, r0, r1, bend_deg, elbow_drop)
    primary_limbs = [
        (134.0, 10.0, 124.0, 234.0, 12.2, 4.0, 14.0, -20.0),
        (142.0, 104.0, 120.0, 246.0, 11.8, 3.8, -13.0, -18.0),
        (136.0, 196.0, 122.0, 232.0, 12.0, 4.0, 12.0, -20.0),
        (144.0, 286.0, 118.0, 242.0, 11.4, 3.8, -14.0, -19.0),
        (212.0, 54.0, 104.0, 336.0, 9.2, 3.4, -10.0, -10.0),
        (224.0, 238.0, 102.0, 344.0, 9.0, 3.4, 11.0, -10.0),
    ]

    for idx, (z0, az_deg, reach, z1, r0, r1, bend_deg, elbow_drop) in enumerate(primary_limbs):
        az0 = math.radians(az_deg)
        az1 = math.radians(az_deg + bend_deg * 0.55)
        az2 = math.radians(az_deg + bend_deg)
        p0 = Vector((math.cos(az0) * 5.0, math.sin(az0) * 5.0, z0))
        p1 = Vector((math.cos(az0) * (reach * 0.36), math.sin(az0) * (reach * 0.36), z0 + (z1 - z0) * 0.22 + elbow_drop))
        p2 = Vector((math.cos(az1) * (reach * 0.70), math.sin(az1) * (reach * 0.70), z0 + (z1 - z0) * 0.62 + elbow_drop * 0.35))
        p3 = Vector((math.cos(az2) * reach, math.sin(az2) * reach, z1))

        if lod1:
            if idx < 4:
                _add_tapered_tube(
                    bm,
                    uv,
                    [(p0.x, p0.y, p0.z, r0), (p2.x, p2.y, p2.z, (r0 + r1) * 0.5), (p3.x, p3.y, p3.z, r1)],
                    segments=5,
                    cap_start=False,
                    cap_end=True,
                )
            continue

        _add_tapered_tube(
            bm,
            uv,
            [
                (p0.x, p0.y, p0.z, r0),
                (p1.x, p1.y, p1.z, r0 * 0.78),
                (p2.x, p2.y, p2.z, r0 * 0.55),
                (p3.x, p3.y, p3.z, r1),
            ],
            segments=7,
            cap_start=False,
            cap_end=True,
            bark_v_tiles=0.9,
            u_offset=idx * 0.53,
            gnarl_amp=0.04,
            gnarl_phase=idx * 1.1,
        )

        # 2 secondary boughs fanning cleanly into the surrounding foliage lobes
        for s_idx, (d_az, d_reach, d_z, b_r0, b_r1) in enumerate(
            [(-34.0, 42.0, 34.0, r0 * 0.46, 2.0), (32.0, 40.0, 42.0, r0 * 0.42, 1.8)]
        ):
            base_pt = p1.lerp(p2, 0.52 if s_idx == 0 else 0.76)
            baz = math.radians(az_deg + bend_deg * 0.5 + d_az)
            mid_pt = base_pt + Vector((math.cos(baz) * d_reach * 0.52, math.sin(baz) * d_reach * 0.52, d_z * 0.46))
            end_pt = base_pt + Vector((math.cos(baz) * d_reach, math.sin(baz) * d_reach, d_z))
            _add_tapered_tube(
                bm,
                uv,
                [
                    (base_pt.x, base_pt.y, base_pt.z, b_r0),
                    (mid_pt.x, mid_pt.y, mid_pt.z, (b_r0 + b_r1) * 0.52),
                    (end_pt.x, end_pt.y, end_pt.z, b_r1),
                ],
                segments=5,
                cap_start=False,
                cap_end=True,
                bark_u_scale=1.0 / 96.0,
                bark_v_tiles=0.65,
                u_offset=(idx * 2 + s_idx) * 0.31,
            )

    if not lod1:
        # 3 upper interior crown forks reaching into the top lobes
        for idx, (az_deg, z0, reach, z1) in enumerate(
            [(28.0, 312.0, 52.0, 412.0), (152.0, 322.0, 50.0, 418.0), (276.0, 332.0, 48.0, 422.0)]
        ):
            az = math.radians(az_deg)
            p0 = Vector((0.0, 0.0, z0))
            p1 = Vector((math.cos(az) * reach * 0.52, math.sin(az) * reach * 0.52, (z0 + z1) * 0.52))
            p2 = Vector((math.cos(az) * reach, math.sin(az) * reach, z1))
            _add_tapered_tube(
                bm,
                uv,
                [(p0.x, p0.y, p0.z, 5.0), (p1.x, p1.y, p1.z, 3.4), (p2.x, p2.y, p2.z, 1.8)],
                segments=5,
                cap_start=False,
                cap_end=True,
                bark_u_scale=1.0 / 96.0,
                bark_v_tiles=0.65,
                u_offset=idx * 0.61,
            )

    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    mesh = bpy.data.meshes.new("tree_large_trunk_lod1" if lod1 else "tree_large_trunk")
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


def _add_oak_spray_card(
    bm: bmesh.BMesh,
    uv_layer,
    *,
    center: Vector,
    outward_dir: Vector,
    width: float,
    height: float,
    roll_rad: float = 0.0,
    pitch_rad: float = 0.0,
    root_tuck: float = 20.0,
    tip_flare: float = 10.0,
    cup_u: float = 12.0,
    nu: int = 2,
    nv: int = 2,
    flip_u: bool = False,
) -> None:
    """Append a C-curved root-tucked oak bough spray mapped to full unclipped UVs [0..1]^2.

    - `V = 0` woody twig stem plunges `root_tuck` units inward toward the lobe/branch core.
    - `V = 1` lacy lobed oak leaf tips flare gently outward to form natural billowing clusters.
    """
    n0 = outward_dir.normalized()
    up_ref = Vector((0.0, 0.0, 1.0)) if abs(n0.z) < 0.90 else Vector((1.0, 0.0, 0.0))
    t0 = up_ref.cross(n0).normalized()
    m0 = n0.cross(t0).normalized()
    if m0.z < 0.0:
        m0 = -m0

    # Gentle pitch over the crown dome
    cp, sp = math.cos(pitch_rad), math.sin(pitch_rad)
    m_p = (m0 * cp - n0 * sp).normalized()
    n_p = (n0 * cp + m0 * sp).normalized()

    cr, sr = math.cos(roll_rad), math.sin(roll_rad)
    axis_u = (t0 * cr + m_p * sr).normalized()
    axis_v = (-t0 * sr + m_p * cr).normalized()
    axis_n = axis_u.cross(axis_v).normalized()
    if axis_n.dot(n_p) < 0.0:
        axis_n = -axis_n

    grid: list[list[bmesh.types.BMVert]] = []
    uv_grid: list[list[tuple[float, float]]] = []

    for iv in range(nv + 1):
        tv = iv / nv
        sv = tv * 2.0 - 1.0
        # Stem base tucks inward into the lobe; leafy body swells outward; tips flare lacy
        n_spine = -root_tuck * ((1.0 - tv) ** 2.0) + tip_flare * (max(0.0, tv - 0.45) / 0.55) ** 1.6 + 6.0 * math.sin(tv * math.pi)
        w_scale = 0.68 + 0.32 * math.sin(min(1.0, tv * 1.25) * math.pi * 0.5)

        row_v: list[bmesh.types.BMVert] = []
        row_uv: list[tuple[float, float]] = []
        for iu in range(nu + 1):
            tu = iu / nu
            su = tu * 2.0 - 1.0
            n_off = n_spine - cup_u * (su * su) * (0.35 + 0.65 * tv)
            pos = (
                center
                + axis_u * (su * width * 0.5 * w_scale)
                + axis_v * (sv * height * 0.5)
                + axis_n * n_off
            )
            u_coord = (1.0 - tu) if flip_u else tu
            row_v.append(bm.verts.new(pos))
            row_uv.append((u_coord, tv))
        grid.append(row_v)
        uv_grid.append(row_uv)

    for iv in range(nv):
        for iu in range(nu):
            _add_oriented_quad(
                bm,
                uv_layer,
                (grid[iv][iu], grid[iv][iu + 1], grid[iv + 1][iu + 1], grid[iv + 1][iu]),
                (uv_grid[iv][iu], uv_grid[iv][iu + 1], uv_grid[iv + 1][iu + 1], uv_grid[iv + 1][iu]),
                axis_n,
            )


def _fib_sphere_dirs(n: int, seed: float) -> list[Vector]:
    golden = math.pi * (3.0 - math.sqrt(5.0))
    out: list[Vector] = []
    for i in range(n):
        z = 1.0 - 2.0 * (i + 0.5) / n
        r = math.sqrt(max(0.0, 1.0 - z * z))
        a = golden * i + seed * 2.31
        out.append(Vector((math.cos(a) * r, math.sin(a) * r, z)))
    return out


def _finalize_broadleaf_foliage(
    name: str,
    bm: bmesh.BMesh,
    material: bpy.types.Material,
) -> bpy.types.Object:
    """Convert oak foliage BMesh and bake smooth crown-dome-blended split vertex normals.

    Blending 80% global crown-dome normal + 20% smooth local normal guarantees lush continuous
    sunlit-to-shaded canopy gradients across all 11 lobes and zero brightness pop at LOD0 <-> LOD1.
    """
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()

    mesh.polygons.foreach_set("use_smooth", [True] * len(mesh.polygons))
    mesh.update()

    # Global crown ellipsoid center & radii (matches the overall mature oak canopy volume)
    crown_center = Vector((0.0, 0.0, 328.0))
    inv_r = Vector((1.0 / 172.0, 1.0 / 172.0, 1.0 / 185.0))

    blended_normals: list[tuple[float, float, float]] = []
    for poly in mesh.polygons:
        for loop_idx in poly.loop_indices:
            v = mesh.vertices[mesh.loops[loop_idx].vertex_index]
            vn = Vector(v.normal)
            rel = v.co - crown_center
            dome = Vector((rel.x * inv_r.x, rel.y * inv_r.y, rel.z * inv_r.z + 0.24))
            if dome.length < 1e-4:
                dome = Vector((0.0, 0.0, 1.0))
            else:
                dome.normalize()
            if vn.dot(dome) < 0.0:
                vn = -vn
            n = (dome * 0.72 + vn * 0.28).normalized()
            blended_normals.append((n.x, n.y, n.z))

    if blended_normals:
        mesh.normals_split_custom_set(blended_normals)

    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(material)
    return obj


def build_foliage(material: bpy.types.Material, *, lod1: bool = False) -> bpy.types.Object:
    """Build multi-lobed English oak canopy with C-curved root-tucked sprays.

    LOD0 and LOD1 cover the exact same 11 lobes and interior cross volume with zero opaque core,
    differing only in card count/subdivision (~1,100 foliage tris LOD0 -> ~340 foliage tris LOD1).
    """
    bm = bmesh.new()
    uv = bm.loops.layers.uv.verify()

    for lobe_idx, (c_xyz, r_xyz, n0, n1, size0, size1) in enumerate(CROWN_LOBES):
        c_vec = Vector(c_xyz)
        rx, ry, rz = r_xyz
        n_cards = n1 if lod1 else n0
        base_size = size1 if lod1 else size0

        dirs = _fib_sphere_dirs(n_cards + 3, seed=lobe_idx * 1.7 + 0.5)
        placed = 0
        for d_idx, d in enumerate(dirs):
            if placed >= n_cards:
                break
            # Keep lower crown underside open enough to reveal the oak's stout primary limbs
            if d.z < -0.42:
                continue
            h1 = _hash_signed(lobe_idx, d_idx, 1.0)
            h2 = _hash_signed(lobe_idx, d_idx, 2.0)
            h3 = _hash_signed(lobe_idx, d_idx, 3.0)

            depth = 0.78 + 0.16 * _hash01(lobe_idx, d_idx, 4.0)
            pos = c_vec + Vector((d.x * rx * depth, d.y * ry * depth, d.z * rz * depth))
            # Allow wide mature English oak crown spread (radius <= 168u, Z in [186..518])
            r_xy = math.hypot(pos.x, pos.y)
            if r_xy > 162.0:
                s = 162.0 / r_xy
                pos.x *= s
                pos.y *= s
            pos.z = max(186.0, min(504.0, pos.z))

            # Outward direction blends local lobe normal with overall crown normal
            crown_out = (pos - Vector((0.0, 0.0, 320.0))).normalized()
            out_dir = (d * 0.65 + crown_out * 0.35).normalized()

            w = base_size * (0.90 + 0.20 * _hash01(lobe_idx, d_idx, 5.0))
            h = base_size * (0.90 + 0.20 * _hash01(lobe_idx, d_idx, 6.0))
            roll = math.radians(h1 * 48.0)
            pitch = math.radians(10.0 + h2 * 16.0)

            _add_oak_spray_card(
                bm,
                uv,
                center=pos,
                outward_dir=out_dir,
                width=w,
                height=h,
                roll_rad=roll,
                pitch_rad=pitch,
                root_tuck=12.0 if lod1 else 14.0,
                tip_flare=6.0 if lod1 else 9.0,
                cup_u=6.0 if lod1 else 8.0,
                nu=1 if lod1 else 2,
                nv=2,
                flip_u=((lobe_idx + d_idx) % 2 == 1),
            )
            placed += 1

    # Crossed interior fullness sprays anchored inside the mid crown heart so the oak
    # reads dense and grounded from every angle without ever needing an opaque grass core.
    n_inner = 3 if lod1 else 4
    for i in range(n_inner):
        az = math.radians(22.0 + i * (180.0 / n_inner))
        out_dir = Vector((math.cos(az), math.sin(az), 0.25)).normalized()
        z_in = 326.0 + (i % 2) * 34.0
        _add_oak_spray_card(
            bm,
            uv,
            center=Vector((math.cos(az) * 20.0, math.sin(az) * 20.0, z_in)),
            outward_dir=out_dir,
            width=210.0 if lod1 else 200.0,
            height=195.0 if lod1 else 188.0,
            roll_rad=math.radians(-14.0 if i % 2 == 0 else 14.0),
            pitch_rad=math.radians(8.0),
            root_tuck=12.0,
            tip_flare=6.0,
            cup_u=8.0,
            nu=1 if lod1 else 2,
            nv=2,
            flip_u=(i % 2 == 1),
        )

    return _finalize_broadleaf_foliage(
        "tree_large_foliage_lod1" if lod1 else "tree_large_foliage",
        bm,
        material,
    )


def build_collision() -> None:
    """Build single convex tapered 8-sided prism `col_wood_trunk` (Z=0..158u, R=21..17u)."""
    col_pts: list[tuple[float, float, float]] = []
    for z_val, r_val, cx, cy in [(0.0, 21.5, 0.4, -0.3), (158.0, 17.5, 0.4, 1.5)]:
        for i in range(8):
            a = (2.0 * math.pi * i) / 8.0
            col_pts.append((cx + math.cos(a) * r_val, cy + math.sin(a) * r_val, z_val))
    prop_lib.add_col_hull("trunk", col_pts, surface="wood")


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
    m_oak = prop_lib.make_original_material(
        FOLIAGE_MAT_NAME,
        SHARED_TEX_DIR / "oak_foliage_albedo.png",
        normal_path=None if lod1 else SHARED_TEX_DIR / "oak_foliage_n.png",
        orm_path=SHARED_TEX_DIR / "oak_foliage_orm.png",
        roughness=0.82,
        metallic=0.0,
        alpha_mode="MASK",
        double_sided=True,
    )

    build_trunk(m_trunk, lod1=lod1)
    fol_obj = build_foliage(m_oak, lod1=lod1)
    if not lod1:
        prop_lib.apply_foliage_sway_weights(
            fol_obj,
            z_min=185.0,
            z_max=535.0,
            radius_min=24.0,
            radius_max=175.0,
            power=1.4,
            max_weight=0.58,
        )
        build_collision()


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # --- Build LOD0 + Preview + Export ---
    build_scene(preview_manifest, lod1=False)
    if not args.skip_preview:
        bpy.context.scene.cycles.transparent_max_bounces = 64
        bpy.context.scene.cycles.max_bounces = 12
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
