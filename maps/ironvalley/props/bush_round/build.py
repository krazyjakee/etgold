#!/usr/bin/env python3
"""Deterministic Blender Python build script for Iron Valley prop `bush_round`.

Dense rounded temperate woodland cover shrub (~128x128x96u, Z=0 grounded,
non-solid with ZERO `col_*` collision nodes). Uses 100% stock/HD VFS-referenced
materials (`leaves_temperate2` + `trunk_temperate`) so zero copyrighted pixels
are embedded in the exported `.glb` files.

Design:
- Uses full unclipped UV bounds `U in [0.00, 1.00]`, `V in [0.00, 0.96]` on
  `leaves_temperate2` (0% opaque on left/right/top edges; only the thin central
  woody stem touches V=0.00). Zero straight horizontal/vertical leaf cutoffs!
- Every outer bough card uses a C-curved root-tucked profile: the stem base
  (`V=0.00`) plunges deeply inward into the bush's dark woody interior while the
  lush leafy canopy (`V=0.15..0.96`) swells outward and curves softly upward
  over the bush dome — presenting broad sunlit foliage faces to eye-level,
  oblique, and elevated cameras with zero floating bottom edges.
- Guaranteed outward face winding + smooth ellipsoidal dome-blended vertex
  normals eliminate harsh flat-card lighting seams and dark flipped cards.

Usage:
    blender --background --python maps/ironvalley/props/bush_round/build.py -- \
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

# Full unclipped shrub bounds on `leaves_temperate2` (identical alpha silhouette on stock & HD):
# U=0.00 and U=1.00 are 0% opaque, V=0.96 is 0% opaque, and V=0.00 is only the 3.5%-wide central stem.
LEAF_UV_FULL = (0.00, 1.00, 0.00, 0.96)


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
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


def _ground_point(p: Vector, z_min: float = 0.0) -> Vector:
    return Vector((p.x, p.y, max(z_min, p.z)))


def _add_oriented_quad(
    bm: bmesh.BMesh,
    uv_layer,
    verts: tuple[bmesh.types.BMVert, bmesh.types.BMVert, bmesh.types.BMVert, bmesh.types.BMVert],
    uvs: tuple[tuple[float, float], tuple[float, float], tuple[float, float], tuple[float, float]],
    outward_hint: Vector,
) -> None:
    """Create a smooth quad whose geometric face normal agrees with `outward_hint`."""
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


def add_curved_lobe_bough(
    bm: bmesh.BMesh,
    uv_layer,
    *,
    azimuth_deg: float,
    elev_deg: float,
    dome_rx: float = 45.0,
    dome_ry: float = 45.0,
    dome_rz: float = 68.0,
    dome_z0: float = 16.0,
    radial_offset: float = 0.0,
    roll_deg: float = 0.0,
    pitch_over_deg: float = 18.0,
    yaw_offset_deg: float = 0.0,
    width: float = 68.0,
    height: float = 68.0,
    root_tuck: float = 24.0,
    tip_tuck: float = 6.0,
    cup_u: float = 11.0,
    twist_deg: float = 0.0,
    flip_u: bool = False,
    nu: int = 2,
    nv: int = 3,
    uv_rect: tuple[float, float, float, float] = LEAF_UV_FULL,
) -> None:
    """Append a C-curved, root-tucked broadleaf bough spray over the bush dome.

    - Uses full unclipped `V in [0.00, 0.96]`, `U in [0.00, 1.00]`.
    - The bottom stem edge (`tv = 0`, `V = 0.00`) plunges `root_tuck` units DEEPLY
      inside the bush core along `-axis_n` so the stem roots organically inside the
      shrub and zero straight bottom edges or hanging gaps ever appear.
    - The lush leafy body (`tv in [0.25..1.0]`) swells outward & upward over the dome
      so broad sunlit foliage faces eye-level, oblique, and top-down views cleanly.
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
            dome_z0 + (dome_rz + radial_offset * 0.55) * se,
        )
    )

    ca2, sa2 = math.cos(az + yaw_off), math.sin(az + yaw_off)
    n0 = Vector((ce * ca2 / dome_rx, ce * sa2 / dome_ry, se / dome_rz)).normalized()
    t0 = Vector((-sa2, ca2, 0.0))
    m0 = n0.cross(t0).normalized()
    if m0.z < 0.0:
        m0 = -m0

    # Pitch top gently over the dome so normals catch sky/sunlight warmly
    cp, sp = math.cos(pitch), math.sin(pitch)
    m_pitched = (m0 * cp - n0 * sp).normalized()
    n_pitched = (n0 * cp + m0 * sp).normalized()

    cr, sr = math.cos(roll), math.sin(roll)
    axis_u = (t0 * cr + m_pitched * sr).normalized()
    axis_v = (-t0 * sr + m_pitched * cr).normalized()
    axis_n = axis_u.cross(axis_v).normalized()
    if axis_n.dot(n_pitched) < 0.0:
        axis_n = -axis_n

    u0, u1, v0, v1 = uv_rect
    if flip_u:
        u0, u1 = u1, u0

    grid: list[list[bmesh.types.BMVert]] = []
    uv_grid: list[list[tuple[float, float]]] = []

    for iv in range(nv + 1):
        tv = iv / nv  # 0 at inner stem base (V=0), 1 at outer feathery tips (V=0.96)
        sv = tv * 2.0 - 1.0  # -1..+1
        # Asymmetric organic branch curve: stem base (tv=0) tucks cleanly inside the shrub core
        # so zero straight bottom edges appear, while feathery leaf tips (tv->1) flare softly
        # outward (`tip_tuck` negative = outward flare) so lacy leaf tips form the silhouette!
        root_curve = -root_tuck * ((1.0 - tv) ** 2.1)
        tip_curve = -tip_tuck * (max(0.0, tv - 0.50) / 0.50) ** 1.8
        swell = 3.5 * math.sin(tv * math.pi)
        n_spine = root_curve + tip_curve + swell

        # Slightly taper the buried stem corners at tv=0 so transparent base never pokes out
        w_scale = 0.62 + 0.38 * math.sin(min(1.0, tv * 1.35) * math.pi * 0.5)

        ang = twist * sv
        ct, st = math.cos(ang), math.sin(ang)
        u_vec = axis_u * ct + axis_n * st
        n_vec = -axis_u * st + axis_n * ct

        row_v: list[bmesh.types.BMVert] = []
        row_uv: list[tuple[float, float]] = []
        for iu in range(nu + 1):
            tu = iu / nu
            su = tu * 2.0 - 1.0
            n_off = n_spine - cup_u * (su * su) * (0.35 + 0.65 * tv)
            pos = (
                center
                + u_vec * (su * width * 0.5 * w_scale)
                + axis_v * (sv * height * 0.5)
                + n_vec * n_off
            )
            pos = _ground_point(pos, 0.0)
            row_v.append(bm.verts.new(pos))
            row_uv.append((u0 + (u1 - u0) * tu, v0 + (v1 - v0) * tv))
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


def add_interior_core_card(
    bm: bmesh.BMesh,
    uv_layer,
    *,
    anchor: tuple[float, float, float],
    azimuth_deg: float,
    tilt_deg: float = 6.0,
    width: float = 96.0,
    height: float = 90.0,
    cup_depth: float = 10.0,
    arch_depth: float = 8.0,
    flip_u: bool = False,
    nu: int = 2,
    nv: int = 3,
    uv_rect: tuple[float, float, float, float] = LEAF_UV_FULL,
) -> None:
    """Append a grounded, full-unclipped crossed interior core shrub card for solid cover."""
    az = math.radians(azimuth_deg)
    ti = math.radians(tilt_deg)
    radial = Vector((math.cos(az), math.sin(az), 0.0))
    tangent = Vector((-math.sin(az), math.cos(az), 0.0))
    up = Vector((0.0, 0.0, 1.0))

    growth = (up * math.cos(ti) - radial * math.sin(ti)).normalized()
    normal = (radial * math.cos(ti) + up * math.sin(ti)).normalized()

    origin = Vector(anchor)
    u0, u1, v0, v1 = uv_rect
    if flip_u:
        u0, u1 = u1, u0

    grid: list[list[bmesh.types.BMVert]] = []
    uv_grid: list[list[tuple[float, float]]] = []

    for iv in range(nv + 1):
        tv = iv / nv
        w_scale = 0.72 + 0.28 * math.sin(min(1.0, tv * 1.2) * math.pi * 0.5)
        row_v: list[bmesh.types.BMVert] = []
        row_uv: list[tuple[float, float]] = []
        for iu in range(nu + 1):
            tu = iu / nu
            su = tu * 2.0 - 1.0
            n_off = -cup_depth * (su * su) + arch_depth * math.sin(tv * math.pi)
            h_round = -height * 0.10 * (su * su) * (tv * tv)
            pos = (
                origin
                + tangent * (su * width * 0.5 * w_scale)
                + growth * (tv * height + h_round)
                + normal * n_off
            )
            pos = _ground_point(pos, 0.0)
            row_v.append(bm.verts.new(pos))
            row_uv.append((u0 + (u1 - u0) * tu, v0 + (v1 - v0) * tv))
        grid.append(row_v)
        uv_grid.append(row_uv)

    for iv in range(nv):
        for iu in range(nu):
            _add_oriented_quad(
                bm,
                uv_layer,
                (grid[iv][iu], grid[iv][iu + 1], grid[iv + 1][iu + 1], grid[iv + 1][iu]),
                (uv_grid[iv][iu], uv_grid[iv][iu + 1], uv_grid[iv + 1][iu + 1], uv_grid[iv + 1][iu]),
                normal,
            )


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


def _finalize_foliage_object(
    name: str,
    bm: bmesh.BMesh,
    material: bpy.types.Material,
) -> bpy.types.Object:
    """Convert open foliage BMesh to a smooth-shaded mesh with dome-transferred normals."""
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()

    mesh.polygons.foreach_set("use_smooth", [True] * len(mesh.polygons))
    mesh.update()

    blended_normals: list[tuple[float, float, float]] = []
    for poly in mesh.polygons:
        fn = Vector(poly.normal)
        for loop_idx in poly.loop_indices:
            v = mesh.vertices[mesh.loops[loop_idx].vertex_index]
            vn = Vector(v.normal)
            dome = Vector((v.co.x / 54.0, v.co.y / 54.0, (max(0.0, v.co.z) - 6.0) / 68.0 + 0.35))
            if dome.length < 1e-4:
                dome = Vector((0.0, 0.0, 1.0))
            else:
                dome.normalize()
            if dome.dot(fn) < 0.0:
                dome = -dome
            n = (vn * 0.28 + dome * 0.72).normalized()
            blended_normals.append((n.x, n.y, n.z))
    if blended_normals:
        mesh.normals_split_custom_set(blended_normals)

    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(material)
    return obj


def _finalize_solid_object(name: str, bm: bmesh.BMesh, material: bpy.types.Material) -> bpy.types.Object:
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
    # Primitive 1: C-curved root-tucked broadleaf lobes (27 cards = 324 tris)
    # Full unclipped `leaves_temperate2` (V in [0.00..0.96]), stem buried cleanly
    # inside the shrub core while leafy clusters face outward & upward.
    # Irregular multi-lobed woodland proportions (~126x126x94u, plump & shaggy,
    # never a beehive or trimmed topiary ball).
    # ------------------------------------------------------------------
    bm_fol = bmesh.new()
    uv_fol = bm_fol.loops.layers.uv.verify()

    # Asymmetric organic lobe modulation around azimuth (creates 4 natural woody bough swells)
    def lobe_radius_mod(az_deg: float) -> float:
        a = math.radians(az_deg)
        return 6.5 * math.sin(3.0 * a + 0.5) + 4.0 * math.cos(2.0 * a - 1.1) + 2.5 * math.sin(5.0 * a)

    # Layer A: 9 lower-dome billowing skirt lobes hugging the ground (r ~ 56..64u, Z=0..56u)
    n_low = 9
    for i in range(n_low):
        h1 = _hash01(1.0, i, 1.0)
        h2 = _hash01(1.0, i, 2.0)
        h3 = _hash01(1.0, i, 3.0)
        az = i * (360.0 / n_low) + 8.0 + (h1 - 0.5) * 18.0
        roll = (24.0 + 20.0 * h2) * (-1.0 if i % 2 == 0 else 1.0)
        add_curved_lobe_bough(
            bm_fol,
            uv_fol,
            azimuth_deg=az,
            elev_deg=8.0 + 11.0 * h3,
            dome_rx=46.5,
            dome_ry=46.5,
            dome_rz=56.0,
            dome_z0=14.0,
            radial_offset=lobe_radius_mod(az) + (-2.0 + 5.0 * h1),
            roll_deg=roll,
            pitch_over_deg=4.0 + 7.0 * h2,
            yaw_offset_deg=(h3 - 0.5) * 34.0,
            width=66.0 + 10.0 * h1,
            height=64.0 + 9.0 * h2,
            root_tuck=16.0 + 4.0 * h3,
            tip_tuck=-7.5 - 3.0 * h1,
            cup_u=7.5,
            twist_deg=(h2 - 0.5) * 24.0,
            flip_u=(i % 2 == 1),
            nu=2,
            nv=3,
        )

    # Layer B: 8 mid-shoulder irregular wild bough clusters (el = 30..46 deg)
    n_mid = 8
    for i in range(n_mid):
        h1 = _hash01(2.0, i, 1.0)
        h2 = _hash01(2.0, i, 2.0)
        h3 = _hash01(2.0, i, 3.0)
        az = i * (360.0 / n_mid) + 26.0 + (h1 - 0.5) * 20.0
        roll = (26.0 + 22.0 * h1) * (1.0 if i % 2 == 0 else -1.0)
        add_curved_lobe_bough(
            bm_fol,
            uv_fol,
            azimuth_deg=az,
            elev_deg=30.0 + 16.0 * h2,
            dome_rx=44.5,
            dome_ry=44.5,
            dome_rz=58.0,
            dome_z0=15.0,
            radial_offset=lobe_radius_mod(az) * 0.9 + (-3.0 + 7.0 * h3),
            roll_deg=roll,
            pitch_over_deg=2.0 + 7.0 * h1,
            yaw_offset_deg=(h2 - 0.5) * 38.0,
            width=62.0 + 10.0 * h3,
            height=62.0 + 10.0 * h1,
            root_tuck=14.0 + 4.0 * h2,
            tip_tuck=-8.0 - 3.5 * h3,
            cup_u=7.5,
            twist_deg=(h3 - 0.5) * 26.0,
            flip_u=(i % 2 == 0),
            nu=2,
            nv=3,
        )

    # Layer C: 7 shaggy sunlit crown sprays flaring upward & outward to break up the top silhouette
    n_top = 7
    for i in range(n_top):
        h1 = _hash01(3.0, i, 1.0)
        h2 = _hash01(3.0, i, 2.0)
        h3 = _hash01(3.0, i, 3.0)
        az = i * (360.0 / n_top) + 12.0 + (h1 - 0.5) * 24.0
        roll = (28.0 + 22.0 * h2) * (-1.0 if i % 2 == 0 else 1.0)
        add_curved_lobe_bough(
            bm_fol,
            uv_fol,
            azimuth_deg=az,
            elev_deg=54.0 + 22.0 * h3,
            dome_rx=40.0,
            dome_ry=40.0,
            dome_rz=60.0 + 7.0 * h1,
            dome_z0=16.0,
            radial_offset=lobe_radius_mod(az) * 0.55 + (-1.5 + 6.0 * h2),
            roll_deg=roll,
            pitch_over_deg=-4.0 + 8.0 * h2,
            yaw_offset_deg=(h3 - 0.5) * 40.0,
            width=56.0 + 9.0 * h1,
            height=58.0 + 10.0 * h2,
            root_tuck=13.0,
            tip_tuck=-7.0 - 3.0 * h1,
            cup_u=7.0,
            twist_deg=(h1 - 0.5) * 24.0,
            flip_u=(i % 2 == 1),
            nu=2,
            nv=3,
        )

    # Layer D: 4 grounded crossed interior core sprays for solid cover through the bush center
    for az, w, h, flip in (
        (16.0, 100.0, 92.0, False),
        (62.0, 98.0, 95.0, True),
        (108.0, 102.0, 88.0, False),
        (152.0, 96.0, 90.0, True),
    ):
        add_interior_core_card(
            bm_fol,
            uv_fol,
            anchor=(0.0, 0.0, 0.0),
            azimuth_deg=az,
            tilt_deg=5.0,
            width=w,
            height=h,
            cup_depth=10.0,
            arch_depth=8.0,
            flip_u=flip,
            nu=2,
            nv=3,
        )

    fol_obj = _finalize_foliage_object("bush_foliage", bm_fol, m_leaves)
    prop_lib.apply_foliage_sway_weights(
        fol_obj,
        z_min=3.0,
        z_max=92.0,
        radius_min=8.0,
        radius_max=62.0,
        power=1.4,
        max_weight=0.85,
    )

    # ------------------------------------------------------------------
    # Primitive 2: Low hidden dark-brown woody interior twigs
    # ------------------------------------------------------------------
    bm_twig = bmesh.new()
    uv_twig = bm_twig.loops.layers.uv.verify()

    stem_specs = [
        (16.0, 2.2, 16.0, 14.0, 34.0, 36.0, 10.0, 2.8, 1.4),
        (76.0, 2.4, 18.0, 13.0, 36.0, 32.0, -12.0, 2.6, 1.3),
        (138.0, 2.1, 15.0, 15.0, 33.0, 38.0, 9.0, 2.9, 1.4),
        (198.0, 2.3, 17.0, 14.0, 35.0, 34.0, -11.0, 2.7, 1.3),
        (258.0, 2.4, 16.0, 15.0, 34.0, 37.0, 10.0, 2.8, 1.4),
        (318.0, 2.2, 18.0, 13.0, 35.0, 33.0, -9.0, 2.6, 1.3),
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

    for idx, fork_az_off, fork_len, fork_dz in (
        (0, -34.0, 17.0, 15.0),
        (2, 32.0, 18.0, 14.0),
        (4, -30.0, 16.0, 16.0),
    ):
        elbow_pt, base_az = elbows[idx]
        fa = math.radians(base_az + fork_az_off)
        tip_pt = elbow_pt + Vector((fork_len * math.cos(fa), fork_len * math.sin(fa), fork_dz))
        add_tapered_twig(bm_twig, uv_twig, [elbow_pt, tip_pt], [1.1, 0.0], sides=4)

    _finalize_solid_object("bush_twigs", bm_twig, m_trunk)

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

    # LOD1: 7 simplified unclipped curved cards (56..64 tris = ~20% of LOD0, zero col_*)
    bm_lod1 = bmesh.new()
    uv_lod1 = bm_lod1.loops.layers.uv.verify()

    # 3 star-crossed grounded interior sprays matching LOD0's full 128x128x96u silhouette
    for az, flip in ((14.0, False), (74.0, True), (134.0, False)):
        add_interior_core_card(
            bm_lod1,
            uv_lod1,
            anchor=(0.0, 0.0, 0.0),
            azimuth_deg=az,
            tilt_deg=5.0,
            width=122.0,
            height=94.0,
            cup_depth=11.0,
            arch_depth=9.0,
            flip_u=flip,
            nu=2,
            nv=2,
        )

    # 4 root-tucked shoulder/cap lobes so elevated & 3/4 views stay plump and sunlit
    for i in range(4):
        az = i * 90.0 + 40.0
        add_curved_lobe_bough(
            bm_lod1,
            uv_lod1,
            azimuth_deg=az,
            elev_deg=48.0,
            dome_rx=44.0,
            dome_ry=44.0,
            dome_rz=68.0,
            dome_z0=16.0,
            radial_offset=2.0,
            roll_deg=22.0 if i % 2 == 0 else -22.0,
            pitch_over_deg=12.0,
            yaw_offset_deg=10.0 if i % 2 == 0 else -10.0,
            width=76.0,
            height=76.0,
            root_tuck=22.0,
            tip_tuck=6.0,
            cup_u=11.0,
            flip_u=(i % 2 == 1),
            nu=2,
            nv=2,
        )

    _finalize_foliage_object("bush_foliage_lod1", bm_lod1, m_leaves)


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
        bpy.context.scene.cycles.transparent_max_bounces = 48
        prop_lib.render_preview_sheet(
            PROP_DIR / "preview.png",
            panel_size=384,
            samples=16,
            show_collision_panel=False,
        )
    lod0_path = prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)
    ensure_glb_foliage_alpha_mask(lod0_path)

    # Build and export LOD1 (zero col_* nodes, zero wind sway)
    build_lod1(preview_manifest)
    lod1_path = prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)
    ensure_glb_foliage_alpha_mask(lod1_path)


if __name__ == "__main__":
    main()
