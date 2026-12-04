#!/usr/bin/env python3
"""Deterministic Blender Python build script for Iron Valley prop `fallen_log`.

Felled horizontal oak trunk (~220x64x48u along X) with flared root buttress
at -X, saw-cut heartwood face at +X, and two short broken branch stubs.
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

VFS_BARK = "models/mapobjects/tree_temperate_sd/trunk_temperate"
VFS_WOOD = "textures/castle_wood/cwood_c10"


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def _make_materials(preview_manifest: dict[str, dict]):
    m_bark = prop_lib.make_vfs_material(
        VFS_BARK,
        fallback_srgb=(0.1179, 0.0993, 0.0761),
        roughness=0.93,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_wood = prop_lib.make_vfs_material(
        VFS_WOOD,
        fallback_srgb=(0.126, 0.0797, 0.0532),
        roughness=0.88,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    return m_bark, m_wood


def _build_trunk(
    name: str,
    m_bark: bpy.types.Material,
    m_wood: bpy.types.Material,
    *,
    segs: int,
    sections: list[tuple[float, float, float, float]],
) -> bpy.types.Object:
    """Build a multi-section horizontal trunk along X with cylindrical bark UVs and cut end cap."""
    bm = bmesh.new()
    uv_layer = bm.loops.layers.uv.verify()

    ring_verts: list[list[bmesh.types.BMVert]] = []
    for x, yc, zc, r in sections:
        row: list[bmesh.types.BMVert] = []
        for s in range(segs):
            ang = (s / segs) * math.tau
            flute = 1.0 + (0.09 if x < -50.0 else 0.03) * math.sin(ang * 4.0 + x * 0.03)
            ry = r * flute
            rz = r * (0.94 + 0.06 * math.cos(ang * 3.0))
            row.append(bm.verts.new((x, yc + ry * math.cos(ang), zc + rz * math.sin(ang))))
        ring_verts.append(row)

    # Side bark faces (material slot 0 = bark)
    for i in range(len(sections) - 1):
        u0 = (sections[i][0] + 100.0) / 72.0
        u1 = (sections[i + 1][0] + 100.0) / 72.0
        for s in range(segs):
            s_next = (s + 1) % segs
            v0 = s / segs * 2.0
            v1 = (s + 1) / segs * 2.0
            f = bm.faces.new(
                (
                    ring_verts[i][s],
                    ring_verts[i + 1][s],
                    ring_verts[i + 1][s_next],
                    ring_verts[i][s_next],
                )
            )
            f.material_index = 0
            f.smooth = True
            for loop, uv in zip(f.loops, [(u0, v0), (u1, v0), (u1, v1), (u0, v1)]):
                loop[uv_layer].uv = uv

    # Root-end cap (bark, slot 0)
    x0, y0, z0, r0 = sections[0]
    root_c = bm.verts.new((x0 - 4.0, y0, z0))
    for s in range(segs):
        s_next = (s + 1) % segs
        f = bm.faces.new((root_c, ring_verts[0][s], ring_verts[0][s_next]))
        f.material_index = 0
        for loop in f.loops:
            loop[uv_layer].uv = (0.5, 0.5)

    # Saw-cut heartwood face at +X (slot 1)
    xn, yn, zn, rn = sections[-1]
    cut_c = bm.verts.new((xn + 1.0, yn, zn))
    for s in range(segs):
        s_next = (s + 1) % segs
        f = bm.faces.new((cut_c, ring_verts[-1][s_next], ring_verts[-1][s]))
        f.material_index = 1
        for loop in f.loops:
            co = loop.vert.co
            loop[uv_layer].uv = (0.5 + (co.y - yn) / (2.2 * rn), 0.5 + (co.z - zn) / (2.2 * rn))

    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(m_bark)
    obj.data.materials.append(m_wood)
    return obj


def build_lod0(preview_manifest: dict[str, dict]) -> None:
    prop_lib.reset_scene()
    m_bark, m_wood = _make_materials(preview_manifest)

    sections = [
        (-96.0, 0.0, 15.0, 23.0),
        (-70.0, 1.5, 13.0, 19.0),
        (-20.0, 3.0, 12.5, 17.0),
        (35.0, 0.0, 11.5, 15.5),
        (85.0, -2.5, 10.5, 14.0),
        (110.0, -3.0, 10.0, 13.5),
    ]
    _build_trunk("log_trunk", m_bark, m_wood, segs=12, sections=sections)

    # Flared root buttress limbs at -X (grounded firmly to Z = -4u)
    roots = [
        ("root_n", (-94.0, 19.0, 11.0), 8.5, 4.0, 32.0, (55.0, -25.0, 115.0)),
        ("root_s", (-94.0, -18.0, 10.0), 8.5, 4.0, 32.0, (-55.0, -25.0, -115.0)),
        ("root_top", (-98.0, 2.0, 26.0), 7.0, 3.5, 28.0, (0.0, -48.0, 12.0)),
        ("root_low", (-96.0, -4.0, 3.0), 7.5, 4.0, 26.0, (12.0, -80.0, -35.0)),
    ]
    for name, c, r0, r1, h, rot in roots:
        prop_lib.add_cylinder(
            name,
            center=c,
            radius=r0,
            radius_top=r1,
            height=h,
            segments=7,
            material=m_bark,
            rotation_deg=rot,
            units_per_tile=64.0,
        )

    # Two short broken branch stubs along upper flank
    prop_lib.add_cylinder(
        "branch_stub_a",
        center=(-14.0, 16.0, 26.0),
        radius=5.5,
        radius_top=3.5,
        height=24.0,
        segments=7,
        material=m_bark,
        rotation_deg=(-48.0, 30.0, 15.0),
        units_per_tile=64.0,
    )
    prop_lib.add_cylinder(
        "branch_stub_b",
        center=(46.0, -13.0, 22.0),
        radius=4.8,
        radius_top=3.0,
        height=20.0,
        segments=7,
        material=m_bark,
        rotation_deg=(44.0, 24.0, -20.0),
        units_per_tile=64.0,
    )

    # Convex collision hulls (trunk + root buttress, surface=wood)
    prop_lib.add_col_box("trunk", center=(8.0, 0.0, 14.0), size=(200.0, 32.0, 28.0), surface="wood")
    prop_lib.add_col_box("roots", center=(-92.0, 0.0, 19.0), size=(36.0, 56.0, 38.0), surface="wood")


def build_lod1(preview_manifest: dict[str, dict]) -> None:
    prop_lib.reset_scene()
    m_bark, m_wood = _make_materials(preview_manifest)
    sections = [
        (-96.0, 0.0, 15.0, 22.0),
        (0.0, 1.5, 12.0, 16.5),
        (110.0, -3.0, 10.0, 13.5),
    ]
    _build_trunk("log_trunk_lod1", m_bark, m_wood, segs=8, sections=sections)


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)
    build_lod0(preview_manifest)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(
            PROP_DIR / "preview.png",
            panel_size=384,
            samples=16,
            show_collision_panel=True,
        )
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    build_lod1(preview_manifest)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
