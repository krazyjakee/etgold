#!/usr/bin/env python3
"""Deterministic Blender Python builder for Iron Valley prop `rail_track`.

Modular straight WWII European standard-gauge railway track segment:
- Coordinate space: id Tech 3 Z-up (32u = 1m), ground at Z = 0, forward +X.
- Dimensions: 256u long (x = -128..+128 for seamless end-to-end tiling),
  ~88u sleeper span (within 96u footprint), 14u tall (z = 0..14).
- Non-solid prop (`solid = false`, zero `col_*` collision nodes so vehicles and
  infantry cross tracks smoothly without snagging).
- 100% stock/HD VFS-referenced materials (`embedded_images == 0` in exported GLBs).

Usage:
    blender --background --python maps/iron_valley/props/rail_track/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/rail_track/textures.json
"""

from __future__ import annotations

import argparse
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

# Shared dimensional constants (id Tech 3 Z-up, 32u = 1m)
TRACK_LENGTH = 256.0
HALF_LENGTH = TRACK_LENGTH * 0.5  # 128.0u exact for seamless tiling
RAIL_GAUGE_CENTER = 48.0          # ~1.435m European standard gauge at 32u/m
RAIL_YS = (-RAIL_GAUGE_CENTER * 0.5, RAIL_GAUGE_CENTER * 0.5)  # (-24.0, +24.0)

SLEEPER_WIDTH_X = 10.0
SLEEPER_LENGTH_Y = 88.0
SLEEPER_HEIGHT_Z = 6.0

RAIL_BASE_Z = 6.6
RAIL_TOP_Z = 14.0

# Vignoles flat-bottom flanged I-profile cross-section (y_local, z) ordered CCW when viewed from +X.
# Indices 6->7->8->9 form the worn metallic running crown (`rail_top_wils`).
RAIL_PROFILE: list[tuple[float, float]] = [
    (-3.20, 6.60),   # 0: bottom-left foot
    (3.20, 6.60),    # 1: bottom-right foot
    (3.20, 7.30),    # 2: right foot outer edge
    (0.80, 8.00),    # 3: right web base
    (0.80, 11.40),   # 4: right web top
    (2.10, 12.10),   # 5: right head fishing underside
    (2.10, 13.50),   # 6: right head outer shoulder
    (1.55, 14.00),   # 7: right head crown chamfer
    (-1.55, 14.00),  # 8: left head crown chamfer
    (-2.10, 13.50),  # 9: left head outer shoulder
    (-2.10, 12.10),  # 10: left head fishing underside
    (-0.80, 11.40),  # 11: left web top
    (-0.80, 8.00),   # 12: left web base
    (-3.20, 7.30),   # 13: left foot outer edge
]
RAIL_TOP_SEGMENTS = {6, 7, 8}  # profile edges (6->7), (7->8), (8->9)


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def link_bmesh(name: str, bm: bmesh.BMesh, material: bpy.types.Material) -> bpy.types.Object:
    """Finalize a BMesh (ensure consistent outward normals) and link as a single scene object."""
    bmesh.ops.recalc_face_normals(bm, faces=list(bm.faces))
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(material)
    return obj


def append_sleeper(
    bm: bmesh.BMesh,
    uv_layer,
    *,
    cx: float,
    cy: float,
    sx: float,
    sy: float,
    sz: float,
    chamfer: float,
    sleeper_index: int,
) -> None:
    """Add one timber sleeper to `bm` with crisp top-and-corner bevels and lengthwise wood grain UVs.

    `textures/wood/wood_m06a` has horizontal planks along U with a vertical seam near U = 0.49.
    We map each sleeper's long Y axis strictly inside [0.02, 0.44] or [0.54, 0.96] so the wood
    grain always runs cleanly along the tie length without crossing the vertical divider.
    """
    sub = bmesh.new()
    bmesh.ops.create_cube(sub, size=1.0)
    bmesh.ops.transform(
        sub,
        matrix=Matrix.Diagonal((sx, sy, sz, 1.0)),
        verts=sub.verts,
    )
    if chamfer > 0.0:
        # Chamfer top 4 edges + 4 vertical corner edges; keep bottom flush on ground Z=0
        bevel_edges = [
            e
            for e in sub.edges
            if not (e.verts[0].co.z < 0.0 and e.verts[1].co.z < 0.0)
        ]
        bmesh.ops.bevel(
            sub,
            geom=bevel_edges,
            offset=float(chamfer),
            segments=1,
            affect="EDGES",
            clamp_overlap=True,
        )

    bmesh.ops.transform(
        sub,
        matrix=Matrix.Translation((cx, cy, sz * 0.5)),
        verts=sub.verts,
    )
    bmesh.ops.recalc_face_normals(sub, faces=list(sub.faces))

    # Deterministic per-sleeper UV region (avoids vertical beam at U ~ 0.49 in wood_m06a)
    use_right_half = (sleeper_index % 2) == 1
    u_min = 0.55 if use_right_half else 0.03
    u_max = 0.96 if use_right_half else 0.44
    v_offset = (sleeper_index * 0.193) % 1.0
    v_scale = 1.0 / 64.0

    # Copy geometry into target bmesh and assign clean lengthwise plank UVs
    vert_map: dict[bmesh.types.BMVert, bmesh.types.BMVert] = {}
    for v in sub.verts:
        vert_map[v] = bm.verts.new(v.co)

    half_y = sy * 0.5
    for f in sub.faces:
        nf = bm.faces.new([vert_map[v] for v in f.verts])
        n = f.normal
        ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
        for loop in nf.loops:
            co = loop.vert.co
            ly = co.y - cy
            lx = co.x - cx
            lz = co.z
            if ay >= ax and ay >= az:
                # End-grain caps at y = +/-44u
                u = u_min + ((lx + sx * 0.5) / sx) * 0.14
                v = v_offset + lz * v_scale
            else:
                # Top, sides, chamfers, and bottom: wood grain runs along Y
                t_y = max(0.0, min(1.0, (ly + half_y) / sy))
                u = u_min + t_y * (u_max - u_min)
                if az >= ax:
                    v = v_offset + (lx + sx * 0.5) * v_scale
                else:
                    v = v_offset + lz * v_scale
            loop[uv_layer].uv = (u, v)

    sub.free()


def append_flanged_rail(
    bm_side: bmesh.BMesh,
    uv_side,
    bm_top: bmesh.BMesh,
    uv_top,
    *,
    y_center: float,
    x_start: float = -HALF_LENGTH,
    x_end: float = HALF_LENGTH,
) -> None:
    """Extrude one Vignoles flanged I-profile rail from `x_start` to `x_end`.

    Top running crown faces go to `bm_top` (`textures/props/rail_top_wils`, 1024x64 strip).
    Web/foot/head-side faces and end caps go to `bm_side` (`textures/props/rail_side_wils`).
    """
    n_pts = len(RAIL_PROFILE)
    z_min = RAIL_BASE_Z
    z_side_max = 13.50
    z_span = max(1e-4, z_side_max - z_min)

    # 1) Side & top longitudinal strips
    for idx in range(n_pts):
        nxt = (idx + 1) % n_pts
        y0, z0 = RAIL_PROFILE[idx]
        y1, z1 = RAIL_PROFILE[nxt]

        is_top = idx in RAIL_TOP_SEGMENTS
        target_bm = bm_top if is_top else bm_side
        target_uv = uv_top if is_top else uv_side

        p00 = (x_start, y_center + y0, z0)
        p10 = (x_end, y_center + y0, z0)
        p11 = (x_end, y_center + y1, z1)
        p01 = (x_start, y_center + y1, z1)

        verts = [target_bm.verts.new(p) for p in (p00, p10, p11, p01)]
        face = target_bm.faces.new(verts)

        for loop in face.loops:
            co = loop.vert.co
            u = (co.x + HALF_LENGTH) / 128.0  # Exact 0..2 tiling across 256u segment
            if is_top:
                y_loc = co.y - y_center
                v = 0.15 + max(0.0, min(1.0, (y_loc + 2.10) / 4.20)) * 0.70
            else:
                v = max(0.0, min(1.0, (co.z - z_min) / z_span))
            loop[target_uv].uv = (u, v)

    # 2) Clean convex-split end caps at x_start and x_end (foot, web, head rectangles/trapezoids)
    # Using explicit convex quads avoids concave n-gon triangulation artifacts on the I-profile.
    cap_quads = [
        (0, 1, 2, 13),   # lower foot rectangle
        (13, 2, 3, 12),  # upper foot taper
        (12, 3, 4, 11),  # vertical web
        (11, 4, 5, 10),  # head underside flare
        (10, 5, 6, 9),   # head main body
        (9, 6, 7, 8),    # head crown chamfer
    ]
    for x_cap, reverse_winding in ((x_start, True), (x_end, False)):
        ring = [bm_side.verts.new((x_cap, y_center + py, pz)) for (py, pz) in RAIL_PROFILE]
        for q in cap_quads:
            q_verts = [ring[i] for i in (reversed(q) if reverse_winding else q)]
            face = bm_side.faces.new(q_verts)
            for loop in face.loops:
                co = loop.vert.co
                y_loc = co.y - y_center
                u = 0.04 + ((y_loc + 3.20) / 6.40) * 0.06
                v = max(0.0, min(1.0, (co.z - z_min) / (RAIL_TOP_Z - z_min)))
                loop[uv_side].uv = (u, v)


def append_tapered_prism(
    bm: bmesh.BMesh,
    uv_layer,
    *,
    cx: float,
    cy: float,
    z0: float,
    z1: float,
    bx: float,
    by: float,
    tx: float,
    ty: float,
    include_bottom: bool = False,
    uv_scale: float = 1.0 / 24.0,
    uv_offset: tuple[float, float] = (0.25, 0.25),
) -> None:
    """Append an axis-aligned 6-face (or 5-face open-bottom) tapered metal block/clip/bolt."""
    hbx, hby = bx * 0.5, by * 0.5
    htx, hty = tx * 0.5, ty * 0.5
    b0 = bm.verts.new((cx - hbx, cy - hby, z0))
    b1 = bm.verts.new((cx + hbx, cy - hby, z0))
    b2 = bm.verts.new((cx + hbx, cy + hby, z0))
    b3 = bm.verts.new((cx - hbx, cy + hby, z0))
    t0 = bm.verts.new((cx - htx, cy - hty, z1))
    t1 = bm.verts.new((cx + htx, cy - hty, z1))
    t2 = bm.verts.new((cx + htx, cy + hty, z1))
    t3 = bm.verts.new((cx - htx, cy + hty, z1))

    quads = [
        (t0, t1, t2, t3),  # top
        (b0, b1, t1, t0),  # -Y
        (b1, b2, t2, t1),  # +X
        (b2, b3, t3, t2),  # +Y
        (b3, b0, t0, t3),  # -X
    ]
    if include_bottom:
        quads.append((b3, b2, b1, b0))

    ou, ov = uv_offset
    for q in quads:
        face = bm.faces.new(q)
        face.normal_update()
        n = face.normal
        ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
        for loop in face.loops:
            co = loop.vert.co
            lx, ly, lz = co.x - cx, co.y - cy, co.z - z0
            if az >= ax and az >= ay:
                u, v = ou + lx * uv_scale, ov + ly * uv_scale
            elif ax >= ay:
                u, v = ou + ly * uv_scale, ov + lz * uv_scale
            else:
                u, v = ou + lx * uv_scale, ov + lz * uv_scale
            loop[uv_layer].uv = (u, v)


def append_spike_head(
    bm: bmesh.BMesh,
    uv_layer,
    *,
    cx: float,
    cy: float,
    z0: float,
    z1: float,
    size: float,
) -> None:
    """Append a chunky 4-sided low-poly pyramidal rail spike/bolt head (4 tris)."""
    hs = size * 0.5
    b0 = bm.verts.new((cx - hs, cy - hs, z0))
    b1 = bm.verts.new((cx + hs, cy - hs, z0))
    b2 = bm.verts.new((cx + hs, cy + hs, z0))
    b3 = bm.verts.new((cx - hs, cy + hs, z0))
    apex = bm.verts.new((cx, cy, z1))

    for tri in ((b0, b1, apex), (b1, b2, apex), (b2, b3, apex), (b3, b0, apex)):
        face = bm.faces.new(tri)
        for loop in face.loops:
            co = loop.vert.co
            loop[uv_layer].uv = (
                0.35 + (co.x - cx) * 0.08,
                0.35 + (co.y - cy) * 0.08 + (co.z - z0) * 0.06,
            )


def append_tie_plate_assembly(
    bm_metal: bmesh.BMesh,
    uv_metal,
    *,
    cx: float,
    cy: float,
    detailed: bool,
) -> None:
    """Add a cast-steel railway tie plate, clamping clips, and 4 corner bolts/spikes."""
    # Base plate seated on top of sleeper (z = 6.0..6.75)
    append_tapered_prism(
        bm_metal,
        uv_metal,
        cx=cx,
        cy=cy,
        z0=SLEEPER_HEIGHT_Z,
        z1=6.75,
        bx=9.2,
        by=14.8,
        tx=8.6,
        ty=14.2,
        include_bottom=False,
        uv_scale=1.0 / 18.0,
        uv_offset=(0.50, 0.50),
    )

    if not detailed:
        return

    # Inner & outer clamping shoulders/clips holding the rail foot flange (rail foot is y +/- 3.2)
    for side in (-1.0, 1.0):
        # Main clip bar overlapping the outer edge of the rail foot
        append_tapered_prism(
            bm_metal,
            uv_metal,
            cx=cx,
            cy=cy + side * 3.85,
            z0=6.68,
            z1=7.95,
            bx=4.2,
            by=2.6,
            tx=3.4,
            ty=1.9,
            include_bottom=False,
            uv_scale=1.0 / 16.0,
            uv_offset=(0.42, 0.30),
        )
        # Two corner coach-bolt / rail-spike heads per side (4 per tie plate)
        for dx in (-2.75, 2.75):
            append_spike_head(
                bm_metal,
                uv_metal,
                cx=cx + dx,
                cy=cy + side * 5.75,
                z0=6.68,
                z1=7.75,
                size=1.55,
            )


def append_simple_rail_bar(
    bm_side: bmesh.BMesh,
    uv_side,
    bm_top: bmesh.BMesh,
    uv_top,
    *,
    y_center: float,
    x_start: float = -HALF_LENGTH,
    x_end: float = HALF_LENGTH,
) -> None:
    """LOD1 simplified rectangular steel rail bar preserving rail_top_wils & rail_side_wils."""
    hw = 2.20
    z0 = RAIL_BASE_Z
    z1 = RAIL_TOP_Z

    # Top running face -> rail_top_wils
    tv = [
        bm_top.verts.new((x_start, y_center - hw, z1)),
        bm_top.verts.new((x_end, y_center - hw, z1)),
        bm_top.verts.new((x_end, y_center + hw, z1)),
        bm_top.verts.new((x_start, y_center + hw, z1)),
    ]
    tf = bm_top.faces.new(tv)
    for loop in tf.loops:
        co = loop.vert.co
        u = (co.x + HALF_LENGTH) / 128.0
        v = max(0.0, min(1.0, ((co.y - y_center) + hw) / (2.0 * hw)))
        loop[uv_top].uv = (u, v)

    # Sides, bottom, and end caps -> rail_side_wils
    sv = [
        bm_side.verts.new((x_start, y_center - hw, z0)),  # 0
        bm_side.verts.new((x_end, y_center - hw, z0)),    # 1
        bm_side.verts.new((x_end, y_center + hw, z0)),    # 2
        bm_side.verts.new((x_start, y_center + hw, z0)),  # 3
        bm_side.verts.new((x_start, y_center - hw, z1)),  # 4
        bm_side.verts.new((x_end, y_center - hw, z1)),    # 5
        bm_side.verts.new((x_end, y_center + hw, z1)),    # 6
        bm_side.verts.new((x_start, y_center + hw, z1)),  # 7
    ]
    side_quads = [
        (sv[0], sv[1], sv[5], sv[4]),  # -Y side
        (sv[2], sv[3], sv[7], sv[6]),  # +Y side
        (sv[3], sv[2], sv[1], sv[0]),  # bottom
        (sv[3], sv[0], sv[4], sv[7]),  # -X end
        (sv[1], sv[2], sv[6], sv[5]),  # +X end
    ]
    for q in side_quads:
        face = bm_side.faces.new(q)
        for loop in face.loops:
            co = loop.vert.co
            u = (co.x + HALF_LENGTH) / 128.0
            v = max(0.0, min(1.0, (co.z - z0) / (z1 - z0)))
            loop[uv_side].uv = (u, v)


def build_geometry(preview_manifest: dict[str, dict], *, lod1: bool = False) -> None:
    """Build either LOD0 or LOD1 geometry (one merged mesh object per material, zero col_* nodes)."""
    prop_lib.reset_scene()

    # Stock/HD VFS-referenced materials (zero copyrighted bytes ever exported into .glb)
    m_wood = prop_lib.make_vfs_material(
        "textures/wood/wood_m06a",
        fallback_srgb=(0.1479, 0.101, 0.0719),
        roughness=0.88,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_rail_side = prop_lib.make_vfs_material(
        "textures/props/rail_side_wils",
        fallback_srgb=(0.092, 0.0659, 0.0592),
        roughness=0.62,
        metallic=0.50,
        preview_manifest=preview_manifest,
    )
    m_rail_top = prop_lib.make_vfs_material(
        "textures/props/rail_top_wils",
        fallback_srgb=(0.0894, 0.0648, 0.0582),
        roughness=0.28,
        metallic=0.65,
        preview_manifest=preview_manifest,
    )
    m_metal = prop_lib.make_vfs_material(
        "textures/metals_sd/detail_b",
        fallback_srgb=(0.1316, 0.1345, 0.1054),
        roughness=0.56,
        metallic=0.55,
        preview_manifest=preview_manifest,
    )

    bm_wood = bmesh.new()
    uv_wood = bm_wood.loops.layers.uv.verify()

    bm_rail_side = bmesh.new()
    uv_rail_side = bm_rail_side.loops.layers.uv.verify()

    bm_rail_top = bmesh.new()
    uv_rail_top = bm_rail_top.loops.layers.uv.verify()

    bm_metal = bmesh.new()
    uv_metal = bm_metal.loops.layers.uv.verify()

    if not lod1:
        # 10 evenly spaced timber sleepers across [-128, +128] (pitch = 25.6u -> seamless tiling)
        sleeper_count = 10
        pitch = TRACK_LENGTH / sleeper_count
        # Subtle deterministic weathered sleeper length/center variation (symmetric around Y=0)
        y_offsets = (-0.30, 0.25, -0.15, 0.30, -0.20, 0.20, -0.30, 0.15, -0.25, 0.30)
        y_lengths = (0.0, 0.30, -0.20, 0.20, -0.10, 0.10, -0.20, 0.20, -0.30, 0.0)

        for i in range(sleeper_count):
            cx = -HALF_LENGTH + (i + 0.5) * pitch
            cy = y_offsets[i]
            sy = SLEEPER_LENGTH_Y + y_lengths[i]
            append_sleeper(
                bm_wood,
                uv_wood,
                cx=cx,
                cy=cy,
                sx=SLEEPER_WIDTH_X,
                sy=sy,
                sz=SLEEPER_HEIGHT_Z,
                chamfer=0.55,
                sleeper_index=i,
            )
            for ry in RAIL_YS:
                append_tie_plate_assembly(bm_metal, uv_metal, cx=cx, cy=ry, detailed=True)

        for ry in RAIL_YS:
            append_flanged_rail(
                bm_rail_side,
                uv_rail_side,
                bm_rail_top,
                uv_rail_top,
                y_center=ry,
            )

        link_bmesh("rail_track_sleepers", bm_wood, m_wood)
        link_bmesh("rail_track_rails_side", bm_rail_side, m_rail_side)
        link_bmesh("rail_track_rails_top", bm_rail_top, m_rail_top)
        link_bmesh("rail_track_tie_plates", bm_metal, m_metal)
    else:
        # LOD1: 5 simplified ties + simplified tie plate pads + 2 simple rectangular rail bars
        # (~20-30% of LOD0 triangles, zero col_* nodes)
        sleeper_count = 5
        pitch = TRACK_LENGTH / sleeper_count
        for i in range(sleeper_count):
            cx = -HALF_LENGTH + (i + 0.5) * pitch
            append_sleeper(
                bm_wood,
                uv_wood,
                cx=cx,
                cy=0.0,
                sx=SLEEPER_WIDTH_X + 2.0,
                sy=SLEEPER_LENGTH_Y,
                sz=SLEEPER_HEIGHT_Z,
                chamfer=0.45,
                sleeper_index=i * 2,
            )
            for ry in RAIL_YS:
                append_tie_plate_assembly(bm_metal, uv_metal, cx=cx, cy=ry, detailed=False)

        for ry in RAIL_YS:
            append_simple_rail_bar(
                bm_rail_side,
                uv_rail_side,
                bm_rail_top,
                uv_rail_top,
                y_center=ry,
            )

        link_bmesh("rail_track_sleepers_lod1", bm_wood, m_wood)
        link_bmesh("rail_track_rails_side_lod1", bm_rail_side, m_rail_side)
        link_bmesh("rail_track_rails_top_lod1", bm_rail_top, m_rail_top)
        link_bmesh("rail_track_tie_plates_lod1", bm_metal, m_metal)


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # Build LOD0, render 2x2 verification sheet while preview textures are attached, then export GLB
    build_geometry(preview_manifest, lod1=False)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(
            PROP_DIR / "preview.png",
            panel_size=384,
            samples=16,
            show_collision_panel=True,
        )
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    # Build and export LOD1 (non-solid, zero col_* nodes)
    build_geometry(preview_manifest, lod1=True)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
