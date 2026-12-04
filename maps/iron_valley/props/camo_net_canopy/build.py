#!/usr/bin/env python3
"""Blender Python generator for the Iron Valley prop `camo_net_canopy`.

WWII European military camouflage netting canopy shelter:
- 4 slightly splayed weathered timber corner poles (Ø5u, higher at front +X for rain runoff)
- Timber perimeter crossbars, center ridge pole, and corner knee braces
- Rope lashing collars and 8 corner rope guy-lines staked to angled rusted iron ground pegs
- Sagging, draped burlap-scrim camouflage netting roof (alpha-masked, double-sided)
- Hanging side & back curtain skirts (~30-36u drop) with open +X front walk-under clearance (>= 86u)
- Collision (LOD0 only): ONLY 4 slim `col_wood_pole_*` convex boxes around the 4 support poles
- LOD1: simplified canopy + 4 poles + perimeter frame + primary guy-lines, zero `col_*` nodes

Usage:
    blender --background --python maps/iron_valley/props/camo_net_canopy/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/camo_net_canopy/textures.json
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


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def _align_matrix(p0: Vector, p1: Vector) -> tuple[Matrix, float]:
    """Return a 4x4 transform placing a Z-aligned cylinder of length L from p0 to p1."""
    diff = p1 - p0
    length = diff.length
    mid = (p0 + p1) * 0.5
    if length < 1e-5:
        return Matrix.Translation(mid), 0.0
    direction = diff.normalized()
    rot_q = Vector((0.0, 0.0, 1.0)).rotation_difference(direction)
    return Matrix.Translation(mid) @ rot_q.to_matrix().to_4x4(), length


def _add_tube_to_bm(
    bm: bmesh.BMesh,
    p0: Vector,
    p1: Vector,
    r0: float,
    r1: float,
    *,
    segments: int = 8,
    cap_ends: bool = True,
    u_scale: float = 64.0,
    v_scale: float = 64.0,
) -> None:
    """Append a tapered cylinder from p0 to p1 into `bm` with clean cylindrical UVs."""
    mat, length = _align_matrix(p0, p1)
    if length < 1e-4:
        return

    uv_layer = bm.loops.layers.uv.verify()
    ring0: list[bmesh.types.BMVert] = []
    ring1: list[bmesh.types.BMVert] = []
    half = length * 0.5
    for i in range(segments):
        ang = (2.0 * math.pi * i) / segments
        ca, sa = math.cos(ang), math.sin(ang)
        v0 = bm.verts.new(mat @ Vector((ca * r0, sa * r0, -half)))
        v1 = bm.verts.new(mat @ Vector((ca * r1, sa * r1, half)))
        ring0.append(v0)
        ring1.append(v1)

    circ = max(1.0, math.pi * (r0 + r1))
    u_tiles = max(0.25, circ / u_scale)
    v_tiles = length / v_scale

    for i in range(segments):
        j = (i + 1) % segments
        u0 = (i / segments) * u_tiles
        u1 = ((i + 1) / segments) * u_tiles
        f = bm.faces.new((ring0[i], ring0[j], ring1[j], ring1[i]))
        f.loops[0][uv_layer].uv = (u0, 0.0)
        f.loops[1][uv_layer].uv = (u1, 0.0)
        f.loops[2][uv_layer].uv = (u1, v_tiles)
        f.loops[3][uv_layer].uv = (u0, v_tiles)

    if cap_ends:
        f_bot = bm.faces.new(list(reversed(ring0)))
        for idx, lp in enumerate(f_bot.loops):
            ang = (2.0 * math.pi * idx) / segments
            lp[uv_layer].uv = (0.5 + 0.25 * math.cos(ang), 0.5 + 0.25 * math.sin(ang))
        f_top = bm.faces.new(ring1)
        for idx, lp in enumerate(f_top.loops):
            ang = (2.0 * math.pi * idx) / segments
            lp[uv_layer].uv = (0.5 + 0.25 * math.cos(ang), 0.5 + 0.25 * math.sin(ang))


def _add_box_to_bm(
    bm: bmesh.BMesh,
    center: Vector,
    size: tuple[float, float, float],
    *,
    rot_deg: tuple[float, float, float] = (0.0, 0.0, 0.0),
    bevel: float = 0.0,
    units_per_tile: float = 64.0,
) -> None:
    """Append a box (optionally beveled) with tri-planar world-unit UVs into `bm`."""
    sub = bmesh.new()
    bmesh.ops.create_cube(sub, size=1.0)
    bmesh.ops.transform(sub, matrix=Matrix.Diagonal((size[0], size[1], size[2], 1.0)), verts=sub.verts)
    if bevel > 0.0:
        bmesh.ops.bevel(
            sub,
            geom=list(sub.edges),
            offset=float(bevel),
            segments=1,
            affect="EDGES",
            clamp_overlap=True,
        )
    rot_m = Euler([math.radians(a) for a in rot_deg], "XYZ").to_matrix().to_4x4()
    bmesh.ops.transform(sub, matrix=Matrix.Translation(center) @ rot_m, verts=sub.verts)
    bmesh.ops.recalc_face_normals(sub, faces=sub.faces)

    uv_layer = bm.loops.layers.uv.verify()
    inv = 1.0 / max(1e-4, float(units_per_tile))
    vert_map = {}
    for v in sub.verts:
        vert_map[v] = bm.verts.new(v.co)
    for f in sub.faces:
        nf = bm.faces.new([vert_map[v] for v in f.verts])
        n = f.normal
        ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
        for lp in nf.loops:
            co = lp.vert.co
            if az >= ax and az >= ay:
                lp[uv_layer].uv = (co.x * inv, co.y * inv)
            elif ax >= ay:
                lp[uv_layer].uv = (co.y * inv, co.z * inv)
            else:
                lp[uv_layer].uv = (co.x * inv, co.z * inv)
    sub.free()


def _add_lashing_collar(
    bm: bmesh.BMesh,
    center: Vector,
    axis_dir: Vector,
    radius: float,
    height: float,
    *,
    wraps: int = 3,
    segments: int = 8,
) -> None:
    """Create stacked rope wraps lashed around a pole/crossbar joint."""
    axis = axis_dir.normalized()
    for k in range(wraps):
        t = (k / max(1, wraps - 1)) - 0.5 if wraps > 1 else 0.0
        band_h = height / wraps
        p0 = center + axis * (t * (height - band_h) - band_h * 0.48)
        p1 = center + axis * (t * (height - band_h) + band_h * 0.48)
        r_mid = radius * (1.0 + 0.08 * math.cos(k * 2.1))
        _add_tube_to_bm(bm, p0, p1, r_mid * 0.94, r_mid * 1.03, segments=segments, cap_ends=True, u_scale=24.0, v_scale=24.0)


def _add_ground_stake(
    bm_metal: bmesh.BMesh,
    bm_rope: bmesh.BMesh,
    ground_pos: Vector,
    inward_dir: Vector,
    *,
    lod1: bool = False,
) -> Vector:
    """Build an angled rusted iron tent stake driven into ground at Z=0, returning rope tie-off point."""
    horiz = Vector((inward_dir.x, inward_dir.y, 0.0))
    if horiz.length < 1e-4:
        horiz = Vector((1.0, 0.0, 0.0))
    horiz.normalize()

    # Stake leans AWAY from the shelter so rope tension pulls against the lean
    lean_dir = (-horiz * 0.40 + Vector((0.0, 0.0, 1.0))).normalized()
    # Raise base center slightly by radius * sin(tilt) so lowest bottom-cap vertex touches Z = 0.0 cleanly
    tilt_sin = math.hypot(lean_dir.x, lean_dir.y)
    r_bot = 1.3
    p_base = Vector((ground_pos.x, ground_pos.y, r_bot * tilt_sin))
    stake_len = 13.0
    p_top = p_base + lean_dir * stake_len
    tie_pt = p_base + lean_dir * 8.2

    segs = 4 if lod1 else 6
    _add_tube_to_bm(bm_metal, p_base, p_top, r_bot, 1.5, segments=segs, cap_ends=True, u_scale=32.0, v_scale=32.0)

    if not lod1:
        # Forged stake head collar / J-hook lip
        p_cap0 = p_top - lean_dir * 1.4
        p_cap1 = p_top + lean_dir * 0.7
        _add_tube_to_bm(bm_metal, p_cap0, p_cap1, 1.95, 1.8, segments=6, cap_ends=True, u_scale=24.0, v_scale=24.0)
        # Retaining hook lug on the tension side
        hook_end = tie_pt + horiz * 2.2 + Vector((0.0, 0.0, 1.1))
        _add_tube_to_bm(bm_metal, tie_pt - horiz * 0.4, hook_end, 0.72, 0.52, segments=4, cap_ends=True, u_scale=16.0, v_scale=16.0)
        # Hemp loop knot tied around stake
        _add_lashing_collar(bm_rope, tie_pt, lean_dir, 1.95, 2.0, wraps=1, segments=6)

    return tie_pt


def _build_canopy_net(
    bm: bmesh.BMesh,
    corners_top: dict[str, Vector],
    ridge_back: Vector,
    ridge_front: Vector,
    *,
    lod1: bool = False,
) -> None:
    """Build draped, sagging camouflage netting roof + side/back curtains + short front valance.

    All vertices are built with continuous cloth UVs (`~74u` per UV tile) so the diamond cord
    mesh and burlap scrim stay uniform and undistorted across roof sag and hanging skirts.
    """
    uv_layer = bm.loops.layers.uv.verify()

    fl = corners_top["fl"]  # +X, +Y (front left)
    fr = corners_top["fr"]  # +X, -Y (front right)
    bl = corners_top["bl"]  # -X, +Y (back left)
    br = corners_top["br"]  # -X, -Y (back right)

    # Expand canopy perimeter slightly past pole centerlines so net wraps cleanly over timber beams
    overhang = 4.6
    p_fl = fl + Vector((overhang, overhang, 1.8))
    p_fr = fr + Vector((overhang, -overhang, 1.8))
    p_bl = bl + Vector((-overhang, overhang, 1.8))
    p_br = br + Vector((-overhang, -overhang, 1.8))

    tile_u = 74.0  # id Tech 3 units per 512px camo net tile (~4.6u diamond mesh cell pitch)

    nx = 8 if lod1 else 14
    ny = 6 if lod1 else 12

    def roof_point(u: float, v: float) -> Vector:
        """Evaluate draped roof surface point for u in [0..1] (back->front), v in [0..1] (right->left)."""
        bot = p_br.lerp(p_fr, u)
        top = p_bl.lerp(p_fl, u)
        base = bot.lerp(top, v)

        # Smooth catenary sag in the two bays flanking the central timber ridge beam
        edge_x = 4.0 * u * (1.0 - u)  # 0 at front/back beams, 1 at mid-X
        # bay_y peaks at v=0.25 and v=0.75 (0 at side beams and 0 at the central ridge v=0.5)
        bay_y = math.sin(v * math.pi * 2.0) ** 2
        edge_y = 4.0 * v * (1.0 - v)

        # Catenary droop in bays + gentle droop along eave spans between front/back poles
        sag_bay = 8.8 * bay_y * (0.35 + 0.65 * edge_x)
        sag_eave = 3.8 * edge_x * (1.0 - edge_y)
        # Slight upward tent-peak tension directly over the 4 wooden corner pole tips
        d_corners = min(
            math.hypot(u, v),
            math.hypot(u, 1.0 - v),
            math.hypot(1.0 - u, v),
            math.hypot(1.0 - u, 1.0 - v),
        )
        pole_peak = 3.0 * math.exp(-(d_corners / 0.16) ** 2)

        # Subtle organic cloth wrinkles (disabled on LOD1 for clean low-poly silhouette)
        ripple = 0.0
        if not lod1:
            ripple = (
                0.95 * math.sin(u * math.pi * 3.0 + 0.4) * math.sin(v * math.pi * 2.0)
                + 0.55 * math.sin((u + v) * math.pi * 4.0)
            ) * (0.30 + 0.70 * edge_x * edge_y)

        z = base.z - sag_bay - sag_eave + pole_peak + ripple

        # Guarantee the net drapes cleanly OVER the central ridge beam (zero timber clipping!)
        ridge_z_here = ridge_back.z + (ridge_front.z - ridge_back.z) * u
        ridge_envelope = math.exp(-((v - 0.5) / 0.15) ** 2)
        min_ridge_z = ridge_z_here + 2.6
        if ridge_envelope > 0.05:
            z = max(z, z * (1.0 - ridge_envelope) + min_ridge_z * ridge_envelope)
            if abs(v - 0.5) < 0.08:
                z = max(z, min_ridge_z)

        # Guarantee generous walk-under clearance everywhere (>= 89u)
        z = max(89.0, z)
        return Vector((base.x, base.y, z))

    # 1. Build roof grid
    roof_verts: list[list[bmesh.types.BMVert]] = []
    roof_coords: list[list[Vector]] = []
    for ix in range(nx + 1):
        u = ix / nx
        row_v = []
        row_c = []
        for iy in range(ny + 1):
            v = iy / ny
            co = roof_point(u, v)
            row_v.append(bm.verts.new(co))
            row_c.append(co)
        roof_verts.append(row_v)
        roof_coords.append(row_c)

    span_x = p_fl.x - p_bl.x
    span_y = p_fl.y - p_fr.y

    for ix in range(nx):
        for iy in range(ny):
            v00 = roof_verts[ix][iy]
            v10 = roof_verts[ix + 1][iy]
            v11 = roof_verts[ix + 1][iy + 1]
            v01 = roof_verts[ix][iy + 1]
            f = bm.faces.new((v00, v10, v11, v01))
            u0 = (ix / nx) * (span_x / tile_u)
            u1 = ((ix + 1) / nx) * (span_x / tile_u)
            vv0 = (iy / ny) * (span_y / tile_u)
            vv1 = ((iy + 1) / ny) * (span_y / tile_u)
            f.loops[0][uv_layer].uv = (u0, vv0)
            f.loops[1][uv_layer].uv = (u1, vv0)
            f.loops[2][uv_layer].uv = (u1, vv1)
            f.loops[3][uv_layer].uv = (u0, vv1)

    def build_skirt(
        top_row_verts: list[bmesh.types.BMVert],
        top_row_coords: list[Vector],
        outward_dir: Vector,
        *,
        drop_min: float,
        drop_max: float,
        nz: int,
        edge_len: float,
        uv_u_offset: float,
        billow: float,
        scallop_cycles: float,
        phase: float,
        reverse_winding: bool = False,
    ) -> None:
        """Hang a naturally draped curtain skirt directly from a roof perimeter edge."""
        n_cols = len(top_row_verts) - 1
        grid: list[list[bmesh.types.BMVert]] = [list(top_row_verts)]
        drops: list[float] = []
        for ic in range(n_cols + 1):
            t = ic / n_cols
            wave = 0.5 + 0.5 * math.sin(t * math.pi * scallop_cycles + phase)
            # Gentle organic hem undulation staying firmly within [drop_min, drop_max]
            drop = drop_min + (drop_max - drop_min) * wave
            drops.append(drop)

        for iz in range(1, nz + 1):
            s = iz / nz
            row: list[bmesh.types.BMVert] = []
            for ic in range(n_cols + 1):
                t = ic / n_cols
                anchor = top_row_coords[ic]
                drop = drops[ic]
                # Skirt drapes slightly outward over the crossbar, then hangs with subtle wind billow
                out_flare = 1.8 * math.sin(s * math.pi * 0.65) + billow * (s ** 1.25) * math.sin(t * math.pi * 2.0 + phase)
                if not lod1:
                    out_flare += 1.3 * s * math.sin(t * math.pi * 5.0 + s * 2.0 + phase)
                co = anchor + outward_dir * out_flare + Vector((0.0, 0.0, -drop * s))
                row.append(bm.verts.new(co))
            grid.append(row)

        for iz in range(nz):
            s0 = iz / nz
            s1 = (iz + 1) / nz
            for ic in range(n_cols):
                t0 = ic / n_cols
                t1 = (ic + 1) / n_cols
                a = grid[iz][ic]
                b = grid[iz][ic + 1]
                c = grid[iz + 1][ic + 1]
                d = grid[iz + 1][ic]
                verts_quad = (a, d, c, b) if reverse_winding else (a, b, c, d)
                f = bm.faces.new(verts_quad)

                ua = uv_u_offset + t0 * (edge_len / tile_u)
                ub = uv_u_offset + t1 * (edge_len / tile_u)
                avg_d0 = drops[ic] / tile_u
                avg_d1 = drops[ic + 1] / tile_u
                va0, va1 = -s0 * avg_d0, -s1 * avg_d0
                vb0, vb1 = -s0 * avg_d1, -s1 * avg_d1
                if reverse_winding:
                    uvs = [(ua, va0), (ua, va1), (ub, vb1), (ub, vb0)]
                else:
                    uvs = [(ua, va0), (ub, vb0), (ub, vb1), (ua, va1)]
                for lp, uv in zip(f.loops, uvs):
                    lp[uv_layer].uv = uv

    nz_skirt = 2 if lod1 else 4
    nz_front = 1 if lod1 else 2

    # 2. Right side curtain (-Y edge: iy == 0, ix from 0..nx) — hangs ~31-38u down
    right_verts = [roof_verts[ix][0] for ix in range(nx + 1)]
    right_coords = [roof_coords[ix][0] for ix in range(nx + 1)]
    build_skirt(
        right_verts,
        right_coords,
        Vector((0.0, -1.0, 0.0)),
        drop_min=31.0,
        drop_max=38.0,
        nz=nz_skirt,
        edge_len=span_x,
        uv_u_offset=0.15,
        billow=3.0,
        scallop_cycles=3.0,
        phase=0.4,
        reverse_winding=False,
    )

    # 3. Left side curtain (+Y edge: iy == ny, ix from 0..nx) — hangs ~30-37u down
    left_verts = [roof_verts[ix][ny] for ix in range(nx + 1)]
    left_coords = [roof_coords[ix][ny] for ix in range(nx + 1)]
    build_skirt(
        left_verts,
        left_coords,
        Vector((0.0, 1.0, 0.0)),
        drop_min=30.0,
        drop_max=37.0,
        nz=nz_skirt,
        edge_len=span_x,
        uv_u_offset=0.42,
        billow=2.8,
        scallop_cycles=3.0,
        phase=1.9,
        reverse_winding=True,
    )

    # 4. Rear curtain (-X edge: ix == 0, iy from 0..ny) — hangs ~34-41u down
    back_verts = [roof_verts[0][iy] for iy in range(ny + 1)]
    back_coords = [roof_coords[0][iy] for iy in range(ny + 1)]
    build_skirt(
        back_verts,
        back_coords,
        Vector((-1.0, 0.0, 0.0)),
        drop_min=34.0,
        drop_max=41.0,
        nz=nz_skirt,
        edge_len=span_y,
        uv_u_offset=0.68,
        billow=2.6,
        scallop_cycles=2.5,
        phase=0.9,
        reverse_winding=True,
    )

    # 5. Short front valance (+X edge: ix == nx, iy from 0..ny) — leaves wide-open walk-under entrance (>= 92u clearance!)
    front_verts = [roof_verts[nx][iy] for iy in range(ny + 1)]
    front_coords = [roof_coords[nx][iy] for iy in range(ny + 1)]
    build_skirt(
        front_verts,
        front_coords,
        Vector((1.0, 0.0, 0.0)),
        drop_min=6.5,
        drop_max=11.5,
        nz=nz_front,
        edge_len=span_y,
        uv_u_offset=0.25,
        billow=1.3,
        scallop_cycles=3.5,
        phase=2.5,
        reverse_winding=False,
    )


def _finalize_bm_object(name: str, bm: bmesh.BMesh, material: bpy.types.Material, *, smooth: bool = False) -> bpy.types.Object:
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    if smooth:
        mesh.polygons.foreach_set("use_smooth", [True] * len(mesh.polygons))
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(material)
    return obj


def build_geometry(preview_manifest: dict[str, dict], *, lod1: bool = False) -> None:
    prop_lib.reset_scene()

    tex_dir = PROP_DIR / "textures"
    m_net = prop_lib.make_original_material(
        "iron_valley_camo_net",
        tex_dir / "camo_net_albedo.png",
        normal_path=tex_dir / "camo_net_n.png",
        orm_path=tex_dir / "camo_net_orm.png",
        roughness=0.92,
        metallic=0.0,
        alpha_mode="MASK",
        double_sided=True,
    )
    m_wood = prop_lib.make_vfs_material(
        "textures/wood/wood_m06a",
        fallback_srgb=(0.1479, 0.101, 0.0719),
        roughness=0.88,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_rope = prop_lib.make_vfs_material(
        "textures/town_wood/wood_c01",
        fallback_srgb=(0.1924, 0.1764, 0.1767),
        roughness=0.92,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_metal = prop_lib.make_vfs_material(
        "textures/metals_sd/detail_b",
        fallback_srgb=(0.1316, 0.1345, 0.1054),
        roughness=0.55,
        metallic=0.82,
        preview_manifest=preview_manifest,
    )

    # 4 slightly splayed weathered wooden corner poles (id Tech 3 Z-up, +X forward, ground Z = 0)
    # Front (+X) poles are taller (~107u) than rear (-X) poles (~98u) for authentic rain runoff.
    # Footprint of poles ~136 x 102u; guy-lines + stakes reach ~192 x 144u total envelope!
    poles = {
        "fl": (Vector((68.0, 52.0, 0.0)), Vector((64.5, 49.0, 107.0))),
        "fr": (Vector((68.0, -52.0, 0.0)), Vector((64.5, -49.0, 107.0))),
        "bl": (Vector((-68.0, 52.0, 0.0)), Vector((-64.5, 49.0, 98.0))),
        "br": (Vector((-68.0, -52.0, 0.0)), Vector((-64.5, -49.0, 98.0))),
    }
    corners_top = {k: v[1] for k, v in poles.items()}

    bm_wood = bmesh.new()
    bm_rope = bmesh.new()
    bm_metal = bmesh.new()
    bm_net = bmesh.new()

    pole_segs = 6 if lod1 else 8
    pole_r_base = 2.85  # Ø ~5.7u at base, tapering to Ø ~4.7u at top (matches Ø5u spec)
    pole_r_top = 2.35

    # 1. Four main rustic timber poles
    for key, (p0, p1) in poles.items():
        # Raise bottom center slightly by radius * sin(tilt) so lowest bottom-cap vertex rests at Z = 0.0
        axis = (p1 - p0).normalized()
        p0_adj = Vector((p0.x, p0.y, pole_r_base * math.hypot(axis.x, axis.y)))
        if lod1:
            _add_tube_to_bm(bm_wood, p0_adj, p1, pole_r_base, pole_r_top, segments=pole_segs, u_scale=32.0, v_scale=96.0)
        else:
            # Split into 2 segments with a subtle natural rustic bend so poles feel hand-hewn
            mid = p0_adj.lerp(p1, 0.52)
            sx = 1.0 if p0.x > 0 else -1.0
            sy = 1.0 if p0.y > 0 else -1.0
            mid += Vector((sx * 0.6, sy * 0.5, 0.0))
            r_mid = 0.5 * (pole_r_base + pole_r_top)
            _add_tube_to_bm(bm_wood, p0_adj, mid, pole_r_base, r_mid, segments=pole_segs, cap_ends=True, u_scale=32.0, v_scale=96.0)
            _add_tube_to_bm(bm_wood, mid, p1, r_mid, pole_r_top, segments=pole_segs, cap_ends=True, u_scale=32.0, v_scale=96.0)

            # Iron base ferrule/collar & pole-top iron band to prevent timber splitting
            _add_tube_to_bm(bm_metal, p0_adj, p0_adj + axis * 3.2, pole_r_base + 0.35, pole_r_base + 0.25, segments=6, u_scale=24.0, v_scale=24.0)
            _add_tube_to_bm(bm_metal, p1 - axis * 3.0, p1 - axis * 0.4, pole_r_top + 0.3, pole_r_top + 0.28, segments=6, u_scale=24.0, v_scale=24.0)

    # 2. Timber perimeter crossbars + central ridge crossbar
    bar_drop = 4.4
    fl_bar = corners_top["fl"] - Vector((0.0, 0.0, bar_drop))
    fr_bar = corners_top["fr"] - Vector((0.0, 0.0, bar_drop))
    bl_bar = corners_top["bl"] - Vector((0.0, 0.0, bar_drop))
    br_bar = corners_top["br"] - Vector((0.0, 0.0, bar_drop))

    bar_segs = 5 if lod1 else 6
    bar_r = 1.9
    over = 3.0

    def add_crossbar(a: Vector, b: Vector, r: float) -> None:
        d = (b - a).normalized()
        _add_tube_to_bm(bm_wood, a - d * over, b + d * over, r, r * 0.96, segments=bar_segs, cap_ends=True, u_scale=32.0, v_scale=96.0)

    # Front (+X), Back (-X), Left (+Y), Right (-Y) perimeter beams
    add_crossbar(fr_bar, fl_bar, bar_r)
    add_crossbar(br_bar, bl_bar, bar_r)
    add_crossbar(bl_bar, fl_bar, bar_r)
    add_crossbar(br_bar, fr_bar, bar_r)

    # Central longitudinal ridge beam (slightly crowned above crossbars, tucked cleanly under draped net)
    front_mid = fr_bar.lerp(fl_bar, 0.5) + Vector((0.0, 0.0, 2.2))
    back_mid = br_bar.lerp(bl_bar, 0.5) + Vector((0.0, 0.0, 2.2))
    add_crossbar(back_mid, front_mid, 1.75)

    if not lod1:
        # Short king-post blocks supporting the raised center ridge beam on front & rear crossbars
        _add_box_to_bm(bm_wood, fr_bar.lerp(fl_bar, 0.5) + Vector((0.0, 0.0, 1.1)), (3.6, 4.2, 3.0), bevel=0.25, units_per_tile=64.0)
        _add_box_to_bm(bm_wood, br_bar.lerp(bl_bar, 0.5) + Vector((0.0, 0.0, 1.1)), (3.6, 4.2, 3.0), bevel=0.25, units_per_tile=64.0)

        # Diagonal timber corner knee-braces tucked neatly at pole-to-beam junctions
        brace_r = 1.3
        for key, (p0, p1) in poles.items():
            axis = (p1 - p0).normalized()
            joint = p1 - Vector((0.0, 0.0, bar_drop))
            brace_base = p1 - axis * 18.5
            sx = -1.0 if p1.x > 0 else 1.0
            sy = -1.0 if p1.y > 0 else 1.0
            _add_tube_to_bm(bm_wood, brace_base, joint + Vector((sx * 15.5, 0.0, -0.4)), brace_r, brace_r, segments=5, u_scale=24.0, v_scale=48.0)
            _add_tube_to_bm(bm_wood, brace_base, joint + Vector((0.0, sy * 14.5, -0.4)), brace_r, brace_r, segments=5, u_scale=24.0, v_scale=48.0)
            # Rope lashing collars at each corner pole-crossbar junction
            _add_lashing_collar(bm_rope, joint, axis, pole_r_top + 0.85, 4.8, wraps=2, segments=6)

        # Center ridge lashings
        _add_lashing_collar(bm_rope, front_mid - Vector((0.0, 0.0, 0.8)), Vector((0.0, 0.0, 1.0)), 2.8, 3.0, wraps=1, segments=6)
        _add_lashing_collar(bm_rope, back_mid - Vector((0.0, 0.0, 0.8)), Vector((0.0, 0.0, 1.0)), 2.8, 3.0, wraps=1, segments=6)

    # 3. Corner rope guy-lines & angled iron ground stakes
    # Each corner has 2 guy-lines (one angled out along X, one angled out along Y — matching reference.png).
    # Positioned so angled stake caps hit the exact ~192 x 144u target bounding envelope!
    guy_configs = [
        # (corner_key, stake_ground_xy)
        ("fl", (89.5, 63.0)),
        ("fl", (75.5, 66.5)),
        ("fr", (89.5, -63.0)),
        ("fr", (75.5, -66.5)),
        ("bl", (-89.5, 63.0)),
        ("bl", (-75.5, 66.5)),
        ("br", (-89.5, -63.0)),
        ("br", (-75.5, -66.5)),
    ]

    # Keep all 8 simplified guy-lines on LOD1 so LOD transitions have zero silhouette pop (~21-25% of LOD0 tris)
    active_guys = guy_configs
    rope_segs = 3 if lod1 else 4
    rope_r = 0.72 if not lod1 else 0.80

    for corner_key, (gx, gy) in active_guys:
        pole_top = corners_top[corner_key]
        anchor = pole_top - Vector((0.0, 0.0, 4.0))
        ground_pt = Vector((gx, gy, 0.0))
        inward = Vector((pole_top.x - gx, pole_top.y - gy, 0.0))
        tie_pt = _add_ground_stake(bm_metal, bm_rope, ground_pt, inward, lod1=lod1)

        if lod1:
            _add_tube_to_bm(bm_rope, anchor, tie_pt, rope_r, rope_r, segments=rope_segs, cap_ends=False, u_scale=16.0, v_scale=48.0)
        else:
            # Slight realistic catenary sag along each taut rope guy-line + wooden tensioner toggle
            mid_pt = anchor.lerp(tie_pt, 0.5) - Vector((0.0, 0.0, 1.6))
            _add_tube_to_bm(bm_rope, anchor, mid_pt, rope_r, rope_r, segments=rope_segs, cap_ends=False, u_scale=16.0, v_scale=48.0)
            _add_tube_to_bm(bm_rope, mid_pt, tie_pt, rope_r, rope_r, segments=rope_segs, cap_ends=False, u_scale=16.0, v_scale=48.0)
            # Wooden guy-line tensioner block ~25% up from stake
            tog_p0 = mid_pt.lerp(tie_pt, 0.45)
            tog_p1 = mid_pt.lerp(tie_pt, 0.56)
            _add_tube_to_bm(bm_wood, tog_p0, tog_p1, 1.15, 1.15, segments=5, cap_ends=True, u_scale=16.0, v_scale=16.0)

    # 4. Draped, sagging camouflage net roof + side/back skirts + open front valance
    _build_canopy_net(bm_net, corners_top, back_mid, front_mid, lod1=lod1)

    # Emit ONLY 4 joined render mesh objects (one per material) -> minimal draw calls & primitives!
    _finalize_bm_object("camo_net_canopy_wood", bm_wood, m_wood, smooth=False)
    _finalize_bm_object("camo_net_canopy_rope", bm_rope, m_rope, smooth=False)
    _finalize_bm_object("camo_net_canopy_metal", bm_metal, m_metal, smooth=False)
    net_obj = _finalize_bm_object("camo_net_canopy_net", bm_net, m_net, smooth=True)

    # 5. Wind sway mask + collision (LOD0 ONLY): pin net near the 4 corner poles so only the
    #    draped center and hanging skirts sway, and place 4 slim `col_wood_pole_*` boxes so
    #    players can walk freely underneath the netting!
    if not lod1:
        prop_lib.apply_canopy_sway_weights(
            net_obj,
            list(corners_top.values()),
            anchor_radius=16.0,
            falloff_radius=78.0,
            max_weight=0.85,
        )
        for key, (p0, p1) in poles.items():
            diff = p1 - p0
            length = diff.length
            mid = (p0 + p1) * 0.5
            # Compute Euler rotation aligning local +Z with pole axis
            rot_q = Vector((0.0, 0.0, 1.0)).rotation_difference(diff.normalized())
            rot_deg = tuple(math.degrees(a) for a in rot_q.to_euler("XYZ"))
            prop_lib.add_col_box(
                f"pole_{key}",
                center=(mid.x, mid.y, mid.z),
                size=(6.0, 6.0, length),
                surface="wood",
                rotation_deg=rot_deg,
            )


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # Build LOD0, render 2x2 verification sheet with preview textures, then export stripped GLB
    build_geometry(preview_manifest, lod1=False)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(PROP_DIR / "preview.png", panel_size=384, samples=16)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    # Build and export LOD1 (zero col_* nodes)
    build_geometry(preview_manifest, lod1=True)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
