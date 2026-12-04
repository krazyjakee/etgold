#!/usr/bin/env python3
"""Blender Python build script for Iron Valley prop `tarp_cargo_stack`.

WWII military cargo pallet (96x72x52u, id Tech 3 Z-up, 32u = 1m) with slatted
timber base, stacked supply crates peeking out underneath, sculpted olive-drab
heavy canvas tarpaulin with corner pleats and weighted stitched hem, oxidized
iron grommets, and braided hemp lashing ropes tied to the pallet rails.

Usage:
    blender --background --python maps/iron_valley/props/tarp_cargo_stack/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/tarp_cargo_stack/textures.json
"""

from __future__ import annotations

import argparse
import math
import sys
from pathlib import Path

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
TEX_DIR = PROP_DIR / "textures"

# Target dimensions in id Tech 3 Z-up units (32u = 1m)
LX = 96.0
LY = 72.0
LZ = 52.0
PALLET_H = 6.0


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def _append_box(
    bm: bmesh.BMesh,
    center: tuple[float, float, float],
    size: tuple[float, float, float],
    *,
    rotation_deg: tuple[float, float, float] = (0.0, 0.0, 0.0),
    bevel_width: float = 0.0,
    bevel_segments: int = 1,
    uv_scale: tuple[float, float] = (128.0, 128.0),
    uv_rotate_z_90: bool = False,
    fit_side_uv: bool = False,
    uv_offset: tuple[float, float] = (0.0, 0.0),
) -> None:
    """Create a box (optionally beveled) directly into `bm` with clean UVs."""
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
    rot_m = Euler([math.radians(a) for a in rotation_deg], "XYZ").to_matrix().to_4x4()
    trans_m = Matrix.Translation(Vector(center))
    xform = trans_m @ rot_m

    # Compute UVs in local box space before merging so grain aligns cleanly with boards/crates
    uv_layer = tmp.loops.layers.uv.verify()
    sx, sy, sz = max(1e-4, size[0]), max(1e-4, size[1]), max(1e-4, size[2])
    inv_u = 1.0 / max(1e-4, uv_scale[0])
    inv_v = 1.0 / max(1e-4, uv_scale[1])
    ou, ov = uv_offset
    for face in tmp.faces:
        n = face.normal
        ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
        for loop in face.loops:
            co = loop.vert.co
            if fit_side_uv and az < 0.7:
                if ax >= ay:
                    u = (co.y / sy) + 0.5
                    v = (co.z / sz) + 0.5
                else:
                    u = (co.x / sx) + 0.5
                    v = (co.z / sz) + 0.5
            else:
                if az >= ax and az >= ay:
                    if uv_rotate_z_90:
                        u, v = co.y * inv_u + ou, co.x * inv_v + ov
                    else:
                        u, v = co.x * inv_u + ou, co.y * inv_v + ov
                elif ax >= ay:
                    u, v = co.y * inv_u + ou, co.z * inv_v + ov
                else:
                    u, v = co.x * inv_u + ou, co.z * inv_v + ov
            loop[uv_layer].uv = (u, v)

    bmesh.ops.transform(tmp, matrix=xform, verts=tmp.verts)
    _merge_bmesh(bm, tmp)
    tmp.free()


def _merge_bmesh(dst: bmesh.BMesh, src: bmesh.BMesh) -> None:
    """Copy geometry + UV layer + smooth flags from `src` into `dst`."""
    src_uv = src.loops.layers.uv.verify()
    dst_uv = dst.loops.layers.uv.verify()
    vmap: dict[int, bmesh.types.BMVert] = {}
    src.verts.index_update()
    for v in src.verts:
        vmap[v.index] = dst.verts.new(v.co)
    for f in src.faces:
        try:
            nf = dst.faces.new([vmap[v.index] for v in f.verts])
        except ValueError:
            continue
        nf.smooth = f.smooth
        for sl, dl in zip(f.loops, nf.loops):
            dl[dst_uv].uv = sl[src_uv].uv


def _finalize_mesh(name: str, bm: bmesh.BMesh, material: bpy.types.Material) -> bpy.types.Object:
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(material)
    return obj


def _build_pallet(bm: bmesh.BMesh, *, lod1: bool) -> None:
    """Build 96x72x6u WWII 3-runner slatted timber cargo pallet."""
    runner_w = 6.0
    runner_ys = (-LY * 0.5 + runner_w * 0.5, 0.0, LY * 0.5 - runner_w * 0.5)

    if lod1:
        # Simplified 3 runners + 4 coarse deck planks
        for ry in runner_ys:
            _append_box(
                bm,
                center=(0.0, ry, 2.0),
                size=(LX, runner_w, 4.0),
                uv_scale=(96.0, 48.0),
            )
        for i in range(4):
            sx = -LX * 0.375 + i * (LX * 0.25)
            _append_box(
                bm,
                center=(sx, 0.0, 5.0),
                size=(22.0, LY, 2.0),
                uv_scale=(96.0, 48.0),
                uv_rotate_z_90=True,
            )
        return

    # 1) 3 bottom longitudinal runners along X (Z = 0.0 .. 1.6u)
    runner_h = 1.6
    for idx, ry in enumerate(runner_ys):
        _append_box(
            bm,
            center=(0.0, ry, runner_h * 0.5),
            size=(LX, runner_w, runner_h),
            uv_scale=(96.0, 48.0),
            uv_offset=(idx * 0.23, idx * 0.17),
        )

    # 2) 9 stout timber spacer blocks (Z = 1.6 .. 4.3u) creating forklift openings on all 4 sides
    block_h = 2.7
    block_z = runner_h + block_h * 0.5
    block_xs = (-LX * 0.5 + 4.5, 0.0, LX * 0.5 - 4.5)
    for ix, bx in enumerate(block_xs):
        for iy, by in enumerate(runner_ys):
            _append_box(
                bm,
                center=(bx, by, block_z),
                size=(9.0, runner_w, block_h),
                uv_scale=(64.0, 32.0),
                uv_offset=(ix * 0.31, iy * 0.19),
            )

    # 3) 8 slatted top deck boards spanning Y (Z = 4.3 .. 6.0u)
    slat_h = PALLET_H - (runner_h + block_h)
    slat_z = PALLET_H - slat_h * 0.5
    num_slats = 8
    slat_w = 10.2
    gap = (LX - num_slats * slat_w) / (num_slats - 1)
    x_start = -LX * 0.5 + slat_w * 0.5
    for i in range(num_slats):
        sx = x_start + i * (slat_w + gap)
        _append_box(
            bm,
            center=(sx, 0.0, slat_z),
            size=(slat_w, LY, slat_h),
            uv_scale=(96.0, 48.0),
            uv_rotate_z_90=True,
            uv_offset=(i * 0.13, i * 0.27),
        )


def _add_framed_crate(
    bm_crate: bmesh.BMesh,
    bm_metal: bmesh.BMesh,
    center: tuple[float, float, float],
    size: tuple[float, float, float],
    *,
    outer_sx: float,
    outer_sy: float,
    add_straps: bool = True,
) -> None:
    """Add a WWII wooden supply crate with recessed plank faces & exterior framing battens."""
    cx, cy, cz = center
    sx, sy, sz = size
    batten = 2.4
    recess = 1.1

    # Main recessed box body (fits box_m01 framing nicely on sides)
    _append_box(
        bm_crate,
        center=(cx, cy, cz),
        size=(sx - recess * 2.0, sy - recess * 2.0, sz - recess * 1.5),
        fit_side_uv=True,
        uv_scale=(64.0, 32.0),
    )

    # Vertical corner posts on exterior-visible corners (3 of 4 corners; skip hidden center corner)
    for ox in (-1.0, 1.0):
        for oy in (-1.0, 1.0):
            if ox == -outer_sx and oy == -outer_sy:
                continue
            _append_box(
                bm_crate,
                center=(cx + ox * (sx * 0.5 - batten * 0.5), cy + oy * (sy * 0.5 - batten * 0.5), cz),
                size=(batten, batten, sz),
                uv_scale=(48.0, 24.0),
            )

    # Bottom horizontal rails + exterior center cleat on the two visible outer faces
    rz_bot = cz - (sz * 0.5 - batten * 0.5)
    _append_box(
        bm_crate,
        center=(cx, cy + outer_sy * (sy * 0.5 - batten * 0.5), rz_bot),
        size=(sx - batten * 2.0, batten, batten),
        uv_scale=(48.0, 24.0),
    )
    _append_box(
        bm_crate,
        center=(cx + outer_sx * (sx * 0.5 - batten * 0.5), cy, rz_bot),
        size=(batten, sy - batten * 2.0, batten),
        uv_scale=(48.0, 24.0),
    )
    _append_box(
        bm_crate,
        center=(cx, cy + outer_sy * (sy * 0.5 - batten * 0.45), cz),
        size=(batten * 0.9, batten * 0.85, sz - batten * 1.8),
        uv_scale=(48.0, 24.0),
    )

    if add_straps:
        # Dark oxidized iron corner brackets on the outer corner & outer flanking corners
        strap_w = 1.6
        for ox, oy in ((outer_sx, outer_sy), (-outer_sx, outer_sy), (outer_sx, -outer_sy)):
            _append_box(
                bm_metal,
                center=(
                    cx + ox * (sx * 0.5 - 1.4),
                    cy + oy * (sy * 0.5 - 1.4),
                    cz - sz * 0.5 + 3.2,
                ),
                size=(3.4, 3.4, strap_w),
                uv_scale=(24.0, 24.0),
            )


def _build_crates(bm_crate: bmesh.BMesh, bm_metal: bmesh.BMesh, *, lod1: bool) -> None:
    """Build stepped stack of wooden supply crates resting on the pallet (Z >= 6.0u)."""
    if lod1:
        # Single clean peeking crate block underneath the simplified LOD1 tarp
        _append_box(
            bm_crate,
            center=(0.0, 0.0, PALLET_H + 10.5),
            size=(82.0, 58.0, 21.0),
            fit_side_uv=True,
            uv_scale=(64.0, 32.0),
        )
        return

    # Lower tier: 4 slightly varied crates (2x2 layout) resting directly on pallet Z=6.0u
    # Visible around lower perimeter below the arched tarp hem
    crates = [
        # (center_x, center_y, z0, sx, sy, sz, outer_sx, outer_sy)
        (-21.2, -15.4, PALLET_H, 40.4, 28.8, 21.0, -1.0, -1.0),
        (20.6, -15.0, PALLET_H, 39.8, 28.0, 20.0, 1.0, -1.0),
        (-20.8, 15.2, PALLET_H, 40.0, 28.6, 20.5, -1.0, 1.0),
        (21.0, 15.0, PALLET_H, 40.2, 28.4, 21.5, 1.0, 1.0),
    ]
    for cx, cy, z0, sx, sy, sz, osx, osy in crates:
        _add_framed_crate(
            bm_crate,
            bm_metal,
            (cx, cy, z0 + sz * 0.5),
            (sx, sy, sz),
            outer_sx=osx,
            outer_sy=osy,
            add_straps=True,
        )

    # Inner solid backing core behind the bottom crate gaps so no hollow void shows
    _append_box(
        bm_crate,
        center=(0.0, 0.0, PALLET_H + 11.0),
        size=(72.0, 48.0, 22.0),
        uv_scale=(64.0, 32.0),
    )

    # Mid tier (partially under tarp shoulder) so underside view looking up never sees empty space
    _append_box(
        bm_crate,
        center=(-0.8, 0.2, PALLET_H + 26.5),
        size=(76.0, 52.0, 12.0),
        uv_scale=(64.0, 32.0),
    )


def _smoothstep(edge0: float, edge1: float, x: float) -> float:
    t = max(0.0, min(1.0, (x - edge0) / max(1e-6, edge1 - edge0)))
    return t * t * (3.0 - 2.0 * t)


def _tarp_surface_point(u: float, v: float) -> tuple[float, float, float]:
    """Evaluate 3D point on the sculpted draped WWII olive-drab tarpaulin for (u, v) in [-1, 1]^2.

    Shape language matched to reference.png & Iron Valley rail depot concept art:
    - Stepped, slightly asymmetric top crown peaking at Z = 52.0u
    - Taut sloped shoulders descending over the stepped mid-tier crates
    - Hanging vertical skirts wrapping the 84x60u crate stack
    - Classic folded corner pleats ("dog-ears") flaring slightly and dipping down to Z ~ 10.5..12u
    - Arched side hems rising to Z ~ 18..21.5u so the framed wooden crates peek out underneath
    - Crisp vertical drapery folds along the skirts
    """
    au, av = abs(u), abs(v)
    r = max(au, av)  # L-infinity distance from center: 0 at crown center, 1 at bottom hem
    su = 1.0 if u >= 0.0 else -1.0
    sv = 1.0 if v >= 0.0 else -1.0

    # Key radial milestones in parameter space:
    # r in [0.00, 0.34]: top crown plateau (steep-edged upper crate)
    # r in [0.34, 0.58]: sloped tent-like transition down to main crate shoulder
    # r in [0.58, 1.00]: hanging vertical skirt down to weighted bottom hem
    r_crown = 0.34
    r_shoulder = 0.58

    # Footprint half-extents at crown, shoulder, and hem
    cx_crown, cy_crown = 24.5, 14.5
    cx_sh, cy_sh = 41.8, 29.8
    cx_hem, cy_hem = 43.2, 31.2

    # Slight realistic crown offset toward -X (asymmetric stacked cargo under tarp)
    crown_shift_x = -2.2 * (1.0 - _smoothstep(0.15, 0.70, r))
    crown_shift_y = 0.8 * (1.0 - _smoothstep(0.15, 0.70, r))

    # Map u, v piecewise-smoothly to base (x, y)
    def axis_coord(val: float, c_crown: float, c_sh: float, c_hem: float) -> float:
        a = abs(val)
        s = 1.0 if val >= 0.0 else -1.0
        if a <= r_crown:
            return s * (a / r_crown) * c_crown
        elif a <= r_shoulder:
            t = (a - r_crown) / (r_shoulder - r_crown)
            return s * (c_crown + t * (c_sh - c_crown))
        else:
            t = (a - r_shoulder) / (1.0 - r_shoulder)
            # Gentle outward drape flare toward bottom hem
            return s * (c_sh + (t ** 1.15) * (c_hem - c_sh))

    x = axis_coord(u, cx_crown, cx_sh, cx_hem) + crown_shift_x
    y = axis_coord(v, cy_crown, cy_sh, cy_hem) + crown_shift_y

    # Corner proximity factor: 1 at the 4 corners (|u|≈|v|), 0 along side midlines
    corner_raw = min(au, av) / max(1e-4, r)
    corner_w = corner_raw ** 2.1

    # Bottom hem Z profile: dips low at the 4 corner pleats (Z ~ 10.5..12u),
    # arches higher along side midlines (Z ~ 18.5..21.5u) to show the crates underneath.
    on_long_side = 1.0 if av >= au else 0.0
    mid_hem_z = 19.2 if on_long_side > 0.5 else 21.0
    corner_hem_z = 10.8
    # Subtle side-to-side organic variation
    hem_var = 0.9 * math.sin(u * 2.7 + 0.6) + 0.7 * math.cos(v * 3.1 - 0.4)
    hem_z = mid_hem_z * (1.0 - corner_w) + corner_hem_z * corner_w + hem_var

    # Elevation Z profile across crown -> shoulder -> hanging skirt
    z_crown_top = 52.0
    z_shoulder_edge = 39.4

    if r <= r_crown:
        t = r / r_crown
        # Slight taut sag in center, crisp ridge at top crate edges, gentle slope along X
        sag = -0.65 * (1.0 - t * t) * (1.0 - 0.35 * (au / max(r_crown, 1e-4)))
        crown_tilt = -0.45 * (u / r_crown) + 0.35 * math.sin(u * 4.5 + v * 2.2) * 0.35
        # Soft shoulder rounding right near r_crown
        edge_drop = -1.1 * _smoothstep(0.75, 1.0, t)
        z = z_crown_top + sag + crown_tilt + edge_drop
    elif r <= r_shoulder:
        t = (r - r_crown) / (r_shoulder - r_crown)
        # Slightly concave catenary tension across the sloped upper face
        t_curve = t + 0.11 * math.sin(math.pi * t)
        # Diagonal tension ridge along corners stays slightly higher/tauter
        diag_lift = 1.65 * corner_w * math.sin(math.pi * t)
        z = (z_crown_top - 1.1) * (1.0 - t_curve) + z_shoulder_edge * t_curve + diag_lift
    else:
        t = (r - r_shoulder) / (1.0 - r_shoulder)
        # Smooth descent from shoulder down to the arched/corner-dipped hem
        z = z_shoulder_edge * (1.0 - t) + hem_z * t
        # Soft shoulder roll-over just below r_shoulder
        z += 0.85 * math.sin(math.pi * min(1.0, t * 2.2)) * (1.0 - _smoothstep(0.0, 0.45, t))

    # --- Sculpted Canvas Folds & Corner Pleats ---
    skirt_t = _smoothstep(r_shoulder - 0.06, 1.0, r)
    slope_t = _smoothstep(r_crown * 0.7, r_shoulder + 0.12, r) * (1.0 - 0.4 * skirt_t)

    # 1) Corner pleat flare: crisp diagonal dog-ear folds projecting outward at all 4 corners
    pleat_envelope = skirt_t * (corner_raw ** 2.3)
    pleat_flare = 3.1 * pleat_envelope
    # Asymmetric fold tuck on one side of each corner for crisp shadow catch
    pleat_crease = 1.55 * skirt_t * math.sin((au - av) * 14.5) * (corner_raw ** 1.8)

    # 2) Vertical drapery flutes along the hanging skirts (grow deeper toward the hem)
    if av >= au:
        # Long sides (±Y): 4 organic drapery waves along X
        fold_wave = (
            1.45 * math.sin(u * 3.2 * math.pi + sv * 0.7)
            + 0.72 * math.cos(u * 5.5 * math.pi - sv * 1.1)
        )
        # Tension ripples on the sloped upper panel
        slope_wave = 0.65 * math.sin(u * 4.0 * math.pi + sv * 0.4) * slope_t
        y += sv * (fold_wave * skirt_t * (1.0 - 0.40 * corner_w) + pleat_flare + pleat_crease * 0.45)
        x += su * (pleat_flare * 0.85 - pleat_crease * 0.40)
        z += slope_wave
    else:
        # Short ends (±X): 3 organic drapery waves along Y
        fold_wave = (
            1.35 * math.sin(v * 2.6 * math.pi + su * 0.9)
            + 0.65 * math.cos(v * 4.5 * math.pi + su * 0.5)
        )
        slope_wave = 0.58 * math.sin(v * 3.4 * math.pi - su * 0.5) * slope_t
        x += su * (fold_wave * skirt_t * (1.0 - 0.40 * corner_w) + pleat_flare + pleat_crease * 0.45)
        y += sv * (pleat_flare * 0.85 - pleat_crease * 0.40)
        z += slope_wave

    # Keep tarp cleanly inside target 96x72x52u bounds
    x = max(-LX * 0.485, min(LX * 0.485, x))
    y = max(-LY * 0.485, min(LY * 0.485, y))
    z = max(PALLET_H + 3.2, min(LZ, z))
    return (x, y, z)


def _tarp_normal(u: float, v: float) -> Vector:
    eps = 0.015
    p0 = Vector(_tarp_surface_point(u, v))
    pu = Vector(_tarp_surface_point(min(1.0, u + eps), v)) - Vector(_tarp_surface_point(max(-1.0, u - eps), v))
    pv = Vector(_tarp_surface_point(u, min(1.0, v + eps))) - Vector(_tarp_surface_point(u, max(-1.0, v - eps)))
    n = pu.cross(pv)
    if n.length < 1e-6:
        return Vector((0.0, 0.0, 1.0))
    return n.normalized()


def _build_tarp(bm: bmesh.BMesh, *, lod1: bool) -> None:
    """Build the sculpted olive-drab tarpaulin mesh with continuous non-seamed sheet UVs."""
    nu = 16 if lod1 else 22
    nv = 12 if lod1 else 16

    # Non-uniform spacing clusters extra resolution near shoulder (0.58) and hem (1.0)
    def sample_axis(n: int) -> list[float]:
        out: list[float] = []
        for i in range(n + 1):
            t = -1.0 + 2.0 * (i / n)
            out.append(t)
        return out

    us = sample_axis(nu)
    vs = sample_axis(nv)

    uv_layer = bm.loops.layers.uv.verify()
    grid: list[list[bmesh.types.BMVert]] = []
    # Compute cumulative arc-length UVs so woven canvas grain & stitched seams never stretch
    pts = [[Vector(_tarp_surface_point(u, v)) for u in us] for v in vs]

    # Measure arc-lengths along U and V at centerlines for uniform sheet UV scaling
    u_coords = [0.0] * (nu + 1)
    mid_j = nv // 2
    for i in range(1, nu + 1):
        u_coords[i] = u_coords[i - 1] + (pts[mid_j][i] - pts[mid_j][i - 1]).length
    v_coords = [0.0] * (nv + 1)
    mid_i = nu // 2
    for j in range(1, nv + 1):
        v_coords[j] = v_coords[j - 1] + (pts[j][mid_i] - pts[j - 1][mid_i]).length

    tile_units = 76.0  # ~76u per 512px tile -> crisp WWII woven duck-cloth texel density

    for j in range(nv + 1):
        row: list[bmesh.types.BMVert] = []
        for i in range(nu + 1):
            row.append(bm.verts.new(pts[j][i]))
        grid.append(row)

    for j in range(nv):
        for i in range(nu):
            v00 = grid[j][i]
            v10 = grid[j][i + 1]
            v11 = grid[j + 1][i + 1]
            v01 = grid[j + 1][i]
            f = bm.faces.new((v00, v10, v11, v01))
            f.smooth = True
            uvs = [
                (u_coords[i] / tile_units, v_coords[j] / tile_units),
                (u_coords[i + 1] / tile_units, v_coords[j] / tile_units),
                (u_coords[i + 1] / tile_units, v_coords[j + 1] / tile_units),
                (u_coords[i] / tile_units, v_coords[j + 1] / tile_units),
            ]
            for loop, uv in zip(f.loops, uvs):
                loop[uv_layer].uv = uv

    if lod1:
        return

    # Add a weighted, stitched hem rim + underside return cuff along the entire outer perimeter
    # so the tarp looks thick and solid from low/crouched player viewpoints.
    perim_params: list[tuple[float, float]] = []
    perim_verts: list[bmesh.types.BMVert] = []
    # Counter-clockwise perimeter: bottom (j=0), right (i=nu), top (j=nv), left (i=0)
    for i in range(nu):
        perim_params.append((us[i], vs[0]))
        perim_verts.append(grid[0][i])
    for j in range(nv):
        perim_params.append((us[nu], vs[j]))
        perim_verts.append(grid[j][nu])
    for i in range(nu, 0, -1):
        perim_params.append((us[i], vs[nv]))
        perim_verts.append(grid[nv][i])
    for j in range(nv, 0, -1):
        perim_params.append((us[0], vs[j]))
        perim_verts.append(grid[j][0])

    n_perim = len(perim_verts)
    inner_edge_verts: list[bmesh.types.BMVert] = []
    inner_up_verts: list[bmesh.types.BMVert] = []
    for (pu, pv), ov in zip(perim_params, perim_verts):
        p = ov.co
        # Inward horizontal direction toward center
        inward = Vector((-p.x, -p.y, 0.0))
        if inward.length > 1e-4:
            inward.normalize()
        # Hem thickness (~0.9u inward) and tucked return (~2.6u up and inward)
        iv = bm.verts.new(p + inward * 0.9 + Vector((0.0, 0.0, 0.15)))
        uv_top = bm.verts.new(p + inward * 2.2 + Vector((0.0, 0.0, 3.8)))
        inner_edge_verts.append(iv)
        inner_up_verts.append(uv_top)

    arc = 0.0
    for k in range(n_perim):
        kn = (k + 1) % n_perim
        seg_len = (perim_verts[kn].co - perim_verts[k].co).length
        u0 = arc / tile_units
        u1 = (arc + seg_len) / tile_units
        arc += seg_len

        # Bottom thickness bevel strip
        f_rim = bm.faces.new((perim_verts[k], inner_edge_verts[k], inner_edge_verts[kn], perim_verts[kn]))
        f_rim.smooth = False
        for loop, uv in zip(f_rim.loops, [(u0, 0.0), (u0, 0.03), (u1, 0.03), (u1, 0.0)]):
            loop[uv_layer].uv = uv

        # Inner tucked return cuff
        f_in = bm.faces.new((inner_edge_verts[k], inner_up_verts[k], inner_up_verts[kn], inner_edge_verts[kn]))
        f_in.smooth = True
        for loop, uv in zip(f_in.loops, [(u0, 0.03), (u0, 0.12), (u1, 0.12), (u1, 0.03)]):
            loop[uv_layer].uv = uv


def _append_grommet(
    bm_metal: bmesh.BMesh,
    center: Vector,
    normal: Vector,
    *,
    radius: float = 1.05,
    thickness: float = 0.55,
    segments: int = 8,
) -> None:
    """Add an oxidized iron tarp grommet ring oriented along the local canvas normal."""
    tmp = bmesh.new()
    # Outer ring + recessed dark inner eyelet cylinder
    bmesh.ops.create_cone(
        tmp,
        cap_ends=True,
        cap_tris=False,
        segments=segments,
        radius1=radius,
        radius2=radius * 0.92,
        depth=thickness,
    )
    uv_layer = tmp.loops.layers.uv.verify()
    for f in tmp.faces:
        f.smooth = True
        for loop in f.loops:
            co = loop.vert.co
            loop[uv_layer].uv = (0.5 + co.x * 0.18, 0.5 + co.y * 0.18)

    quat = Vector((0.0, 0.0, 1.0)).rotation_difference(normal.normalized())
    xform = Matrix.Translation(center) @ quat.to_matrix().to_4x4()
    bmesh.ops.transform(tmp, matrix=xform, verts=tmp.verts)
    _merge_bmesh(bm_metal, tmp)
    tmp.free()


def _append_rope_tube(
    bm_rope: bmesh.BMesh,
    points: list[Vector],
    *,
    radius: float = 0.52,
    sides: int = 6,
) -> None:
    """Sweep a low-poly braided rope tube along a 3D polyline with continuous cylindrical UVs."""
    if len(points) < 2:
        return
    uv_layer = bm_rope.loops.layers.uv.verify()
    rings: list[list[bmesh.types.BMVert]] = []
    arc_lengths: list[float] = [0.0]

    for idx, pt in enumerate(points):
        if idx == 0:
            tangent = (points[1] - points[0]).normalized()
        elif idx == len(points) - 1:
            tangent = (points[-1] - points[-2]).normalized()
        else:
            tangent = ((points[idx + 1] - points[idx]).normalized() + (points[idx] - points[idx - 1]).normalized())
            if tangent.length < 1e-5:
                tangent = (points[idx + 1] - points[idx]).normalized()
            else:
                tangent.normalize()
        if idx > 0:
            arc_lengths.append(arc_lengths[-1] + (pt - points[idx - 1]).length)

        ref = Vector((0.0, 0.0, 1.0)) if abs(tangent.z) < 0.92 else Vector((1.0, 0.0, 0.0))
        binorm = tangent.cross(ref).normalized()
        norm = binorm.cross(tangent).normalized()

        ring: list[bmesh.types.BMVert] = []
        for s in range(sides):
            ang = 2.0 * math.pi * s / sides
            offset = (math.cos(ang) * binorm + math.sin(ang) * norm) * radius
            ring.append(bm_rope.verts.new(pt + offset))
        rings.append(ring)

    # Connect rings with quad faces and cylindrical UVs along arc-length
    rope_tile = 10.0
    for r_idx in range(len(rings) - 1):
        r0 = rings[r_idx]
        r1 = rings[r_idx + 1]
        v0 = arc_lengths[r_idx] / rope_tile
        v1 = arc_lengths[r_idx + 1] / rope_tile
        for s in range(sides):
            sn = (s + 1) % sides
            u0 = s / sides
            u1 = (s + 1) / sides
            f = bm_rope.faces.new((r0[s], r0[sn], r1[sn], r1[s]))
            f.smooth = True
            for loop, uv in zip(f.loops, [(u0, v0), (u1, v0), (u1, v1), (u0, v1)]):
                loop[uv_layer].uv = uv

    # End caps
    f_start = bm_rope.faces.new(list(reversed(rings[0])))
    f_end = bm_rope.faces.new(rings[-1])
    for f in (f_start, f_end):
        for loop in f.loops:
            loop[uv_layer].uv = (0.5, 0.5)


def _build_grommets_and_ropes(bm_metal: bmesh.BMesh, bm_rope: bmesh.BMesh) -> None:
    """Place oxidized metal grommets along the tarp hem and lash braided hemp ropes to the pallet."""
    # Grommet anchor coordinates in tarp (u, v) space (just inside the hem r=0.955)
    # Long sides (±Y): 4 grommets per side; Short ends (±X): 2 grommets per end = 12 total
    hem_r = 0.955
    anchors: list[tuple[float, float, Vector]] = []

    # -Y and +Y long sides
    for sy in (-1.0, 1.0):
        for u_pos in (-0.82, -0.29, 0.29, 0.82):
            p_grom = Vector(_tarp_surface_point(u_pos, sy * hem_r))
            # Pallet tie-down target tucked cleanly inside outer pallet perimeter (<= ±47.4, ±35.4)
            tx = max(-LX * 0.45, min(LX * 0.45, p_grom.x))
            ty = sy * (LY * 0.5 - 1.35)
            anchors.append((u_pos, sy * hem_r, Vector((tx, ty, 5.2))))

    # -X and +X short ends
    for sx in (-1.0, 1.0):
        for v_pos in (-0.42, 0.42):
            p_grom = Vector(_tarp_surface_point(sx * hem_r, v_pos))
            tx = sx * (LX * 0.5 - 1.35)
            ty = max(-LY * 0.43, min(LY * 0.43, p_grom.y))
            anchors.append((sx * hem_r, v_pos, Vector((tx, ty, 5.2))))

    for u_a, v_a, tie_pt in anchors:
        p = Vector(_tarp_surface_point(u_a, v_a))
        n = _tarp_normal(u_a, v_a)
        # Ensure normal points outward from cargo center
        outward_ref = Vector((p.x, p.y, 0.0))
        if n.dot(outward_ref) < 0.0:
            n = -n
        grom_pos = p + n * 0.28
        _append_grommet(bm_metal, grom_pos, n, radius=1.02, thickness=0.50, segments=6)

        # Build taut lashing rope from grommet down to pallet deck rail, tucked inside footprint
        mid1 = grom_pos.lerp(tie_pt, 0.48) + n * 0.35
        if abs(tie_pt.y) > LY * 0.44:
            wrap_dir = Vector((0.0, 1.0 if tie_pt.y > 0 else -1.0, 0.0))
            side_tan = Vector((1.0, 0.0, 0.0))
        else:
            wrap_dir = Vector((1.0 if tie_pt.x > 0 else -1.0, 0.0, 0.0))
            side_tan = Vector((0.0, 1.0, 0.0))

        p_top_edge = tie_pt + wrap_dir * 0.55 + Vector((0.0, 0.0, 0.85))
        p_outer_mid = tie_pt + wrap_dir * 0.72 + Vector((0.0, 0.0, -0.55))
        p_under = tie_pt - wrap_dir * 1.45 + Vector((0.0, 0.0, -1.15))

        rope_pts = [
            grom_pos + n * 0.15,
            mid1,
            p_top_edge,
            p_outer_mid,
            p_under,
        ]
        _append_rope_tube(bm_rope, rope_pts, radius=0.48, sides=4)

        # Small knot collar wrap right at the pallet deck edge
        knot_ring = [
            p_top_edge - side_tan * 0.65 + wrap_dir * 0.05,
            p_top_edge + side_tan * 0.80 + wrap_dir * 0.12 + Vector((0.0, 0.0, -0.55)),
            p_top_edge - side_tan * 0.45 + wrap_dir * 0.05 + Vector((0.0, 0.0, -1.05)),
        ]
        _append_rope_tube(bm_rope, knot_ring, radius=0.52, sides=4)

    # Diagonal corner lashings pinning the 4 low corner pleats tightly to the pallet corners
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            p_corner = Vector(_tarp_surface_point(sx * 0.94, sy * 0.94))
            n_corner = _tarp_normal(sx * 0.94, sy * 0.94)
            if n_corner.dot(Vector((sx, sy, 0.0))) < 0.0:
                n_corner = -n_corner
            g_pos = p_corner + n_corner * 0.30
            _append_grommet(bm_metal, g_pos, n_corner, radius=0.98, thickness=0.48, segments=6)

            # Diagonal tie-down to pallet corner block (kept cleanly inside ±47.4, ±35.4)
            p_pallet_corner = Vector((sx * (LX * 0.5 - 2.1), sy * (LY * 0.5 - 2.1), 5.1))
            p_corner_low = Vector((sx * (LX * 0.5 - 1.3), sy * (LY * 0.5 - 1.3), 2.8))
            p_corner_in = Vector((sx * (LX * 0.5 - 3.6), sy * (LY * 0.5 - 3.6), 2.6))
            _append_rope_tube(
                bm_rope,
                [g_pos + n_corner * 0.15, g_pos.lerp(p_pallet_corner, 0.5) + n_corner * 0.3, p_pallet_corner, p_corner_low, p_corner_in],
                radius=0.46,
                sides=4,
            )


def _add_collision() -> None:
    """Create 1 clean convex `col_wood_cargo` hull tightly wrapping the pallet & tarped cargo stack."""
    # 16 unique vertices forming a tapered convex prism (pallet 96x72 -> shoulder 86x62 -> crown 56x36 at Z=51)
    pts: list[tuple[float, float, float]] = []
    # Ground pallet footprint (Z = 0.0)
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            pts.append((sx * 48.0, sy * 36.0, 0.0))
    # Lower crate/tarp skirt level (Z = 38.0)
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            pts.append((sx * 44.0, sy * 32.0, 38.0))
    # Stepped upper crown plateau (Z = 51.5)
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            pts.append((sx * 27.0, sy * 17.0, 51.5))

    prop_lib.add_col_hull("cargo", pts, surface="wood")


def build_geometry(preview_manifest: dict[str, dict], *, lod1: bool = False) -> None:
    prop_lib.reset_scene()

    # Original PBR materials (embedded cleanly into .glb)
    m_tarp = prop_lib.make_original_material(
        "iron_valley_tarp_canvas",
        TEX_DIR / "tarp_canvas_albedo.png",
        normal_path=TEX_DIR / "tarp_canvas_n.png",
        orm_path=TEX_DIR / "tarp_canvas_orm.png",
        roughness=0.90,
        metallic=0.0,
    )
    m_rope = prop_lib.make_original_material(
        "iron_valley_hemp_rope",
        TEX_DIR / "hemp_rope_albedo.png",
        normal_path=TEX_DIR / "hemp_rope_n.png",
        orm_path=TEX_DIR / "hemp_rope_orm.png",
        roughness=0.94,
        metallic=0.0,
    )

    # Stock / HD VFS-referenced materials (preview images auto-stripped before GLB export)
    m_pallet = prop_lib.make_vfs_material(
        "textures/wood/wood_m02",
        fallback_srgb=(0.1927, 0.1549, 0.1237),
        roughness=0.88,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_crate = prop_lib.make_vfs_material(
        "textures/props/box_m01",
        fallback_srgb=(0.1033, 0.0879, 0.0604),
        roughness=0.86,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_metal = prop_lib.make_vfs_material(
        "textures/metals_sd/detail_b",
        fallback_srgb=(0.1316, 0.1345, 0.1054),
        roughness=0.52,
        metallic=0.80,
        preview_manifest=preview_manifest,
    )

    # Accumulate one BMesh per material to keep render_primitives minimal (5 in LOD0, 3 in LOD1)
    bm_pallet = bmesh.new()
    bm_crate = bmesh.new()
    bm_tarp = bmesh.new()
    bm_metal = bmesh.new()
    bm_rope = bmesh.new()

    _build_pallet(bm_pallet, lod1=lod1)
    _build_crates(bm_crate, bm_metal, lod1=lod1)
    _build_tarp(bm_tarp, lod1=lod1)

    if not lod1:
        _build_grommets_and_ropes(bm_metal, bm_rope)

    suffix = "_lod1" if lod1 else ""
    _finalize_mesh(f"pallet_base{suffix}", bm_pallet, m_pallet)
    _finalize_mesh(f"cargo_crates{suffix}", bm_crate, m_crate)
    _finalize_mesh(f"canvas_tarp{suffix}", bm_tarp, m_tarp)

    if not lod1:
        _finalize_mesh("hardware_grommets", bm_metal, m_metal)
        _finalize_mesh("lashing_ropes", bm_rope, m_rope)
        _add_collision()
    else:
        bm_metal.free()
        bm_rope.free()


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
