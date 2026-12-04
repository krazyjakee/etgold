#!/usr/bin/env python3
"""Procedural Blender build script for ETGold Iron Valley prop `rock_mossy`.

Moss-capped woodland granite boulder (~224x208x144u, ground origin Z=0, base skirt sunk
to Z=-8u) matching `props.rs` `rock_mossy` footprint and `reference.png`.

Features:
- Unified multi-lobe stratified angular granite boulder (`models/mapobjects/rocks_sd/rock_temperate2_big`)
  with crisp flat-shaded facets, grounded lower ledges, and deep geological crevices.
- Organic scalloped mossy turf cap pads (`textures/temperate_sd/grass_dense1`) draped closely
  along each upper rock shelf and shoulder slope (+1.6u..+2.8u proud of rock with inward-tucked
  lips for zero Z-fighting and zero floating edges).
- Merged into 2 render primitives (rock + moss) in both LOD0 (~650-760 tris) and LOD1 (~135-170 tris).
- 1 tight convex collision hull `col_rubble_mossy` (<= 28 vertices) in LOD0 only.

Usage:
    blender --background --python maps/iron_valley/props/rock_mossy/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/rock_mossy/textures.json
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


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def _hash_noise(x: float, y: float, z: float, seed: int) -> float:
    """Deterministic angular perturbation in [-1, 1]."""
    v = (
        math.sin(x * 0.037 + y * 0.023 + seed * 1.7) * 0.55
        + math.cos(y * 0.041 - z * 0.031 + seed * 2.9) * 0.30
        + math.sin((x - y) * 0.029 + z * 0.047 + seed * 4.3) * 0.15
    )
    return max(-1.0, min(1.0, v))


def _angular_radius_profile(
    theta: float,
    rx: float,
    ry: float,
    seed: int,
    chisel_strength: float = 0.15,
) -> tuple[float, float]:
    """Return an asymmetric, angularly faceted horizontal contour offset (dx, dy)."""
    mod = (
        1.0
        + chisel_strength * math.cos(2.0 * theta + seed * 1.13)
        + (chisel_strength * 0.70) * math.sin(3.0 * theta - seed * 2.07)
        + (chisel_strength * 0.40) * math.cos(5.0 * theta + seed * 0.61)
    )
    return rx * mod * math.cos(theta), ry * mod * math.sin(theta)


def _add_faceted_rock_lobe(
    bm: bmesh.BMesh,
    *,
    center_xy: tuple[float, float],
    rx: float,
    ry: float,
    z_base: float,
    z_top: float,
    top_tilt: tuple[float, float],
    segments: int,
    ring_specs: Sequence[tuple[float, float, float, float]],
    seed: int,
    chisel: float = 0.15,
    yaw_deg: float = 0.0,
) -> dict:
    """Build a closed, angular, flat-shaded granite lobe directly into `bm`.

    `ring_specs`: list of `(t_z, scale_xy, shift_x, shift_y)` from bottom (`t_z=0`)
    to top shelf rim (`t_z=1`).
    """
    cx, cy = center_xy
    yaw = math.radians(yaw_deg)
    cos_y, sin_y = math.cos(yaw), math.sin(yaw)
    tilt_x, tilt_y = top_tilt
    height = z_top - z_base

    rings: list[list[bmesh.types.BMVert]] = []
    ring_coords: list[list[Vector]] = []

    for r_idx, (tz, sxy, shx, shy) in enumerate(ring_specs):
        ring_v: list[bmesh.types.BMVert] = []
        ring_p: list[Vector] = []
        # Subtle angular twist on intermediate rings produces crisp diagonal rock cleavage planes
        twist = 0.11 * math.sin(r_idx * 1.45 + seed) if 0 < r_idx < len(ring_specs) - 1 else 0.0
        for i in range(segments):
            theta = (2.0 * math.pi * i) / segments + twist
            lx, ly = _angular_radius_profile(theta, rx * sxy, ry * sxy, seed, chisel)
            wx = cx + shx + (lx * cos_y - ly * sin_y)
            wy = cy + shy + (lx * sin_y + ly * cos_y)
            wz = z_base + height * tz

            # Progressive upper shelf tilt
            if tz > 0.30:
                tilt_w = (tz - 0.30) / 0.70
                wz += tilt_w * (tilt_x * (wx - cx) + tilt_y * (wy - cy))

            # Crisp facet perturbation (keep base flat at z_base)
            if r_idx > 0:
                n = _hash_noise(wx, wy, wz, seed + r_idx * 17 + i)
                radial = Vector((wx - cx - shx, wy - cy - shy, 0.0))
                if radial.length > 1e-3:
                    radial.normalize()
                    wx += radial.x * n * (min(rx, ry) * 0.075)
                    wy += radial.y * n * (min(rx, ry) * 0.075)
                if r_idx < len(ring_specs) - 1:
                    wz += n * (height * 0.042)
                else:
                    wz += n * (height * 0.018)
            else:
                wz = z_base

            p = Vector((wx, wy, wz))
            ring_v.append(bm.verts.new(p))
            ring_p.append(p)
        rings.append(ring_v)
        ring_coords.append(ring_p)

    # Connect side quads
    for r_idx in range(len(rings) - 1):
        r0 = rings[r_idx]
        r1 = rings[r_idx + 1]
        for i in range(segments):
            j = (i + 1) % segments
            bm.faces.new((r0[i], r0[j], r1[j], r1[i]))

    # Flat bottom cap at z_base
    bot_center_xy = sum((p for p in ring_coords[0]), Vector((0.0, 0.0, 0.0))) / segments
    v_bot = bm.verts.new(Vector((bot_center_xy.x, bot_center_xy.y, z_base)))
    for i in range(segments):
        j = (i + 1) % segments
        bm.faces.new((rings[0][j], rings[0][i], v_bot))

    # Gently domed top shelf cap
    top_pts = ring_coords[-1]
    top_center = sum(top_pts, Vector((0.0, 0.0, 0.0))) / segments
    crown_lift = max(3.5, height * 0.068)
    top_crown_pt = Vector((top_center.x, top_center.y, top_center.z + crown_lift))
    v_top = bm.verts.new(top_crown_pt)
    for i in range(segments):
        j = (i + 1) % segments
        bm.faces.new((rings[-1][i], rings[-1][j], v_top))

    return {
        "center_xy": center_xy,
        "top_ring": top_pts,
        "shoulder_ring": ring_coords[-2],
        "top_crown": top_crown_pt,
        "height": height,
        "rx": rx,
        "ry": ry,
        "all_rings": ring_coords,
    }


def _add_moss_cap(
    bm: bmesh.BMesh,
    lobe_info: dict,
    *,
    thickness: float,
    drape_frac: float,
    clearance: float,
    seed: int,
    lod1: bool = False,
) -> None:
    """Sculpt an organic mossy turf pad hugging a lobe's top shelf and upper shoulder slope.

    By draping the lower scalloped edge directly along the rock's own `top_ring -> shoulder_ring`
    slope and offsetting strictly outward by `clearance` (~1.8-2.4u), the moss hugs the boulder
    naturally (no mushroom overhang) while maintaining guaranteed positive clearance (zero Z-fighting).
    """
    top_ring: list[Vector] = lobe_info["top_ring"]
    shoulder_ring: list[Vector] = lobe_info["shoulder_ring"]
    top_crown: Vector = lobe_info["top_crown"]
    n_pts = len(top_ring)

    ring_center = sum(top_ring, Vector((0.0, 0.0, 0.0))) / n_pts

    # Build paired (top_pt, shoulder_pt) perimeter samples; subdivide 2x in LOD0 for wavy scallops
    if not lod1:
        top_samples: list[Vector] = []
        sh_samples: list[Vector] = []
        for i in range(n_pts):
            j = (i + 1) % n_pts
            top_samples.append(top_ring[i])
            sh_samples.append(shoulder_ring[i])
            top_samples.append((top_ring[i] + top_ring[j]) * 0.5)
            sh_samples.append((shoulder_ring[i] + shoulder_ring[j]) * 0.5)
    else:
        top_samples = list(top_ring)
        sh_samples = list(shoulder_ring)

    m = len(top_samples)

    r_under: list[bmesh.types.BMVert] = []
    r_skirt: list[bmesh.types.BMVert] = []
    r_lip: list[bmesh.types.BMVert] = []
    r_upper: list[bmesh.types.BMVert] = []

    for i in range(m):
        pt_top = top_samples[i]
        pt_sh = sh_samples[i]
        ang = (2.0 * math.pi * i) / m

        out = Vector((pt_top.x - ring_center.x, pt_top.y - ring_center.y, 0.0))
        out_dir = out.normalized() if out.length > 1e-3 else Vector((1.0, 0.0, 0.0))

        # Organic wavy scallop hanging further down along selected facets
        wave = (
            0.52 * math.sin(3.0 * ang + seed * 1.37)
            + 0.30 * math.cos(5.0 * ang - seed * 0.83)
            + 0.18 * math.sin(2.0 * ang + seed * 2.11)
        )
        t_drape = max(0.14, min(0.62, drape_frac * (1.0 + 0.45 * wave)))

        # Point directly on the underlying rock shoulder slope
        on_slope = pt_top.lerp(pt_sh, t_drape)

        # Outward surface normal estimate along the shoulder face
        slope_vec = pt_sh - pt_top
        tangent = Vector((-out_dir.y, out_dir.x, 0.0))
        face_n = slope_vec.cross(tangent)
        if face_n.dot(out_dir) < 0.0:
            face_n = -face_n
        if face_n.length > 1e-4:
            face_n.normalize()
        else:
            face_n = out_dir

        # Lower wavy edge hugs the granite face just `clearance` units proud (zero mushroom brim!)
        local_clear = clearance * (1.0 + 0.14 * wave)
        p_skirt = on_slope + face_n * (local_clear * 0.90)

        # Tucked inner lip curls gently back INTO the rock so no thin paper edge floats
        p_under = on_slope - face_n * 2.8 + Vector((0.0, 0.0, 1.0))

        # Softly rounded upper moss shoulder curving cleanly over the granite top-shelf corner
        local_thick = thickness * (1.0 + 0.14 * math.cos(3.0 * ang + seed))
        p_lip = pt_top + out_dir * (local_clear * 0.45) + Vector((0.0, 0.0, local_thick * 0.58))

        r_under.append(bm.verts.new(p_under))
        r_skirt.append(bm.verts.new(p_skirt))
        r_lip.append(bm.verts.new(p_lip))

        if not lod1:
            # Soft domed transition ring halfway across the upper shelf
            mid_xy = ring_center.lerp(pt_top, 0.54)
            # Keep strictly above the rock's top cap plane (which rises linearly to top_crown)
            rock_mid_z = (pt_top.z + top_crown.z) * 0.5
            p_upper = Vector((mid_xy.x, mid_xy.y, rock_mid_z + local_thick * 1.08))
            r_upper.append(bm.verts.new(p_upper))

    # Raised velvety crown center sitting cleanly above rock top_crown
    crown_v = bm.verts.new(
        Vector((top_crown.x, top_crown.y, top_crown.z + thickness * 1.32))
    )

    if not lod1:
        ring_stack = [r_under, r_skirt, r_lip, r_upper]
    else:
        # In LOD1, skip r_under & r_upper for crisp ultra-lean silhouette
        ring_stack = [r_skirt, r_lip]

    for k in range(len(ring_stack) - 1):
        ra = ring_stack[k]
        rb = ring_stack[k + 1]
        for i in range(m):
            j = (i + 1) % m
            bm.faces.new((ra[i], ra[j], rb[j], rb[i]))

    # Cap top dome
    top_r = ring_stack[-1]
    for i in range(m):
        j = (i + 1) % m
        bm.faces.new((top_r[i], top_r[j], crown_v))


def _finalize_mesh_object(
    name: str,
    bm: bmesh.BMesh,
    material: bpy.types.Material,
    *,
    smooth: bool,
    units_per_tile: float,
    uv_offset: tuple[float, float] = (0.0, 0.0),
) -> bpy.types.Object:
    bmesh.ops.triangulate(bm, faces=list(bm.faces))
    bmesh.ops.recalc_face_normals(bm, faces=list(bm.faces))
    for face in bm.faces:
        face.smooth = smooth
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(material)
    prop_lib.apply_box_uv(obj, units_per_tile=units_per_tile, uv_offset=uv_offset)
    return obj


def _normalize_to_target_bounds(
    render_objs: Sequence[bpy.types.Object],
    *,
    target_size: tuple[float, float, float],
    target_min_z: float,
) -> tuple[Vector, Vector, Vector]:
    """Scale and center the assembled boulder cleanly to match the exact ET footprint & Z-skirt."""
    lo = Vector((float("inf"), float("inf"), float("inf")))
    hi = Vector((float("-inf"), float("-inf"), float("-inf")))
    for obj in render_objs:
        for v in obj.data.vertices:
            co = v.co
            lo.x = min(lo.x, co.x)
            lo.y = min(lo.y, co.y)
            lo.z = min(lo.z, co.z)
            hi.x = max(hi.x, co.x)
            hi.y = max(hi.y, co.y)
            hi.z = max(hi.z, co.z)

    cur_size = hi - lo
    sx = target_size[0] / max(1e-3, cur_size.x)
    sy = target_size[1] / max(1e-3, cur_size.y)
    sz = target_size[2] / max(1e-3, cur_size.z)
    scale_vec = Vector((sx, sy, sz))

    mid_x = (lo.x + hi.x) * 0.5
    mid_y = (lo.y + hi.y) * 0.5
    origin = Vector((mid_x, mid_y, lo.z))
    shift = Vector((0.0, 0.0, target_min_z))

    for obj in render_objs:
        mesh = obj.data
        for v in mesh.vertices:
            p = v.co
            v.co = Vector((
                (p.x - origin.x) * scale_vec.x + shift.x,
                (p.y - origin.y) * scale_vec.y + shift.y,
                (p.z - origin.z) * scale_vec.z + shift.z,
            ))
        mesh.update()

    return scale_vec, shift, origin


def _apply_norm_pt(p: Vector, scale_vec: Vector, shift: Vector, origin: Vector) -> Vector:
    return Vector((
        (p.x - origin.x) * scale_vec.x + shift.x,
        (p.y - origin.y) * scale_vec.y + shift.y,
        (p.z - origin.z) * scale_vec.z + shift.z,
    ))


def _build_collision_points(
    lobes: Sequence[dict],
    scale_vec: Vector,
    shift: Vector,
    origin: Vector,
) -> list[tuple[float, float, float]]:
    """Select <= 24 tight convex envelope points wrapping the boulder silhouette."""
    pts: list[Vector] = []

    # 1. Base footprint octagon at Z = -8u
    base_candidates: list[Vector] = []
    for lb in lobes:
        for p in lb["all_rings"][0]:
            base_candidates.append(_apply_norm_pt(p, scale_vec, shift, origin))
    for k in range(8):
        ang = (2.0 * math.pi * k) / 8.0
        d = Vector((math.cos(ang), math.sin(ang), 0.0))
        best = max(base_candidates, key=lambda v: v.x * d.x + v.y * d.y)
        pts.append(Vector((best.x * 0.96, best.y * 0.96, -8.0)))

    # 2. Mid-body wide perimeter (8 directional extremes)
    mid_candidates: list[Vector] = []
    for lb in lobes:
        for r_idx in (1, 2):
            if r_idx < len(lb["all_rings"]):
                for p in lb["all_rings"][r_idx]:
                    mid_candidates.append(_apply_norm_pt(p, scale_vec, shift, origin))
    for k in range(8):
        ang = (2.0 * math.pi * k) / 8.0 + math.pi / 8.0
        d = Vector((math.cos(ang), math.sin(ang), 0.0))
        best = max(mid_candidates, key=lambda v: v.x * d.x + v.y * d.y)
        pts.append(Vector((best.x * 0.96, best.y * 0.96, best.z)))

    # 3. Upper shoulder & summit cap extremes (6 directional + 1 peak = 23 total points <= 28!)
    top_candidates: list[Vector] = []
    for lb in lobes:
        for p in lb["top_ring"]:
            q = _apply_norm_pt(p, scale_vec, shift, origin)
            top_candidates.append(Vector((q.x, q.y, q.z + 3.5)))
        qc = _apply_norm_pt(lb["top_crown"], scale_vec, shift, origin)
        top_candidates.append(Vector((qc.x, qc.y, qc.z + 4.5)))

    for k in range(6):
        ang = (2.0 * math.pi * k) / 6.0
        d = Vector((math.cos(ang), math.sin(ang), 0.55))
        best = max(top_candidates, key=lambda v: v.dot(d))
        pts.append(Vector((best.x * 0.96, best.y * 0.96, best.z)))

    peak = max(top_candidates, key=lambda v: v.z)
    pts.append(Vector((peak.x, peak.y, min(136.0, peak.z))))

    return [(p.x, p.y, p.z) for p in pts]


def build_geometry(preview_manifest: dict[str, dict], *, lod1: bool = False) -> None:
    prop_lib.reset_scene()

    # Stock/HD VFS-referenced materials ONLY (zero embedded images in exported GLBs)
    m_rock = prop_lib.make_vfs_material(
        "models/mapobjects/rocks_sd/rock_temperate2_big",
        fallback_srgb=(0.249, 0.2316, 0.1905),
        roughness=0.92,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_moss = prop_lib.make_vfs_material(
        "textures/temperate_sd/grass_dense1",
        fallback_srgb=(0.1234, 0.1308, 0.0425),
        roughness=0.94,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )

    bm_rock = bmesh.new()
    bm_moss = bmesh.new()

    z_base = -8.0

    # Ring profiles: (t_z, scale_xy, shift_x, shift_y)
    # Broad planted base (0.91-0.94) -> wide angular mid-waist -> stratified upper shoulder -> flat-ish top shelf
    if not lod1:
        crown_rings = [
            (0.00, 0.93, 0.0, 0.0),
            (0.24, 1.05, 1.5, -2.5),
            (0.56, 0.95, 0.5, 1.5),
            (0.84, 0.80, -2.5, 3.5),
            (1.00, 0.68, -3.5, 4.5),
        ]
        shoulder_rings = [
            (0.00, 0.92, 0.0, 0.0),
            (0.32, 1.05, -2.5, -1.5),
            (0.72, 0.92, -0.5, 1.0),
            (1.00, 0.74, 1.5, 1.5),
        ]
        buttress_rings = [
            (0.00, 0.91, 0.0, 0.0),
            (0.34, 1.04, 2.5, 0.0),
            (0.74, 0.89, 1.0, 1.0),
            (1.00, 0.70, -1.5, 1.5),
        ]
        step_rings = [
            (0.00, 0.92, 0.0, 0.0),
            (0.46, 1.04, 1.5, -1.5),
            (1.00, 0.76, 0.0, 1.0),
        ]
        spur_rings = [
            (0.00, 0.91, 0.0, 0.0),
            (0.48, 1.03, -1.5, 1.5),
            (1.00, 0.72, 1.0, -1.0),
        ]
        segs = (8, 7, 7, 6, 6)
    else:
        # Lean 3-lobe LOD1 shell targeting ~135-165 tris total (zero col_*)
        crown_rings = [
            (0.00, 0.93, 0.0, 0.0),
            (0.42, 1.04, 1.0, 0.0),
            (1.00, 0.68, -3.0, 4.0),
        ]
        shoulder_rings = [
            (0.00, 0.92, 0.0, 0.0),
            (0.45, 1.04, -2.0, -1.0),
            (1.00, 0.74, 1.5, 1.5),
        ]
        buttress_rings = [
            (0.00, 0.91, 0.0, 0.0),
            (0.46, 1.03, 2.0, 0.0),
            (1.00, 0.70, -1.5, 1.5),
        ]
        segs = (6, 5, 5)

    # Tighter unified monolithic overlap matching reference.png (one massive terraced boulder!)
    # 1. Main Upper Crown Lobe (tallest central-back granite mass)
    lobe_crown = _add_faceted_rock_lobe(
        bm_rock,
        center_xy=(-4.0, 14.0),
        rx=84.0,
        ry=76.0,
        z_base=z_base,
        z_top=124.0,
        top_tilt=(-0.10, -0.07),
        segments=segs[0],
        ring_specs=crown_rings,
        seed=11,
        chisel=0.14,
        yaw_deg=14.0,
    )

    # 2. Broad Mid-Left / Front-West Terraced Shoulder Lobe
    lobe_shoulder = _add_faceted_rock_lobe(
        bm_rock,
        center_xy=(-38.0, -28.0),
        rx=68.0,
        ry=60.0,
        z_base=z_base,
        z_top=86.0,
        top_tilt=(0.07, -0.12),
        segments=segs[1],
        ring_specs=shoulder_rings,
        seed=23,
        chisel=0.15,
        yaw_deg=-22.0,
    )

    # 3. Mid-Right / East Flank Buttress Lobe
    lobe_buttress = _add_faceted_rock_lobe(
        bm_rock,
        center_xy=(46.0, 8.0),
        rx=56.0,
        ry=56.0,
        z_base=z_base,
        z_top=76.0,
        top_tilt=(-0.15, -0.05),
        segments=segs[2],
        ring_specs=buttress_rings,
        seed=37,
        chisel=0.14,
        yaw_deg=28.0,
    )

    lobes = [lobe_crown, lobe_shoulder, lobe_buttress]

    if not lod1:
        # 4. Lower Front-Right Step Outcrop Lobe (tucked cleanly into front-right crevice)
        lobe_step = _add_faceted_rock_lobe(
            bm_rock,
            center_xy=(30.0, -44.0),
            rx=46.0,
            ry=42.0,
            z_base=z_base,
            z_top=52.0,
            top_tilt=(-0.05, -0.12),
            segments=segs[3],
            ring_specs=step_rings,
            seed=53,
            chisel=0.13,
            yaw_deg=-12.0,
        )

        # 5. Rear-West Granite Flank Spur (fills out back-west silhouette cleanly)
        lobe_spur = _add_faceted_rock_lobe(
            bm_rock,
            center_xy=(-44.0, 36.0),
            rx=46.0,
            ry=42.0,
            z_base=z_base,
            z_top=64.0,
            top_tilt=(0.12, 0.08),
            segments=segs[4],
            ring_specs=spur_rings,
            seed=71,
            chisel=0.13,
            yaw_deg=35.0,
        )
        lobes.extend([lobe_step, lobe_spur])

    # Sculpt organic slope-hugging mossy turf cap pads onto the upper terraces (zero Z-fighting)
    _add_moss_cap(
        bm_moss,
        lobe_crown,
        thickness=5.4,
        drape_frac=0.44,
        clearance=2.0,
        seed=101,
        lod1=lod1,
    )
    _add_moss_cap(
        bm_moss,
        lobe_shoulder,
        thickness=4.8,
        drape_frac=0.42,
        clearance=1.9,
        seed=202,
        lod1=lod1,
    )
    _add_moss_cap(
        bm_moss,
        lobe_buttress,
        thickness=4.2,
        drape_frac=0.40,
        clearance=1.8,
        seed=303,
        lod1=lod1,
    )
    if not lod1:
        _add_moss_cap(
            bm_moss,
            lobe_step,
            thickness=3.8,
            drape_frac=0.38,
            clearance=1.7,
            seed=404,
            lod1=False,
        )

    # Finalize into exactly 2 merged render primitives (rock + moss)
    rock_obj = _finalize_mesh_object(
        "rock_body" if not lod1 else "rock_body_lod1",
        bm_rock,
        m_rock,
        smooth=False,  # crisp faceted granite shading
        units_per_tile=128.0,
        uv_offset=(0.12, 0.08),
    )
    moss_obj = _finalize_mesh_object(
        "moss_caps" if not lod1 else "moss_caps_lod1",
        bm_moss,
        m_moss,
        smooth=True,  # velvety organic moss shading contrasting with angular rock
        units_per_tile=96.0,
        uv_offset=(0.25, 0.15),
    )

    # Normalize overall footprint & height cleanly to exact target dimensions:
    # 224 x 208 x 144u, base skirt sunk to Z = -8u (top peak at Z = +136u).
    scale_vec, shift, origin = _normalize_to_target_bounds(
        [rock_obj, moss_obj],
        target_size=(224.0, 208.0, 144.0),
        target_min_z=-8.0,
    )
    # Re-project UVs after final scaling so texel density is exact in world ET units
    prop_lib.apply_box_uv(rock_obj, units_per_tile=128.0, uv_offset=(0.12, 0.08))
    prop_lib.apply_box_uv(moss_obj, units_per_tile=96.0, uv_offset=(0.25, 0.15))

    if not lod1:
        # 1 tight convex collision hull `col_rubble_mossy` (<= 28 verts)
        col_pts = _build_collision_points(lobes, scale_vec, shift, origin)
        prop_lib.add_col_hull("mossy", col_pts, surface="rubble")


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # Build LOD0, render verification sheet while preview textures are attached, then export GLB
    build_geometry(preview_manifest, lod1=False)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(PROP_DIR / "preview.png", panel_size=384, samples=16)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    # Build and export LOD1 (zero collision nodes)
    build_geometry(preview_manifest, lod1=True)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
