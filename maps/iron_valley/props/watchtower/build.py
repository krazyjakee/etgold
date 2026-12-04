#!/usr/bin/env python3
"""Blender Python build script for Iron Valley prop `watchtower`.

Authentic WWII wooden military guard watchtower (Radar Hill, Rail Depot, and HQs):
- Target dimensions: 200x200x466u (id Tech 3 Z-up, 32u = 1m, ground Z = 0, forward -Y)
  - X = -100..+100u (roof eaves), Y = -100..+100u (roof eaves), Z = -20..+446u
- 4 heavy tapered timber corner posts (`textures/wood/wood_m06a`) sunk to Z = -20u in
  stepped timber footing blocks, angling inward from ±78u at Z = 0 to ±72u at the
  guard deck Z = 256u, then rising vertically to Z = 376u to support the roof
- 2 full structural tiers of bold horizontal ledger beams and lapped diagonal X-bracing
  on all 4 sides below the deck, reinforced with forged iron corner gusset plates and
  carriage bolts (`textures/metals_sd/detail_b`)
- Elevated overhanging planked guard deck at Z = 244..256u (`textures/wood/wood_m02`, ±88u)
  supported on under-deck joists and corbel brackets, framing an open ladder hatch
  (x = -32..+32, y = -64..-8) with recessed timber curb trim
- Waist-high horizontal timber plank parapet walls (Z = 256..300u) with corner posts,
  mid-wall vertical studs, and overhanging chamfered top ledge rails
- Climbable vertical timber ladder on the -Y side (x = -22..+22, y = -64..-58, Z = 0..304u)
  with chamfered side rails, 18 evenly spaced rungs every 16u, and iron standoff tie brackets
- Overhanging 4-sided pyramidal shingled roof (`textures/town_roof/roof_c03a`, base ±100u at
  Z = 376u, apex at Z = 446u) with slope-aligned shingle UVs, raised hip ridge battens,
  iron apex finial, exposed sloped rafter tails, and interior plank roof sheathing
- Collision (LOD0 only, 14 convex pieces):
  - 4 `col_wood_leg_*` hulls
  - 4 `col_wood_deck_*` boxes framing the open hatch
  - 4 `col_wood_parapet_*` boxes
  - 1 `col_ladder_climb` box (x = -24..+24, y = -66..-58, Z = 0..304u)
  - 1 `col_roof_pyramid` hull (9 verts)
- LOD1: simplified watchtower silhouette (~25-30% of LOD0 tris, zero `col_*`)
- 100% VFS-referenced stock/HD materials (zero embedded images in exported GLBs)

Usage:
    blender --background --python maps/iron_valley/props/watchtower/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/watchtower/textures.json
"""

from __future__ import annotations

import argparse
import math
import sys
from pathlib import Path
from typing import Sequence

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


def _link_bmesh(name: str, bm: bmesh.BMesh, material: bpy.types.Material) -> bpy.types.Object:
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(material)
    return obj


# =============================================================================
# GEOMETRY PRIMITIVE HELPERS
# =============================================================================


def _append_box(
    bm: bmesh.BMesh,
    center: Sequence[float],
    size: Sequence[float],
    *,
    rotation_deg: Sequence[float] = (0.0, 0.0, 0.0),
    bevel_width: float = 0.0,
    bevel_segments: int = 1,
) -> list[bmesh.types.BMFace]:
    """Append a (possibly beveled) box into `bm` and return the created faces."""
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
    rot_mat = Euler([math.radians(a) for a in rotation_deg], "XYZ").to_matrix().to_4x4()
    trans_mat = Matrix.Translation(Vector(center))
    bmesh.ops.transform(tmp, matrix=trans_mat @ rot_mat, verts=tmp.verts)

    vert_map = [bm.verts.new(v.co) for v in tmp.verts]
    new_faces = [bm.faces.new([vert_map[v.index] for v in f.verts]) for f in tmp.faces]
    tmp.free()
    return new_faces


def _append_beam_between(
    bm: bmesh.BMesh,
    p0: Sequence[float],
    p1: Sequence[float],
    width_a: float,
    width_b: float,
    *,
    up_hint: Sequence[float] = (0.0, 0.0, 1.0),
    bevel: float = 0.0,
) -> tuple[list[bmesh.types.BMFace], Vector, Vector, float]:
    """Create a rectangular (optionally chamfered) timber beam from p0 to p1.

    `width_a` runs along the side axis perpendicular to beam & up_hint.
    `width_b` runs along the binormal axis (aligned as closely as possible with up_hint).
    Returns (faces, origin, unit_axis, length).
    """
    v0 = Vector(p0)
    v1 = Vector(p1)
    delta = v1 - v0
    length = delta.length
    if length < 1e-4:
        return [], v0, Vector((1.0, 0.0, 0.0)), 0.0

    t_dir = delta / length
    hint = Vector(up_hint).normalized()
    if abs(t_dir.dot(hint)) > 0.98:
        hint = Vector((1.0, 0.0, 0.0)) if abs(t_dir.x) < 0.9 else Vector((0.0, 1.0, 0.0))
    side_a = t_dir.cross(hint).normalized()
    side_b = side_a.cross(t_dir).normalized()

    ha = width_a * 0.5
    hb = width_b * 0.5
    c = min(bevel, ha * 0.35, hb * 0.35) if bevel > 0.0 else 0.0

    if c > 0.0:
        profile = [
            (-ha + c, -hb),
            (ha - c, -hb),
            (ha, -hb + c),
            (ha, hb - c),
            (ha - c, hb),
            (-ha + c, hb),
            (-ha, hb - c),
            (-ha, -hb + c),
        ]
    else:
        profile = [
            (-ha, -hb),
            (ha, -hb),
            (ha, hb),
            (-ha, hb),
        ]

    r0 = [bm.verts.new(v0 + side_a * pa + side_b * pb) for (pa, pb) in profile]
    r1 = [bm.verts.new(v1 + side_a * pa + side_b * pb) for (pa, pb) in profile]

    faces: list[bmesh.types.BMFace] = []
    n = len(profile)
    for i in range(n):
        j = (i + 1) % n
        faces.append(bm.faces.new((r0[i], r0[j], r1[j], r1[i])))
    faces.append(bm.faces.new(list(reversed(r0))))
    faces.append(bm.faces.new(r1))
    return faces, v0, t_dir, length


def _append_tapered_post(
    bm: bmesh.BMesh,
    rings: Sequence[tuple[float, float, float, float, float]],
    *,
    chamfer: float = 0.0,
) -> list[bmesh.types.BMFace]:
    """Create a multi-section vertical/tapered square timber post along Z.

    Each ring entry is `(cx, cy, z, width_x, width_y)`.
    """
    vert_rings: list[list[bmesh.types.BMVert]] = []
    for cx, cy, z, wx, wy in rings:
        hx = wx * 0.5
        hy = wy * 0.5
        c = min(chamfer, hx * 0.3, hy * 0.3) if chamfer > 0.0 else 0.0
        if c > 0.0:
            pts = [
                (cx - hx + c, cy - hy, z),
                (cx + hx - c, cy - hy, z),
                (cx + hx, cy - hy + c, z),
                (cx + hx, cy + hy - c, z),
                (cx + hx - c, cy + hy, z),
                (cx - hx + c, cy + hy, z),
                (cx - hx, cy + hy - c, z),
                (cx - hx, cy - hy + c, z),
            ]
        else:
            pts = [
                (cx - hx, cy - hy, z),
                (cx + hx, cy - hy, z),
                (cx + hx, cy + hy, z),
                (cx - hx, cy + hy, z),
            ]
        vert_rings.append([bm.verts.new(p) for p in pts])

    faces: list[bmesh.types.BMFace] = []
    n = len(vert_rings[0])
    for r_idx in range(len(vert_rings) - 1):
        ra = vert_rings[r_idx]
        rb = vert_rings[r_idx + 1]
        for i in range(n):
            j = (i + 1) % n
            faces.append(bm.faces.new((ra[i], ra[j], rb[j], rb[i])))
    faces.append(bm.faces.new(list(reversed(vert_rings[0]))))
    faces.append(bm.faces.new(vert_rings[-1]))
    return faces


def _append_bolt_head(
    bm: bmesh.BMesh,
    center: Sequence[float],
    width: float,
    height: float,
    *,
    normal_axis: Sequence[float],
) -> list[bmesh.types.BMFace]:
    """Append a low-poly forged tapered square carriage bolt head along `normal_axis`."""
    hw = width * 0.5
    tw = hw * 0.65
    hh = height * 0.5
    base = [
        Vector((-hw, -hw, -hh)),
        Vector((hw, -hw, -hh)),
        Vector((hw, hw, -hh)),
        Vector((-hw, hw, -hh)),
    ]
    top = [
        Vector((-tw, -tw, hh)),
        Vector((tw, -tw, hh)),
        Vector((tw, tw, hh)),
        Vector((-tw, tw, hh)),
    ]
    n = Vector(normal_axis).normalized()
    quat = Vector((0.0, 0.0, 1.0)).rotation_difference(n)
    xform = Matrix.Translation(Vector(center)) @ quat.to_matrix().to_4x4()
    bv = [bm.verts.new(xform @ p) for p in base]
    tv = [bm.verts.new(xform @ p) for p in top]
    faces: list[bmesh.types.BMFace] = []
    for i in range(4):
        j = (i + 1) % 4
        faces.append(bm.faces.new((bv[i], bv[j], tv[j], tv[i])))
    faces.append(bm.faces.new(tv))
    return faces


# =============================================================================
# UV MAPPING HELPERS (ALIGNED TO VERIFIED HD/STOCK TEXTURES)
# =============================================================================


def _apply_timber_uv_axis(
    bm: bmesh.BMesh,
    faces: list[bmesh.types.BMFace],
    *,
    axis: Vector,
    origin: Vector,
    length: float,
    u_range: tuple[float, float] = (0.04, 0.43),
    v_scale: float = 42.0,
    v_offset: float = 0.0,
    tile_u: bool = False,
    u_units: float = 160.0,
) -> None:
    """Map dark creosote wood grain (`textures/wood/wood_m06a`) lengthwise along `axis`.

    Constrains U strictly inside [0.04, 0.43] or [0.57, 0.96] so the texture's vertical
    center post seam at u=0.5 never cuts awkwardly across posts, ledgers, or X-braces.
    """
    uv_layer = bm.loops.layers.uv.verify()
    bmesh.ops.recalc_face_normals(bm, faces=faces)
    t_dir = axis.normalized()
    ref = Vector((0.0, 0.0, 1.0)) if abs(t_dir.z) < 0.9 else Vector((1.0, 0.0, 0.0))
    b1 = t_dir.cross(ref).normalized()
    b2 = t_dir.cross(b1).normalized()
    u0, u1 = u_range
    u_span = u1 - u0
    inv_len = 1.0 / max(1e-4, length)

    for face in faces:
        n = face.normal
        dn1 = abs(n.dot(b1))
        dn2 = abs(n.dot(b2))
        dnt = abs(n.dot(t_dir))
        for loop in face.loops:
            rel = loop.vert.co - origin
            dist_along = rel.dot(t_dir)
            if tile_u:
                # Ping-pong / fractional wrap strictly within u_range
                frac = (dist_along / max(1e-4, u_units)) % 1.0
                along = frac
            else:
                along = max(0.0, min(1.0, dist_along * inv_len))
            c1 = rel.dot(b1)
            c2 = rel.dot(b2)
            if dnt >= dn1 and dnt >= dn2:
                u = u0 + (0.5 + c1 / max(1e-4, v_scale * 0.8)) * u_span * 0.35
                v = c2 / v_scale + v_offset
            elif dn1 >= dn2:
                u = u0 + along * u_span
                v = c2 / v_scale + v_offset
            else:
                u = u0 + along * u_span
                v = c1 / v_scale + v_offset
            loop[uv_layer].uv = (u, v)


def _apply_plank_uv_horiz(
    bm: bmesh.BMesh,
    faces: list[bmesh.types.BMFace],
    *,
    units_u: float = 192.0,
    units_v: float = 96.0,
    uv_offset: tuple[float, float] = (0.0, 0.0),
) -> None:
    """Apply clean horizontal-plank UVs for `textures/wood/wood_m02` (2048x1024, 2:1 aspect).

    Runs planks horizontally along U (X on front/back walls and deck floor, Y on side walls)
    and stacks courses cleanly along V.
    """
    uv_layer = bm.loops.layers.uv.verify()
    bmesh.ops.recalc_face_normals(bm, faces=faces)
    inv_u = 1.0 / max(1e-4, units_u)
    inv_v = 1.0 / max(1e-4, units_v)
    ou, ov = uv_offset
    for face in faces:
        n = face.normal
        ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
        for loop in face.loops:
            co = loop.vert.co
            if az >= ax and az >= ay:
                u, v = co.x * inv_u + ou, co.y * inv_v + ov
            elif ax >= ay:
                u, v = co.y * inv_u + ou, co.z * inv_v + ov
            else:
                u, v = co.x * inv_u + ou, co.z * inv_v + ov
            loop[uv_layer].uv = (u, v)


def _apply_roof_slope_uv(
    bm: bmesh.BMesh,
    faces: list[bmesh.types.BMFace],
    *,
    eave_dir: Vector,
    slope_dir: Vector,
    origin: Vector,
    units_u: float = 104.0,
    units_v: float = 104.0,
    uv_offset: tuple[float, float] = (0.0, 0.0),
) -> None:
    """Project slope-aligned shingle UVs for `textures/town_roof/roof_c03a`.

    `eave_dir` runs horizontally along the eave edge (U); `slope_dir` runs upslope
    from eave toward apex (V) so overlapping shingle courses stay perfectly horizontal
    and step downward toward the eaves on all 4 pyramid sides.
    """
    uv_layer = bm.loops.layers.uv.verify()
    ed = eave_dir.normalized()
    sd = slope_dir.normalized()
    inv_u = 1.0 / max(1e-4, units_u)
    inv_v = 1.0 / max(1e-4, units_v)
    ou, ov = uv_offset
    for face in faces:
        for loop in face.loops:
            rel = loop.vert.co - origin
            u = rel.dot(ed) * inv_u + ou
            v = rel.dot(sd) * inv_v + ov
            loop[uv_layer].uv = (u, v)


def _apply_metal_box_uv(
    bm: bmesh.BMesh,
    faces: list[bmesh.types.BMFace],
    *,
    units_u: float = 28.0,
    units_v: float = 56.0,
    uv_offset: tuple[float, float] = (0.18, 0.14),
) -> None:
    """Apply clean world-space tri-planar UVs for `textures/metals_sd/detail_b` (256x512)."""
    uv_layer = bm.loops.layers.uv.verify()
    bmesh.ops.recalc_face_normals(bm, faces=faces)
    inv_u = 1.0 / max(1e-4, units_u)
    inv_v = 1.0 / max(1e-4, units_v)
    ou, ov = uv_offset
    for face in faces:
        n = face.normal
        ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
        for loop in face.loops:
            co = loop.vert.co
            if az >= ax and az >= ay:
                u, v = co.x * inv_u + ou, co.y * inv_v + ov
            elif ax >= ay:
                u, v = co.y * inv_u + ou, co.z * inv_v + ov
            else:
                u, v = co.x * inv_u + ou, co.z * inv_v + ov
            loop[uv_layer].uv = (u, v)


# =============================================================================
# WATCHTOWER STRUCTURAL BUILDER
# =============================================================================


def _leg_center_at_z(sx: float, sy: float, z: float) -> Vector:
    """Return corner post centerline at height `z`.

    Tapers linearly from ±78u at Z=0 to ±72u at Z=256u (and extends linearly down to Z=-20u),
    then rises vertically at ±72u from Z=256u to Z=376u.
    """
    if z >= 256.0:
        c = 72.0
    else:
        c = 78.0 + (72.0 - 78.0) * (z / 256.0)
    return Vector((sx * c, sy * c, z))


def build_geometry(preview_manifest: dict[str, dict], *, lod1: bool = False) -> None:
    prop_lib.reset_scene()

    # Verified stock/HD VFS-referenced materials (zero copyrighted images embedded in GLB)
    m_timber = prop_lib.make_vfs_material(
        "textures/wood/wood_m06a",
        fallback_srgb=(0.1479, 0.101, 0.0719),
        roughness=0.88,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_planks = prop_lib.make_vfs_material(
        "textures/wood/wood_m02",
        fallback_srgb=(0.1927, 0.1549, 0.1237),
        roughness=0.86,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_roof = prop_lib.make_vfs_material(
        "textures/town_roof/roof_c03a",
        fallback_srgb=(0.0997, 0.075, 0.0823),
        roughness=0.90,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_iron = prop_lib.make_vfs_material(
        "textures/metals_sd/detail_b",
        fallback_srgb=(0.1316, 0.1345, 0.1054),
        roughness=0.52,
        metallic=0.50,
        preview_manifest=preview_manifest,
    )

    # Accumulate 1 BMesh per material -> 4 render primitives in LOD0, 3 in LOD1
    bm_timber = bmesh.new()
    bm_planks = bmesh.new()
    bm_roof = bmesh.new()
    bm_iron = bmesh.new()

    # =========================================================================
    # KEY STRUCTURAL DIMENSIONS (id Tech 3 Z-up, 32u = 1m)
    # =========================================================================
    z_sink = -20.0
    z_foot_top = 10.0
    z_sill = 19.0        # Lower horizontal ledger center (Z = 14..24)
    z_mid = 130.0        # Mid-tier horizontal ledger center (Z = 124..136)
    z_girder = 238.0     # Under-deck ledger center (Z = 232..244)
    z_deck_bot = 244.0
    z_deck_top = 256.0
    z_parapet_top = 300.0
    z_plate_bot = 366.0
    z_roof_base = 376.0
    z_roof_apex = 446.0

    post_w_bot = 15.0
    post_w_deck = 15.0
    post_w_top = 14.5

    corners = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)]

    # =========================================================================
    # 1. FOUR HEAVY TAPERED CORNER POSTS & STEPPED FOOTING BLOCKS
    # =========================================================================
    for c_idx, (sx, sy) in enumerate(corners):
        u_rng = (0.04, 0.43) if (c_idx % 2 == 0) else (0.57, 0.96)
        p_sink = _leg_center_at_z(sx, sy, z_sink)
        p_ground = _leg_center_at_z(sx, sy, 0.0)
        p_deck_b = _leg_center_at_z(sx, sy, z_deck_bot)
        p_deck_t = _leg_center_at_z(sx, sy, z_deck_top)
        p_top = _leg_center_at_z(sx, sy, z_roof_base)

        # 1a. Continuous corner post: tapered Z=-20..256, vertical Z=256..376
        post_rings = [
            (p_sink.x, p_sink.y, z_sink, post_w_bot, post_w_bot),
            (p_deck_b.x, p_deck_b.y, z_deck_bot, post_w_deck, post_w_deck),
            (p_deck_t.x, p_deck_t.y, z_deck_top, post_w_top, post_w_top),
            (p_top.x, p_top.y, z_roof_base, post_w_top, post_w_top),
        ]
        post_faces = _append_tapered_post(
            bm_timber,
            post_rings,
            chamfer=0.0 if lod1 else 0.75,
        )
        _apply_timber_uv_axis(
            bm_timber,
            post_faces,
            axis=Vector((0.0, 0.0, 1.0)),
            origin=Vector((p_ground.x, p_ground.y, z_sink)),
            length=z_roof_base - z_sink,
            u_range=u_rng,
            v_scale=44.0,
            v_offset=0.11 + c_idx * 0.23,
            tile_u=True,
            u_units=180.0,
        )

        # 1b. Stepped timber footing block (Z=-20..+10u) anchoring each leg into terrain
        if not lod1:
            foot_rings = [
                (p_sink.x, p_sink.y, z_sink, 23.0, 23.0),
                (p_ground.x, p_ground.y, 1.0, 23.0, 23.0),
                (p_ground.x, p_ground.y, z_foot_top - 2.5, 22.0, 22.0),
                (p_ground.x, p_ground.y, z_foot_top, 18.0, 18.0),
            ]
            foot_faces = _append_tapered_post(bm_timber, foot_rings, chamfer=0.85)
            _apply_timber_uv_axis(
                bm_timber,
                foot_faces,
                axis=Vector((0.0, 0.0, 1.0)),
                origin=Vector((p_ground.x, p_ground.y, z_sink)),
                length=32.0,
                u_range=(0.57, 0.96) if (c_idx % 2 == 0) else (0.04, 0.43),
                v_scale=36.0,
                v_offset=0.4 + c_idx * 0.17,
            )
            # Heavy iron base anchor collar strapping the corner post to its footing block
            collar_faces = _append_box(
                bm_iron,
                center=(p_ground.x, p_ground.y, z_foot_top + 1.5),
                size=(16.6, 16.6, 3.2),
            )
            _apply_metal_box_uv(bm_iron, collar_faces, units_u=24.0, units_v=48.0)
        else:
            # LOD1: simple un-chamfered footing block for grounded silhouette at distance
            foot_faces = _append_box(
                bm_timber,
                center=(p_ground.x, p_ground.y, (z_sink + z_foot_top) * 0.5),
                size=(22.0, 22.0, z_foot_top - z_sink),
            )
            _apply_timber_uv_axis(
                bm_timber,
                foot_faces,
                axis=Vector((0.0, 0.0, 1.0)),
                origin=Vector((p_ground.x, p_ground.y, z_sink)),
                length=30.0,
                u_range=(0.57, 0.96),
                v_scale=36.0,
            )

    # =========================================================================
    # 2. HORIZONTAL LEDGER BEAMS & TWO TIERS OF LAPPED X-BRACING (ALL 4 SIDES)
    # =========================================================================
    # Each side tuple: (corner_a_idx, corner_b_idx, outward_normal_xy)
    sides = [
        (0, 1, Vector((0.0, -1.0, 0.0))),  # Front (-Y, ladder side)
        (1, 2, Vector((1.0, 0.0, 0.0))),   # Right (+X)
        (2, 3, Vector((0.0, 1.0, 0.0))),   # Back (+Y)
        (3, 0, Vector((-1.0, 0.0, 0.0))),  # Left (-X)
    ]

    # Horizontal ledgers at 3 below-deck levels + 1 roof wall-plate ring beam
    ledger_specs = [
        (z_sill, 10.0, 9.0, True),     # Lower sill ledger (Z = 14..24)
        (z_mid, 12.0, 10.0, True),     # Mid-tier ledger (Z = 124..136)
        (z_girder, 12.0, 11.0, True),  # Under-deck girder (Z = 232..244)
        (371.0, 10.0, 11.0, False),    # Roof wall-plate header beam (Z = 366..376)
    ]

    for l_idx, (lz, l_height, l_thick, add_gussets) in enumerate(ledger_specs):
        for s_idx, (ia, ib, out_n) in enumerate(sides):
            sa = corners[ia]
            sb = corners[ib]
            pa = _leg_center_at_z(sa[0], sa[1], lz)
            pb = _leg_center_at_z(sb[0], sb[1], lz)
            span_dir = (pb - pa).normalized()
            # Inset slightly into post centers so beam ends seat cleanly inside posts
            p0 = pa + span_dir * 4.0
            p1 = pb - span_dir * 4.0
            faces, orig, axis, length = _append_beam_between(
                bm_timber,
                p0,
                p1,
                width_a=l_thick,
                width_b=l_height,
                up_hint=(0.0, 0.0, 1.0),
                bevel=0.0 if lod1 else 0.55,
            )
            _apply_timber_uv_axis(
                bm_timber,
                faces,
                axis=axis,
                origin=orig,
                length=length,
                u_range=(0.04, 0.43) if ((l_idx + s_idx) % 2 == 0) else (0.57, 0.96),
                v_scale=34.0,
                v_offset=0.19 * (l_idx + s_idx),
            )

        # Forged iron wrap-around corner gusset plates + bolts at all 4 corners (LOD0)
        if not lod1 and add_gussets:
            for sx, sy in corners:
                pc = _leg_center_at_z(sx, sy, lz)
                post_half = post_w_bot * 0.5
                # Two wrap wings along X and Y outer faces of each corner post
                plate_h = l_height + 2.4
                plate_len = 24.0
                # Wing along X (on the sy outer face)
                wx_c = Vector((pc.x - sx * (plate_len * 0.5 - post_half - 0.6), pc.y + sy * (post_half + 0.55), lz))
                f_gx = _append_box(bm_iron, center=wx_c, size=(plate_len, 1.1, plate_h))
                _apply_metal_box_uv(bm_iron, f_gx, units_u=24.0, units_v=48.0)
                # Wing along Y (on the sx outer face)
                wy_c = Vector((pc.x + sx * (post_half + 0.55), pc.y - sy * (plate_len * 0.5 - post_half - 0.6), lz))
                f_gy = _append_box(bm_iron, center=wy_c, size=(1.1, plate_len, plate_h))
                _apply_metal_box_uv(bm_iron, f_gy, units_u=24.0, units_v=48.0)

                # Bold forged carriage bolt heads on each gusset wing (2 per wing)
                for b_off in (3.5, 12.5):
                    bx = _append_bolt_head(
                        bm_iron,
                        center=(pc.x - sx * (b_off - 3.0), pc.y + sy * (post_half + 1.35), lz),
                        width=1.85,
                        height=0.70,
                        normal_axis=(0.0, sy, 0.0),
                    )
                    _apply_metal_box_uv(bm_iron, bx, units_u=24.0, units_v=48.0)
                    by = _append_bolt_head(
                        bm_iron,
                        center=(pc.x + sx * (post_half + 1.35), pc.y - sy * (b_off - 3.0), lz),
                        width=1.85,
                        height=0.70,
                        normal_axis=(sx, 0.0, 0.0),
                    )
                    _apply_metal_box_uv(bm_iron, by, units_u=24.0, units_v=48.0)
        elif not lod1 and l_idx == 3:
            # Subtle iron corner tie straps at the roof wall-plate joints (Z=371u)
            for sx, sy in corners:
                pc = _leg_center_at_z(sx, sy, lz)
                post_half = post_w_top * 0.5
                f_rx = _append_box(
                    bm_iron,
                    center=(pc.x - sx * 5.0, pc.y + sy * (post_half + 0.45), lz),
                    size=(18.0, 0.9, 9.6),
                )
                f_ry = _append_box(
                    bm_iron,
                    center=(pc.x + sx * (post_half + 0.45), pc.y - sy * 5.0, lz),
                    size=(0.9, 18.0, 9.6),
                )
                _apply_metal_box_uv(bm_iron, f_rx + f_ry, units_u=24.0, units_v=48.0)

    # 2b. Diagonal X-bracing in 2 structural tiers on all 4 sides
    brace_tiers = [
        (z_sill + 3.0, z_mid - 4.0),       # Tier 1: Z = 22..126u
        (z_mid + 4.0, z_girder - 4.0),     # Tier 2: Z = 134..234u
    ]
    brace_w = 8.0
    brace_thick = 5.4

    for t_idx, (zb, zt) in enumerate(brace_tiers):
        for s_idx, (ia, ib, out_n) in enumerate(sides):
            sa = corners[ia]
            sb = corners[ib]
            pa_bot = _leg_center_at_z(sa[0], sa[1], zb)
            pb_bot = _leg_center_at_z(sb[0], sb[1], zb)
            pa_top = _leg_center_at_z(sa[0], sa[1], zt)
            pb_top = _leg_center_at_z(sb[0], sb[1], zt)

            # Offset the two crossing diagonals along `out_n` so they lap cleanly without z-fighting
            diag_pairs = [
                (pa_bot + out_n * 1.4, pb_top + out_n * 1.4, (0.04, 0.43)),
                (pb_bot - out_n * 1.4, pa_top - out_n * 1.4, (0.57, 0.96)),
            ]
            for d_idx, (d0, d1, u_rng) in enumerate(diag_pairs):
                # Trim slightly inside the corner post centers
                ddir = (d1 - d0).normalized()
                q0 = d0 + ddir * 5.0
                q1 = d1 - ddir * 5.0
                faces, orig, axis, length = _append_beam_between(
                    bm_timber,
                    q0,
                    q1,
                    width_a=brace_w,
                    width_b=brace_thick,
                    up_hint=out_n,
                    bevel=0.0 if lod1 else 0.40,
                )
                _apply_timber_uv_axis(
                    bm_timber,
                    faces,
                    axis=axis,
                    origin=orig,
                    length=length,
                    u_range=u_rng,
                    v_scale=32.0,
                    v_offset=0.27 * (t_idx + s_idx + d_idx),
                )

            # Central iron through-bolt & washer plate at the X-brace crossing (LOD0)
            if not lod1:
                x_mid = (pa_bot + pb_bot + pa_top + pb_top) * 0.25
                w_pos = x_mid + out_n * (1.4 + brace_thick * 0.5 + 0.35)
                if abs(out_n.x) > 0.5:
                    w_size = (0.7, 5.2, 5.2)
                else:
                    w_size = (5.2, 0.7, 5.2)
                wf = _append_box(bm_iron, center=w_pos, size=w_size)
                bf = _append_bolt_head(
                    bm_iron,
                    center=w_pos + out_n * 0.65,
                    width=2.0,
                    height=0.85,
                    normal_axis=out_n,
                )
                _apply_metal_box_uv(bm_iron, wf + bf, units_u=24.0, units_v=48.0)

    # 2c. Upper corner knee-braces supporting roof wall-plate (kept un-beveled in LOD1 for silhouette)
    for s_idx, (ia, ib, out_n) in enumerate(sides):
        sa = corners[ia]
        sb = corners[ib]
        for p_corner, p_other in ((sa, sb), (sb, sa)):
            pc = Vector((p_corner[0] * 72.0, p_corner[1] * 72.0, 0.0))
            po = Vector((p_other[0] * 72.0, p_other[1] * 72.0, 0.0))
            along = (po - pc).normalized()
            k0 = Vector((pc.x, pc.y, 342.0)) + along * 5.0
            k1 = Vector((pc.x, pc.y, 370.0)) + along * 30.0
            kf, korig, kax, klen = _append_beam_between(
                bm_timber, k0, k1, width_a=6.0, width_b=6.5, up_hint=out_n, bevel=0.0 if lod1 else 0.35
            )
            _apply_timber_uv_axis(
                bm_timber, kf, axis=kax, origin=korig, length=klen, u_range=(0.04, 0.43), v_scale=28.0
            )

    if not lod1:
        # 4 under-deck diagonal corner corbel struts projecting from posts to overhanging ±88 deck corners
        for sx, sy in corners:
            p_low = _leg_center_at_z(sx, sy, 222.0)
            p_out = Vector((sx * 85.0, sy * 85.0, z_deck_bot + 1.0))
            cf, corig, cax, clen = _append_beam_between(
                bm_timber, p_low, p_out, width_a=7.0, width_b=7.0, up_hint=(0.0, 0.0, 1.0), bevel=0.35
            )
            _apply_timber_uv_axis(
                bm_timber, cf, axis=cax, origin=corig, length=clen, u_range=(0.57, 0.96), v_scale=28.0
            )

    # =========================================================================
    # 3. ELEVATED PLANKED GUARD DECK (Z = 244..256u, ±88u) WITH OPEN HATCH
    #    Open hatch: x = -32..+32, y = -64..-8
    # =========================================================================
    # 3a. Heavy exterior deck rim fascia beams framing the ±88u platform edge (wood_m06a)
    fascia_h = 12.0  # Z = 244..256
    fascia_t = 5.5
    deck_rim_parts = [
        # Front (-Y) and Back (+Y) full-width rim fascia
        ((0.0, -88.0 + fascia_t * 0.5, 250.0), (176.0, fascia_t, fascia_h), Vector((1.0, 0.0, 0.0)), Vector((-88.0, -85.25, 250.0)), 176.0),
        ((0.0, 88.0 - fascia_t * 0.5, 250.0), (176.0, fascia_t, fascia_h), Vector((1.0, 0.0, 0.0)), Vector((-88.0, 85.25, 250.0)), 176.0),
        # Left (-X) and Right (+X) side rim fascia between front & back
        ((-88.0 + fascia_t * 0.5, 0.0, 250.0), (fascia_t, 176.0 - 2.0 * fascia_t, fascia_h), Vector((0.0, 1.0, 0.0)), Vector((-85.25, -82.5, 250.0)), 165.0),
        ((88.0 - fascia_t * 0.5, 0.0, 250.0), (fascia_t, 176.0 - 2.0 * fascia_t, fascia_h), Vector((0.0, 1.0, 0.0)), Vector((85.25, -82.5, 250.0)), 165.0),
    ]
    for r_idx, (rc, rs, rax, rorig, rlen) in enumerate(deck_rim_parts):
        rf = _append_box(bm_timber, center=rc, size=rs, bevel_width=0.0 if lod1 else 0.45)
        _apply_timber_uv_axis(
            bm_timber,
            rf,
            axis=rax,
            origin=rorig,
            length=rlen,
            u_range=(0.04, 0.43) if (r_idx % 2 == 0) else (0.57, 0.96),
            v_scale=36.0,
            v_offset=0.22 * r_idx,
        )

    # 3b. Under-deck structural joists & hatch framing headers (Z = 244..251u, wood_m06a)
    if not lod1:
        joist_specs = [
            # Longitudinal joists running Y along hatch edges (x = -34.5 and x = +34.5)
            ((-34.5, 0.0, 247.5), (5.0, 165.0, 7.0), Vector((0.0, 1.0, 0.0))),
            ((34.5, 0.0, 247.5), (5.0, 165.0, 7.0), Vector((0.0, 1.0, 0.0))),
            # Transverse hatch header joists at y = -66.5 and y = -5.5
            ((0.0, -66.5, 247.5), (165.0, 5.0, 7.0), Vector((1.0, 0.0, 0.0))),
            ((0.0, -5.5, 247.5), (165.0, 5.0, 7.0), Vector((1.0, 0.0, 0.0))),
            # Rear deck floor joist at y = +38.0
            ((0.0, 38.0, 247.5), (165.0, 5.5, 7.0), Vector((1.0, 0.0, 0.0))),
        ]
        for j_idx, (jc, js, jax) in enumerate(joist_specs):
            jf = _append_box(bm_timber, center=jc, size=js, bevel_width=0.0)
            _apply_timber_uv_axis(
                bm_timber,
                jf,
                axis=jax,
                origin=Vector(jc) - jax * (max(js) * 0.5),
                length=max(js),
                u_range=(0.57, 0.96),
                v_scale=30.0,
                v_offset=0.13 * j_idx,
            )

        # Raised subtle hatch curb trim framing x=-32..+32, y=-64..-8 on top edge (Z=251..256.4)
        curb_specs = [
            ((0.0, -65.25, 253.7), (69.0, 2.5, 5.4), Vector((1.0, 0.0, 0.0))),
            ((0.0, -6.75, 253.7), (69.0, 2.5, 5.4), Vector((1.0, 0.0, 0.0))),
            ((-33.25, -36.0, 253.7), (2.5, 56.0, 5.4), Vector((0.0, 1.0, 0.0))),
            ((33.25, -36.0, 253.7), (2.5, 56.0, 5.4), Vector((0.0, 1.0, 0.0))),
        ]
        for cc, cs, cax in curb_specs:
            cf = _append_box(bm_timber, center=cc, size=cs, bevel_width=0.0)
            _apply_timber_uv_axis(
                bm_timber,
                cf,
                axis=cax,
                origin=Vector(cc) - cax * (max(cs) * 0.5),
                length=max(cs),
                u_range=(0.04, 0.43),
                v_scale=28.0,
            )

    # 3c. Deck floorboards (`textures/wood/wood_m02`) framing exact open hatch (x=-32..+32, y=-64..-8)
    deck_slabs = [
        # (x0, x1, y0, y1)
        (-82.5, 82.5, -82.5, -64.0),  # Front deck strip (-Y of hatch)
        (-82.5, 82.5, -8.0, 82.5),    # Main rear deck (+Y of hatch)
        (-82.5, -32.0, -64.0, -8.0),  # Left side of hatch
        (32.0, 82.5, -64.0, -8.0),    # Right side of hatch
    ]
    plank_z_bot = 250.5 if not lod1 else z_deck_bot
    plank_z_top = z_deck_top
    plank_thick = plank_z_top - plank_z_bot
    plank_z_c = (plank_z_bot + plank_z_top) * 0.5

    if not lod1:
        # Subdivide each deck region into individual crisp planks running along X (10-12u wide)
        for s_idx, (x0, x1, y0, y1) in enumerate(deck_slabs):
            span_y = y1 - y0
            n_planks = max(2, round(span_y / 11.2))
            pw = span_y / n_planks
            for pi in range(n_planks):
                py0 = y0 + pi * pw + 0.16
                py1 = y0 + (pi + 1) * pw - 0.16
                pf = _append_box(
                    bm_planks,
                    center=((x0 + x1) * 0.5, (py0 + py1) * 0.5, plank_z_c),
                    size=(x1 - x0 - 0.15, py1 - py0, plank_thick),
                    bevel_width=0.0,
                )
                _apply_plank_uv_horiz(
                    bm_planks,
                    pf,
                    units_u=192.0,
                    units_v=96.0,
                    uv_offset=((pi * 0.17 + s_idx * 0.11) % 1.0, (pi * 0.09) % 1.0),
                )
    else:
        for x0, x1, y0, y1 in deck_slabs:
            pf = _append_box(
                bm_planks,
                center=((x0 + x1) * 0.5, (y0 + y1) * 0.5, plank_z_c),
                size=(x1 - x0, y1 - y0, plank_thick),
                bevel_width=0.0,
            )
            _apply_plank_uv_horiz(bm_planks, pf, units_u=192.0, units_v=96.0)

    # =========================================================================
    # 4. WAIST-HIGH TIMBER PLANK PARAPET WALLS (Z = 256..300u) + TOP RAIL LEDGE
    # =========================================================================
    # Spans cleanly between the 4 vertical upper corner posts (±72 ± 7.25 -> ±64.75..±79.25)
    # Recessed nicely at ±74.5..±79.5 so corner posts project proudly on corners (like reference.png)
    parapet_span = 129.5  # -64.75 .. +64.75 between inner corner post faces
    parapet_mid_r = 77.0  # Wall centerline radius
    parapet_thick = 5.0   # ±74.5 .. ±79.5
    parapet_z0 = z_deck_top
    parapet_z1 = z_parapet_top - 4.5  # Top ledge cap sits at Z = 295.5..300.0

    parapet_sides = [
        # (axis_is_x, sign_offset)
        (True, -1.0),   # Front (-Y)
        (True, 1.0),    # Back (+Y)
        (False, -1.0),  # Left (-X)
        (False, 1.0),   # Right (+X)
    ]

    for p_idx, (axis_is_x, sgn) in enumerate(parapet_sides):
        # 4a. Horizontal plank infill (4 crisp individual plank courses in LOD0, 1 slab in LOD1)
        if not lod1:
            n_courses = 4
            ch = (parapet_z1 - parapet_z0 - 2.0) / n_courses
            for ci in range(n_courses):
                cz = parapet_z0 + 1.0 + (ci + 0.5) * ch
                # Subtle clapboard/plank depth variation for crisp directional shadows
                r_off = parapet_mid_r + (0.28 if (ci % 2 == 0) else -0.18) * sgn
                if axis_is_x:
                    pc = (0.0, sgn * r_off, cz)
                    ps = (parapet_span, parapet_thick, ch - 0.30)
                else:
                    pc = (sgn * r_off, 0.0, cz)
                    ps = (parapet_thick, parapet_span, ch - 0.30)
                pf = _append_box(bm_planks, center=pc, size=ps, bevel_width=0.0)
                _apply_plank_uv_horiz(
                    bm_planks,
                    pf,
                    units_u=192.0,
                    units_v=96.0,
                    uv_offset=((p_idx * 0.23 + ci * 0.19) % 1.0, (ci * 0.14) % 1.0),
                )

            # Single bold center vertical stud + bottom kick-rail (`wood_m06a`, matches reference.png)
            stud_h = parapet_z1 - parapet_z0
            stud_z = (parapet_z0 + parapet_z1) * 0.5
            if axis_is_x:
                sc = (0.0, sgn * parapet_mid_r, stud_z)
                ss = (7.0, parapet_thick + 2.4, stud_h)
                kc = (0.0, sgn * (parapet_mid_r + 0.4), parapet_z0 + 2.0)
                ks = (parapet_span, parapet_thick + 1.4, 4.0)
                kax = Vector((1.0, 0.0, 0.0))
            else:
                sc = (sgn * parapet_mid_r, 0.0, stud_z)
                ss = (parapet_thick + 2.4, 7.0, stud_h)
                kc = (sgn * (parapet_mid_r + 0.4), 0.0, parapet_z0 + 2.0)
                ks = (parapet_thick + 1.4, parapet_span, 4.0)
                kax = Vector((0.0, 1.0, 0.0))

            sf = _append_box(bm_timber, center=sc, size=ss, bevel_width=0.0)
            _apply_timber_uv_axis(
                bm_timber, sf, axis=Vector((0.0, 0.0, 1.0)), origin=Vector((sc[0], sc[1], parapet_z0)),
                length=stud_h, u_range=(0.04, 0.43), v_scale=28.0,
            )
            kf = _append_box(bm_timber, center=kc, size=ks, bevel_width=0.0)
            _apply_timber_uv_axis(
                bm_timber, kf, axis=kax, origin=Vector(kc) - kax * (parapet_span * 0.5),
                length=parapet_span, u_range=(0.57, 0.96), v_scale=28.0,
            )
        else:
            cz = (parapet_z0 + parapet_z1) * 0.5
            ch = parapet_z1 - parapet_z0
            if axis_is_x:
                pc, ps = (0.0, sgn * parapet_mid_r, cz), (parapet_span, parapet_thick, ch)
            else:
                pc, ps = (sgn * parapet_mid_r, 0.0, cz), (parapet_thick, parapet_span, ch)
            pf = _append_box(bm_planks, center=pc, size=ps, bevel_width=0.0)
            _apply_plank_uv_horiz(bm_planks, pf, units_u=192.0, units_v=96.0)

        # 4b. Overhanging chamfered top parapet ledge rail (Z = 295.5..300.0, wood_m06a)
        rail_h = 4.5
        rail_w = 10.5  # Overhangs both inside & outside cleanly (±72.0 .. ±82.5)
        rail_r = 77.25
        rail_z = z_parapet_top - rail_h * 0.5
        if axis_is_x:
            rc = (0.0, sgn * rail_r, rail_z)
            rs = (parapet_span + 2.0, rail_w, rail_h)
            rax = Vector((1.0, 0.0, 0.0))
        else:
            rc = (sgn * rail_r, 0.0, rail_z)
            rs = (rail_w, parapet_span + 2.0, rail_h)
            rax = Vector((0.0, 1.0, 0.0))
        rf = _append_box(bm_timber, center=rc, size=rs, bevel_width=0.0 if lod1 else 0.45)
        _apply_timber_uv_axis(
            bm_timber,
            rf,
            axis=rax,
            origin=Vector(rc) - rax * (parapet_span * 0.5),
            length=parapet_span + 2.0,
            u_range=(0.04, 0.43) if (p_idx % 2 == 0) else (0.57, 0.96),
            v_scale=30.0,
            v_offset=0.17 * p_idx,
        )

    # =========================================================================
    # 5. CLIMBABLE VERTICAL TIMBER LADDER ON -Y SIDE
    #    Exact bounds: x = -22..+22, y = -64..-58, Z = 0..304u, rungs every 16u
    # =========================================================================
    ladder_z0 = 0.0
    ladder_z1 = 304.0
    ladder_y0 = -64.0
    ladder_y1 = -58.0
    ladder_yc = (ladder_y0 + ladder_y1) * 0.5  # -61.0

    # 5a. Two vertical timber side rails (x = -22..-18 and x = +18..+22)
    for r_idx, rx in enumerate((-20.0, 20.0)):
        rail_f = _append_box(
            bm_timber,
            center=(rx, ladder_yc, (ladder_z0 + ladder_z1) * 0.5),
            size=(4.0, 6.0, ladder_z1 - ladder_z0),
            bevel_width=0.0,
        )
        _apply_timber_uv_axis(
            bm_timber,
            rail_f,
            axis=Vector((0.0, 0.0, 1.0)),
            origin=Vector((rx, ladder_yc, 0.0)),
            length=ladder_z1,
            u_range=(0.04, 0.43) if r_idx == 0 else (0.57, 0.96),
            v_scale=24.0,
            tile_u=True,
            u_units=150.0,
        )

    # 5b. Evenly spaced timber rungs every 16u (Z = 16, 32, ..., 288 -> 18 rungs in LOD0; every 32u in LOD1)
    rung_step = 32.0 if lod1 else 16.0
    rz = 16.0
    rung_idx = 0
    while rz <= 292.0:
        rf = _append_box(
            bm_timber,
            center=(0.0, ladder_yc, rz + 1.5),
            size=(38.0, 3.6, 3.0),
            bevel_width=0.0,
        )
        _apply_timber_uv_axis(
            bm_timber,
            rf,
            axis=Vector((1.0, 0.0, 0.0)),
            origin=Vector((-19.0, ladder_yc, rz + 1.5)),
            length=38.0,
            u_range=(0.57, 0.96) if (rung_idx % 2 == 0) else (0.04, 0.43),
            v_scale=22.0,
            v_offset=0.13 * rung_idx,
        )
        # Small forged iron pin/bolt on outside of both rails every 3rd rung (LOD0)
        if not lod1 and (rung_idx % 3 == 0):
            for sx in (-1.0, 1.0):
                bf = _append_bolt_head(
                    bm_iron,
                    center=(sx * 22.25, ladder_yc, rz + 1.5),
                    width=1.25,
                    height=0.50,
                    normal_axis=(sx, 0.0, 0.0),
                )
                _apply_metal_box_uv(bm_iron, bf, units_u=24.0, units_v=48.0)
        rz += rung_step
        rung_idx += 1

    # 5c. Structural timber standoff struts + iron tie straps anchoring ladder rails to -Y ledgers (LOD0)
    if not lod1:
        for tie_z in (z_sill, z_mid, z_girder):
            # Front ledger Y centerline at height tie_z
            ledger_y = _leg_center_at_z(-1.0, -1.0, tie_z).y
            y_front_end = ledger_y + 2.0
            y_back_end = ladder_y0  # -64.0 (strictly on -Y side, clear of +Y climbing path)
            if y_back_end - y_front_end > 2.0:
                strut_len = y_back_end - y_front_end
                strut_yc = (y_front_end + y_back_end) * 0.5
                for rx in (-20.0, 20.0):
                    sf = _append_box(
                        bm_timber,
                        center=(rx, strut_yc, tie_z),
                        size=(4.0, strut_len, 4.8),
                        bevel_width=0.0,
                    )
                    _apply_timber_uv_axis(
                        bm_timber,
                        sf,
                        axis=Vector((0.0, 1.0, 0.0)),
                        origin=Vector((rx, y_front_end, tie_z)),
                        length=strut_len,
                        u_range=(0.04, 0.43),
                        v_scale=22.0,
                    )
                    # Iron U-strap wrapping rail to standoff
                    strap = _append_box(
                        bm_iron,
                        center=(rx, ladder_y0 - 0.5, tie_z),
                        size=(5.2, 3.6, 3.4),
                    )
                    _apply_metal_box_uv(bm_iron, strap, units_u=24.0, units_v=48.0)

    # =========================================================================
    # 6. OVERHANGING 4-SIDED PYRAMIDAL SHINGLED ROOF (Z = 376..446u, ±100u)
    #    With exposed rafter eaves, hip ridge battens, iron finial & roof sheathing
    # =========================================================================
    eave_r = 100.0
    z_eave_bot = 373.2   # Clean 2.8u roof eave skirt thickness
    z_eave_top = z_roof_base  # 376.0u
    apex_top = Vector((0.0, 0.0, z_roof_apex - 1.2))  # 444.8u (iron finial caps cleanly to 446.0u)

    # 6a. Four sloped pyramidal roof shingle planes + eave fascia skirt (`textures/town_roof/roof_c03a`)
    roof_corners_top = [
        Vector((-eave_r, -eave_r, z_eave_top)),
        Vector((eave_r, -eave_r, z_eave_top)),
        Vector((eave_r, eave_r, z_eave_top)),
        Vector((-eave_r, eave_r, z_eave_top)),
    ]
    roof_corners_bot = [
        Vector((-eave_r, -eave_r, z_eave_bot)),
        Vector((eave_r, -eave_r, z_eave_bot)),
        Vector((eave_r, eave_r, z_eave_bot)),
        Vector((-eave_r, eave_r, z_eave_bot)),
    ]

    # Build 4 crisp triangular roof slopes + vertical eave edge skirt
    v_apex = bm_roof.verts.new(apex_top)
    v_top_ring = [bm_roof.verts.new(p) for p in roof_corners_top]
    v_bot_ring = [bm_roof.verts.new(p) for p in roof_corners_bot]

    for i in range(4):
        j = (i + 1) % 4
        # Sloped shingle face
        f_slope = bm_roof.faces.new((v_top_ring[i], v_top_ring[j], v_apex))
        # Vertical eave fascia lip
        f_lip = bm_roof.faces.new((v_bot_ring[i], v_bot_ring[j], v_top_ring[j], v_top_ring[i]))

        # Compute exact eave direction (U) and upslope vector (V) for horizontal shingle courses
        p_a = roof_corners_top[i]
        p_b = roof_corners_top[j]
        eave_mid = (p_a + p_b) * 0.5
        eave_dir = (p_b - p_a).normalized()
        slope_dir = (apex_top - eave_mid).normalized()
        _apply_roof_slope_uv(
            bm_roof,
            [f_slope, f_lip],
            eave_dir=eave_dir,
            slope_dir=slope_dir,
            origin=p_a,
            units_u=96.0,
            units_v=96.0,
            uv_offset=(0.0, 0.02),
        )

    # 6b. Interior/underside planked roof sheathing (`textures/wood/wood_m02`)
    # Recessed smoothly inside the pyramid so looking up from the guard deck shows planked ceiling!
    soffit_r = eave_r - 1.0
    v_in_apex = bm_planks.verts.new(Vector((0.0, 0.0, z_roof_apex - 7.5)))
    v_in_ring = [
        bm_planks.verts.new(Vector((-soffit_r, -soffit_r, z_eave_bot))),
        bm_planks.verts.new(Vector((soffit_r, -soffit_r, z_eave_bot))),
        bm_planks.verts.new(Vector((soffit_r, soffit_r, z_eave_bot))),
        bm_planks.verts.new(Vector((-soffit_r, soffit_r, z_eave_bot))),
    ]
    soffit_faces: list[bmesh.types.BMFace] = []
    for i in range(4):
        j = (i + 1) % 4
        # Winding faces downward/inward toward the guard platform
        soffit_faces.append(bm_planks.faces.new((v_in_ring[j], v_in_ring[i], v_in_apex)))
    _apply_plank_uv_horiz(bm_planks, soffit_faces, units_u=160.0, units_v=80.0)

    # 6c. Raised hip ridge trim battens along all 4 pyramid corners + exposed sloped rafter eaves
    for i in range(4):
        c_pt = roof_corners_top[i]
        # Hip ridge cap timber running from eave corner up to apex (kept in LOD1 too for crisp roof silhouette)
        p_start = c_pt + Vector((0.0, 0.0, 0.4))
        p_end = Vector((0.0, 0.0, z_roof_apex - 1.5))
        # Pull start slightly inward so total bounding box stays exact ±100.0u
        h_dir = (p_end - p_start).normalized()
        p_start_in = p_start + h_dir * 3.8
        hf, horig, hax, hlen = _append_beam_between(
            bm_timber,
            p_start_in,
            p_end,
            width_a=5.2,
            width_b=3.2,
            up_hint=(0.0, 0.0, 1.0),
            bevel=0.0 if lod1 else 0.35,
        )
        _apply_timber_uv_axis(
            bm_timber, hf, axis=hax, origin=horig, length=hlen, u_range=(0.57, 0.96), v_scale=28.0
        )

    if not lod1:
        for i in range(4):
            c_pt = roof_corners_top[i]
            # Diagonal corner hip rafter clearly visible underneath the eaves
            hr_bot = Vector((c_pt.x * 0.96, c_pt.y * 0.96, z_eave_bot - 4.0))
            hr_top = Vector((0.0, 0.0, z_roof_apex - 10.5))
            hrf, hrorig, hrax, hrlen = _append_beam_between(
                bm_timber,
                hr_bot,
                hr_top,
                width_a=4.8,
                width_b=6.2,
                up_hint=(0.0, 0.0, 1.0),
                bevel=0.0,
            )
            _apply_timber_uv_axis(
                bm_timber, hrf, axis=hrax, origin=hrorig, length=hrlen, u_range=(0.04, 0.43), v_scale=28.0
            )

        # Exposed common rafter tails boldly projecting below the eaves on all 4 sides (5 per side = 20 rafters)
        rafter_offsets = (-60.0, -30.0, 0.0, 30.0, 60.0)
        for s_idx, (axis_is_x, sgn) in enumerate(parapet_sides):
            for r_off in rafter_offsets:
                # Slope matches roof pyramid: dz/dr = 0.688; positioned so rafter tails show crisply under eave line
                r_out = 97.5
                r_in = max(abs(r_off) + 2.0, 46.0)
                z_out = z_eave_bot - 3.6 + (100.0 - r_out) * 0.688
                z_in = z_eave_bot - 3.6 + (100.0 - r_in) * 0.688
                if axis_is_x:
                    p_r0 = Vector((r_off, sgn * r_out, z_out))
                    p_r1 = Vector((r_off, sgn * r_in, z_in))
                else:
                    p_r0 = Vector((sgn * r_out, r_off, z_out))
                    p_r1 = Vector((sgn * r_in, r_off, z_in))
                rf, rorig, rax, rlen = _append_beam_between(
                    bm_timber,
                    p_r0,
                    p_r1,
                    width_a=4.4,
                    width_b=6.4,
                    up_hint=(0.0, 0.0, 1.0),
                    bevel=0.0,
                )
                _apply_timber_uv_axis(
                    bm_timber,
                    rf,
                    axis=rax,
                    origin=rorig,
                    length=rlen,
                    u_range=(0.04, 0.43) if (s_idx % 2 == 0) else (0.57, 0.96),
                    v_scale=26.0,
                )

        # Forged iron pyramidal apex cap / finial (tops off at exact Z = 446.0u)
        cap_rings = [
            (0.0, 0.0, z_roof_apex - 4.8, 12.0, 12.0),
            (0.0, 0.0, z_roof_apex - 1.2, 5.2, 5.2),
            (0.0, 0.0, z_roof_apex, 1.4, 1.4),
        ]
        cap_faces = _append_tapered_post(bm_iron, cap_rings, chamfer=0.25)
        _apply_metal_box_uv(bm_iron, cap_faces, units_u=24.0, units_v=48.0)
    else:
        # LOD1: ensure exact Z = 446.0 peak with minimal apex cap
        cap_faces = _append_box(
            bm_roof,
            center=(0.0, 0.0, z_roof_apex - 1.0),
            size=(4.0, 4.0, 2.0),
        )
        _apply_roof_slope_uv(
            bm_roof,
            cap_faces,
            eave_dir=Vector((1.0, 0.0, 0.0)),
            slope_dir=Vector((0.0, 1.0, 0.0)),
            origin=Vector((0.0, 0.0, z_roof_apex)),
            units_u=96.0,
            units_v=96.0,
        )

    # =========================================================================
    # 7. LINK RENDER MESHES (4 PRIMITIVES IN LOD0, 3 IN LOD1)
    # =========================================================================
    _link_bmesh("watchtower_timber", bm_timber, m_timber)
    _link_bmesh("watchtower_planks", bm_planks, m_planks)
    _link_bmesh("watchtower_roof", bm_roof, m_roof)
    if len(bm_iron.verts) > 0:
        _link_bmesh("watchtower_iron", bm_iron, m_iron)
    else:
        bm_iron.free()

    # =========================================================================
    # 8. CONVEX COLLISION HULLS (LOD0 ONLY — 14 NON-OVERLAPPING CONVEX PIECES)
    # =========================================================================
    if not lod1:
        # 8a. 4 `col_wood_leg_*` convex hulls (8 verts each: tapered prism Z=-20..376)
        leg_labels = [
            ("leg_fl", -1.0, -1.0),
            ("leg_fr", 1.0, -1.0),
            ("leg_br", 1.0, 1.0),
            ("leg_bl", -1.0, 1.0),
        ]
        for label, sx, sy in leg_labels:
            pb = _leg_center_at_z(sx, sy, z_sink)
            pt = _leg_center_at_z(sx, sy, z_roof_base)
            hb = 8.0
            ht = 7.5
            pts = [
                (pb.x - hb, pb.y - hb, z_sink),
                (pb.x + hb, pb.y - hb, z_sink),
                (pb.x + hb, pb.y + hb, z_sink),
                (pb.x - hb, pb.y + hb, z_sink),
                (pt.x - ht, pt.y - ht, z_roof_base),
                (pt.x + ht, pt.y - ht, z_roof_base),
                (pt.x + ht, pt.y + ht, z_roof_base),
                (pt.x - ht, pt.y + ht, z_roof_base),
            ]
            prop_lib.add_col_hull(label, pts, surface="wood")

        # 8b. 4 `col_wood_deck_*` boxes framing exact open ladder hatch (x=-32..+32, y=-64..-8)
        deck_col_specs = [
            ("deck_front", (0.0, -76.0, 250.0), (176.0, 24.0, 12.0)),   # x=-88..+88, y=-88..-64
            ("deck_back", (0.0, 40.0, 250.0), (176.0, 96.0, 12.0)),     # x=-88..+88, y=-8..+88
            ("deck_left", (-60.0, -36.0, 250.0), (56.0, 56.0, 12.0)),   # x=-88..-32, y=-64..-8
            ("deck_right", (60.0, -36.0, 250.0), (56.0, 56.0, 12.0)),   # x=+32..+88, y=-64..-8
        ]
        for label, c, s in deck_col_specs:
            prop_lib.add_col_box(label, center=c, size=s, surface="wood")

        # 8c. 4 `col_wood_parapet_*` boxes (Z=256..300u, spanning cleanly between corner posts)
        parapet_col_specs = [
            ("parapet_front", (0.0, -77.5, 278.0), (130.0, 7.0, 44.0)),
            ("parapet_back", (0.0, 77.5, 278.0), (130.0, 7.0, 44.0)),
            ("parapet_left", (-77.5, 0.0, 278.0), (7.0, 130.0, 44.0)),
            ("parapet_right", (77.5, 0.0, 278.0), (7.0, 130.0, 44.0)),
        ]
        for label, c, s in parapet_col_specs:
            prop_lib.add_col_box(label, center=c, size=s, surface="wood")

        # 8d. 1 climbable `col_ladder_climb` box (exact x=-24..+24, y=-66..-58, Z=0..304u)
        prop_lib.add_col_box(
            "climb",
            center=(0.0, -62.0, 152.0),
            size=(48.0, 8.0, 304.0),
            surface="ladder",
        )

        # 8e. 1 `col_roof_pyramid` convex hull (9 unique verts <= 16)
        roof_hull_pts = [
            (-100.0, -100.0, z_eave_bot),
            (100.0, -100.0, z_eave_bot),
            (100.0, 100.0, z_eave_bot),
            (-100.0, 100.0, z_eave_bot),
            (-100.0, -100.0, z_eave_top),
            (100.0, -100.0, z_eave_top),
            (100.0, 100.0, z_eave_top),
            (-100.0, 100.0, z_eave_top),
            (0.0, 0.0, z_roof_apex),
        ]
        prop_lib.add_col_hull("pyramid", roof_hull_pts, surface="roof")


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # 1. Build LOD0 with preview textures attached -> render preview.png -> export LOD0 GLB
    build_geometry(preview_manifest, lod1=False)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(
            PROP_DIR / "preview.png",
            panel_size=384,
            samples=16,
            show_collision_panel=True,
        )
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    # 2. Build LOD1 -> export LOD1 GLB (zero col_* nodes)
    build_geometry(preview_manifest, lod1=True)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
