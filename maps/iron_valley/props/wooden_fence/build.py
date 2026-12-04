#!/usr/bin/env python3
"""Blender Python builder for maps/iron_valley/props/wooden_fence.

Modular weathered WWII Central European timber post-and-wire / rustic rail
perimeter fence segment (192x16x64u in id Tech 3 Z-up, ground origin Z = 0,
seamless end-to-end tiling from X = -96 to X = +96).

Usage:
    blender --background --python maps/iron_valley/props/wooden_fence/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/wooden_fence/textures.json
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

# Target dimensions (id Tech 3 Z-up, 32u = 1m)
FENCE_LEN_X = 192.0
HALF_LEN_X = FENCE_LEN_X * 0.5  # 96.0
POST_POS_X = (-92.0, 0.0, 92.0)
POST_SIZE_XY = 8.0
POST_HEIGHT_Z = 64.0
POST_CAP_H = 3.5
POST_CAP_INSET = 1.65

RAIL_Z_CENTER = 53.5
RAIL_HEIGHT_Z = 6.5
RAIL_THICK_Y = 4.6
# Inset 0.15u inside outer post faces (X = +/-96.0) to eliminate coplanar Z-fighting while
# keeping the overall prop span strictly [-96.0, +96.0] (192.0u) for seamless end-to-end tiling.
INTERNAL_HALF_SPAN_X = HALF_LEN_X - 0.15

WIRE_Y_OFFSET = -2.45  # Seated inside post depth [-4, +4], cleanly clear of diagonal brace [-2.0, +2.0]
WIRE_Z_LOD0 = (40.0, 26.2, 12.4)
WIRE_Z_LOD1 = (35.5, 17.5)


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def _merge_bm(dst: bmesh.BMesh, src: bmesh.BMesh) -> None:
    """Copy all geometry and UV coords from `src` into `dst`, then free `src`."""
    src_uv = src.loops.layers.uv.verify()
    dst_uv = dst.loops.layers.uv.verify()

    vert_map = {}
    for v in src.verts:
        vert_map[v] = dst.verts.new(v.co)

    for f in src.faces:
        try:
            nf = dst.faces.new([vert_map[v] for v in f.verts])
        except ValueError:
            continue
        for old_loop, new_loop in zip(f.loops, nf.loops):
            new_loop[dst_uv].uv = old_loop[src_uv].uv.copy()

    src.free()


def _project_local_box_uv(
    bm: bmesh.BMesh,
    *,
    u_scale: float = 1.0 / 128.0,
    v_scale: float = 1.0 / 128.0,
    u_offset: float = 0.0,
    v_offset: float = 0.0,
) -> None:
    """Apply clean box UVs in the BMesh's current (local) coordinate frame."""
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    uv_layer = bm.loops.layers.uv.verify()
    for face in bm.faces:
        n = face.normal
        ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
        for loop in face.loops:
            co = loop.vert.co
            if az >= ax and az >= ay:
                u = co.x * u_scale + u_offset
                v = co.y * v_scale + v_offset
            elif ax >= ay:
                u = co.y * u_scale + u_offset
                v = co.z * v_scale + v_offset
            else:
                u = co.x * u_scale + u_offset
                v = co.z * v_scale + v_offset
            loop[uv_layer].uv = (u, v)


def _make_chamfered_post(
    x_pos: float,
    *,
    chamfer: float = 0.90,
    cap_height: float = POST_CAP_H,
    cap_inset: float = POST_CAP_INSET,
    u_offset: float = 0.0,
    v_offset: float = 0.0,
    lod1: bool = False,
) -> bmesh.BMesh:
    """Create a rough-hewn chamfered square timber fence post with a beveled top cap.

    Grounded strictly at Z = 0.0 and topped at Z = POST_HEIGHT_Z (64.0u).
    """
    bm = bmesh.new()
    hw = POST_SIZE_XY * 0.5
    hd = POST_SIZE_XY * 0.5

    def octagon_pts(rx: float, ry: float, c: float, z: float) -> list[tuple[float, float, float]]:
        c = min(c, rx * 0.45, ry * 0.45)
        return [
            (-rx + c, -ry, z),
            (rx - c, -ry, z),
            (rx, -ry + c, z),
            (rx, ry - c, z),
            (rx - c, ry, z),
            (-rx + c, ry, z),
            (-rx, ry - c, z),
            (-rx, -ry + c, z),
        ]

    if lod1:
        # Lightweight 8-sided chamfered shaft with flat top (keeps silhouette match at ~40% lower tris)
        z_levels = [
            (0.0, hw, hd, chamfer),
            (POST_HEIGHT_Z - cap_height, hw, hd, chamfer),
            (POST_HEIGHT_Z, hw - cap_inset, hd - cap_inset, chamfer * 0.55),
        ]
        # Use 4-sided shaft + 4-sided cap if very low poly, or 8-sided shaft with single ring
        rings = []
        for z, rx, ry, c in (z_levels[0], z_levels[1], z_levels[2]):
            rings.append([bm.verts.new(p) for p in octagon_pts(rx, ry, c, z)])
        for r0, r1 in zip(rings, rings[1:]):
            n = len(r0)
            for i in range(n):
                j = (i + 1) % n
                bm.faces.new((r0[i], r0[j], r1[j], r1[i]))
        bm.faces.new(list(reversed(rings[0])))
        bm.faces.new(rings[-1])
    else:
        # 8-sided chamfered rough-hewn timber shaft + beveled hipped top cap
        z_levels = [
            (0.0, hw, hd, chamfer),
            (POST_HEIGHT_Z - cap_height, hw, hd, chamfer),
            (POST_HEIGHT_Z, hw - cap_inset, hd - cap_inset, chamfer * 0.55),
        ]
        rings = []
        for z, rx, ry, c in z_levels:
            rings.append([bm.verts.new(p) for p in octagon_pts(rx, ry, c, z)])

        for r0, r1 in zip(rings, rings[1:]):
            n = len(r0)
            for i in range(n):
                j = (i + 1) % n
                bm.faces.new((r0[i], r0[j], r1[j], r1[i]))
        bm.faces.new(list(reversed(rings[0])))
        bm.faces.new(rings[-1])

    # Project UVs in local space: wood_c01 is 512x1024 with vertical grain along V
    _project_local_box_uv(
        bm,
        u_scale=1.0 / 48.0,
        v_scale=1.0 / 128.0,
        u_offset=u_offset,
        v_offset=v_offset,
    )

    bmesh.ops.transform(bm, matrix=Matrix.Translation((x_pos, 0.0, 0.0)), verts=bm.verts)
    return bm


def _make_plank_segment(
    length: float,
    thick_y: float,
    height_z: float,
    *,
    chamfer: float = 0.0,
    u_min: float = 0.04,
    u_max: float = 0.45,
    v_offset: float = 0.15,
    v_scale: float = 1.0 / 96.0,
) -> bmesh.BMesh:
    """Create a horizontal timber plank centered at origin along X, with horizontal wood grain UVs.

    `u_min..u_max` keeps UVs cleanly inside one horizontal-plank half of `wood_m06a`
    (avoiding the vertical center batten at u = 0.47..0.53).
    """
    bm = bmesh.new()
    hl = length * 0.5
    hy = thick_y * 0.5
    hz = height_z * 0.5

    if chamfer > 0.0:
        c = min(chamfer, hy * 0.4, hz * 0.4)
        profile = [
            (-hy + c, -hz),
            (hy - c, -hz),
            (hy, -hz + c),
            (hy, hz - c),
            (hy - c, hz),
            (-hy + c, hz),
            (-hy, hz - c),
            (-hy, -hz + c),
        ]
    else:
        profile = [
            (-hy, -hz),
            (hy, -hz),
            (hy, hz),
            (-hy, hz),
        ]

    ring_l = [bm.verts.new((-hl, py, pz)) for (py, pz) in profile]
    ring_r = [bm.verts.new((hl, py, pz)) for (py, pz) in profile]
    n = len(profile)
    for i in range(n):
        j = (i + 1) % n
        bm.faces.new((ring_l[i], ring_r[i], ring_r[j], ring_l[j]))
    bm.faces.new(list(reversed(ring_l)))
    bm.faces.new(ring_r)

    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    uv_layer = bm.loops.layers.uv.verify()
    u_span = u_max - u_min
    for face in bm.faces:
        nf = face.normal
        ax, ay, az = abs(nf.x), abs(nf.y), abs(nf.z)
        for loop in face.loops:
            co = loop.vert.co
            t_x = (co.x + hl) / max(1e-4, length)
            u_long = u_min + t_x * u_span
            if ax >= ay and ax >= az:
                u = u_min + ((co.y + hy) / max(1e-4, thick_y)) * 0.08
                v = v_offset + (co.z + hz) * v_scale
            elif az >= ay:
                u = u_long
                v = v_offset + (co.y + hy) * v_scale
            else:
                u = u_long
                v = v_offset + (co.z + hz) * v_scale
            loop[uv_layer].uv = (u, v)

    return bm


def _make_top_rail(*, lod1: bool = False) -> bmesh.BMesh:
    """Create the top horizontal rail spanning cleanly inside the end posts (X = +/-95.85)."""
    bm_out = bmesh.new()
    if lod1:
        bm_seg = _make_plank_segment(
            INTERNAL_HALF_SPAN_X * 2.0,
            RAIL_THICK_Y,
            RAIL_HEIGHT_Z,
            chamfer=0.0,
            u_min=0.04,
            u_max=0.45,
            v_offset=0.22,
        )
        bmesh.ops.transform(bm_seg, matrix=Matrix.Translation((0.0, 0.0, RAIL_Z_CENTER)), verts=bm_seg.verts)
        _merge_bm(bm_out, bm_seg)
    else:
        # Two seamless half-bay planks meeting inside the center post (X = 0) so each bay
        # maps cleanly onto uninterrupted horizontal planks of wood_m06a.
        bay_len = INTERNAL_HALF_SPAN_X
        for x_ctr, u_rng, v_off in (
            (-bay_len * 0.5, (0.04, 0.45), 0.18),
            (bay_len * 0.5, (0.55, 0.96), 0.58),
        ):
            bm_seg = _make_plank_segment(
                bay_len,
                RAIL_THICK_Y,
                RAIL_HEIGHT_Z,
                chamfer=0.45,
                u_min=u_rng[0],
                u_max=u_rng[1],
                v_offset=v_off,
            )
            bmesh.ops.transform(bm_seg, matrix=Matrix.Translation((x_ctr, 0.0, RAIL_Z_CENTER)), verts=bm_seg.verts)
            _merge_bm(bm_out, bm_seg)
    return bm_out


def _make_diagonal_brace() -> bmesh.BMesh:
    """Create the diagonal timber corner brace strut in the +X bay (X = 0..+92).

    Runs from near the base of the middle post up to the underside of the top rail
    at the right post, cleanly embedded into both posts so there are zero gaps.
    """
    p_start = Vector((1.5, 0.0, 7.2))
    p_end = Vector((90.5, 0.0, RAIL_Z_CENTER - 1.8))
    delta = p_end - p_start
    length = delta.length
    mid = (p_start + p_end) * 0.5
    angle_y = -math.atan2(delta.z, delta.x)

    bm = _make_plank_segment(
        length,
        4.0,
        5.0,
        chamfer=0.42,
        u_min=0.56,
        u_max=0.95,
        v_offset=0.35,
    )
    rot_mat = Matrix.Rotation(angle_y, 4, "Y")
    trans_mat = Matrix.Translation(mid)
    bmesh.ops.transform(bm, matrix=trans_mat @ rot_mat, verts=bm.verts)
    return bm


def _make_wire_strand(
    z_height: float,
    *,
    radius: float = 0.58,
    y_pos: float = WIRE_Y_OFFSET,
    half_span_x: float = HALF_LEN_X,
) -> bmesh.BMesh:
    """Create a taut square/diamond-section rusted iron wire spanning X = -half_span_x..+half_span_x."""
    bm = bmesh.new()
    profile = [(0.0, -radius), (radius, 0.0), (0.0, radius), (-radius, 0.0)]
    ring_l = [bm.verts.new((-half_span_x, y_pos + py, z_height + pz)) for (py, pz) in profile]
    ring_r = [bm.verts.new((half_span_x, y_pos + py, z_height + pz)) for (py, pz) in profile]
    for i in range(4):
        j = (i + 1) % 4
        bm.faces.new((ring_l[i], ring_r[i], ring_r[j], ring_l[j]))
    bm.faces.new(list(reversed(ring_l)))
    bm.faces.new(ring_r)
    _project_local_box_uv(bm, u_scale=1.0 / 32.0, v_scale=1.0 / 32.0)
    return bm


def _make_pointed_spike(length: float, radius: float) -> bmesh.BMesh:
    """Create a sharp double-ended 4-sided diamond needle (8 tris) for crisp barbed wire points."""
    bm = bmesh.new()
    hl = length * 0.5
    v_top = bm.verts.new((0.0, 0.0, hl))
    v_bot = bm.verts.new((0.0, 0.0, -hl))
    ring = [
        bm.verts.new((radius, 0.0, 0.0)),
        bm.verts.new((0.0, radius, 0.0)),
        bm.verts.new((-radius, 0.0, 0.0)),
        bm.verts.new((0.0, -radius, 0.0)),
    ]
    for i in range(4):
        j = (i + 1) % 4
        bm.faces.new((ring[i], ring[j], v_top))
        bm.faces.new((ring[j], ring[i], v_bot))
    _project_local_box_uv(bm, u_scale=1.0 / 24.0, v_scale=1.0 / 24.0)
    return bm


def _make_barb_knot(x_pos: float, y_pos: float, z_pos: float, twist_deg: float = 0.0) -> bmesh.BMesh:
    """Create a compact low-poly WWII barbed wire twist knot (2 crossed sharp diamond needles, 16 tris)."""
    bm = bmesh.new()
    configs = [
        (36.0 + twist_deg, 20.0),
        (-54.0 + twist_deg, -20.0),
    ]
    for rot_x_deg, rot_y_deg in configs:
        sb = _make_pointed_spike(length=4.4, radius=0.45)
        rot_m = Euler((math.radians(rot_x_deg), math.radians(rot_y_deg), 0.0), "XYZ").to_matrix().to_4x4()
        bmesh.ops.transform(sb, matrix=rot_m, verts=sb.verts)
        _merge_bm(bm, sb)

    bmesh.ops.transform(bm, matrix=Matrix.Translation((x_pos, y_pos, z_pos)), verts=bm.verts)
    return bm


def _make_wire_ferrule(x_pos: float, y_pos: float, z_pos: float) -> bmesh.BMesh:
    """Create a compact rusted iron staple/ferrule collar where a wire anchors into a post side face."""
    bm = bmesh.new()
    bmesh.ops.create_cube(bm, size=1.0)
    scale_m = Matrix.Diagonal((1.4, 1.8, 1.8, 1.0))
    trans_m = Matrix.Translation((x_pos, y_pos, z_pos))
    bmesh.ops.transform(bm, matrix=trans_m @ scale_m, verts=bm.verts)
    _project_local_box_uv(bm, u_scale=1.0 / 32.0, v_scale=1.0 / 32.0)
    return bm


def _link_bm(name: str, bm: bmesh.BMesh, material: bpy.types.Material) -> bpy.types.Object:
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(material)
    return obj


def build_geometry(preview_manifest: dict[str, dict], *, lod1: bool = False) -> None:
    prop_lib.reset_scene()

    # Stock/HD VFS-referenced materials (zero copyrighted images embedded in .glb)
    m_wood_posts = prop_lib.make_vfs_material(
        "textures/town_wood/wood_c01",
        fallback_srgb=(0.1924, 0.1764, 0.1767),
        roughness=0.88,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_wood_rails = prop_lib.make_vfs_material(
        "textures/wood/wood_m06a",
        fallback_srgb=(0.1479, 0.1010, 0.0719),
        roughness=0.86,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_metal_wire = prop_lib.make_vfs_material(
        "textures/metals_sd/detail_b",
        fallback_srgb=(0.1316, 0.1345, 0.1054),
        roughness=0.54,
        metallic=0.82,
        preview_manifest=preview_manifest,
    )

    # 1. Posts (accumulated into 1 BMesh -> 1 render primitive)
    bm_posts = bmesh.new()
    post_uv_offsets = ((0.06, 0.02), (0.39, 0.17), (0.71, 0.09))
    for px, (uo, vo) in zip(POST_POS_X, post_uv_offsets):
        _merge_bm(
            bm_posts,
            _make_chamfered_post(px, u_offset=uo, v_offset=vo, lod1=lod1),
        )
    _link_bm("fence_posts_lod1" if lod1 else "fence_posts", bm_posts, m_wood_posts)

    # 2. Top wooden rail (+ diagonal timber brace strut in LOD0) -> 1 render primitive
    bm_rails = bmesh.new()
    _merge_bm(bm_rails, _make_top_rail(lod1=lod1))
    if not lod1:
        _merge_bm(bm_rails, _make_diagonal_brace())
    _link_bm("fence_rails_lod1" if lod1 else "fence_rails", bm_rails, m_wood_rails)

    # 3. Rusted iron wire strands (+ barb knots & post entry ferrules in LOD0) -> 1 render primitive
    bm_metal = bmesh.new()
    if lod1:
        # LOD1: 2 simple wire bars spanning cleanly between the outer posts
        for wz in WIRE_Z_LOD1:
            _merge_bm(
                bm_metal,
                _make_wire_strand(wz, radius=0.60, y_pos=0.0, half_span_x=INTERNAL_HALF_SPAN_X),
            )
    else:
        # LOD0: 3 taut wire strands with sharp barb knots & iron anchor ferrules at post sides
        for row_idx, wz in enumerate(WIRE_Z_LOD0):
            _merge_bm(
                bm_metal,
                _make_wire_strand(wz, radius=0.58, y_pos=WIRE_Y_OFFSET, half_span_x=INTERNAL_HALF_SPAN_X),
            )

            # 4 staggered barb knots per bay (8 per strand, 24 total) matching reference.png
            stagger = (row_idx - 1) * 2.8
            left_bay_xs = (-76.0 + stagger, -56.5 - stagger * 0.5, -36.0 + stagger * 0.6, -16.5 - stagger * 0.4)
            right_bay_xs = (16.5 + stagger * 0.5, 36.5 - stagger * 0.6, 56.5 + stagger * 0.4, 76.0 - stagger)
            for idx, bx in enumerate((*left_bay_xs, *right_bay_xs)):
                twist = ((row_idx * 37 + idx * 29) % 70) - 35
                _merge_bm(bm_metal, _make_barb_knot(bx, WIRE_Y_OFFSET, wz, twist_deg=float(twist)))

            # Compact iron anchor ferrules where each wire enters the inner faces of the posts
            for fx in (-88.0, -4.0, 4.0, 88.0):
                _merge_bm(bm_metal, _make_wire_ferrule(fx, WIRE_Y_OFFSET, wz))

    _link_bm("fence_wire_lod1" if lod1 else "fence_wire_hardware", bm_metal, m_metal_wire)

    # 4. Collision (LOD0 only): the slim 192x10x62u fence volume is movement-only clip (shots and
    #    sight pass through the open bays and wire); the posts, top rail and brace stay solid.
    if not lod1:
        prop_lib.add_col_box(
            "fence",
            center=(0.0, 0.0, 31.0),
            size=(FENCE_LEN_X, 10.0, 62.0),
            surface="wood",
            clip=True,
        )
        for i, px in enumerate(POST_POS_X):
            prop_lib.add_col_box(
                f"post_{i}",
                center=(px, 0.0, POST_HEIGHT_Z * 0.5),
                size=(POST_SIZE_XY, POST_SIZE_XY, POST_HEIGHT_Z),
                surface="wood",
            )
        prop_lib.add_col_box(
            "rail",
            center=(0.0, 0.0, RAIL_Z_CENTER),
            size=(INTERNAL_HALF_SPAN_X * 2.0, RAIL_THICK_Y, RAIL_HEIGHT_Z),
            surface="wood",
        )
        brace_a = Vector((1.5, 0.0, 7.2))
        brace_b = Vector((90.5, 0.0, RAIL_Z_CENTER - 1.8))
        brace_d = brace_b - brace_a
        prop_lib.add_col_box(
            "brace",
            center=tuple((brace_a + brace_b) * 0.5),
            size=(brace_d.length, 4.0, 5.0),
            rotation_deg=(0.0, -math.degrees(math.atan2(brace_d.z, brace_d.x)), 0.0),
            surface="wood",
        )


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
