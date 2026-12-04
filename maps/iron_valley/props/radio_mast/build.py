#!/usr/bin/env python3
"""Blender Python build script for Iron Valley prop `radio_mast`.

Tall WWII German steel lattice radio / communications antenna mast on a chamfered
concrete footing (Radar Hill landmark prop).

Dimensions (id Tech 3 Z-up, 32u = 1m):
  - Footprint / dipole envelope: 112 x 112 x 640u (grounded at Z = 0)
  - Concrete foundation plinth: 104 x 104 x 24u with chamfered top & corners
  - Tapered 4-leg open lattice truss: 80x80u at Z=24u to 28x28u at Z=580u
    with 12 graduated horizontal strut bays, X-bracing on all 4 faces, and corner
    riveted splice gussets
  - Upper circular steel service ring + lower cross-arm dipoles at Z=540u
  - Upper central mast column + wide rectangular-loop dipole array at Z=590u
  - Stepped slender lightning-rod mast tip to Z=640u
  - Collision (LOD0 only): convex `col_footing` (104x104x24u), movement-only tapered central
    `col_clip_metal_tower` prism (48x48u base to 24x24u top, Z=24..580u), solid hulls on the
    4 corner legs and the feeder junction box (shots and sight pass through the open lattice)
  - LOD1: simplified tapered 4-leg frame with 6 bays, single alternating diagonals,
    simplified service ring & antenna crossbars (~25% of LOD0 triangles, zero col_*)

Usage:
    blender --background --python maps/iron_valley/props/radio_mast/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/radio_mast/textures.json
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

PROP_NAME = "radio_mast"

# ---------------------------------------------------------------------------
# Key dimensions (id Tech 3 Z-up units, 32u = 1m)
# ---------------------------------------------------------------------------
PLINTH_W = 104.0
PLINTH_H = 24.0

TRUSS_Z0 = PLINTH_H           # 24.0
TRUSS_Z1 = 580.0              # top of 4-leg lattice truss
TRUSS_HALF_BOT = 37.4         # + 2.6 half-leg = 40.0 -> 80x80u outer span at Z=24u
TRUSS_HALF_TOP = 12.1         # + 1.9 half-leg = 14.0 -> 28x28u outer span at Z=580u
LEG_W_BOT = 5.2
LEG_W_TOP = 3.8

SERVICE_RING_Z = 540.0
SERVICE_RING_R = 29.0
SERVICE_RAIL_H = 24.0

UPPER_DIPOLE_Z = 590.0
TOTAL_H = 640.0
DIPOLE_HALF_SPAN = 56.0       # 112u total envelope along X (lower) and Y (upper)


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


# ---------------------------------------------------------------------------
# BMesh procedural primitives (batched per material -> tiny primitive count!)
# ---------------------------------------------------------------------------

def bm_add_box(
    bm: bmesh.BMesh,
    center: Sequence[float],
    size: Sequence[float],
    *,
    rotation_deg: Sequence[float] = (0.0, 0.0, 0.0),
    bevel_width: float = 0.0,
    bevel_segments: int = 1,
) -> None:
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
    bmesh.ops.transform(tmp, matrix=trans_m @ rot_m, verts=tmp.verts)
    _merge_bmesh(bm, tmp)


def bm_add_frustum_box(
    bm: bmesh.BMesh,
    p0: Vector,
    p1: Vector,
    w0: float,
    d0: float,
    w1: float,
    d1: float,
) -> None:
    """Add a 6-faced tapered prism with horizontal top/bottom end caps centered at p0 and p1."""
    hw0, hd0 = w0 * 0.5, d0 * 0.5
    hw1, hd1 = w1 * 0.5, d1 * 0.5
    b = [
        bm.verts.new((p0.x - hw0, p0.y - hd0, p0.z)),
        bm.verts.new((p0.x + hw0, p0.y - hd0, p0.z)),
        bm.verts.new((p0.x + hw0, p0.y + hd0, p0.z)),
        bm.verts.new((p0.x - hw0, p0.y + hd0, p0.z)),
    ]
    t = [
        bm.verts.new((p1.x - hw1, p1.y - hd1, p1.z)),
        bm.verts.new((p1.x + hw1, p1.y - hd1, p1.z)),
        bm.verts.new((p1.x + hw1, p1.y + hd1, p1.z)),
        bm.verts.new((p1.x - hw1, p1.y + hd1, p1.z)),
    ]
    bm.faces.new((b[3], b[2], b[1], b[0]))  # bottom
    bm.faces.new((t[0], t[1], t[2], t[3]))  # top
    for i in range(4):
        j = (i + 1) % 4
        bm.faces.new((b[i], b[j], t[j], t[i]))


def bm_add_strut(
    bm: bmesh.BMesh,
    p0: Vector,
    p1: Vector,
    width: float,
    thickness: float | None = None,
    up_hint: Vector | None = None,
) -> None:
    """Add an oriented rectangular beam connecting p0 to p1."""
    if thickness is None:
        thickness = width
    delta = p1 - p0
    length = delta.length
    if length < 1e-4:
        return
    axis = delta / length
    ref = up_hint if up_hint is not None else Vector((0.0, 0.0, 1.0))
    if abs(axis.dot(ref)) > 0.96:
        ref = Vector((1.0, 0.0, 0.0))
    side = axis.cross(ref).normalized()
    up = side.cross(axis).normalized()

    hw = width * 0.5
    ht = thickness * 0.5
    offsets = [
        -side * hw - up * ht,
        side * hw - up * ht,
        side * hw + up * ht,
        -side * hw + up * ht,
    ]
    v0 = [bm.verts.new(p0 + o) for o in offsets]
    v1 = [bm.verts.new(p1 + o) for o in offsets]
    bm.faces.new((v0[3], v0[2], v0[1], v0[0]))
    bm.faces.new((v1[0], v1[1], v1[2], v1[3]))
    for i in range(4):
        j = (i + 1) % 4
        bm.faces.new((v0[i], v0[j], v1[j], v1[i]))


def bm_add_cylinder(
    bm: bmesh.BMesh,
    center: Sequence[float],
    radius_bot: float,
    radius_top: float,
    height: float,
    *,
    segments: int = 10,
    rotation_deg: Sequence[float] = (0.0, 0.0, 0.0),
) -> None:
    tmp = bmesh.new()
    bmesh.ops.create_cone(
        tmp,
        cap_ends=True,
        cap_tris=False,
        segments=int(segments),
        radius1=float(radius_bot),
        radius2=float(radius_top),
        depth=float(height),
    )
    rot_m = Euler([math.radians(a) for a in rotation_deg], "XYZ").to_matrix().to_4x4()
    trans_m = Matrix.Translation(Vector(center))
    bmesh.ops.transform(tmp, matrix=trans_m @ rot_m, verts=tmp.verts)
    _merge_bmesh(bm, tmp)


def bm_add_ring(
    bm: bmesh.BMesh,
    z_center: float,
    r_inner: float,
    r_outer: float,
    height: float,
    *,
    segments: int = 16,
) -> None:
    """Add a closed annular ring (flat deck, rim flange, or handrail ring)."""
    z0 = z_center - height * 0.5
    z1 = z_center + height * 0.5
    inner_b, inner_t, outer_b, outer_t = [], [], [], []
    for i in range(segments):
        ang = 2.0 * math.pi * i / segments
        ca, sa = math.cos(ang), math.sin(ang)
        inner_b.append(bm.verts.new((ca * r_inner, sa * r_inner, z0)))
        inner_t.append(bm.verts.new((ca * r_inner, sa * r_inner, z1)))
        outer_b.append(bm.verts.new((ca * r_outer, sa * r_outer, z0)))
        outer_t.append(bm.verts.new((ca * r_outer, sa * r_outer, z1)))
    for i in range(segments):
        j = (i + 1) % segments
        bm.faces.new((outer_b[i], outer_b[j], outer_t[j], outer_t[i]))  # outer wall
        bm.faces.new((inner_b[j], inner_b[i], inner_t[i], inner_t[j]))  # inner wall
        bm.faces.new((inner_t[i], outer_t[i], outer_t[j], inner_t[j]))  # top face
        bm.faces.new((outer_b[i], inner_b[i], inner_b[j], outer_b[j]))  # bottom face


def bm_add_gusset_fin(
    bm: bmesh.BMesh,
    p_base_in: Vector,
    p_base_out: Vector,
    p_top_in: Vector,
    thickness: float,
) -> None:
    """Add a triangular steel stiffening gusset plate with thickness."""
    e1 = p_base_out - p_base_in
    e2 = p_top_in - p_base_in
    n = e1.cross(e2)
    if n.length < 1e-4:
        return
    n = n.normalized() * (thickness * 0.5)
    a = [bm.verts.new(p - n) for p in (p_base_in, p_base_out, p_top_in)]
    b = [bm.verts.new(p + n) for p in (p_base_in, p_base_out, p_top_in)]
    bm.faces.new((a[2], a[1], a[0]))
    bm.faces.new((b[0], b[1], b[2]))
    for i in range(3):
        j = (i + 1) % 3
        bm.faces.new((a[i], a[j], b[j], b[i]))


def _merge_bmesh(dst: bmesh.BMesh, src: bmesh.BMesh) -> None:
    vert_map = {}
    for v in src.verts:
        vert_map[v] = dst.verts.new(v.co)
    for f in src.faces:
        try:
            dst.faces.new([vert_map[v] for v in f.verts])
        except ValueError:
            pass
    src.free()


def finalize_mesh(
    name: str,
    bm: bmesh.BMesh,
    material: bpy.types.Material,
    *,
    units_per_tile: float = 64.0,
) -> bpy.types.Object:
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(material)
    prop_lib.apply_box_uv(obj, units_per_tile=units_per_tile)
    return obj


# ---------------------------------------------------------------------------
# Tower math helpers
# ---------------------------------------------------------------------------

def truss_half_w(z: float) -> float:
    t = max(0.0, min(1.0, (z - TRUSS_Z0) / (TRUSS_Z1 - TRUSS_Z0)))
    return TRUSS_HALF_BOT + (TRUSS_HALF_TOP - TRUSS_HALF_BOT) * t


def truss_leg_w(z: float) -> float:
    t = max(0.0, min(1.0, (z - TRUSS_Z0) / (TRUSS_Z1 - TRUSS_Z0)))
    return LEG_W_BOT + (LEG_W_TOP - LEG_W_BOT) * t


def graduated_bay_levels(z0: float, z1: float, n_bays: int, ratio: float = 0.945) -> list[float]:
    """Generate monotonically spaced bay Z levels (slightly taller at the wider base)."""
    weights = [ratio**i for i in range(n_bays)]
    total_w = sum(weights)
    span = z1 - z0
    zs = [z0]
    acc = z0
    for w in weights:
        acc += span * (w / total_w)
        zs.append(acc)
    zs[-1] = z1
    return zs


def corner_pts(z: float, inset: float = 0.0) -> list[Vector]:
    hw = truss_half_w(z) - inset
    return [
        Vector((-hw, -hw, z)),
        Vector((+hw, -hw, z)),
        Vector((+hw, +hw, z)),
        Vector((-hw, +hw, z)),
    ]


# ---------------------------------------------------------------------------
# Main Prop Builder
# ---------------------------------------------------------------------------

def build_geometry(preview_manifest: dict[str, dict], *, lod1: bool = False) -> None:
    prop_lib.reset_scene()

    # Stock/HD VFS-referenced materials (zero copyrighted bytes exported into .glb)
    m_concrete = prop_lib.make_vfs_material(
        "textures/miltary_wall/concrete_c05",
        fallback_srgb=(0.2537, 0.2587, 0.2487),
        roughness=0.92,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_frame = prop_lib.make_vfs_material(
        "textures/factory_sd/metal_wall1",
        fallback_srgb=(0.157, 0.1573, 0.1757),
        roughness=0.62,
        metallic=0.35,
        preview_manifest=preview_manifest,
    )
    m_detail = prop_lib.make_vfs_material(
        "textures/metals_sd/detail_b",
        fallback_srgb=(0.1316, 0.1345, 0.1054),
        roughness=0.56,
        metallic=0.42,
        preview_manifest=preview_manifest,
    )

    bm_concrete = bmesh.new()
    bm_frame = bmesh.new()
    bm_detail = bmesh.new()

    # -----------------------------------------------------------------------
    # 1. Square Chamfered Concrete Foundation Plinth (104 x 104 x 24u, Z=0..24)
    # -----------------------------------------------------------------------
    if not lod1:
        # Lower main concrete slab Z=0..19u (full 104x104u footprint, grounded flush at Z=0)
        # Upper chamfered concrete crown Z=19..24u tapering cleanly to 98x98u
        bm_add_frustum_box(
            bm_concrete,
            Vector((0.0, 0.0, 0.0)),
            Vector((0.0, 0.0, 19.5)),
            PLINTH_W,
            PLINTH_W,
            PLINTH_W,
            PLINTH_W,
        )
        bm_add_frustum_box(
            bm_concrete,
            Vector((0.0, 0.0, 19.5)),
            Vector((0.0, 0.0, PLINTH_H)),
            PLINTH_W,
            PLINTH_W,
            PLINTH_W - 6.0,
            PLINTH_W - 6.0,
        )
        # Subtle recessed poured concrete plinth apron pads under the 4 corner anchor plates
        for sx in (-1.0, 1.0):
            for sy in (-1.0, 1.0):
                bm_add_box(
                    bm_concrete,
                    center=(sx * TRUSS_HALF_BOT, sy * TRUSS_HALF_BOT, PLINTH_H + 0.5),
                    size=(18.0, 18.0, 1.0),
                )
    else:
        bm_add_box(
            bm_concrete,
            center=(0.0, 0.0, PLINTH_H * 0.5),
            size=(PLINTH_W, PLINTH_W, PLINTH_H),
        )

    # -----------------------------------------------------------------------
    # 2. 4 Corner Steel Base Anchor Plates, Bolts, Gussets & Feeder Junction Box
    # -----------------------------------------------------------------------
    base_plate_z = PLINTH_H + (1.0 if not lod1 else 0.0)
    plate_h = 2.4
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            cx = sx * TRUSS_HALF_BOT
            cy = sy * TRUSS_HALF_BOT
            bm_add_box(
                bm_detail,
                center=(cx, cy, base_plate_z + plate_h * 0.5),
                size=(15.5, 15.5, plate_h),
                bevel_width=0.35 if not lod1 else 0.0,
            )
            if not lod1:
                # 4 anchor bolt nuts per plate
                for bx in (-5.2, 5.2):
                    for by in (-5.2, 5.2):
                        bm_add_cylinder(
                            bm_detail,
                            center=(cx + bx, cy + by, base_plate_z + plate_h + 1.1),
                            radius_bot=1.1,
                            radius_top=1.0,
                            height=2.2,
                            segments=6,
                        )
                # Twin triangular stiffening gusset fins anchoring each leg to its base plate
                leg_top_z = base_plate_z + plate_h + 18.0
                hw_top = truss_half_w(leg_top_z)
                p_in = Vector((cx, cy, base_plate_z + plate_h))
                p_top = Vector((sx * hw_top, sy * hw_top, leg_top_z))
                bm_add_gusset_fin(
                    bm_detail,
                    p_in,
                    Vector((cx + sx * 7.2, cy, base_plate_z + plate_h)),
                    p_top,
                    thickness=1.4,
                )
                bm_add_gusset_fin(
                    bm_detail,
                    p_in,
                    Vector((cx, cy + sy * 7.2, base_plate_z + plate_h)),
                    p_top,
                    thickness=1.4,
                )

    if not lod1:
        # Compact military steel radio feeder junction box on concrete plinth + vertical coaxial conduit
        bm_add_box(
            bm_detail,
            center=(12.0, 0.0, PLINTH_H + 8.0),
            size=(12.0, 16.0, 16.0),
            bevel_width=0.5,
        )
        bm_add_box(
            bm_detail,
            center=(18.2, 0.0, PLINTH_H + 8.0),
            size=(1.2, 13.0, 13.0),
        )
        # Vertical feeder conduit rising inside the lattice to the upper mast
        bm_add_cylinder(
            bm_frame,
            center=(6.0, 0.0, (PLINTH_H + 16.0 + TRUSS_Z1) * 0.5),
            radius_bot=1.35,
            radius_top=1.15,
            height=TRUSS_Z1 - (PLINTH_H + 16.0),
            segments=6,
        )

    # -----------------------------------------------------------------------
    # 3. Tapered 4-Leg Open Steel Lattice Truss (Z = 24u .. 580u)
    # -----------------------------------------------------------------------
    # 4 continuous tapered corner legs (flush on base plates up to top cap plate)
    leg_z0 = base_plate_z + plate_h
    pts_bot = corner_pts(leg_z0)
    pts_top = corner_pts(TRUSS_Z1)
    for p0, p1 in zip(pts_bot, pts_top):
        bm_add_frustum_box(bm_frame, p0, p1, LEG_W_BOT, LEG_W_BOT, LEG_W_TOP, LEG_W_TOP)

    if not lod1:
        # LOD0: 12 graduated bays, horizontal perimeter struts, full diagonal X-bracing on all 4 faces,
        # and riveted corner splice gusset plates at every bay joint.
        bay_zs = graduated_bay_levels(leg_z0 + 4.0, TRUSS_Z1, n_bays=12, ratio=0.945)

        for bi in range(len(bay_zs) - 1):
            za = bay_zs[bi]
            zb = bay_zs[bi + 1]
            t_mid = (0.5 * (za + zb) - TRUSS_Z0) / (TRUSS_Z1 - TRUSS_Z0)
            h_thick = 2.8 - 0.7 * t_mid
            d_thick = 2.1 - 0.5 * t_mid

            ca = corner_pts(za)
            cb = corner_pts(zb)

            # Horizontal perimeter struts at top of bay (and bottom of bay 0)
            levels_to_ring = [ca, cb] if bi == 0 else [cb]
            for ring_pts in levels_to_ring:
                for fi in range(4):
                    fj = (fi + 1) % 4
                    bm_add_strut(bm_frame, ring_pts[fi], ring_pts[fj], h_thick, h_thick)

            # Diagonal X-bracing on all 4 faces
            for fi in range(4):
                fj = (fi + 1) % 4
                # Slight outward/inward offset (0.25u) prevents coplanar Z-fighting at X crossing
                face_n = ((ca[fi] + ca[fj]) * 0.5)
                face_n = Vector((face_n.x, face_n.y, 0.0)).normalized()
                off = face_n * 0.25
                bm_add_strut(bm_frame, ca[fi] + off, cb[fj] + off, d_thick, d_thick)
                bm_add_strut(bm_frame, ca[fj] - off, cb[fi] - off, d_thick, d_thick)

            # Riveted corner splice gusset clips at top of every bay (signature detail from reference.png)
            if bi < len(bay_zs) - 2:
                gw = truss_leg_w(zb) + 2.2
                gh = 7.4 - 1.4 * t_mid
                for pt in cb:
                    bm_add_box(bm_detail, center=pt, size=(gw, gw, gh))

            # Internal plan diagonal tie every 3rd bay for structural depth
            if bi in (2, 5, 8):
                bm_add_strut(bm_frame, cb[0], cb[2], 1.6, 1.6)
                bm_add_strut(bm_frame, cb[1], cb[3], 1.6, 1.6)
    else:
        # LOD1: 6 bays with horizontal perimeter struts and alternating single diagonals (~25% tris)
        bay_zs = graduated_bay_levels(leg_z0 + 4.0, TRUSS_Z1, n_bays=6, ratio=0.90)
        for bi in range(len(bay_zs) - 1):
            za = bay_zs[bi]
            zb = bay_zs[bi + 1]
            t_mid = (0.5 * (za + zb) - TRUSS_Z0) / (TRUSS_Z1 - TRUSS_Z0)
            h_thick = 3.0 - 0.7 * t_mid
            d_thick = 2.2 - 0.5 * t_mid
            ca = corner_pts(za)
            cb = corner_pts(zb)
            for fi in range(4):
                fj = (fi + 1) % 4
                bm_add_strut(bm_frame, cb[fi], cb[fj], h_thick, h_thick)
                if (bi + fi) % 2 == 0:
                    bm_add_strut(bm_frame, ca[fi], cb[fj], d_thick, d_thick)
                else:
                    bm_add_strut(bm_frame, ca[fj], cb[fi], d_thick, d_thick)

    # -----------------------------------------------------------------------
    # 4. Upper Service Ring & Lower Cross-Arm Dipole Array at Z = 540u
    # -----------------------------------------------------------------------
    ring_segs = 16 if not lod1 else 8
    ring_r_in = truss_half_w(SERVICE_RING_Z) + 2.0
    ring_r_out = SERVICE_RING_R

    # Annular steel walkway deck & outer toe-kick flange
    bm_add_ring(bm_detail, SERVICE_RING_Z - 1.2, ring_r_in, ring_r_out, 2.4, segments=ring_segs)
    if not lod1:
        bm_add_ring(bm_detail, SERVICE_RING_Z + 1.5, ring_r_out - 1.6, ring_r_out + 0.4, 3.0, segments=ring_segs)

    # Guardrail rings (top rail + mid rail in LOD0; single top rail in LOD1)
    rail_r = ring_r_out - 0.9
    bm_add_ring(
        bm_frame,
        SERVICE_RING_Z + SERVICE_RAIL_H,
        rail_r - 1.0,
        rail_r + 1.0,
        2.0,
        segments=ring_segs,
    )
    if not lod1:
        bm_add_ring(
            bm_frame,
            SERVICE_RING_Z + SERVICE_RAIL_H * 0.52,
            rail_r - 0.75,
            rail_r + 0.75,
            1.5,
            segments=ring_segs,
        )

    # Vertical guardrail stanchions
    n_posts = 8 if not lod1 else 4
    for pi in range(n_posts):
        ang = 2.0 * math.pi * pi / n_posts + math.pi * 0.25
        px, py = math.cos(ang) * rail_r, math.sin(ang) * rail_r
        bm_add_box(
            bm_frame,
            center=(px, py, SERVICE_RING_Z + SERVICE_RAIL_H * 0.5),
            size=(1.8, 1.8, SERVICE_RAIL_H),
        )

    # Diagonal knee-brace brackets supporting the service ring from the 4 corner legs
    if not lod1:
        brace_z_lo = SERVICE_RING_Z - 26.0
        brace_pts_lo = corner_pts(brace_z_lo)
        for pi in range(4):
            p_leg = brace_pts_lo[pi]
            ang = math.atan2(p_leg.y, p_leg.x)
            p_ring = Vector((math.cos(ang) * (ring_r_out - 2.0), math.sin(ang) * (ring_r_out - 2.0), SERVICE_RING_Z - 2.2))
            bm_add_strut(bm_frame, p_leg, p_ring, 2.0, 2.0)

    # Lower cross-arm dipole antenna array at Z = 536u (mounted cleanly under the service ring rim,
    # aligned along X: -56..+56u -> 112u X envelope)
    lower_boom_z = SERVICE_RING_Z - 4.0
    bm_add_box(
        bm_frame,
        center=(0.0, 0.0, lower_boom_z),
        size=(DIPOLE_HALF_SPAN * 2.0, 2.4, 2.4),
    )
    for sx in (-1.0, 1.0):
        # Twin dipole vertical/transverse reflector elements near the boom ends
        if not lod1:
            bm_add_box(
                bm_detail,
                center=(sx * (ring_r_out - 1.5), 0.0, lower_boom_z + 1.2),
                size=(5.0, 4.4, 4.8),
            )
            for x_bar in (36.0, 46.0, 55.2):
                bm_add_box(
                    bm_frame,
                    center=(sx * x_bar, 0.0, lower_boom_z),
                    size=(1.6, 1.6, 14.0),
                )
            for dz in (-6.2, 6.2):
                bm_add_box(
                    bm_frame,
                    center=(sx * 45.6, 0.0, lower_boom_z + dz),
                    size=(20.8, 1.4, 1.4),
                )
        else:
            bm_add_box(
                bm_frame,
                center=(sx * 54.8, 0.0, lower_boom_z),
                size=(2.4, 2.4, 14.0),
            )

    # -----------------------------------------------------------------------
    # 5. Top Cap Plate (Z=580u), Central Antenna Mast & Upper Dipole Array (Z=590u)
    # -----------------------------------------------------------------------
    # Riveted top cap plate uniting the 4 lattice legs
    bm_add_box(
        bm_detail,
        center=(0.0, 0.0, TRUSS_Z1 + 1.5),
        size=(32.0, 32.0, 3.0),
        bevel_width=0.4 if not lod1 else 0.0,
    )

    # Central tubular steel antenna mast column (Z=581.5 .. 600u)
    mast_segs = 10 if not lod1 else 6
    bm_add_cylinder(
        bm_frame,
        center=(0.0, 0.0, 590.75),
        radius_bot=3.8,
        radius_top=3.0,
        height=18.5,
        segments=mast_segs,
    )
    if not lod1:
        # Base mounting flange & dipole hub clamp collar on central mast
        bm_add_cylinder(
            bm_detail,
            center=(0.0, 0.0, TRUSS_Z1 + 4.5),
            radius_bot=6.0,
            radius_top=5.2,
            height=3.5,
            segments=10,
        )
        bm_add_box(
            bm_detail,
            center=(0.0, 0.0, UPPER_DIPOLE_Z),
            size=(9.5, 10.5, 7.5),
            bevel_width=0.4,
        )

    # Iconic WWII rectangular-loop cross-arm dipole array at Z = 590u (aligned along Y: -56..+56u -> 112u Y envelope)
    bm_add_box(
        bm_frame,
        center=(0.0, 0.0, UPPER_DIPOLE_Z),
        size=(2.6, DIPOLE_HALF_SPAN * 2.0, 2.6),
    )
    for sy in (-1.0, 1.0):
        # Upper and lower parallel loop rods on each wing (y = ±14 .. ±56u, z = 590 ± 6.5u)
        for dz in (-6.5, 6.5):
            bm_add_box(
                bm_frame,
                center=(0.0, sy * 35.0, UPPER_DIPOLE_Z + dz),
                size=(1.8, 42.0, 1.8),
            )
        # Vertical end & intermediate spacer ribs forming the crisp ladder-loop silhouette from reference.png
        rib_ys = (14.5, 28.0, 42.0, 55.1) if not lod1 else (15.0, 55.0)
        for ry in rib_ys:
            bm_add_box(
                bm_frame,
                center=(0.0, sy * ry, UPPER_DIPOLE_Z),
                size=(1.8, 1.8, 14.8),
            )
        if not lod1:
            # Diagonal stabilizer struts tying dipole boom back down to top cap plate
            bm_add_strut(
                bm_frame,
                Vector((0.0, sy * 12.0, TRUSS_Z1 + 3.0)),
                Vector((0.0, sy * 24.0, UPPER_DIPOLE_Z - 1.0)),
                1.5,
                1.5,
            )

    # -----------------------------------------------------------------------
    # 6. Slender Stepped Lightning-Rod Mast Tip (Z = 600u .. 640u)
    # -----------------------------------------------------------------------
    if not lod1:
        # Insulator collar at transition to upper spire
        bm_add_cylinder(
            bm_detail,
            center=(0.0, 0.0, 600.5),
            radius_bot=3.4,
            radius_top=2.9,
            height=3.0,
            segments=8,
        )
        # Lower lightning spire section (Z=601 .. 622u)
        bm_add_cylinder(
            bm_frame,
            center=(0.0, 0.0, 611.5),
            radius_bot=2.0,
            radius_top=1.5,
            height=21.0,
            segments=8,
        )
        # Upper slender lightning rod needle (Z=622 .. 640u, exact apex at Z=640.0)
        bm_add_cylinder(
            bm_frame,
            center=(0.0, 0.0, 631.0),
            radius_bot=1.2,
            radius_top=0.55,
            height=18.0,
            segments=8,
        )
    else:
        bm_add_cylinder(
            bm_frame,
            center=(0.0, 0.0, 620.0),
            radius_bot=2.1,
            radius_top=0.6,
            height=40.0,
            segments=6,
        )

    # -----------------------------------------------------------------------
    # Finalize batched render meshes (3 render primitives total!)
    # -----------------------------------------------------------------------
    suffix = "_lod1" if lod1 else ""
    finalize_mesh(f"{PROP_NAME}_concrete{suffix}", bm_concrete, m_concrete, units_per_tile=128.0)
    finalize_mesh(f"{PROP_NAME}_steel_frame{suffix}", bm_frame, m_frame, units_per_tile=64.0)
    finalize_mesh(f"{PROP_NAME}_steel_detail{suffix}", bm_detail, m_detail, units_per_tile=48.0)

    # -----------------------------------------------------------------------
    # 7. Convex Collision Hulls (LOD0 ONLY; ZERO in LOD1)
    # -----------------------------------------------------------------------
    if not lod1:
        # Convex concrete footing: 104 x 104 x 24u (Z = 0 .. 24u)
        prop_lib.add_col_box(
            "footing",
            center=(0.0, 0.0, PLINTH_H * 0.5),
            size=(PLINTH_W, PLINTH_W, PLINTH_H),
            surface="",
        )
        # Open lattice: the tapered central prism (48x48u base to 24x24u top, Z = 24 .. 580u)
        # is movement-only clip so shots and line of sight pass between the members ...
        tower_col_pts = [
            (-24.0, -24.0, TRUSS_Z0),
            (+24.0, -24.0, TRUSS_Z0),
            (+24.0, +24.0, TRUSS_Z0),
            (-24.0, +24.0, TRUSS_Z0),
            (-12.0, -12.0, TRUSS_Z1),
            (+12.0, -12.0, TRUSS_Z1),
            (+12.0, +12.0, TRUSS_Z1),
            (-12.0, +12.0, TRUSS_Z1),
        ]
        prop_lib.add_col_hull("tower", tower_col_pts, surface="metal", clip=True)
        # ... while the 4 tapered corner legs (exact render frustums) stay solid
        for i, (p0, p1) in enumerate(zip(corner_pts(leg_z0), corner_pts(TRUSS_Z1))):
            hw0, hw1 = LEG_W_BOT * 0.5, LEG_W_TOP * 0.5
            leg_pts = [
                (p.x + sx * hw, p.y + sy * hw, p.z)
                for p, hw in ((p0, hw0), (p1, hw1))
                for sx in (-1.0, 1.0)
                for sy in (-1.0, 1.0)
            ]
            prop_lib.add_col_hull(f"leg_{i}", leg_pts, surface="metal")
        # Feeder junction box on the plinth (12 x 16 x 16u + front door plate)
        prop_lib.add_col_box(
            "junction_box",
            center=(12.6, 0.0, PLINTH_H + 8.0),
            size=(13.2, 16.0, 16.0),
            surface="metal",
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
