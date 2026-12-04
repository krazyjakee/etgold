#!/usr/bin/env python3
"""Deterministic Blender Python builder for Iron Valley prop `timber_log_pile`.

Usage:
    blender --background --python maps/iron_valley/props/timber_log_pile/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/timber_log_pile/textures.json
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


def _link_bmesh_object(
    name: str,
    bm: bmesh.BMesh,
    material: bpy.types.Material,
) -> bpy.types.Object:
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(material)
    return obj


def _add_organic_log(
    bm_bark: bmesh.BMesh,
    bm_ends: bmesh.BMesh,
    *,
    center_y: float,
    center_z: float,
    length: float,
    x_offset: float,
    radius: float,
    taper: float,
    seed: int,
    segments: int = 12,
    length_rings: int = 5,
    chamfer: float = 0.85,
    organic_amp: float = 0.32,
    bow_amp: float = 0.35,
    end_u_center: float = 0.31,
    end_v_center: float = 0.14,
) -> None:
    """Append a rough-hewn bark-clad log along the X axis into `bm_bark` and cut ends into `bm_ends`."""
    uv_bark = bm_bark.loops.layers.uv.verify()
    uv_ends = bm_ends.loops.layers.uv.verify()

    x0 = x_offset - length * 0.5
    x1 = x_offset + length * 0.5

    # Build longitudinal stations: [outer_chamfer_start, main rings..., outer_chamfer_end]
    # Main bark stations span [x0 + chamfer, x1 - chamfer]
    inner_x0 = x0 + chamfer
    inner_x1 = x1 - chamfer

    stations: list[tuple[float, float, float]] = []  # (x, rad_scale, t_along)
    if chamfer > 0.0:
        stations.append((x0, 0.86, 0.0))
    for i in range(length_rings + 1):
        t = i / max(1, length_rings)
        x = inner_x0 + (inner_x1 - inner_x0) * t
        stations.append((x, 1.0, t))
    if chamfer > 0.0:
        stations.append((x1, 0.86, 1.0))

    # Deterministic per-log angular/axial variation
    phase_a = seed * 1.73 + 0.4
    phase_b = seed * 2.91 + 1.1
    phase_c = seed * 0.87 + 2.3
    tilt_neg = ((seed % 3) - 1) * 0.025  # subtle hand-sawn end obliqueness
    tilt_pos = (((seed + 1) % 3) - 1) * 0.025

    def ring_point(x: float, rad_scale: float, t: float, seg_idx: int) -> Vector:
        theta = (2.0 * math.pi * seg_idx) / segments
        # Slight taper from one end to the other
        taper_mul = 1.0 + taper * (t - 0.5)
        # Subtle ovality + rough bark flutes
        oval = 1.0 + 0.035 * math.cos(2.0 * theta + phase_a)
        flute = organic_amp * (
            0.55 * math.sin(3.0 * theta + phase_b + t * 2.2)
            + 0.45 * math.cos(5.0 * theta + phase_c - t * 3.1)
        )
        r = max(2.0, (radius * taper_mul * oval + flute) * rad_scale)

        # Gentle natural bow/crook along length (zero at ends so pile aligns cleanly)
        bow = math.sin(math.pi * t)
        dy_bow = bow_amp * bow * math.sin(phase_a)
        dz_bow = bow_amp * 0.5 * bow * math.cos(phase_b)

        # Subtle saw-cut tilt near ends
        dx_cut = 0.0
        if t <= 0.02:
            dx_cut = tilt_neg * r * math.cos(theta + phase_c)
        elif t >= 0.98:
            dx_cut = tilt_pos * r * math.cos(theta + phase_a)

        px = x + dx_cut
        py = center_y + dy_bow + r * math.cos(theta)
        pz = center_z + dz_bow + r * math.sin(theta)
        return Vector((px, py, pz))

    # Create rings in bm_bark
    bark_rings: list[list[bmesh.types.BMVert]] = []
    for x, rscale, t in stations:
        ring = [bm_bark.verts.new(ring_point(x, rscale, t, j)) for j in range(segments)]
        bark_rings.append(ring)

    # Bark UV parameters: trunk_temperate grain runs horizontally (along U).
    # Map U along X (96u per tile) and V around circumference (64u per tile).
    u_tile = 96.0
    v_tile = 64.0
    circ = 2.0 * math.pi * radius
    u_off = (seed * 0.23) % 1.0
    v_off = (seed * 0.37) % 1.0

    for r_idx in range(len(bark_rings) - 1):
        ring_a = bark_rings[r_idx]
        ring_b = bark_rings[r_idx + 1]
        xa = stations[r_idx][0]
        xb = stations[r_idx + 1][0]
        ua = (xa - x0) / u_tile + u_off
        ub = (xb - x0) / u_tile + u_off
        is_chamfer_band = chamfer > 0.0 and (r_idx == 0 or r_idx == len(bark_rings) - 2)
        for j in range(segments):
            jn = (j + 1) % segments
            # Counter-clockwise outward winding along +X:
            # ring_a[j] -> ring_b[j] -> ring_b[jn] -> ring_a[jn]
            # Verify normal: (b[j]-a[j]) = +X, (a[jn]-a[j]) = +theta; (+X) x (+theta) = -radial,
            # so use ring_a[j], ring_a[jn], ring_b[jn], ring_b[j] for +radial outward normal!
            va = (j / segments) * (circ / v_tile) + v_off
            vb = ((j + 1) / segments) * (circ / v_tile) + v_off
            f = bm_bark.faces.new((ring_a[j], ring_a[jn], ring_b[jn], ring_b[j]))
            f.smooth = not is_chamfer_band
            uvs = [(ua, va), (ua, vb), (ub, vb), (ub, va)]
            for loop, uv in zip(f.loops, uvs):
                loop[uv_bark].uv = uv

    # Cut wood end caps in bm_ends (using pale weathered plank patch on wood_c01)
    # wood_c01 is 1024x2048; single weathered plank width ~0.115 in U, bright pale lower region v~0.08..0.22
    cap_u_scale = 1.0 / 138.0  # ~0.095 U span for 13u diameter -> stays cleanly inside one plank!
    cap_v_scale = 1.0 / 276.0  # matches 1:2 texture aspect ratio for square texels
    rot_ang = (seed * 0.9) % (2.0 * math.pi)
    ca, sa = math.cos(rot_ang), math.sin(rot_ang)

    for end_sign, st_idx in ((-1, 0), (1, len(stations) - 1)):
        x_end, rscale_end, t_end = stations[st_idx]
        pts = [ring_point(x_end, rscale_end, t_end, j) for j in range(segments)]
        # Center vertex slightly recessed/crowned by 0.15u for saw-cut texture realism
        c_pt = sum(pts, Vector((0.0, 0.0, 0.0))) / len(pts)
        c_pt.x += end_sign * 0.12

        end_verts = [bm_ends.verts.new(p) for p in pts]
        center_v = bm_ends.verts.new(c_pt)

        # Slightly different V patch on far end while staying inside bright weathered wood band
        v_ctr = end_v_center + (0.012 if end_sign > 0 else -0.012)

        for j in range(segments):
            jn = (j + 1) % segments
            if end_sign > 0:
                tri_verts = (center_v, end_verts[j], end_verts[jn])
            else:
                tri_verts = (center_v, end_verts[jn], end_verts[j])
            f = bm_ends.faces.new(tri_verts)
            f.smooth = False
            for loop in f.loops:
                dy = loop.vert.co.y - c_pt.y
                dz = loop.vert.co.z - c_pt.z
                # Rotate slightly for natural cross-grain variation
                ry = dy * ca - dz * sa
                rz = dy * sa + dz * ca
                u = end_u_center + ry * cap_u_scale
                v = v_ctr + rz * cap_v_scale
                loop[uv_ends].uv = (u, v)


def _add_timber_box(
    bm: bmesh.BMesh,
    *,
    center: tuple[float, float, float],
    size: tuple[float, float, float],
    rotation_deg: tuple[float, float, float] = (0.0, 0.0, 0.0),
    bevel_width: float = 0.0,
    grain_axis: str = "Y",
    clamp_min_z: float | None = None,
    u_band: tuple[float, float] = (0.04, 0.43),
    v_offset: float = 0.0,
) -> None:
    """Append a rough-hewn timber beam into `bm` with grain aligned to `grain_axis` on `wood_m06a`.

    `wood_m06a` has horizontal timber planks on u in [0.0, 0.45] and [0.53, 1.0],
    with a vertical divider post near u = 0.49. Keeping U inside `u_band` avoids the divider.
    """
    uv_layer = bm.loops.layers.uv.verify()

    tmp = bmesh.new()
    bmesh.ops.create_cube(tmp, size=1.0)
    bmesh.ops.transform(tmp, matrix=Matrix.Diagonal((size[0], size[1], size[2], 1.0)), verts=tmp.verts)
    if bevel_width > 0.0:
        bmesh.ops.bevel(
            tmp,
            geom=list(tmp.edges),
            offset=float(bevel_width),
            segments=1,
            affect="EDGES",
            clamp_overlap=True,
        )

    # Compute local UVs BEFORE world rotation so grain follows the beam's true length axis!
    tmp_uv = tmp.loops.layers.uv.verify()
    u_min, u_max = u_band
    u_span = u_max - u_min
    tile = 128.0

    # Determine beam length along grain_axis so U stays cleanly inside [u_min, u_max]
    axis_len = {"X": size[0], "Y": size[1], "Z": size[2]}[grain_axis]
    half_len = max(1.0, axis_len * 0.5)

    for face in tmp.faces:
        n = face.normal
        ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
        for loop in face.loops:
            co = loop.vert.co
            if grain_axis == "Y":
                t_len = (co.y + half_len) / (2.0 * half_len)
                u = u_min + max(0.0, min(1.0, t_len)) * u_span
                v_coord = co.z if ax >= az else co.x
                v = v_coord / tile + v_offset
            elif grain_axis == "Z":
                t_len = (co.z + half_len) / (2.0 * half_len)
                u = u_min + max(0.0, min(1.0, t_len)) * u_span
                v_coord = co.y if ax >= ay else co.x
                v = v_coord / tile + v_offset
            else:
                t_len = (co.x + half_len) / (2.0 * half_len)
                u = u_min + max(0.0, min(1.0, t_len)) * u_span
                v_coord = co.z if ay >= az else co.y
                v = v_coord / tile + v_offset
            loop[tmp_uv].uv = (u, v)

    rot_mat = Euler([math.radians(a) for a in rotation_deg], "XYZ").to_matrix().to_4x4()
    trans_mat = Matrix.Translation(Vector(center))
    bmesh.ops.transform(tmp, matrix=trans_mat @ rot_mat, verts=tmp.verts)

    if clamp_min_z is not None:
        for v in tmp.verts:
            if v.co.z < clamp_min_z:
                v.co.z = clamp_min_z

    # Copy tmp into target bm preserving UVs
    vert_map: dict[bmesh.types.BMVert, bmesh.types.BMVert] = {}
    for v in tmp.verts:
        vert_map[v] = bm.verts.new(v.co)
    for face in tmp.faces:
        nf = bm.faces.new([vert_map[v] for v in face.verts])
        nf.smooth = False
        for src_loop, dst_loop in zip(face.loops, nf.loops):
            dst_loop[uv_layer].uv = src_loop[tmp_uv].uv
    tmp.free()


def _add_wedge(
    bm: bmesh.BMesh,
    *,
    x_center: float,
    x_width: float,
    y_inner: float,
    y_outer: float,
    z_base: float,
    z_peak: float,
    u_band: tuple[float, float] = (0.58, 0.78),
    v_offset: float = 0.25,
) -> None:
    """Append a triangular timber chock wedge sitting on a ground chock to brace outer logs."""
    uv_layer = bm.loops.layers.uv.verify()
    hx = x_width * 0.5
    # 6 vertices of a triangular prism wedge
    pts = [
        Vector((x_center - hx, y_inner, z_base)),  # 0: -x inner bottom
        Vector((x_center - hx, y_outer, z_base)),  # 1: -x outer bottom
        Vector((x_center - hx, y_outer, z_peak)),  # 2: -x outer top
        Vector((x_center + hx, y_inner, z_base)),  # 3: +x inner bottom
        Vector((x_center + hx, y_outer, z_base)),  # 4: +x outer bottom
        Vector((x_center + hx, y_outer, z_peak)),  # 5: +x outer top
    ]
    vs = [bm.verts.new(p) for p in pts]
    faces_idx = [
        (0, 2, 1),  # -x tri
        (3, 4, 5),  # +x tri
        (0, 1, 4, 3),  # bottom
        (1, 2, 5, 4),  # outer vertical
        (0, 3, 5, 2),  # sloped inner ramp
    ]
    u0, u1 = u_band
    for idxs in faces_idx:
        f = bm.faces.new([vs[i] for i in idxs])
        f.smooth = False
        for loop in f.loops:
            co = loop.vert.co
            u = u0 + ((co.y - min(y_inner, y_outer)) / max(1.0, abs(y_outer - y_inner))) * (u1 - u0)
            v = (co.x + co.z) / 96.0 + v_offset
            loop[uv_layer].uv = (u, v)


def build_geometry(preview_manifest: dict[str, dict], *, lod1: bool = False) -> None:
    prop_lib.reset_scene()

    # Stock/HD VFS-referenced materials ONLY (zero embedded images in exported GLBs)
    m_bark = prop_lib.make_vfs_material(
        "models/mapobjects/tree_temperate_sd/trunk_temperate",
        fallback_srgb=(0.1179, 0.0993, 0.0761),
        roughness=0.92,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_cut_wood = prop_lib.make_vfs_material(
        "textures/wood/wood_c01",
        fallback_srgb=(0.22, 0.2109, 0.1958),
        roughness=0.88,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_cradle = prop_lib.make_vfs_material(
        "textures/wood/wood_m06a",
        fallback_srgb=(0.1479, 0.101, 0.0719),
        roughness=0.90,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )

    bm_bark = bmesh.new()
    bm_ends = bmesh.new()
    bm_cradle = bmesh.new()

    # 1. Two transverse ground chock timbers resting flush at Z = 0.0
    chock_xs = (-45.0, 45.0)
    chock_w = 6.6
    chock_len = 52.0  # y in [-26.0, +26.0]
    chock_h = 3.8
    for idx, cx in enumerate(chock_xs):
        _add_timber_box(
            bm_cradle,
            center=(cx, 0.0, chock_h * 0.5),
            size=(chock_w, chock_len, chock_h),
            bevel_width=0.0 if lod1 else 0.45,
            grain_axis="Y",
            u_band=(0.04, 0.43) if idx == 0 else (0.56, 0.95),
            v_offset=0.18 + idx * 0.31,
        )

    # 2. Four angled wooden retaining stakes clamped against the outer faces of the chocks
    # Driven into ground at Z = 0.0 and angled outward (~19.5 deg), bracing tightly against the outer logs.
    stake_tilt = 19.5
    stake_len = 25.2
    stake_wx = 3.8
    stake_wy = 3.4
    for c_idx, cx in enumerate(chock_xs):
        # Place stake snugly against the outer face of each chock timber (0.6u overlap = pegged/braced)
        sx = cx + (-4.6 if cx < 0 else 4.6)
        for side in (-1.0, 1.0):
            # Base inner edge sits at |y| ~ 16.4, bracing tightly against outer bottom log;
            # top outer corner reaches |y| ~ 27.6, Z ~ 23.6.
            tilt_rad = math.radians(stake_tilt)
            y_base_mid = 18.2
            y_center = side * (y_base_mid + (stake_len * 0.5 - 0.6) * math.sin(tilt_rad))
            z_center = (stake_len * 0.5 - 0.6) * math.cos(tilt_rad)
            # Positive side (+Y) tilts outward toward +Y => negative rotation around X axis!
            rot_x = -side * stake_tilt
            _add_timber_box(
                bm_cradle,
                center=(sx, y_center, z_center),
                size=(stake_wx, stake_wy, stake_len),
                rotation_deg=(rot_x, 0.0, 0.0),
                bevel_width=0.0 if lod1 else 0.35,
                grain_axis="Z",
                clamp_min_z=0.0,
                u_band=(0.06, 0.42) if (c_idx + int(side > 0)) % 2 == 0 else (0.57, 0.93),
                v_offset=0.11 * (c_idx * 2 + (1 if side > 0 else 0)),
            )

    if not lod1:
        # 3. Four small triangular timber chock wedges tucked under outer bottom logs on the chocks
        for cx in chock_xs:
            for side in (-1.0, 1.0):
                _add_wedge(
                    bm_cradle,
                    x_center=cx,
                    x_width=4.6,
                    y_inner=side * 15.8,
                    y_outer=side * 22.4,
                    z_base=chock_h - 0.25,
                    z_peak=chock_h + 3.2,
                )

        # 4. LOD0: 3-2-1 pyramid stack of 6 heavy rough-hewn bark-clad logs (~136-144u long, ~Ø13.5-14.2u)
        # Resting snugly onto the chocks (bottom at Z ~ 3.0u, slightly seated in chock saddle)
        # and crowning at Z ~ 36.4u.
        # Bright pale weathered plank patches on wood_c01: v ~ 0.075..0.088
        logs_lod0 = [
            # Row 0 (bottom 3): y = -14.2, 0.0, +14.2; z = 9.75; radius ~6.70..6.78
            dict(y=-14.2, z=9.75, length=142.0, x_off=-1.0, r=6.72, taper=0.04, seed=11, eu=0.15, ev=0.080),
            dict(y=0.0, z=9.80, length=144.0, x_off=0.0, r=6.78, taper=-0.03, seed=23, eu=0.55, ev=0.085),
            dict(y=14.2, z=9.75, length=139.0, x_off=1.5, r=6.70, taper=0.04, seed=37, eu=0.25, ev=0.080),
            # Row 1 (middle 2): y = -7.1, +7.1; z = 20.05; radius ~6.55..6.62
            dict(y=-7.1, z=20.05, length=138.0, x_off=1.2, r=6.60, taper=-0.04, seed=53, eu=0.05, ev=0.082),
            dict(y=7.1, z=20.00, length=141.0, x_off=-1.4, r=6.56, taper=0.04, seed=67, eu=0.75, ev=0.085),
            # Row 2 (top 1): y = 0.0; z = 29.85; radius ~6.35 -> crown at Z ~ 36.4u
            dict(y=0.0, z=29.85, length=136.5, x_off=-0.6, r=6.35, taper=-0.03, seed=89, eu=0.85, ev=0.080),
        ]
        for spec in logs_lod0:
            _add_organic_log(
                bm_bark,
                bm_ends,
                center_y=spec["y"],
                center_z=spec["z"],
                length=spec["length"],
                x_offset=spec["x_off"],
                radius=spec["r"],
                taper=spec["taper"],
                seed=spec["seed"],
                segments=12,
                length_rings=4,
                chamfer=0.85,
                organic_amp=0.28,
                bow_amp=0.30,
                end_u_center=spec["eu"],
                end_v_center=spec["ev"],
            )

        # 5. Convex collision hull (LOD0 ONLY): 1 convex trapezoidal prism `col_wood_logs` (12 verts <= 16)
        # Tightly encloses the chocks, stakes, and 3-2-1 log pyramid with flat top for player footing.
        col_pts = []
        for x in (-71.5, 71.5):
            for y, z in (
                (-24.5, 0.0),
                (24.5, 0.0),
                (-26.0, 13.0),
                (26.0, 13.0),
                (-7.0, 36.2),
                (7.0, 36.2),
            ):
                col_pts.append((x, y, z))
        prop_lib.add_col_hull("logs", col_pts, surface="wood")
    else:
        # LOD1: 3-log simplified triangular bundle (~22-30% of LOD0 triangles), ZERO col_* nodes.
        # Larger-radius 2-bottom + 1-top bundle matches the exact 144x56x36u triangular pile silhouette.
        logs_lod1 = [
            dict(y=-11.2, z=12.8, length=142.0, x_off=0.0, r=9.8, taper=0.03, seed=11, eu=0.15, ev=0.080),
            dict(y=11.2, z=12.8, length=141.0, x_off=0.5, r=9.8, taper=-0.03, seed=37, eu=0.55, ev=0.085),
            dict(y=0.0, z=26.7, length=138.0, x_off=-0.4, r=9.4, taper=0.02, seed=89, eu=0.25, ev=0.080),
        ]
        for spec in logs_lod1:
            _add_organic_log(
                bm_bark,
                bm_ends,
                center_y=spec["y"],
                center_z=spec["z"],
                length=spec["length"],
                x_offset=spec["x_off"],
                radius=spec["r"],
                taper=spec["taper"],
                seed=spec["seed"],
                segments=12,
                length_rings=2,
                chamfer=0.0,
                organic_amp=0.15,
                bow_amp=0.0,
                end_u_center=spec["eu"],
                end_v_center=spec["ev"],
            )

    # Link combined meshes (1 render primitive per material -> 3 total render primitives!)
    _link_bmesh_object("timber_logs_bark", bm_bark, m_bark)
    _link_bmesh_object("timber_logs_ends", bm_ends, m_cut_wood)
    _link_bmesh_object("timber_cradle", bm_cradle, m_cradle)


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
