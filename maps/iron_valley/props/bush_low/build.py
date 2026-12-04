#!/usr/bin/env python3
"""Blender Python generator for the Iron Valley prop `bush_low`.

Low temperate European meadow grass-tuft / scrub fern bush (96x96x56u, Z=0 grounded):
- NON-SOLID (`solid = false`), ZERO `col_*` collision nodes in both LOD0 and LOD1.
- Uses ONLY stock/HD VFS-referenced material `models/mapobjects/plants_sd/grass_green1`
  (`alpha_mode="MASK"`, `double_sided=True`), zero embedded images in exported GLBs.
- Verified UV orientation on both stock (`pak0.pk3`) and HD (`z_etgold_hd_v1.pk3`) textures:
  stems anchor at Blender `V = 0.0` (bottom), blade tips reach `V ≈ 0.87` across `U ≈ 0.11..0.76`.
  Cards map `U ∈ [0.06, 0.84]` (flipped on alternating cards) and `V ∈ [0.0, 0.91]` so every
  card tightly frames the visible blades with safe transparent margins and zero clipping.
- LOD0: 18 gracefully curved & cupped outward-splayed grass/fern cards arranged in 4 overlapping
  layers (2 inner cross base-fill cards, 4 tall crown cards, 5 mid-ring splayed cards, 7 low
  wide-splayed outer skirt cards) merged into 1 render primitive (216 tris).
- LOD1: 5 curved crossed & splayed tuft cards preserving the full silhouette and elevated-view
  coverage (60 tris, ~27.8% of LOD0, zero `col_*` nodes).

Usage:
    blender --background --python maps/iron_valley/props/bush_low/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/bush_low/textures.json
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

# Safe UV bounds tightly framing `models/mapobjects/plants_sd/grass_green1`
# (opaque pixels on both stock & HD sit in U=[0.113..0.756], Blender V=[0.001..0.867])
UV_U_MIN = 0.06
UV_U_MAX = 0.84
UV_V_MIN = 0.00
UV_V_MAX = 0.91


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def _add_curved_grass_card(
    bm: bmesh.BMesh,
    *,
    base_xy: tuple[float, float],
    azimuth_deg: float,
    yaw_offset_deg: float = 0.0,
    width: float,
    height: float,
    tilt_deg: float,
    arch_out: float,
    cup_depth: float,
    flip_u: bool = False,
    nx: int = 2,
    nz: int = 3,
    base_z: float = 0.0,
) -> None:
    """Append a double-curved, outward-arching foliage card into `bm`.

    Face winding is explicitly oriented so every card's geometric normal points outward/upward
    (`tan_dir x up = +out_dir`), avoiding inconsistent normal flips on open double-sided sheets.
    """
    uv_layer = bm.loops.layers.uv.verify()

    ang = math.radians(azimuth_deg + yaw_offset_deg)
    out_dir = Vector((math.cos(ang), math.sin(ang), 0.0))
    tan_dir = Vector((-math.sin(ang), math.cos(ang), 0.0))
    tilt = math.radians(tilt_deg)
    sin_t = math.sin(tilt)
    cos_t = math.cos(tilt)

    bx, by = base_xy
    grid: list[list[bmesh.types.BMVert]] = []

    for iz in range(nz + 1):
        tv = iz / nz  # 0 at stem base (V=0), 1 at grass tips (V=UV_V_MAX)
        # Longitudinal fountain arch: rises steeply near base, bends gracefully outward near tips
        s_len = height * tv
        radial_r = s_len * sin_t + arch_out * (tv ** 1.85)
        # Subtle tip droop so blades curve over naturally like meadow grass / fern fronds
        z_droop = arch_out * 0.34 * (tv ** 2.6)
        z_val = max(0.0, base_z + s_len * cos_t - z_droop)

        # Gently broaden from clustered base stems toward lush mid-height fan
        width_scale = 0.72 + 0.28 * math.sin(tv * math.pi * 0.65)
        half_w = 0.5 * width * width_scale

        row: list[bmesh.types.BMVert] = []
        for ix in range(nx + 1):
            tu = ix / nx  # 0..1 across card width
            sx = (tu - 0.5) * 2.0  # -1..+1
            # Transverse parabolic cup so card stays volumetric even at oblique/edge angles
            cup = -cup_depth * (sx * sx) * (0.25 + 0.75 * tv)
            z_edge = -0.14 * abs(cup_depth) * (sx * sx) * tv
            z_pt = max(0.0, z_val + z_edge)

            co = (
                Vector((bx, by, 0.0))
                + out_dir * (radial_r + cup)
                + tan_dir * (sx * half_w)
                + Vector((0.0, 0.0, z_pt))
            )
            row.append(bm.verts.new(co))
        grid.append(row)

    u_lo = UV_U_MAX if flip_u else UV_U_MIN
    u_hi = UV_U_MIN if flip_u else UV_U_MAX

    for iz in range(nz):
        tv0 = iz / nz
        tv1 = (iz + 1) / nz
        v0 = UV_V_MIN + (UV_V_MAX - UV_V_MIN) * tv0
        v1 = UV_V_MIN + (UV_V_MAX - UV_V_MIN) * tv1
        for ix in range(nx):
            tu0 = ix / nx
            tu1 = (ix + 1) / nx
            u0 = u_lo + (u_hi - u_lo) * tu0
            u1 = u_lo + (u_hi - u_lo) * tu1

            f = bm.faces.new((grid[iz][ix], grid[iz][ix + 1], grid[iz + 1][ix + 1], grid[iz + 1][ix]))
            f.loops[0][uv_layer].uv = (u0, v0)
            f.loops[1][uv_layer].uv = (u1, v0)
            f.loops[2][uv_layer].uv = (u1, v1)
            f.loops[3][uv_layer].uv = (u0, v1)


def _finalize_foliage_mesh(
    name: str,
    bm: bmesh.BMesh,
    material: bpy.types.Material,
) -> bpy.types.Object:
    """Convert foliage BMesh to a single smooth-shaded mesh object preserving outward card normals."""
    # Do NOT call `recalc_face_normals` on open double-sided foliage sheets (it flips disconnected cards).
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()

    # Smooth shading across curved strips with gentle upward bias (always aligned with face normal)
    mesh.polygons.foreach_set("use_smooth", [True] * len(mesh.polygons))
    mesh.update()

    blended_normals: list[tuple[float, float, float]] = []
    for poly in mesh.polygons:
        fn = Vector(poly.normal)
        for loop_idx in poly.loop_indices:
            v = mesh.vertices[mesh.loops[loop_idx].vertex_index]
            vn = Vector(v.normal)
            dome = Vector((v.co.x * 0.55, v.co.y * 0.55, max(0.0, v.co.z) + 34.0)).normalized()
            # Keep dome normal strictly in the same hemisphere as the face normal to avoid dark back-terminators
            if dome.dot(fn) < 0.0:
                dome = -dome
            n = (vn * 0.65 + dome * 0.35).normalized()
            blended_normals.append((n.x, n.y, n.z))
    if blended_normals:
        mesh.normals_split_custom_set(blended_normals)

    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(material)
    return obj


def _build_lod0_cards(bm: bmesh.BMesh) -> None:
    """Build 18 overlapping curved/splayed grass-fern tuft cards (~96x96x56u, grounded at Z=0)."""
    # Layer 1: 2 dense inner cross-core cards right through the root crown (eliminates top-down center gap)
    inner_cross_specs = [
        # (az_deg, r_base, yaw_off, width, height, tilt_deg, arch_out, cup, flip_u)
        (32.0, 1.0, 0.0, 54.0, 56.5, 12.0, 6.5, 4.5, False),
        (122.0, 1.0, 0.0, 54.0, 55.5, 13.0, 6.5, 4.5, True),
    ]
    # Layer 2: 4 tall crown clump cards (upright fountain arch reaching Z ≈ 56u)
    crown_specs = [
        (68.0, 4.5, 15.0, 49.0, 60.8, 14.0, 8.5, 4.8, False),
        (158.0, 5.0, -16.0, 50.0, 59.2, 15.0, 9.0, 4.8, True),
        (248.0, 4.4, 17.0, 48.0, 58.6, 14.0, 8.5, 4.6, False),
        (338.0, 5.2, -14.0, 49.0, 60.2, 15.0, 9.0, 4.8, True),
    ]
    # Layer 3: 5 mid-ring lush splayed clumps (thick bushy body & oblique fill)
    mid_specs = [
        (12.0, 9.2, -22.0, 53.0, 50.0, 31.0, 11.0, 5.8, True),
        (84.0, 9.8, 20.0, 54.0, 48.5, 33.0, 11.5, 6.0, False),
        (156.0, 9.4, -19.0, 52.0, 50.5, 30.0, 11.0, 5.6, True),
        (228.0, 9.6, 23.0, 54.0, 49.0, 34.0, 11.5, 6.0, False),
        (300.0, 9.0, -21.0, 53.0, 49.5, 32.0, 11.2, 5.8, True),
    ]
    # Layer 4: 7 outer sprawling skirt tufts (broader multi-tuft base & low splay hitting ~96x96u bounds)
    outer_specs = [
        (38.0, 13.0, 12.0, 52.0, 37.5, 49.0, 9.5, 6.5, False),
        (89.0, 13.6, -14.0, 53.0, 36.8, 51.0, 9.8, 6.6, True),
        (141.0, 12.8, 15.0, 52.0, 38.0, 48.0, 9.2, 6.4, False),
        (192.0, 13.4, -13.0, 53.0, 36.5, 52.0, 9.8, 6.6, True),
        (244.0, 13.0, 14.0, 52.0, 37.5, 50.0, 9.5, 6.5, False),
        (295.0, 13.5, -12.0, 52.0, 37.0, 51.0, 9.6, 6.5, True),
        (347.0, 12.8, 13.0, 53.0, 37.2, 49.0, 9.4, 6.5, False),
    ]

    for az, r_base, yaw, w, h, tilt, arch, cup, flip in (
        inner_cross_specs + crown_specs + mid_specs + outer_specs
    ):
        rad = math.radians(az)
        _add_curved_grass_card(
            bm,
            base_xy=(r_base * math.cos(rad), r_base * math.sin(rad)),
            azimuth_deg=az,
            yaw_offset_deg=yaw,
            width=w,
            height=h,
            tilt_deg=tilt,
            arch_out=arch,
            cup_depth=cup,
            flip_u=flip,
            nx=2,
            nz=3,
        )


def _build_lod1_cards(bm: bmesh.BMesh) -> None:
    """Build 5 simplified crossed/splayed tuft cards (~27.8% of LOD0 tris, zero col_*)."""
    lod1_specs = [
        # 2 tall crossed core cards preserving crown height (~56u)
        (28.0, 0.5, 0.0, 58.0, 59.2, 12.0, 7.0, 4.8, False),
        (118.0, 0.5, 0.0, 58.0, 58.2, 12.0, 7.0, 4.8, True),
        # 3 wide-splayed outer skirt cards at 120° intervals preserving full ~96x96u footprint
        (64.0, 12.0, 0.0, 55.0, 38.0, 50.0, 9.8, 6.5, False),
        (184.0, 12.0, 0.0, 55.0, 38.0, 50.0, 9.8, 6.5, True),
        (304.0, 12.0, 0.0, 55.0, 38.0, 50.0, 9.8, 6.5, False),
    ]
    for az, r_base, yaw, w, h, tilt, arch, cup, flip in lod1_specs:
        rad = math.radians(az)
        _add_curved_grass_card(
            bm,
            base_xy=(r_base * math.cos(rad), r_base * math.sin(rad)),
            azimuth_deg=az,
            yaw_offset_deg=yaw,
            width=w,
            height=h,
            tilt_deg=tilt,
            arch_out=arch,
            cup_depth=cup,
            flip_u=flip,
            nx=2,
            nz=3,
        )


def _patch_glb_alpha_mask(glb_path: Path, cutoff: float = 0.5) -> None:
    """Ensure VFS-referenced alpha-cutout material keeps glTF `alphaMode: MASK` after texture strip.

    Blender 4.2+/5.x omits `alphaMode: MASK` when `strip_preview_only_textures()` disconnects
    the preview image from the BSDF Alpha socket. Patching the JSON chunk preserves the exact
    `GlbAlphaMode::Mask` metadata read by `etgold-models` and `etgold-modkit`.
    """
    raw = glb_path.read_bytes()
    magic, version, total_len = struct.unpack_from("<4sII", raw, 0)
    if magic != b"glTF" or version != 2:
        raise ValueError(f"Unexpected GLB header in {glb_path}")
    json_len, json_type = struct.unpack_from("<I4s", raw, 12)
    if json_type != b"JSON":
        raise ValueError(f"Expected JSON chunk first in {glb_path}")

    gltf = json.loads(raw[20 : 20 + json_len].decode("utf-8"))
    for mat in gltf.get("materials", []):
        mat["alphaMode"] = "MASK"
        mat["alphaCutoff"] = float(cutoff)
        mat["doubleSided"] = True

    json_bytes = json.dumps(gltf, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
    pad = (-len(json_bytes)) % 4
    if pad:
        json_bytes += b" " * pad

    rest = raw[20 + json_len :]
    new_total = 12 + 8 + len(json_bytes) + len(rest)
    out = struct.pack("<4sII", magic, version, new_total) + struct.pack("<I4s", len(json_bytes), b"JSON") + json_bytes + rest
    glb_path.write_bytes(out)


def build_geometry(preview_manifest: dict[str, dict], *, lod1: bool = False) -> None:
    prop_lib.reset_scene()

    # Stock/HD VFS-referenced alpha-masked double-sided foliage material
    m_grass = prop_lib.make_vfs_material(
        "models/mapobjects/plants_sd/grass_green1",
        fallback_srgb=(0.28, 0.33, 0.10),
        roughness=0.90,
        metallic=0.0,
        alpha_mode="MASK",
        double_sided=True,
        preview_manifest=preview_manifest,
    )

    bm = bmesh.new()
    if lod1:
        _build_lod1_cards(bm)
        _finalize_foliage_mesh("bush_low_foliage_lod1", bm, m_grass)
    else:
        _build_lod0_cards(bm)
        fol_obj = _finalize_foliage_mesh("bush_low_foliage", bm, m_grass)
        prop_lib.apply_foliage_sway_weights(
            fol_obj,
            z_min=0.0,
            z_max=56.0,
            radius_min=0.0,
            radius_max=0.0,
            power=1.5,
            max_weight=1.0,
        )

    # NON-SOLID prop (`solid = false`): ZERO col_* collision nodes!


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # Build LOD0, render 2x2 verification sheet with preview textures, then export stripped GLB
    build_geometry(preview_manifest, lod1=False)
    if not args.skip_preview:
        # Increase Cycles transparent bounces so 18 overlapping alpha-masked cards never clip to black
        bpy.context.scene.cycles.transparent_max_bounces = 32
        prop_lib.render_preview_sheet(
            PROP_DIR / "preview.png",
            panel_size=384,
            samples=16,
            show_collision_panel=False,
        )
    lod0_path = prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)
    _patch_glb_alpha_mask(lod0_path, cutoff=0.5)

    # Build and export LOD1 (zero collision nodes)
    build_geometry(preview_manifest, lod1=True)
    lod1_path = prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)
    _patch_glb_alpha_mask(lod1_path, cutoff=0.5)


if __name__ == "__main__":
    main()
