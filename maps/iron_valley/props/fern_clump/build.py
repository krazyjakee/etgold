#!/usr/bin/env python3
"""Deterministic Blender Python build script for Iron Valley prop `fern_clump`.

Woodland & shaded-slope fern / bracken clump (~96x96x48u, Z=0 grounded, non-solid
with GPU wind sway). Uses 100% stock/HD VFS-referenced textures (`grassfoliage2`
and `grassfoliage3`) with zero copyrighted pixels embedded.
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

VFS_FROND = "models/foliage/grassfoliage2"
VFS_SHOOT = "models/foliage/grassfoliage3"
VFS_ALPHA_SET = {VFS_FROND, VFS_SHOOT}


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def _add_arched_card(
    bm: bmesh.BMesh,
    uv_layer,
    *,
    azimuth_deg: float,
    radius_offset: float,
    width: float,
    height: float,
    lean_out: float,
    droop: float,
    cup: float,
    u_min: float = 0.08,
    u_max: float = 0.985,
    v_min: float = 0.00,
    v_top: float = 0.98,
    flip_u: bool = False,
) -> None:
    """Append a 2x3-quad arched foliage card grounded at Z=0."""
    az = math.radians(azimuth_deg)
    ca, sa = math.cos(az), math.sin(az)
    out = Vector((ca, sa, 0.0))
    tan = Vector((-sa, ca, 0.0))
    base_center = out * radius_offset

    cols = [-0.5, 0.0, 0.5]
    rows = [0.0, 0.35, 0.72, 1.0]
    grid: list[list[bmesh.types.BMVert]] = []
    for r in rows:
        row_verts: list[bmesh.types.BMVert] = []
        arch_out = lean_out * (r**1.25)
        z = max(0.0, height * r - droop * (r**2.4))
        for c in cols:
            # Slight V-cup along midrib so fronds catch directional sun
            cup_z = abs(c) * cup * (0.3 + 0.7 * r)
            p = base_center + tan * (c * width) + out * arch_out + Vector((0.0, 0.0, z + cup_z))
            row_verts.append(bm.verts.new(p))
        grid.append(row_verts)

    u_lo, u_hi = (u_max, u_min) if flip_u else (u_min, u_max)
    for j in range(len(rows) - 1):
        v0 = v_min + (v_top - v_min) * rows[j]
        v1 = v_min + (v_top - v_min) * rows[j + 1]
        for i in range(len(cols) - 1):
            u0 = u_lo + (u_hi - u_lo) * (cols[i] + 0.5)
            u1 = u_lo + (u_hi - u_lo) * (cols[i + 1] + 0.5)
            f = bm.faces.new((grid[j][i], grid[j][i + 1], grid[j + 1][i + 1], grid[j + 1][i]))
            f.smooth = True
            uvs = [(u0, v0), (u1, v0), (u1, v1), (u0, v1)]
            for loop, uv in zip(f.loops, uvs):
                loop[uv_layer].uv = uv


def _finalize(name: str, bm: bmesh.BMesh, mat: bpy.types.Material) -> bpy.types.Object:
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(mat)
    return obj


def _make_materials(preview_manifest: dict[str, dict]) -> tuple[bpy.types.Material, bpy.types.Material]:
    m_frond = prop_lib.make_vfs_material(
        VFS_FROND,
        fallback_srgb=(0.0561, 0.0588, 0.0299),
        roughness=0.88,
        metallic=0.0,
        alpha_mode="MASK",
        double_sided=True,
        preview_manifest=preview_manifest,
    )
    m_shoot = prop_lib.make_vfs_material(
        VFS_SHOOT,
        fallback_srgb=(0.149, 0.156, 0.082),
        roughness=0.86,
        metallic=0.0,
        alpha_mode="MASK",
        double_sided=True,
        preview_manifest=preview_manifest,
    )
    return m_frond, m_shoot


def build_lod0(preview_manifest: dict[str, dict]) -> None:
    prop_lib.reset_scene()
    m_frond, m_shoot = _make_materials(preview_manifest)

    bm_outer = bmesh.new()
    uv_outer = bm_outer.loops.layers.uv.verify()
    # 7 radiating outer bracken/fern spray cards
    for k in range(7):
        az = k * (360.0 / 7.0) + (k % 2) * 9.0
        _add_arched_card(
            bm_outer,
            uv_outer,
            azimuth_deg=az,
            radius_offset=4.0,
            width=74.0 if k % 2 == 0 else 68.0,
            height=42.0 if k % 2 == 0 else 36.0,
            lean_out=26.0,
            droop=9.0,
            cup=5.0,
            u_min=0.08,
            u_max=0.985,
            v_min=0.00,
            v_top=0.98,
            flip_u=(k % 2 == 1),
        )
    outer_obj = _finalize("fern_fronds", bm_outer, m_frond)
    prop_lib.apply_foliage_sway_weights(outer_obj, z_min=2.0, z_max=44.0, power=1.4, max_weight=0.75)

    bm_inner = bmesh.new()
    uv_inner = bm_inner.loops.layers.uv.verify()
    # 5 upright inner shoots for dense crown silhouette (`grassfoliage3`: U=[0.20..0.97], V=[0.01..0.97])
    for k in range(5):
        az = k * 72.0 + 22.0
        _add_arched_card(
            bm_inner,
            uv_inner,
            azimuth_deg=az,
            radius_offset=2.0,
            width=58.0,
            height=48.0 - (k % 2) * 5.0,
            lean_out=11.0,
            droop=4.0,
            cup=4.0,
            u_min=0.18,
            u_max=0.985,
            v_min=0.008,
            v_top=0.985,
            flip_u=(k % 2 == 0),
        )
    inner_obj = _finalize("fern_shoots", bm_inner, m_shoot)
    prop_lib.apply_foliage_sway_weights(inner_obj, z_min=2.0, z_max=48.0, power=1.4, max_weight=0.80)


def build_lod1(preview_manifest: dict[str, dict]) -> None:
    prop_lib.reset_scene()
    m_frond, _ = _make_materials(preview_manifest)
    bm = bmesh.new()
    uv = bm.loops.layers.uv.verify()
    for k in range(4):
        _add_arched_card(
            bm,
            uv,
            azimuth_deg=k * 90.0 + 15.0,
            radius_offset=2.0,
            width=76.0,
            height=44.0,
            lean_out=22.0,
            droop=7.0,
            cup=4.0,
            u_min=0.08,
            u_max=0.985,
            v_min=0.00,
            v_top=0.98,
            flip_u=(k % 2 == 1),
        )
    _finalize("fern_clump_lod1", bm, m_frond)


def ensure_glb_foliage_alpha_mask(glb_path: Path) -> None:
    raw = glb_path.read_bytes()
    magic, version, _ = struct.unpack_from("<4sII", raw, 0)
    if magic != b"glTF" or version != 2:
        return
    chunks: list[tuple[bytes, bytes]] = []
    offset = 12
    while offset + 8 <= len(raw):
        clen, ctype = struct.unpack_from("<I4s", raw, offset)
        offset += 8
        chunks.append((ctype, raw[offset : offset + clen]))
        offset += clen
    if not chunks or chunks[0][0] != b"JSON":
        return
    gltf = json.loads(chunks[0][1].decode("utf-8"))
    modified = False
    for mat in gltf.get("materials", []):
        mname = (mat.get("name") or "").lower()
        extras = mat.get("extras") or {}
        if mname in VFS_ALPHA_SET or extras.get("etgold_vfs_texture") in VFS_ALPHA_SET:
            if mat.get("alphaMode") != "MASK":
                mat["alphaMode"] = "MASK"
                mat["alphaCutoff"] = 0.45
                modified = True
            if not mat.get("doubleSided", False):
                mat["doubleSided"] = True
                modified = True
    if not modified:
        return
    json_bytes = json.dumps(gltf, separators=(",", ":")).encode("utf-8")
    pad = (-len(json_bytes)) % 4
    if pad:
        json_bytes += b" " * pad
    new_chunks = [(b"JSON", json_bytes)] + chunks[1:]
    total_len = 12 + sum(8 + len(d) for _, d in new_chunks)
    out = bytearray(struct.pack("<4sII", b"glTF", 2, total_len))
    for ctype, data in new_chunks:
        out.extend(struct.pack("<I4s", len(data), ctype))
        out.extend(data)
    glb_path.write_bytes(bytes(out))


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)
    build_lod0(preview_manifest)
    if not args.skip_preview:
        bpy.context.scene.cycles.transparent_max_bounces = 32
        prop_lib.render_preview_sheet(
            PROP_DIR / "preview.png",
            panel_size=384,
            samples=16,
            show_collision_panel=False,
        )
    p0 = prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)
    ensure_glb_foliage_alpha_mask(p0)

    build_lod1(preview_manifest)
    p1 = prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)
    ensure_glb_foliage_alpha_mask(p1)


if __name__ == "__main__":
    main()
