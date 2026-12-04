#!/usr/bin/env python3
"""Procedural Blender Python build script for iron_valley/fuel_drum.

Authentic WWII 55-gallon ribbed steel fuel drum (26x26x38u in id Tech 3 Z-up,
standing upright on Z = 0). Uses stock/HD VFS-referenced textures only:
- textures/props/barrel_m01 (weathered steel drum shell & recessed lids)
- textures/metals_sd/detail_b (top bung plug & vent cap fittings)

Usage:
    blender --background --python maps/iron_valley/props/fuel_drum/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/fuel_drum/textures.json
"""

from __future__ import annotations

import argparse
import math
import sys
from pathlib import Path
from typing import Sequence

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

# Exact id Tech 3 Z-up target dimensions: Ø26u x 38u tall, standing upright on Z = 0.
DRUM_OUTER_R = 13.0
DRUM_BODY_R = 12.2
DRUM_SHELL_H = 37.35  # Chime lip crest; bung plug collar reaches exact Z = 38.0u
TOP_LID_Z = 36.15
BOT_LID_Z = 0.70

# Rolling hoop centers aligned with horizontal rib bands in textures/props/barrel_m01:
# Lower rib ~ v=0.312 -> Z ≈ 11.65u; Upper rib ~ v=0.688 -> Z ≈ 25.70u.
HOOP_LOW_Z = 11.65
HOOP_HIGH_Z = 25.70


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def _add_lathe_drum(
    bm: bmesh.BMesh,
    uv_layer,
    profile: Sequence[tuple[float, float, str, bool]],
    *,
    segments: int,
    u_repeats: float = 2.0,
    top_uv_center: tuple[float, float] = (0.74, 0.85),
    top_uv_radius: float = 0.115,
    bot_uv_center: tuple[float, float] = (0.50, 0.14),
    bot_uv_radius: float = 0.115,
    angle_offset: float = 0.0,
) -> None:
    """Build a revolved cylindrical drum shell with seamless cylindrical side UVs
    and clean non-ribbed circular cap UVs for the top and bottom recessed lids.

    Each profile point is `(radius, z, uv_region, sharp_before)` where:
      - `uv_region` is one of `"bot_cap"`, `"side"`, `"top_cap"`
      - `sharp_before` marks the ring as a sharp crease (`edge.smooth = False`)
        so crisp mechanical edges (chimes, lid recess) export exact split normals
        while keeping the revolved shell a single watertight manifold.
    """
    # Build ring vertices; reuse the previous ring when consecutive profile points
    # share `(r, z)` so the shell remains a single closed manifold (preventing
    # `recalc_face_normals` from flipping isolated strips like the inner chime rim
    # or recessed bottom lid).
    rings: list[tuple[list[bmesh.types.BMVert], float, float, str, bool]] = []
    sharp_rings: list[list[bmesh.types.BMVert]] = []
    for r, z, region, is_sharp in profile:
        if rings and abs(r - rings[-1][1]) < 1e-5 and abs(z - rings[-1][2]) < 1e-5:
            ring_verts = rings[-1][0]
        else:
            ring_verts = []
            for i in range(segments):
                ang = angle_offset + (2.0 * math.pi * i) / segments
                v = bm.verts.new((r * math.cos(ang), r * math.sin(ang), z))
                ring_verts.append(v)
        if is_sharp:
            sharp_rings.append(ring_verts)
        rings.append((ring_verts, r, z, region, is_sharp))

    # Connect adjacent profile rings with quads.
    # For UV wrapping cleanly without seam distortion, assign UVs directly on loops.
    max_r_cap = max(r for _, r, _, reg, _ in rings if reg in ("top_cap", "bot_cap")) or DRUM_BODY_R

    def cap_uv(x: float, y: float, center: tuple[float, float], uv_r: float) -> tuple[float, float]:
        nx = x / max(1e-4, max_r_cap)
        ny = y / max(1e-4, max_r_cap)
        return (center[0] + nx * uv_r, center[1] + ny * uv_r)

    for idx in range(len(rings) - 1):
        v_ring0, r0, z0, reg0, _ = rings[idx]
        v_ring1, r1, z1, reg1, sharp1 = rings[idx + 1]

        # Skip zero-length duplicate rings used purely for hard-edge normal splits
        if abs(r1 - r0) < 1e-5 and abs(z1 - z0) < 1e-5:
            continue

        # Decide UV mapping mode for this strip
        if reg0 == "top_cap" and reg1 == "top_cap":
            mode = "top_cap"
        elif reg0 == "bot_cap" and reg1 == "bot_cap":
            mode = "bot_cap"
        else:
            mode = "side"

        # Smooth shading for curved side walls and rolled chimes; flat on lid planes
        smooth_strip = mode == "side"

        for i in range(segments):
            j = (i + 1) % segments
            # Wind outward: going from bottom to top along profile (counter-clockwise from outside)
            face = bm.faces.new((v_ring0[i], v_ring0[j], v_ring1[j], v_ring1[i]))
            face.smooth = smooth_strip

            if mode == "side":
                u0 = (i / segments) * u_repeats
                u1 = ((i + 1) / segments) * u_repeats
                v0 = max(0.004, min(0.996, z0 / DRUM_SHELL_H))
                v1 = max(0.004, min(0.996, z1 / DRUM_SHELL_H))
                uvs = [(u0, v0), (u1, v0), (u1, v1), (u0, v1)]
                for loop, uv in zip(face.loops, uvs):
                    loop[uv_layer].uv = uv
            elif mode == "top_cap":
                for loop in face.loops:
                    co = loop.vert.co
                    loop[uv_layer].uv = cap_uv(co.x, co.y, top_uv_center, top_uv_radius)
            else:
                for loop in face.loops:
                    co = loop.vert.co
                    loop[uv_layer].uv = cap_uv(co.x, co.y, bot_uv_center, bot_uv_radius)

    # Bottom center cap (facing -Z)
    bot_verts, _, bot_z, _, _ = rings[0]
    bot_center = bm.verts.new((0.0, 0.0, bot_z))
    for i in range(segments):
        j = (i + 1) % segments
        face = bm.faces.new((bot_center, bot_verts[j], bot_verts[i]))
        face.smooth = False
        for loop in face.loops:
            co = loop.vert.co
            loop[uv_layer].uv = cap_uv(co.x, co.y, bot_uv_center, bot_uv_radius)

    # Top center cap (facing +Z)
    top_verts, _, top_z, _, _ = rings[-1]
    top_center = bm.verts.new((0.0, 0.0, top_z))
    for i in range(segments):
        j = (i + 1) % segments
        face = bm.faces.new((top_center, top_verts[i], top_verts[j]))
        face.smooth = False
        for loop in face.loops:
            co = loop.vert.co
            loop[uv_layer].uv = cap_uv(co.x, co.y, top_uv_center, top_uv_radius)

    # Mark hard crease rings as sharp edges so glTF exports split normals cleanly
    # along the chime lip and recessed lid seams without breaking manifold topology.
    for ring_verts in sharp_rings:
        for i in range(segments):
            j = (i + 1) % segments
            edge = bm.edges.get((ring_verts[i], ring_verts[j]))
            if edge is not None:
                edge.smooth = False


def _add_revolved_fitting(
    bm: bmesh.BMesh,
    uv_layer,
    center_xy: tuple[float, float],
    profile: Sequence[tuple[float, float]],
    *,
    segments: int,
    z_min: float,
    z_max: float,
    uv_box: tuple[float, float, float, float] = (0.18, 0.22, 0.82, 0.78),
) -> None:
    """Add a closed revolved metallic fitting (bung collar/plug or vent cap) at center_xy."""
    cx, cy = center_xy
    u_lo, v_lo, u_hi, v_hi = uv_box
    u_mid = 0.5 * (u_lo + u_hi)
    v_mid = 0.5 * (v_lo + v_hi)
    uv_rad = 0.45 * min(u_hi - u_lo, v_hi - v_lo)
    max_r = max(r for r, _ in profile) or 1.0
    dz = max(1e-4, z_max - z_min)

    rings: list[tuple[list[bmesh.types.BMVert], float, float]] = []
    for r, z in profile:
        rv = []
        for i in range(segments):
            ang = (2.0 * math.pi * i) / segments
            rv.append(bm.verts.new((cx + r * math.cos(ang), cy + r * math.sin(ang), z)))
        rings.append((rv, r, z))

    for idx in range(len(rings) - 1):
        v0, r0, z0 = rings[idx]
        v1, r1, z1 = rings[idx + 1]
        if abs(r1 - r0) < 1e-5 and abs(z1 - z0) < 1e-5:
            continue
        is_flat = abs(z1 - z0) < 0.05
        for i in range(segments):
            j = (i + 1) % segments
            face = bm.faces.new((v0[i], v0[j], v1[j], v1[i]))
            face.smooth = not is_flat
            if is_flat:
                for loop in face.loops:
                    lx = (loop.vert.co.x - cx) / max_r
                    ly = (loop.vert.co.y - cy) / max_r
                    loop[uv_layer].uv = (u_mid + lx * uv_rad, v_mid + ly * uv_rad)
            else:
                u0 = u_lo + (i / segments) * (u_hi - u_lo)
                u1 = u_lo + ((i + 1) / segments) * (u_hi - u_lo)
                tv0 = v_lo + ((z0 - z_min) / dz) * (v_hi - v_lo)
                tv1 = v_lo + ((z1 - z_min) / dz) * (v_hi - v_lo)
                for loop, uv in zip(face.loops, [(u0, tv0), (u1, tv0), (u1, tv1), (u0, tv1)]):
                    loop[uv_layer].uv = uv

    # Cap top opening
    top_v, _, top_z = rings[-1]
    c_top = bm.verts.new((cx, cy, top_z))
    for i in range(segments):
        j = (i + 1) % segments
        face = bm.faces.new((c_top, top_v[i], top_v[j]))
        face.smooth = False
        for loop in face.loops:
            lx = (loop.vert.co.x - cx) / max_r
            ly = (loop.vert.co.y - cy) / max_r
            loop[uv_layer].uv = (u_mid + lx * uv_rad, v_mid + ly * uv_rad)


def _add_lug_box(
    bm: bmesh.BMesh,
    uv_layer,
    center: tuple[float, float, float],
    size: tuple[float, float, float],
    angle_rad: float = 0.0,
) -> None:
    """Add a small metallic wrench lug bar inside the recessed bung cap."""
    hx, hy, hz = size[0] * 0.5, size[1] * 0.5, size[2] * 0.5
    ca, sa = math.cos(angle_rad), math.sin(angle_rad)
    cx, cy, cz = center

    local_corners = [
        (-hx, -hy, -hz),
        (hx, -hy, -hz),
        (hx, hy, -hz),
        (-hx, hy, -hz),
        (-hx, -hy, hz),
        (hx, -hy, hz),
        (hx, hy, hz),
        (-hx, hy, hz),
    ]
    verts = []
    for lx, ly, lz in local_corners:
        wx = cx + lx * ca - ly * sa
        wy = cy + lx * sa + ly * ca
        wz = cz + lz
        verts.append(bm.verts.new((wx, wy, wz)))

    quads = [
        (0, 3, 2, 1),  # bottom
        (4, 5, 6, 7),  # top
        (0, 1, 5, 4),  # -Y
        (2, 3, 7, 6),  # +Y
        (1, 2, 6, 5),  # +X
        (3, 0, 4, 7),  # -X
    ]
    uv_rect = [(0.35, 0.35), (0.65, 0.35), (0.65, 0.65), (0.35, 0.65)]
    for q in quads:
        f = bm.faces.new([verts[k] for k in q])
        f.smooth = False
        for loop, uv in zip(f.loops, uv_rect):
            loop[uv_layer].uv = uv


def _finalize_mesh_object(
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


def _build_drum_profile_lod0() -> list[tuple[float, float, str, bool]]:
    """Detailed WWII 55-gallon ribbed steel drum cross-section (14-seg revolution).

    Profile runs from bottom recessed lid -> bottom rolled chime -> lower wall ->
    lower rolling hoop -> middle wall -> upper rolling hoop -> upper wall ->
    top rolled chime -> inner chime drop -> stamped lid ring -> recessed top lid.
    """
    r_body = DRUM_BODY_R
    r_chime = DRUM_OUTER_R  # 13.0u -> exact Ø26u
    r_hoop = DRUM_OUTER_R   # 13.0u raised rolling hoops matching chimes

    hl = HOOP_LOW_Z
    hh = HOOP_HIGH_Z

    return [
        # Recessed underside lid -> bottom rolled chime
        (11.10, BOT_LID_Z, "bot_cap", False),
        (11.10, BOT_LID_Z, "side", True),  # hard edge split
        (11.65, 0.00, "side", False),
        (12.55, 0.00, "side", False),
        (r_chime, 0.45, "side", False),
        (r_chime, 0.90, "side", False),
        (r_body, 1.35, "side", False),
        # Lower barrel wall (anchor rings keep radial cylindrical normals crisp)
        (r_body, 1.70, "side", False),
        (r_body, hl - 1.30, "side", False),
        (r_body, hl - 0.95, "side", False),
        (r_hoop, hl - 0.25, "side", False),
        (r_hoop, hl + 0.25, "side", False),
        (r_body, hl + 0.95, "side", False),
        (r_body, hl + 1.30, "side", False),
        # Center barrel wall up to upper rolling hoop
        (r_body, hh - 1.30, "side", False),
        (r_body, hh - 0.95, "side", False),
        (r_hoop, hh - 0.25, "side", False),
        (r_hoop, hh + 0.25, "side", False),
        (r_body, hh + 0.95, "side", False),
        (r_body, hh + 1.30, "side", False),
        # Upper barrel wall up to top rolled chime
        (r_body, DRUM_SHELL_H - 1.70, "side", False),
        (r_body, DRUM_SHELL_H - 1.35, "side", False),
        (r_chime, DRUM_SHELL_H - 0.90, "side", False),
        (r_chime, DRUM_SHELL_H - 0.40, "side", False),
        (12.55, DRUM_SHELL_H, "side", False),
        (11.85, DRUM_SHELL_H, "side", False),
        # Inner chime wall dropping to recessed top lid
        (11.85, DRUM_SHELL_H, "side", True),  # crisp inner lip rim
        (11.45, TOP_LID_Z, "side", False),
        # Subtle stamped reinforcement bead on recessed top lid (seen in reference.png)
        (11.45, TOP_LID_Z, "top_cap", True),
        (10.55, TOP_LID_Z, "top_cap", False),
        (10.25, TOP_LID_Z + 0.22, "top_cap", False),
        (9.85, TOP_LID_Z + 0.22, "top_cap", False),
        (9.55, TOP_LID_Z, "top_cap", False),
    ]


def _build_drum_profile_lod1() -> list[tuple[float, float, str, bool]]:
    """Simplified 8-sided drum silhouette (~22-30% of LOD0 tris, no fine bung details)."""
    r_body = DRUM_BODY_R
    r_out = DRUM_OUTER_R
    hl = HOOP_LOW_Z
    hh = HOOP_HIGH_Z

    return [
        # Ground base + bottom chime
        (12.40, 0.00, "bot_cap", False),
        (12.40, 0.00, "side", True),
        (r_out, 0.55, "side", False),
        (r_body, 1.40, "side", False),
        # Simplified lower rolling hoop
        (r_body, hl - 1.00, "side", False),
        (r_out, hl, "side", False),
        (r_body, hl + 1.00, "side", False),
        # Simplified upper rolling hoop
        (r_body, hh - 1.00, "side", False),
        (r_out, hh, "side", False),
        (r_body, hh + 1.00, "side", False),
        # Top chime + simple recessed lid
        (r_body, DRUM_SHELL_H - 1.25, "side", False),
        (r_out, DRUM_SHELL_H - 0.45, "side", False),
        (12.00, DRUM_SHELL_H, "side", False),
        (12.00, DRUM_SHELL_H, "top_cap", True),
        (11.40, TOP_LID_Z, "top_cap", False),
    ]


def build_geometry(preview_manifest: dict[str, dict], *, lod1: bool = False) -> None:
    prop_lib.reset_scene()

    # Stock/HD VFS-referenced materials (zero copyrighted bytes exported into .glb)
    m_barrel = prop_lib.make_vfs_material(
        "textures/props/barrel_m01",
        fallback_srgb=(0.2296, 0.2061, 0.134),
        roughness=0.62,
        metallic=0.45,
        preview_manifest=preview_manifest,
    )
    m_fittings = prop_lib.make_vfs_material(
        "textures/metals_sd/detail_b",
        fallback_srgb=(0.1316, 0.1345, 0.1054),
        roughness=0.48,
        metallic=0.80,
        preview_manifest=preview_manifest,
    )

    if not lod1:
        # 1. Main ribbed 14-segment steel drum shell (1 single render primitive)
        bm_body = bmesh.new()
        uv_body = bm_body.loops.layers.uv.verify()
        _add_lathe_drum(
            bm_body,
            uv_body,
            _build_drum_profile_lod0(),
            segments=14,
            u_repeats=2.0,
            angle_offset=0.0,
        )
        _finalize_mesh_object("fuel_drum_body", bm_body, m_barrel)

        # 2. Top lid fittings joined into 1 render primitive (bung plug + vent cap)
        bm_fit = bmesh.new()
        uv_fit = bm_fit.loops.layers.uv.verify()

        # Large 2-inch bung plug near +X front-right edge (matching reference.png)
        bung_xy = (6.65, -1.35)
        bung_profile = [
            (2.25, TOP_LID_Z - 0.05),
            (2.25, TOP_LID_Z + 0.45),
            (1.95, TOP_LID_Z + 0.70),
            (1.95, 38.00),  # Top rim reaches exact 38.0u height (stands proud above chime)
            (1.55, 38.00),
            (1.45, TOP_LID_Z + 1.05),  # Recessed bung cap socket
        ]
        _add_revolved_fitting(
            bm_fit,
            uv_fit,
            bung_xy,
            bung_profile,
            segments=10,
            z_min=TOP_LID_Z,
            z_max=38.00,
        )
        # Wrench crossbar lug inside recessed bung plug
        _add_lug_box(
            bm_fit,
            uv_fit,
            center=(bung_xy[0], bung_xy[1], TOP_LID_Z + 1.32),
            size=(2.20, 0.45, 0.50),
            angle_rad=math.radians(28.0),
        )

        # Smaller 3/4-inch vent cap opposite the bung plug
        vent_xy = (-6.65, 1.35)
        vent_profile = [
            (1.25, TOP_LID_Z - 0.05),
            (1.25, TOP_LID_Z + 0.45),
            (1.02, TOP_LID_Z + 0.70),
            (1.02, 37.76),
            (0.76, 37.76),
            (0.70, TOP_LID_Z + 1.05),
        ]
        _add_revolved_fitting(
            bm_fit,
            uv_fit,
            vent_xy,
            vent_profile,
            segments=8,
            z_min=TOP_LID_Z,
            z_max=37.78,
        )
        _add_lug_box(
            bm_fit,
            uv_fit,
            center=(vent_xy[0], vent_xy[1], TOP_LID_Z + 1.25),
            size=(0.95, 0.36, 0.36),
            angle_rad=math.radians(-20.0),
        )

        _finalize_mesh_object("fuel_drum_fittings", bm_fit, m_fittings)

        # 3. Single convex 10-sided metal collision prism (20 unique verts, Ø26x38u)
        col_pts: list[tuple[float, float, float]] = []
        col_segs = 10
        col_r = DRUM_OUTER_R
        for z in (0.0, 38.0):
            for i in range(col_segs):
                ang = (2.0 * math.pi * i) / col_segs
                col_pts.append((col_r * math.cos(ang), col_r * math.sin(ang), z))
        prop_lib.add_col_hull("drum", col_pts, surface="metal")
    else:
        # Simplified 8-sided cylinder without fine bung details, ZERO col_* nodes
        bm_lod1 = bmesh.new()
        uv_lod1 = bm_lod1.loops.layers.uv.verify()
        _add_lathe_drum(
            bm_lod1,
            uv_lod1,
            _build_drum_profile_lod1(),
            segments=8,
            u_repeats=2.0,
            angle_offset=0.0,
        )
        _finalize_mesh_object("fuel_drum_lod1", bm_lod1, m_barrel)


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # Build LOD0, render 2x2 verification sheet with preview textures, export stripped GLB
    build_geometry(preview_manifest, lod1=False)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(PROP_DIR / "preview.png", panel_size=384, samples=16)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    # Build and export LOD1 (no collision)
    build_geometry(preview_manifest, lod1=True)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
