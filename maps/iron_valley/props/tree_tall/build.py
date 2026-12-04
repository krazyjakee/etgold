#!/usr/bin/env python3
"""Deterministic Blender Python builder for Iron Valley prop `tree_tall`.

Tall Central European mountain spruce / pine conifer matching Iron Valley
Radar Hill and alpine valley slopes (`210x210x460u`, id Tech 3 Z-up).

Usage:
    blender --background --python maps/iron_valley/props/tree_tall/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/tree_tall/textures.json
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

PROP_NAME = PROP_DIR.name

VFS_TRUNK = "models/mapobjects/tree_temperate_sd/trunk_temperate"
VFS_LEAVES = "models/mapobjects/tree_temperate_sd/leaves_temperate2"

FALLBACK_TRUNK_SRGB = (0.1179, 0.0993, 0.0761)
FALLBACK_LEAVES_SRGB = (0.0999, 0.1085, 0.0693)

# Clean UV crop of `leaves_temperate2` (skips the narrow bare stem at v < 0.09
# and empty top margin at v > 0.97 so lush dark-green needles meet the trunk cleanly)
LEAF_U_MIN = 0.04
LEAF_U_MAX = 0.96
LEAF_V_MIN = 0.09
LEAF_V_MAX = 0.97


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def _deterministic_jitter(seed: int) -> float:
    """Deterministic pseudo-random value in [-1.0, 1.0]."""
    val = math.sin(seed * 12.9898 + 78.233) * 43758.5453
    frac = val - math.floor(val)
    return frac * 2.0 - 1.0


def _trunk_center_offset(z: float) -> tuple[float, float]:
    """Subtle organic trunk sway so the conifer reads naturally without leaning off-center."""
    if z <= 0.0:
        return (0.0, 0.0)
    t = max(0.0, min(1.0, z / 410.0))
    dx = 1.5 * math.sin(t * math.pi * 1.15) * (1.0 - 0.35 * t)
    dy = 1.0 * math.sin(t * math.pi * 0.85 + 0.6) * (1.0 - 0.35 * t)
    return (dx, dy)


def _trunk_radius_at_z(z: float) -> float:
    """Interpolated trunk radius profile (smooth root flare to slender 2.8u tip at Z=410u)."""
    knots = [
        (-12.0, 17.5),
        (0.0, 15.0),
        (16.0, 13.4),
        (42.0, 12.2),
        (90.0, 11.1),
        (165.0, 9.4),
        (245.0, 7.4),
        (330.0, 5.1),
        (410.0, 2.8),
    ]
    if z <= knots[0][0]:
        return knots[0][1]
    if z >= knots[-1][0]:
        return knots[-1][1]
    for i in range(len(knots) - 1):
        z0, r0 = knots[i]
        z1, r1 = knots[i + 1]
        if z0 <= z <= z1:
            t = (z - z0) / (z1 - z0)
            return r0 + (r1 - r0) * t
    return 2.8


def _link_mesh(name: str, bm: bmesh.BMesh, material: bpy.types.Material, *, smooth: bool = False) -> bpy.types.Object:
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    if smooth:
        for poly in mesh.polygons:
            poly.use_smooth = True
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(material)
    return obj


def _ensure_glb_alpha_mask(glb_path: Path, material_name: str, cutoff: float = 0.5) -> None:
    """Ensure stripped VFS foliage material still declares glTF `alphaMode: MASK` & `doubleSided: true`."""
    raw = glb_path.read_bytes()
    magic, version, _total_len = struct.unpack_from("<4sII", raw, 0)
    if magic != b"glTF" or version != 2:
        return
    json_len, json_type = struct.unpack_from("<I4s", raw, 12)
    if json_type != b"JSON":
        return
    gltf = json.loads(raw[20 : 20 + json_len].decode("utf-8"))
    rest = raw[20 + json_len :]

    changed = False
    for mat in gltf.get("materials", []):
        if mat.get("name") == material_name:
            if mat.get("alphaMode") != "MASK":
                mat["alphaMode"] = "MASK"
                changed = True
            if mat.get("alphaCutoff") != cutoff:
                mat["alphaCutoff"] = cutoff
                changed = True
            if not mat.get("doubleSided"):
                mat["doubleSided"] = True
                changed = True

    if not changed:
        return

    new_json = json.dumps(gltf, separators=(",", ":")).encode("utf-8")
    pad = (4 - (len(new_json) % 4)) % 4
    new_json += b" " * pad
    new_total = 12 + 8 + len(new_json) + len(rest)
    out = struct.pack("<4sII", b"glTF", 2, new_total) + struct.pack("<I4s", len(new_json), b"JSON") + new_json + rest
    glb_path.write_bytes(out)


def build_trunk(material: bpy.types.Material, *, lod1: bool = False) -> bpy.types.Object:
    """Build a tapered, subtly root-flared 3D bark trunk with clean cylindrical UVs."""
    bm = bmesh.new()
    uv_layer = bm.loops.layers.uv.verify()

    if lod1:
        z_levels = [-12.0, 0.0, 42.0, 145.0, 280.0, 410.0]
        segments = 6
        flute_amp = 0.0
    else:
        z_levels = [-12.0, 0.0, 16.0, 42.0, 90.0, 165.0, 245.0, 330.0, 410.0]
        segments = 10
        flute_amp = 1.0

    rings: list[list[bmesh.types.BMVert]] = []
    for r_idx, z in enumerate(z_levels):
        cx, cy = _trunk_center_offset(z)
        base_r = _trunk_radius_at_z(z)
        # Smooth root buttress fluting fading out cleanly by Z=38u
        root_weight = max(0.0, 1.0 - max(0.0, z + 12.0) / 50.0) * flute_amp
        ring: list[bmesh.types.BMVert] = []
        for s in range(segments):
            ang = (2.0 * math.pi * s) / segments
            flute = 1.0 + 0.10 * root_weight * math.cos(5.0 * ang + 0.4)
            wobble = 1.0 + (0.025 * _deterministic_jitter(r_idx * 31 + s * 7) if not lod1 else 0.0)
            rad = base_r * flute * wobble
            v = bm.verts.new((cx + rad * math.cos(ang), cy + rad * math.sin(ang), z))
            ring.append(v)
        rings.append(ring)

    u_tiles = 2.0
    v_scale = 1.0 / 96.0

    for r_idx in range(len(rings) - 1):
        ring0 = rings[r_idx]
        ring1 = rings[r_idx + 1]
        z0 = z_levels[r_idx]
        z1 = z_levels[r_idx + 1]
        v0_uv = (z0 + 12.0) * v_scale
        v1_uv = (z1 + 12.0) * v_scale
        for s in range(segments):
            s_next = (s + 1) % segments
            u0 = (s / segments) * u_tiles
            u1 = ((s + 1) / segments) * u_tiles
            face = bm.faces.new((ring0[s], ring0[s_next], ring1[s_next], ring1[s]))
            uvs = [(u0, v0_uv), (u1, v0_uv), (u1, v1_uv), (u0, v1_uv)]
            for loop, uv in zip(face.loops, uvs):
                loop[uv_layer].uv = uv

    bot_face = bm.faces.new(list(reversed(rings[0])))
    for loop in bot_face.loops:
        co = loop.vert.co
        loop[uv_layer].uv = (0.5 + co.x / 64.0, 0.5 + co.y / 64.0)

    top_face = bm.faces.new(list(rings[-1]))
    for loop in top_face.loops:
        co = loop.vert.co
        loop[uv_layer].uv = (0.5 + co.x / 64.0, 0.5 + co.y / 64.0)

    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    obj_name = "tree_tall_trunk_lod1" if lod1 else "tree_tall_trunk"
    return _link_mesh(obj_name, bm, material, smooth=True)


def _add_bough_card(
    bm: bmesh.BMesh,
    uv_layer,
    *,
    origin: Vector,
    azimuth: float,
    length: float,
    max_width: float,
    droop_z: float,
    arch_z: float,
    roll_rad: float = 0.0,
    tip_curl_z: float = 0.0,
    segments_len: int = 3,
    v_min: float = LEAF_V_MIN,
    v_max: float = LEAF_V_MAX,
) -> None:
    """Append one curved, drooping, V-arched spruce bough card into `bm`.

    UV layout targets the lush foliage region of `leaves_temperate2`:
      - v = v_min at inner trunk attachment
      - v = v_max at outer drooping bough tip
      - u = LEAF_U_MIN..LEAF_U_MAX across bough width
    """
    fwd = Vector((math.cos(azimuth), math.sin(azimuth), 0.0))
    side = Vector((-math.sin(azimuth), math.cos(azimuth), 0.0))
    up = Vector((0.0, 0.0, 1.0))

    cos_r = math.cos(roll_rad)
    sin_r = math.sin(roll_rad)
    side_rolled = side * cos_r + up * sin_r
    up_rolled = -side * sin_r + up * cos_r

    def width_factor(t: float) -> float:
        if t <= 0.0:
            return 0.52
        if t < 0.42:
            k = t / 0.42
            return 0.52 + 0.48 * math.sin(k * math.pi * 0.5)
        k = (t - 0.42) / 0.58
        return 1.0 - 0.70 * (k ** 1.35)

    def z_profile(t: float) -> float:
        droop = -droop_z * (0.42 * t + 0.58 * (t ** 1.55))
        curl = tip_curl_z * (t ** 3.0)
        return droop + curl

    def arch_profile(t: float) -> float:
        return arch_z * math.sin(max(0.08, min(0.92, t)) * math.pi)

    rows: list[list[tuple[bmesh.types.BMVert, tuple[float, float]]]] = []
    u_fracs = [0.0, 0.5, 1.0]

    for i in range(segments_len + 1):
        t = i / segments_len
        dist = length * t
        dz = z_profile(t)
        half_w = 0.5 * max_width * width_factor(t)
        ridge = arch_profile(t)
        v_uv = v_min + (v_max - v_min) * t

        spine = origin + fwd * dist + up * dz
        row: list[tuple[bmesh.types.BMVert, tuple[float, float]]] = []
        for uf in u_fracs:
            s_off = (uf - 0.5) * 2.0  # -1, 0, +1
            edge_drop = ridge if s_off == 0.0 else -0.40 * ridge
            pt = spine + side_rolled * (s_off * half_w) + up_rolled * edge_drop
            u_uv = LEAF_U_MIN + (LEAF_U_MAX - LEAF_U_MIN) * uf
            v = bm.verts.new(pt)
            row.append((v, (u_uv, v_uv)))
        rows.append(row)

    for i in range(segments_len):
        for j in range(2):
            v00, uv00 = rows[i][j]
            v01, uv01 = rows[i][j + 1]
            v11, uv11 = rows[i + 1][j + 1]
            v10, uv10 = rows[i + 1][j]
            face = bm.faces.new((v00, v01, v11, v10))
            for loop, uv in zip(face.loops, (uv00, uv01, uv11, uv10)):
                loop[uv_layer].uv = uv


def _add_crown_spire_card(
    bm: bmesh.BMesh,
    uv_layer,
    *,
    center_xy: tuple[float, float],
    z_bot: float,
    z_top: float,
    width_bot: float,
    width_mid: float,
    width_top: float,
    azimuth: float,
    bow_offset: float = 0.0,
) -> None:
    """Append a vertical tapered crown spire card targeting the dense foliage UV region."""
    side = Vector((math.cos(azimuth), math.sin(azimuth), 0.0))
    perp = Vector((-math.sin(azimuth), math.cos(azimuth), 0.0))
    cx, cy = center_xy

    z_mid = z_bot + (z_top - z_bot) * 0.44
    levels = [
        (z_bot, width_bot, LEAF_V_MIN + 0.03, 0.0),
        (z_mid, width_mid, 0.52, bow_offset),
        (z_top, width_top, LEAF_V_MAX, 0.0),
    ]

    rows: list[list[tuple[bmesh.types.BMVert, tuple[float, float]]]] = []
    for z, w, v_uv, bow in levels:
        hw = w * 0.5
        p_l = Vector((cx, cy, z)) - side * hw + perp * bow
        p_r = Vector((cx, cy, z)) + side * hw + perp * bow
        vl = bm.verts.new(p_l)
        vr = bm.verts.new(p_r)
        rows.append([(vl, (LEAF_U_MIN + 0.02, v_uv)), (vr, (LEAF_U_MAX - 0.02, v_uv))])

    for i in range(len(rows) - 1):
        v00, uv00 = rows[i][0]
        v01, uv01 = rows[i][1]
        v11, uv11 = rows[i + 1][1]
        v10, uv10 = rows[i + 1][0]
        face = bm.faces.new((v00, v01, v11, v10))
        for loop, uv in zip(face.loops, (uv00, uv01, uv11, uv10)):
            loop[uv_layer].uv = uv


def build_foliage_lod0(material: bpy.types.Material) -> bpy.types.Object:
    """Build 6 lush shingled conifer bough tiers + inner filler collars + vertical crown spire."""
    bm = bmesh.new()
    uv_layer = bm.loops.layers.uv.verify()

    # 6 main conifer tiers with deep shingle overlap so the spruce canopy reads full and
    # continuous from Z=85u up to Z=460u (matching Iron Valley Radar Hill concept art).
    # Tuple: (z_attach, n_boughs, length, max_width, droop_z, arch_z, tip_curl, az_offset_deg)
    tiers = [
        # Tier 1: widest lower skirt, tips sweep to Z ~ 84u, outer radius ~ 104u
        (158.0, 7, 102.0, 88.0, 74.0, 16.0, 8.0, 10.0),
        # Tier 2: broad lower-mid boughs, tips sweep to Z ~ 138u, radius ~ 91u
        (210.0, 7, 89.0, 80.0, 70.0, 15.0, 7.0, 36.0),
        # Tier 3: mid boughs, tips sweep to Z ~ 196u, radius ~ 76u
        (260.0, 7, 75.0, 70.0, 62.0, 14.0, 5.5, 14.0),
        # Tier 4: upper-mid boughs, tips sweep to Z ~ 252u, radius ~ 62u
        (308.0, 6, 62.0, 60.0, 54.0, 12.5, 4.5, 42.0),
        # Tier 5: upper boughs, tips sweep to Z ~ 305u, radius ~ 49u
        (352.0, 6, 49.0, 50.0, 46.0, 11.0, 3.5, 18.0),
        # Tier 6: high crown collar boughs, tips sweep to Z ~ 354u, radius ~ 36u
        (392.0, 5, 36.0, 38.0, 38.0, 9.0, 2.0, 52.0),
    ]

    seed = 101
    for t_idx, (z_att, count, length, width, droop, arch, curl, az_off) in enumerate(tiers):
        cx, cy = _trunk_center_offset(z_att)
        r_trunk = _trunk_radius_at_z(z_att)
        # Primary outer boughs
        for i in range(count):
            seed += 17
            j_az = _deterministic_jitter(seed) * 0.09
            j_z = _deterministic_jitter(seed + 1) * 5.0
            j_len = 1.0 + _deterministic_jitter(seed + 2) * 0.05
            j_droop = 1.0 + _deterministic_jitter(seed + 3) * 0.07
            roll = _deterministic_jitter(seed + 4) * math.radians(10.0)

            az = math.radians(az_off) + (2.0 * math.pi * i) / count + j_az
            start_r = max(1.0, r_trunk * 0.30)
            origin = Vector((
                cx + start_r * math.cos(az),
                cy + start_r * math.sin(az),
                z_att + j_z,
            ))

            eff_len = length * j_len
            if t_idx == 0:
                eff_len = min(eff_len, 104.5 - start_r)

            _add_bough_card(
                bm,
                uv_layer,
                origin=origin,
                azimuth=az,
                length=eff_len,
                max_width=width,
                droop_z=droop * j_droop,
                arch_z=arch,
                roll_rad=roll,
                tip_curl_z=curl,
                segments_len=3,
            )

        # Steeper inner-skirt filler boughs tucked slightly higher and rotated half a step
        # so there are never bare horizontal gaps exposing the trunk between tiers.
        inner_count = max(4, count - 1)
        z_in = z_att + 22.0
        cx_i, cy_i = _trunk_center_offset(z_in)
        r_ti = _trunk_radius_at_z(z_in)
        for i in range(inner_count):
            seed += 13
            az = math.radians(az_off) + (2.0 * math.pi * (i + 0.5)) / inner_count + _deterministic_jitter(seed) * 0.08
            start_r = max(0.8, r_ti * 0.25)
            origin = Vector((
                cx_i + start_r * math.cos(az),
                cy_i + start_r * math.sin(az),
                z_in + _deterministic_jitter(seed + 1) * 3.5,
            ))
            _add_bough_card(
                bm,
                uv_layer,
                origin=origin,
                azimuth=az,
                length=length * 0.68,
                max_width=width * 0.78,
                droop_z=droop * 0.86,
                arch_z=arch * 0.85,
                roll_rad=_deterministic_jitter(seed + 2) * math.radians(12.0),
                tip_curl_z=0.0,
                segments_len=2,
            )

    # Upper crown collar tiers bridging Tier 6 seamlessly into the pointed spire tip
    upper_collars = [
        # (z_attach, count, length, width, droop, arch, az_off_deg)
        (418.0, 5, 20.0, 22.0, 26.0, 5.5, 20.0),
        (436.0, 4, 12.0, 14.0, 17.0, 3.5, 65.0),
    ]
    for z_c, count, length, width, droop, arch, az_off in upper_collars:
        cx_c, cy_c = _trunk_center_offset(z_c)
        for i in range(count):
            az = math.radians(az_off) + (2.0 * math.pi * i) / count
            origin = Vector((cx_c + 0.6 * math.cos(az), cy_c + 0.6 * math.sin(az), z_c + (i % 2) * 2.5))
            _add_bough_card(
                bm,
                uv_layer,
                origin=origin,
                azimuth=az,
                length=length,
                max_width=width,
                droop_z=droop,
                arch_z=arch,
                roll_rad=0.0,
                tip_curl_z=0.0,
                segments_len=2,
            )

    # Vertical crown spire cards (3 intersecting cards at 60 deg intervals, Z=394..460u)
    cx_top, cy_top = _trunk_center_offset(410.0)
    for i in range(3):
        az = math.radians(15.0 + i * 60.0)
        _add_crown_spire_card(
            bm,
            uv_layer,
            center_xy=(cx_top, cy_top),
            z_bot=394.0,
            z_top=460.0,
            width_bot=32.0,
            width_mid=17.0,
            width_top=2.5,
            azimuth=az,
            bow_offset=1.0 if i % 2 == 0 else -1.0,
        )

    return _link_mesh("tree_tall_foliage", bm, material, smooth=False)


def build_foliage_lod1(material: bpy.types.Material) -> bpy.types.Object:
    """Build simplified LOD1 foliage using the same shingled conifer bough tiers as LOD0.

    Matches LOD0's exact 6-tier spruce silhouette, bough droop, and foliage UV layout with
    1-segment bough cards (~18% of LOD0 tris) so LOD0 -> LOD1 transitions never snap to
    smooth geometric cones.
    """
    bm = bmesh.new()
    uv_layer = bm.loops.layers.uv.verify()

    # Same 6 tier heights and outer envelope as LOD0, slightly wider boughs to fill gaps cleanly
    # Tuple: (z_attach, n_boughs, length, max_width, droop_z, arch_z, tip_curl, az_offset_deg)
    lod1_tiers = [
        (158.0, 7, 102.0, 102.0, 74.0, 14.0, 6.0, 10.0),
        (210.0, 7, 89.0, 92.0, 70.0, 13.0, 5.0, 44.0),
        (260.0, 6, 75.0, 82.0, 62.0, 12.0, 4.0, 18.0),
        (308.0, 6, 62.0, 72.0, 54.0, 11.0, 3.0, 52.0),
        (352.0, 5, 49.0, 60.0, 46.0, 9.5, 2.5, 22.0),
        (392.0, 5, 36.0, 46.0, 38.0, 8.0, 1.5, 58.0),
    ]

    seed = 211
    for t_idx, (z_att, count, length, width, droop, arch, curl, az_off) in enumerate(lod1_tiers):
        cx, cy = _trunk_center_offset(z_att)
        r_trunk = _trunk_radius_at_z(z_att)
        for i in range(count):
            seed += 17
            az = math.radians(az_off) + (2.0 * math.pi * i) / count + _deterministic_jitter(seed) * 0.06
            start_r = max(1.0, r_trunk * 0.30)
            origin = Vector((
                cx + start_r * math.cos(az),
                cy + start_r * math.sin(az),
                z_att + _deterministic_jitter(seed + 1) * 3.0,
            ))
            eff_len = min(length, 104.5 - start_r) if t_idx == 0 else length
            _add_bough_card(
                bm,
                uv_layer,
                origin=origin,
                azimuth=az,
                length=eff_len,
                max_width=width,
                droop_z=droop,
                arch_z=arch,
                roll_rad=_deterministic_jitter(seed + 2) * math.radians(8.0),
                tip_curl_z=curl,
                segments_len=1,
            )

    # Upper crown collar bridging Tier 6 into the pointed spire tip
    cx_c, cy_c = _trunk_center_offset(422.0)
    for i in range(4):
        az = math.radians(24.0) + (2.0 * math.pi * i) / 4
        origin = Vector((cx_c + 0.6 * math.cos(az), cy_c + 0.6 * math.sin(az), 422.0))
        _add_bough_card(
            bm,
            uv_layer,
            origin=origin,
            azimuth=az,
            length=19.0,
            max_width=24.0,
            droop_z=24.0,
            arch_z=5.0,
            roll_rad=0.0,
            tip_curl_z=0.0,
            segments_len=1,
        )

    # Exact same 3 vertical crown spire cards (Z=394..460u) as LOD0
    cx_top, cy_top = _trunk_center_offset(410.0)
    for i in range(3):
        az = math.radians(15.0 + i * 60.0)
        _add_crown_spire_card(
            bm,
            uv_layer,
            center_xy=(cx_top, cy_top),
            z_bot=394.0,
            z_top=460.0,
            width_bot=32.0,
            width_mid=17.0,
            width_top=2.5,
            azimuth=az,
            bow_offset=0.0,
        )

    return _link_mesh("tree_tall_foliage_lod1", bm, material, smooth=False)


def build_collision() -> None:
    """Build single convex tapered 8-sided prism `col_wood_trunk` (Z=0..260u, R=13..7u)."""
    pts: list[tuple[float, float, float]] = []
    sides = 8
    z_bot, r_bot = 0.0, 13.0
    z_top, r_top = 260.0, 7.0
    cx_b, cy_b = _trunk_center_offset(z_bot)
    cx_t, cy_t = _trunk_center_offset(z_top)
    for i in range(sides):
        ang = (2.0 * math.pi * i) / sides
        pts.append((cx_b + r_bot * math.cos(ang), cy_b + r_bot * math.sin(ang), z_bot))
        pts.append((cx_t + r_top * math.cos(ang), cy_t + r_top * math.sin(ang), z_top))
    prop_lib.add_col_hull("trunk", pts, surface="wood")


def build_geometry(preview_manifest: dict[str, dict], *, lod1: bool = False) -> None:
    prop_lib.reset_scene()

    m_trunk = prop_lib.make_vfs_material(
        VFS_TRUNK,
        fallback_srgb=FALLBACK_TRUNK_SRGB,
        roughness=0.92,
        metallic=0.0,
        alpha_mode="OPAQUE",
        double_sided=False,
        preview_manifest=preview_manifest,
    )
    m_leaves = prop_lib.make_vfs_material(
        VFS_LEAVES,
        fallback_srgb=FALLBACK_LEAVES_SRGB,
        roughness=0.85,
        metallic=0.0,
        alpha_mode="MASK",
        double_sided=True,
        preview_manifest=preview_manifest,
    )

    build_trunk(m_trunk, lod1=lod1)
    if lod1:
        build_foliage_lod1(m_leaves)
    else:
        foliage_obj = build_foliage_lod0(m_leaves)
        prop_lib.apply_foliage_sway_weights(
            foliage_obj,
            z_min=75.0,
            z_max=460.0,
            radius_min=10.0,
            radius_max=105.0,
            power=1.4,
            max_weight=0.95,
        )
        build_collision()


def _add_lod1_core() -> None:
    """Dense far silhouette: an opaque dark conifer core cone inside the LOD1 bough tiers, so
    distant spruces read as solid tapered crowns instead of sparse flat whorls."""
    import blender_mesh_kit as kit

    mat = prop_lib.make_vfs_material(
        "textures/temperate_sd/grass_dense1", fallback_srgb=(0.123, 0.133, 0.045), roughness=0.95
    )
    core = kit.Acc("tree_tall_core_lod1", mat, units_per_tile=96.0)
    core.cyl((0.0, 0.0, 150.0), (0.0, 0.0, 430.0), 46.0, 6.0, seg=7)
    core.link()


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # Build LOD0, render 2x2 verification sheet with preview textures, then export stripped GLB
    build_geometry(preview_manifest, lod1=False)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(PROP_DIR / "preview.png", panel_size=384, samples=16)
    lod0_path = prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)
    _ensure_glb_alpha_mask(lod0_path, VFS_LEAVES, cutoff=0.5)

    # Build and export LOD1 (zero collision nodes)
    build_geometry(preview_manifest, lod1=True)
    _add_lod1_core()
    lod1_path = prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)
    _ensure_glb_alpha_mask(lod1_path, VFS_LEAVES, cutoff=0.5)


if __name__ == "__main__":
    main()
