#!/usr/bin/env python3
"""Deterministic Blender builder for `hedgerow` (Iron Valley bocage hedge segment).

A dense Central European field hedge (hawthorn / hornbeam / blackthorn) 512 u long (local X),
~96..116 u deep (local Y) and ~128..148 u tall.
- Recessed opaque core (`textures/temperate_sd/grass_dense1`) blocks sightlines completely
  while staying tucked inside the lush outer foliage shell (never exposed as a bald loaf).
- Full-unclipped (`U in [0, 1]`, `V in [0, 0.96]`) C-curved, root-tucked, tip-flaring broadleaf
  bough sprays (`models/mapobjects/tree_temperate_sd/leaves_temperate2`) emerge organically from
  inside the core across undulating lower, mid, shoulder, crown, and end-cap layers — ZERO
  straight bottom leaf cutoffs, ZERO flat hanging curtains, and ZERO sliced flat loaf ends!
- Smooth cylindrical-dome transferred vertex normals shade the entire hedge as one cohesive,
  sunlit volumetric mass (no dark flipped cards or flat-plane seams).
- Lush curved outward-splaying grass skirt (`models/foliage/grassfoliage1`, unclipped UVs)
  blends both flanks naturally into the valley floor.
- One convex `col_grass_hedge` box blocks movement, bullets, and line of sight.

Origin: ground level at the segment centre. Segments tile end-to-end every 512 u along local X
(leaf boughs overlap the seam smoothly and also cloak exposed ends at vehicle gaps). The core
is sunk to Z = -10 so it sits flush on slopes.

`hedgerow_gap/build.py` imports `build_hedge_section()` from this file to build the gate variant.

Usage:
    blender --background --python maps/ironvalley/props/hedgerow/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/hedgerow/textures.json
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
import blender_mesh_kit as kit  # noqa: E402

VFS_CORE = "textures/temperate_sd/grass_dense1"
VFS_LEAVES = "models/mapobjects/tree_temperate_sd/leaves_temperate2"
VFS_GRASS = "models/foliage/grassfoliage1"
VFS_ALPHA_SET = {VFS_LEAVES, VFS_GRASS}

HALF_LEN = 256.0
# Recessed opaque interior core (deep enough to block every sightline, tucked well inside
# the ~48..58 u billowing outer foliage shell so no smooth bare loaf shows through).
CORE_HALF_DEPTH = 34.0
CORE_HEIGHT = 104.0
# Outer foliage shell reference dimensions
HALF_DEPTH = 46.0
HEIGHT = 122.0
SINK = -10.0
COL_HALF_DEPTH = 38.0
COL_TOP = 118.0

# Full unclipped shrub bounds on `leaves_temperate2` (identical on stock & HD):
# U=0.00 / U=1.00 / V=0.96 are 0% opaque; V=0.00 is only the 3.5%-wide central stem.
LEAF_UV_FULL = (0.00, 1.00, 0.00, 0.96)
# Verified unclipped bounds on `grassfoliage1` (stems anchor at V=0.0, tips reach V~0.92):
GRASS_UV_FULL = (0.12, 0.998, 0.00, 0.95)


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def make_materials(preview_manifest: dict) -> dict:
    return {
        "core": prop_lib.make_vfs_material(
            VFS_CORE,
            fallback_srgb=(0.123, 0.133, 0.045),
            roughness=0.95,
            preview_manifest=preview_manifest,
        ),
        "leaves": prop_lib.make_vfs_material(
            VFS_LEAVES,
            fallback_srgb=(0.0999, 0.1085, 0.0693),
            roughness=0.88,
            alpha_mode="MASK",
            double_sided=True,
            preview_manifest=preview_manifest,
        ),
        "grass": prop_lib.make_vfs_material(
            VFS_GRASS,
            fallback_srgb=(0.127, 0.133, 0.066),
            roughness=0.90,
            alpha_mode="MASK",
            double_sided=True,
            preview_manifest=preview_manifest,
        ),
    }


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


def _undulation(x: float, x0: float, x1: float, seed: float) -> tuple[float, float]:
    """Natural billowing height & width offset along `x` (periodic at tileable ends)."""
    span = max(1.0, x1 - x0)
    u = (x - x0) / span
    dz = (
        9.0 * math.sin(2.0 * math.pi * u * 2.0 + seed * 1.1)
        + 5.5 * math.cos(2.0 * math.pi * u * 3.0 - seed * 0.7)
    )
    dy = (
        4.5 * math.sin(2.0 * math.pi * u * 2.0 - seed * 0.6)
        + 3.0 * math.cos(2.0 * math.pi * u * 4.0 + seed * 0.9)
    )
    return dy, dz


def _profile(
    x: float,
    x0: float,
    x1: float,
    seed: float,
    end_scale: float,
) -> list[tuple[float, float]]:
    """Closed recessed core cross-section (y, z) at station `x`."""
    dy, dz = _undulation(x, x0, x1, seed)
    ws = (1.0 + dy / 55.0) * end_scale
    top = (CORE_HEIGHT + dz * 0.65) * (0.78 + 0.22 * end_scale)
    lean = dy * 0.45 * end_scale
    half = [
        (CORE_HALF_DEPTH - 2.0, SINK),
        (CORE_HALF_DEPTH + 2.0, 26.0),
        (CORE_HALF_DEPTH, 62.0),
        (CORE_HALF_DEPTH - 8.0, top - 16.0),
        (CORE_HALF_DEPTH - 20.0, top - 3.0),
    ]
    right = [(lean + y * ws, z) for y, z in half]
    left = [(lean - y * ws, z) for y, z in reversed(half)]
    return [(y, z) for y, z in right] + [(lean, top + 2.0)] + left


def add_core(
    acc: kit.Acc,
    x0: float,
    x1: float,
    *,
    step: float,
    seed: float,
    round_start: bool,
    round_end: bool,
) -> None:
    n = max(2, int(round((x1 - x0) / step)))
    rings = []
    xs = [x0 + (x1 - x0) * i / n for i in range(n + 1)]
    for i, x in enumerate(xs):
        end_scale = 1.0
        if (i == 0 and round_start) or (i == n and round_end):
            end_scale = 0.65
        elif i == 0 or i == n:
            # Slight organic taper at segment ends so exposed vehicle-gap ends never read blocky
            end_scale = 0.90
        rings.append([Vector((x, y, z)) for y, z in _profile(x, x0, x1, seed, end_scale)])
    if round_start:
        rings.insert(
            0,
            [
                Vector((x0 - 12.0, y * 0.36, z * 0.72 if z > 0 else z))
                for y, z in _profile(x0, x0, x1, seed, 1.0)
            ],
        )
    if round_end:
        rings.append(
            [
                Vector((x1 + 12.0, y * 0.36, z * 0.72 if z > 0 else z))
                for y, z in _profile(x1, x0, x1, seed, 1.0)
            ],
        )
    vr = [[acc.bm.verts.new(p) for p in ring] for ring in rings]
    m = len(vr[0])
    for a, b in zip(vr[:-1], vr[1:]):
        for k in range(m):
            kn = (k + 1) % m
            f = acc.bm.faces.new([a[k], b[k], b[kn], a[kn]])
            f.smooth = True
    acc.bm.faces.new(list(reversed(vr[0])))
    acc.bm.faces.new(vr[-1])


def add_hedge_bough(
    bm: bmesh.BMesh,
    uv_layer,
    *,
    center: Vector,
    out_normal: Vector,
    width: float,
    height: float,
    roll_deg: float = 0.0,
    pitch_over_deg: float = 8.0,
    root_tuck: float = 16.0,
    tip_flare: float = 8.0,
    cup_u: float = 8.0,
    twist_deg: float = 0.0,
    flip_u: bool = False,
    nu: int = 2,
    nv: int = 3,
    min_z: float = -3.0,
) -> None:
    """Append a C-curved, root-tucked, tip-flaring broadleaf bough spray into `bm`.

    - Full unclipped `LEAF_UV_FULL` (`U in [0, 1]`, `V in [0, 0.96]`): zero straight edges!
    - The stem base (`tv = 0`, `V = 0.00`) tucks cleanly into the recessed core while the
      broad lush leafy canopy (`tv in [0.15..1.0]`) sits outside the core so every side
      is richly cloaked in layered foliage, with feathery leaf tips flaring softly outward.
    """
    n0 = out_normal.normalized()
    up_ref = Vector((0.0, 0.0, 1.0))
    if abs(n0.dot(up_ref)) > 0.92:
        up_ref = Vector((1.0, 0.0, 0.0))
    t0 = up_ref.cross(n0).normalized()
    m0 = n0.cross(t0).normalized()
    if m0.z < 0.0:
        m0 = -m0

    pitch = math.radians(pitch_over_deg)
    cp, sp = math.cos(pitch), math.sin(pitch)
    m_pitched = (m0 * cp - n0 * sp).normalized()
    n_pitched = (n0 * cp + m0 * sp).normalized()

    roll = math.radians(roll_deg)
    cr, sr = math.cos(roll), math.sin(roll)
    axis_u = (t0 * cr + m_pitched * sr).normalized()
    axis_v = (-t0 * sr + m_pitched * cr).normalized()
    axis_n = axis_u.cross(axis_v).normalized()
    if axis_n.dot(n_pitched) < 0.0:
        axis_n = -axis_n

    u0, u1, v0, v1 = LEAF_UV_FULL
    if flip_u:
        u0, u1 = u1, u0

    twist = math.radians(twist_deg)
    grid: list[list[bmesh.types.BMVert]] = []
    uv_grid: list[list[tuple[float, float]]] = []

    for iv in range(nv + 1):
        tv = iv / nv
        sv = tv * 2.0 - 1.0
        root_curve = -root_tuck * ((1.0 - tv) ** 2.2)
        tip_curve = tip_flare * (max(0.0, tv - 0.45) / 0.55) ** 1.8
        swell = 4.0 * math.sin(tv * math.pi)
        n_spine = root_curve + tip_curve + swell

        w_scale = 0.64 + 0.36 * math.sin(min(1.0, tv * 1.35) * math.pi * 0.5)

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
            if pos.z < min_z:
                pos.z = min_z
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


def add_curved_grass_tuft(
    bm: bmesh.BMesh,
    uv_layer,
    *,
    base: Vector,
    out_dir: Vector,
    width: float,
    height: float,
    tilt_deg: float,
    arch_out: float,
    cup_depth: float,
    flip_u: bool = False,
) -> None:
    """Append a gracefully curved, outward-splaying grass tuft card rooted at the hedge verge."""
    out = Vector((out_dir.x, out_dir.y, 0.0)).normalized()
    tan = Vector((-out.y, out.x, 0.0))
    tilt = math.radians(tilt_deg)
    sin_t, cos_t = math.sin(tilt), math.cos(tilt)

    u0, u1, v0, v1 = GRASS_UV_FULL
    if flip_u:
        u0, u1 = u1, u0

    nx, nz = 2, 2
    grid: list[list[bmesh.types.BMVert]] = []
    uv_grid: list[list[tuple[float, float]]] = []
    for iz in range(nz + 1):
        tv = iz / nz
        s_len = height * tv
        r_off = s_len * sin_t + arch_out * (tv ** 1.8)
        z_pt = base.z + s_len * cos_t - arch_out * 0.30 * (tv ** 2.4)
        w_scale = 0.75 + 0.25 * math.sin(tv * math.pi * 0.65)
        row_v = []
        row_uv = []
        for ix in range(nx + 1):
            tu = ix / nx
            sx = tu * 2.0 - 1.0
            cup = -cup_depth * (sx * sx) * (0.25 + 0.75 * tv)
            pos = (
                Vector((base.x, base.y, 0.0))
                + out * (r_off + cup)
                + tan * (sx * 0.5 * width * w_scale)
                + Vector((0.0, 0.0, z_pt))
            )
            row_v.append(bm.verts.new(pos))
            row_uv.append((u0 + (u1 - u0) * tu, v0 + (v1 - v0) * tv))
        grid.append(row_v)
        uv_grid.append(row_uv)

    for iz in range(nz):
        for ix in range(nx):
            _add_oriented_quad(
                bm,
                uv_layer,
                (grid[iz][ix], grid[iz][ix + 1], grid[iz + 1][ix + 1], grid[iz + 1][ix]),
                (uv_grid[iz][ix], uv_grid[iz][ix + 1], uv_grid[iz + 1][ix + 1], uv_grid[iz + 1][ix]),
                out,
            )


def _add_end_cap_boughs(
    bm: bmesh.BMesh,
    uv_layer,
    *,
    x_end: float,
    dir_x: float,
    seed: float,
    lod1: bool,
) -> None:
    """Cloak a hedge end (`-X` or `+X`) in lush natural foliage so vehicle-gap and gate ends
    never show a sliced flat loaf cross-section (and tileable ends interlock seamlessly)."""
    if lod1:
        specs = (
            (-28.0, 44.0, 16.0, 74.0, 82.0),
            (28.0, 48.0, 18.0, 74.0, 82.0),
            (0.0, 88.0, 42.0, 72.0, 76.0),
        )
    else:
        specs = (
            (-44.0, 26.0, 10.0, 66.0, 68.0),
            (0.0, 28.0, 12.0, 70.0, 72.0),
            (44.0, 26.0, 10.0, 66.0, 68.0),
            (-36.0, 64.0, 20.0, 66.0, 70.0),
            (4.0, 68.0, 22.0, 70.0, 72.0),
            (38.0, 62.0, 18.0, 66.0, 68.0),
            (-22.0, 96.0, 44.0, 64.0, 66.0),
            (24.0, 98.0, 48.0, 64.0, 66.0),
        )

    for k, (ang_deg, zc, el_deg, w, hh) in enumerate(specs):
        h = kit.hash01(seed, 50.0, dir_x, k)
        a = math.radians(ang_deg)
        el = math.radians(el_deg)
        nrm = Vector((dir_x * math.cos(a) * math.cos(el), math.sin(a) * math.cos(el), math.sin(el))).normalized()
        c = Vector((x_end + dir_x * (4.0 + 4.0 * math.cos(a)), math.sin(a) * 28.0, zc + (h - 0.5) * 8.0))
        add_hedge_bough(
            bm,
            uv_layer,
            center=c,
            out_normal=nrm,
            width=w,
            height=hh,
            roll_deg=(h - 0.5) * 44.0,
            pitch_over_deg=6.0,
            root_tuck=16.0,
            tip_flare=8.0,
            cup_u=8.0,
            flip_u=(k % 2 == 1),
            nu=2,
            nv=2 if lod1 else 3,
            min_z=-2.0,
        )


def add_leaf_boughs(
    bm: bmesh.BMesh,
    uv_layer,
    x0: float,
    x1: float,
    *,
    seed: float,
    lod1: bool,
    round_start: bool,
    round_end: bool,
) -> None:
    """Populate the hedgerow flanks, shoulders, billowing crest, and ends with dense
    unclipped root-tucked broadleaf boughs that completely cloak the recessed opaque core."""
    span = max(32.0, x1 - x0)

    if lod1:
        # LOD1: simplified organic boughs (~28% of LOD0 tris, zero repeating flat curtains)
        n_flank = max(2, int(round(span / 58.0)))
        for i in range(n_flank + 1):
            t = i / n_flank
            x = x0 + span * t
            dy, dz = _undulation(x, x0, x1, seed)
            for side in (-1.0, 1.0):
                h1 = kit.hash01(seed, i, side, 1.0)
                h2 = kit.hash01(seed, i, side, 2.0)
                yaw = math.radians((h1 - 0.5) * 44.0)
                nrm = Vector((math.sin(yaw), side * math.cos(yaw), 0.16 + 0.22 * h2)).normalized()
                y_surf = side * (CORE_HALF_DEPTH + 6.5 + 3.0 * h1) + dy * 0.45
                c = Vector((x + (h2 - 0.5) * 16.0, y_surf, 52.0 + dz * 0.6 + (h1 - 0.5) * 22.0))
                add_hedge_bough(
                    bm,
                    uv_layer,
                    center=c,
                    out_normal=nrm,
                    width=92.0 + 18.0 * h1,
                    height=104.0 + 18.0 * h2,
                    roll_deg=(h2 - 0.5) * 42.0,
                    pitch_over_deg=6.0 + 6.0 * h1,
                    root_tuck=16.0,
                    tip_flare=8.0,
                    cup_u=9.0,
                    flip_u=(h1 > 0.5),
                    nu=2,
                    nv=2,
                    min_z=-2.0,
                )
            # Billowing crest cap bough
            hc = kit.hash01(seed, i, 7.0)
            side_c = -1.0 if (i % 2 == 0) else 1.0
            nrm_c = Vector(((hc - 0.5) * 0.35, side_c * 0.46, 0.85)).normalized()
            c_top = Vector((x + (hc - 0.5) * 16.0, side_c * 14.0 + dy * 0.4, CORE_HEIGHT + 2.0 + dz + 8.0 * hc))
            add_hedge_bough(
                bm,
                uv_layer,
                center=c_top,
                out_normal=nrm_c,
                width=94.0 + 18.0 * hc,
                height=86.0 + 16.0 * hc,
                roll_deg=(hc - 0.5) * 52.0,
                pitch_over_deg=2.0,
                root_tuck=15.0,
                tip_flare=8.0,
                cup_u=8.0,
                flip_u=(i % 2 == 1),
                nu=2,
                nv=2,
            )
        _add_end_cap_boughs(bm, uv_layer, x_end=x0, dir_x=-1.0, seed=seed, lod1=True)
        _add_end_cap_boughs(bm, uv_layer, x_end=x1, dir_x=1.0, seed=seed, lod1=True)
        return

    # ------------------------------------------------------------------
    # LOD0: Dense overlapping multi-stratum organic foliage cloaking the core
    # completely from ground to ragged billowing skyline (zero bare loaf patches!)
    # ------------------------------------------------------------------
    n_low = max(4, int(round(span / 32.0)))
    n_mid = max(4, int(round(span / 32.0)))
    n_top = max(4, int(round(span / 36.0)))

    # 1) Low ground-hugging skirt boughs (completely hides the core base down to Z=0!)
    for i in range(n_low + 1):
        t = i / n_low
        base_x = x0 + span * t
        dy, dz = _undulation(base_x, x0, x1, seed)
        for side in (-1.0, 1.0):
            h1 = kit.hash01(seed, 10.0, i, side, 1.0)
            h2 = kit.hash01(seed, 10.0, i, side, 2.0)
            h3 = kit.hash01(seed, 10.0, i, side, 3.0)
            jx = 0.0 if (i == 0 or i == n_low) else (h1 - 0.5) * 16.0
            yaw = math.radians((h2 - 0.5) * 52.0)
            nrm = Vector((math.sin(yaw), side * math.cos(yaw), 0.10 + 0.16 * h3)).normalized()
            y_surf = side * (CORE_HALF_DEPTH + 6.5 + 4.5 * h1) + dy * 0.45
            c = Vector((base_x + jx, y_surf, 24.0 + 13.0 * h2))
            roll = (16.0 + 20.0 * h3) * (-1.0 if (i + (0 if side < 0 else 1)) % 2 == 0 else 1.0)
            add_hedge_bough(
                bm,
                uv_layer,
                center=c,
                out_normal=nrm,
                width=74.0 + 14.0 * h1,
                height=72.0 + 12.0 * h2,
                roll_deg=roll,
                pitch_over_deg=5.0 + 7.0 * h3,
                root_tuck=14.0 + 3.5 * h1,
                tip_flare=8.0 + 3.0 * h2,
                cup_u=7.5,
                twist_deg=(h2 - 0.5) * 20.0,
                flip_u=(h1 > 0.5),
                nu=2,
                nv=3,
                min_z=-2.0,
            )

    # 2) Mid-flank billowing irregular boughs (staggered in X & Z so zero horizontal seams exist)
    for i in range(n_mid):
        t = (i + 0.5) / n_mid
        base_x = x0 + span * t
        dy, dz = _undulation(base_x, x0, x1, seed)
        for side in (-1.0, 1.0):
            h1 = kit.hash01(seed, 20.0, i, side, 1.0)
            h2 = kit.hash01(seed, 20.0, i, side, 2.0)
            h3 = kit.hash01(seed, 20.0, i, side, 3.0)
            jx = (h1 - 0.5) * 18.0
            yaw = math.radians((h2 - 0.5) * 62.0)
            nrm = Vector((math.sin(yaw), side * math.cos(yaw), 0.22 + 0.24 * h3)).normalized()
            z_wave = dz * 0.75 + 9.0 * math.sin(t * math.pi * 5.0 + side * 1.4)
            y_surf = side * (CORE_HALF_DEPTH + 6.0 + 5.5 * h3) + dy * 0.45
            c = Vector((base_x + jx, y_surf, 62.0 + z_wave + (h2 - 0.5) * 18.0))
            roll = (20.0 + 22.0 * h1) * (1.0 if (i + (0 if side < 0 else 1)) % 2 == 0 else -1.0)
            add_hedge_bough(
                bm,
                uv_layer,
                center=c,
                out_normal=nrm,
                width=74.0 + 16.0 * h3,
                height=72.0 + 14.0 * h1,
                roll_deg=roll,
                pitch_over_deg=7.0 + 8.0 * h2,
                root_tuck=15.0 + 3.5 * h2,
                tip_flare=9.0 + 3.5 * h3,
                cup_u=8.0,
                twist_deg=(h3 - 0.5) * 24.0,
                flip_u=(h2 > 0.5),
                nu=2,
                nv=3,
                min_z=2.0,
            )

    # 3) Upper shoulder & billowing wild hawthorn crown (completely cloaks the core top + wavy skyline!)
    for i in range(n_top + 1):
        t = i / n_top
        base_x = x0 + span * t
        dy, dz = _undulation(base_x, x0, x1, seed)
        for side in (-1.0, 1.0):
            h1 = kit.hash01(seed, 30.0, i, side, 1.0)
            h2 = kit.hash01(seed, 30.0, i, side, 2.0)
            h3 = kit.hash01(seed, 30.0, i, side, 3.0)
            jx = 0.0 if (i == 0 or i == n_top) else (h1 - 0.5) * 18.0
            yaw_x = (h2 - 0.5) * 0.48
            el = math.radians(40.0 + 26.0 * h3)
            nrm = Vector((yaw_x, side * math.cos(el), math.sin(el))).normalized()
            c = Vector((base_x + jx, side * (22.0 + 10.0 * h1) + dy * 0.4, CORE_HEIGHT - 8.0 + dz + 11.0 * h2))
            roll = (20.0 + 24.0 * h2) * (-1.0 if i % 2 == 0 else 1.0)
            add_hedge_bough(
                bm,
                uv_layer,
                center=c,
                out_normal=nrm,
                width=72.0 + 16.0 * h1,
                height=70.0 + 14.0 * h3,
                roll_deg=roll,
                pitch_over_deg=2.0 + 7.0 * h1,
                root_tuck=14.0 + 3.0 * h2,
                tip_flare=9.0 + 4.0 * h1,
                cup_u=8.0,
                twist_deg=(h1 - 0.5) * 24.0,
                flip_u=(h3 > 0.5),
                nu=2,
                nv=3,
            )

        # Shaggy upright crown puffs breaking up the roofline with genuine wild hedgerow rhythm
        if i < n_top:
            xm = base_x + (span / n_top) * 0.5
            dym, dzm = _undulation(xm, x0, x1, seed)
            h1 = kit.hash01(seed, 40.0, i, 1.0)
            h2 = kit.hash01(seed, 40.0, i, 2.0)
            h3 = kit.hash01(seed, 40.0, i, 3.0)
            nrm = Vector(((h1 - 0.5) * 0.60, (h2 - 0.5) * 0.72, 0.84)).normalized()
            c = Vector((xm + (h3 - 0.5) * 14.0, (h1 - 0.5) * 20.0 + dym * 0.4, CORE_HEIGHT + 2.0 + dzm + 14.0 * h2))
            add_hedge_bough(
                bm,
                uv_layer,
                center=c,
                out_normal=nrm,
                width=68.0 + 18.0 * h1,
                height=66.0 + 16.0 * h3,
                roll_deg=(h2 - 0.5) * 76.0,
                pitch_over_deg=-5.0 + 8.0 * h3,
                root_tuck=14.0,
                tip_flare=9.0,
                cup_u=7.5,
                twist_deg=(h3 - 0.5) * 26.0,
                flip_u=(i % 2 == 0),
                nu=2,
                nv=3,
            )

    # 4) End-cap foliage on BOTH ends (cloaks vehicle-gap ends AND gate ends seamlessly!)
    _add_end_cap_boughs(bm, uv_layer, x_end=x0, dir_x=-1.0, seed=seed, lod1=False)
    _add_end_cap_boughs(bm, uv_layer, x_end=x1, dir_x=1.0, seed=seed, lod1=False)


def add_grass_skirt(
    bm: bmesh.BMesh,
    uv_layer,
    x0: float,
    x1: float,
    *,
    step: float,
    seed: float,
) -> None:
    """Add lush curved, outward-splaying wild grass tufts rooting both flanks into the terrain."""
    n = max(1, int(round((x1 - x0) / step)))
    for i in range(n + 1):
        x = x0 + (x1 - x0) * i / n
        dy, _ = _undulation(x, x0, x1, seed)
        for side in (-1.0, 1.0):
            h1 = kit.hash01(seed, 60.0, i, side, 1.0)
            h2 = kit.hash01(seed, 60.0, i, side, 2.0)
            yaw = math.radians((h1 - 0.5) * 68.0)
            out_dir = Vector((math.sin(yaw), side * math.cos(yaw), 0.0))
            y_base = side * (CORE_HALF_DEPTH + 3.0 + 5.0 * h1) + dy * 0.45
            base = Vector((x + (h2 - 0.5) * 18.0, y_base, -3.0))
            add_curved_grass_tuft(
                bm,
                uv_layer,
                base=base,
                out_dir=out_dir,
                width=58.0 + 18.0 * h1,
                height=34.0 + 12.0 * h2,
                tilt_deg=24.0 + 20.0 * h1,
                arch_out=8.0 + 4.5 * h2,
                cup_depth=5.0,
                flip_u=(h2 > 0.5),
            )


def _apply_hedge_dome_normals(obj: bpy.types.Object, *, blend: float = 0.72) -> None:
    """Transfer smooth cylindrical-dome outward/upward normals onto open foliage cards."""
    mesh = obj.data
    mesh.polygons.foreach_set("use_smooth", [True] * len(mesh.polygons))
    mesh.update()

    blended: list[tuple[float, float, float]] = []
    for poly in mesh.polygons:
        fn = Vector(poly.normal)
        for loop_idx in poly.loop_indices:
            v = mesh.vertices[mesh.loops[loop_idx].vertex_index]
            vn = Vector(v.normal)
            dome = Vector((0.0, v.co.y / 46.0, (max(0.0, v.co.z) - 16.0) / 96.0 + 0.42))
            if dome.length < 1e-4:
                dome = Vector((0.0, 0.0, 1.0))
            else:
                dome.normalize()
            if dome.dot(fn) < 0.0:
                dome = -dome
            n = (vn * (1.0 - blend) + dome * blend).normalized()
            blended.append((n.x, n.y, n.z))
    if blended:
        mesh.normals_split_custom_set(blended)


def _link_open_foliage(acc: kit.Acc, *, normal_blend: float = 0.72) -> bpy.types.Object | None:
    """Link an open foliage BMesh WITHOUT calling `recalc_face_normals` (preserves outward winding)."""
    if acc.is_empty():
        acc.bm.free()
        return None
    mesh = bpy.data.meshes.new(acc.name)
    acc.bm.to_mesh(mesh)
    acc.bm.free()
    obj = bpy.data.objects.new(acc.name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(acc.material)
    _apply_hedge_dome_normals(obj, blend=normal_blend)
    return obj


def build_hedge_section(
    accs: dict,
    x0: float,
    x1: float,
    *,
    lod1: bool,
    seed: float,
    round_start: bool = False,
    round_end: bool = False,
    col_label: str | None = "hedge",
) -> None:
    """Add one hedge run from `x0` to `x1` (local X) to the accumulators (+ its collision box)."""
    add_core(
        accs["core"],
        x0,
        x1,
        step=64.0 if lod1 else 32.0,
        seed=seed,
        round_start=round_start,
        round_end=round_end,
    )
    pad = 8.0 if (round_start or round_end) else 0.0
    add_leaf_boughs(
        accs["leaves"].bm,
        accs["leaves"].uv,
        x0 + (pad if round_start else 0.0),
        x1 - (pad if round_end else 0.0),
        seed=seed,
        lod1=lod1,
        round_start=round_start,
        round_end=round_end,
    )
    if not lod1:
        add_grass_skirt(
            accs["grass"].bm,
            accs["grass"].uv,
            x0 + 6.0,
            x1 - 6.0,
            step=32.0,
            seed=seed,
        )
    if col_label and not lod1:
        lo_x = x0 - (8.0 if round_start else 0.0)
        hi_x = x1 + (8.0 if round_end else 0.0)
        kit.col_box_minmax(
            col_label,
            (lo_x, -COL_HALF_DEPTH, SINK),
            (hi_x, COL_HALF_DEPTH, COL_TOP),
            surface="grass",
        )


def new_accs(mats: dict, suffix: str) -> dict:
    return {
        "core": kit.Acc(f"hedge_core{suffix}", mats["core"], units_per_tile=96.0),
        "leaves": kit.Acc(f"hedge_leaves{suffix}", mats["leaves"], box_uv=False),
        "grass": kit.Acc(f"hedge_grass{suffix}", mats["grass"], box_uv=False),
    }


def link_accs(accs: dict, *, lod1: bool) -> None:
    accs["core"].link()
    leaves = _link_open_foliage(accs["leaves"], normal_blend=0.72)
    grass = _link_open_foliage(accs["grass"], normal_blend=0.45)
    if not lod1:
        if leaves is not None:
            prop_lib.apply_foliage_sway_weights(leaves, z_min=20.0, z_max=145.0, power=1.3, max_weight=0.35)
        if grass is not None:
            prop_lib.apply_foliage_sway_weights(grass, z_min=2.0, z_max=36.0, power=1.2, max_weight=0.30)


def ensure_glb_foliage_alpha_mask(glb_path: Path, cutoff: float = 0.5) -> None:
    """Preserve `alphaMode: MASK`, `alphaCutoff`, and `doubleSided: true` after preview texture strip."""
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
        vfs = (extras.get("etgold_vfs_texture") or "").lower()
        if mname in VFS_ALPHA_SET or vfs in VFS_ALPHA_SET:
            if mat.get("alphaMode") != "MASK":
                mat["alphaMode"] = "MASK"
                mat["alphaCutoff"] = float(cutoff)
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


def build(preview_manifest: dict, *, lod1: bool) -> None:
    prop_lib.reset_scene()
    mats = make_materials(preview_manifest)
    accs = new_accs(mats, "_lod1" if lod1 else "")
    build_hedge_section(accs, -HALF_LEN, HALF_LEN, lod1=lod1, seed=1.0)
    link_accs(accs, lod1=lod1)


def main() -> None:
    args = parse_args()
    manifest = prop_lib.load_preview_manifest(args.preview_manifest)
    build(manifest, lod1=False)
    if not args.skip_preview:
        bpy.context.scene.cycles.transparent_max_bounces = 48
        prop_lib.render_preview_sheet(PROP_DIR / "preview.png", panel_size=384, samples=14)
    lod0_path = prop_lib.export_glb(PROP_DIR / "hedgerow.glb", include_collision=True)
    ensure_glb_foliage_alpha_mask(lod0_path)

    build(manifest, lod1=True)
    lod1_path = prop_lib.export_glb(PROP_DIR / "hedgerow_lod1.glb", include_collision=False)
    ensure_glb_foliage_alpha_mask(lod1_path)


if __name__ == "__main__":
    main()
