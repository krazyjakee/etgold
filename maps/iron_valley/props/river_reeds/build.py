#!/usr/bin/env python3
"""Deterministic Blender Python build script for Iron Valley prop `river_reeds`.

Cluster of riverbank cattails (`catail1`) and tall arching sedge grass (`grassfoliage3`),
~80x80x88u, Z=0 grounded, non-solid with GPU wind sway.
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

VFS_CATTAIL = "models/mapobjects/plants_sd/catail1"
VFS_SEDGE = "models/foliage/grassfoliage3"
VFS_ALPHA_SET = {VFS_CATTAIL, VFS_SEDGE}


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def _add_reed_card(
    bm: bmesh.BMesh,
    uv_layer,
    *,
    center_xy: tuple[float, float],
    yaw_deg: float,
    width: float,
    height: float,
    lean: float,
    v_top: float,
    u_min: float = 0.02,
    u_max: float = 0.98,
    v_min: float = 0.01,
    flip_u: bool = False,
) -> None:
    ang = math.radians(yaw_deg)
    ca, sa = math.cos(ang), math.sin(ang)
    tan = Vector((ca, sa, 0.0))
    perp = Vector((-sa, ca, 0.0))
    base = Vector((center_xy[0], center_xy[1], 0.0))

    rows = [0.0, 0.36, 0.72, 1.0]
    cols = [-0.5, 0.5]
    grid: list[list[bmesh.types.BMVert]] = []
    for r in rows:
        row_verts: list[bmesh.types.BMVert] = []
        z = height * r
        shift = perp * (lean * (r**1.7))
        for c in cols:
            row_verts.append(bm.verts.new(base + tan * (c * width) + shift + Vector((0.0, 0.0, z))))
        grid.append(row_verts)

    for j in range(len(rows) - 1):
        v0 = v_min + (v_top - v_min) * rows[j]
        v1 = v_min + (v_top - v_min) * rows[j + 1]
        u0, u1 = (u_max, u_min) if flip_u else (u_min, u_max)
        f = bm.faces.new((grid[j][0], grid[j][1], grid[j + 1][1], grid[j + 1][0]))
        f.smooth = True
        for loop, uv in zip(f.loops, [(u0, v0), (u1, v0), (u1, v1), (u0, v1)]):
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
    m_cat = prop_lib.make_vfs_material(
        VFS_CATTAIL,
        fallback_srgb=(0.0759, 0.0604, 0.0399),
        roughness=0.88,
        metallic=0.0,
        alpha_mode="MASK",
        double_sided=True,
        preview_manifest=preview_manifest,
    )
    m_sedge = prop_lib.make_vfs_material(
        VFS_SEDGE,
        fallback_srgb=(0.149, 0.156, 0.082),
        roughness=0.85,
        metallic=0.0,
        alpha_mode="MASK",
        double_sided=True,
        preview_manifest=preview_manifest,
    )
    return m_cat, m_sedge


def build_lod0(preview_manifest: dict[str, dict]) -> None:
    prop_lib.reset_scene()
    m_cat, m_sedge = _make_materials(preview_manifest)

    # Tall crossed cattail stalk cards (cropped to v=0.73 where the heads top out)
    bm_cat = bmesh.new()
    uv_cat = bm_cat.loops.layers.uv.verify()
    cattail_specs = [
        ((0.0, 0.0), 18.0, 34.0, 88.0, 5.0, False),
        ((0.0, 0.0), 108.0, 34.0, 86.0, -4.0, True),
        ((14.0, -10.0), 54.0, 28.0, 76.0, 7.0, False),
        ((-12.0, 11.0), 142.0, 28.0, 78.0, -6.0, True),
        ((-14.0, -12.0), 82.0, 26.0, 72.0, 6.0, False),
    ]
    for cxy, yaw, w, h, lean, flip in cattail_specs:
        _add_reed_card(
            bm_cat,
            uv_cat,
            center_xy=cxy,
            yaw_deg=yaw,
            width=w,
            height=h,
            lean=lean,
            v_top=0.73,
            flip_u=flip,
        )
    cat_obj = _finalize("cattail_stalks", bm_cat, m_cat)
    prop_lib.apply_foliage_sway_weights(cat_obj, z_min=4.0, z_max=88.0, power=1.6, max_weight=0.85)

    # Dense lower/mid sedge grass collar around the cattail stems (`grassfoliage3`: U=[0.20..0.97], V=[0.01..0.97])
    bm_sedge = bmesh.new()
    uv_sedge = bm_sedge.loops.layers.uv.verify()
    for k in range(8):
        ang = math.radians(k * 45.0 + 11.0)
        r = 5.0 if k % 2 == 0 else 11.0
        _add_reed_card(
            bm_sedge,
            uv_sedge,
            center_xy=(r * math.cos(ang), r * math.sin(ang)),
            yaw_deg=k * 45.0 + 90.0,
            width=56.0 if k % 2 == 0 else 50.0,
            height=58.0 if k % 2 == 0 else 50.0,
            lean=12.0 if k % 2 == 0 else 15.0,
            v_top=0.985,
            u_min=0.18,
            u_max=0.985,
            v_min=0.008,
            flip_u=(k % 2 == 1),
        )
    sedge_obj = _finalize("sedge_blades", bm_sedge, m_sedge)
    prop_lib.apply_foliage_sway_weights(sedge_obj, z_min=3.0, z_max=60.0, power=1.5, max_weight=0.82)


def build_lod1(preview_manifest: dict[str, dict]) -> None:
    prop_lib.reset_scene()
    m_cat, m_sedge = _make_materials(preview_manifest)

    bm_cat = bmesh.new()
    uv_cat = bm_cat.loops.layers.uv.verify()
    for yaw, flip in [(20.0, False), (110.0, True)]:
        _add_reed_card(
            bm_cat,
            uv_cat,
            center_xy=(0.0, 0.0),
            yaw_deg=yaw,
            width=36.0,
            height=86.0,
            lean=4.0,
            v_top=0.73,
            flip_u=flip,
        )
    _finalize("cattail_lod1", bm_cat, m_cat)

    bm_sedge = bmesh.new()
    uv_sedge = bm_sedge.loops.layers.uv.verify()
    for k in range(3):
        _add_reed_card(
            bm_sedge,
            uv_sedge,
            center_xy=(0.0, 0.0),
            yaw_deg=k * 60.0,
            width=62.0,
            height=56.0,
            lean=8.0,
            v_top=0.985,
            u_min=0.18,
            u_max=0.985,
            v_min=0.008,
            flip_u=(k % 2 == 1),
        )
    _finalize("sedge_lod1", bm_sedge, m_sedge)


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
