#!/usr/bin/env python3
"""Deterministic Blender Python build script for Iron Valley prop `haystack`.

Traditional European conical weathered golden straw haystack (~144x144x112u)
around a central wooden staddle pole with tied collar bands and a buried skirt
at Z=-6u so uneven pastures never show gaps.
"""

from __future__ import annotations

import argparse
import math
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
TEX_DIR = PROP_DIR / "textures"

VFS_POLE = "models/mapobjects/tree_temperate_sd/trunk_temperate"


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def _make_materials(preview_manifest: dict[str, dict]):
    m_straw = prop_lib.make_original_material(
        "haystack_straw",
        albedo_path=TEX_DIR / "straw_albedo.png",
        normal_path=TEX_DIR / "straw_n.png",
        orm_path=TEX_DIR / "straw_orm.png",
        roughness=0.92,
        metallic=0.0,
    )
    m_pole = prop_lib.make_vfs_material(
        VFS_POLE,
        fallback_srgb=(0.1179, 0.0993, 0.0761),
        roughness=0.92,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    return m_straw, m_pole


def _build_hay_dome(
    name: str,
    mat: bpy.types.Material,
    *,
    segs: int,
    rings: list[tuple[float, float, float]],
    jitter: float,
) -> bpy.types.Object:
    """Build a revolved conical haystack with subtle organic wobble & radial UVs."""
    bm = bmesh.new()
    uv_layer = bm.loops.layers.uv.verify()

    ring_verts: list[list[bmesh.types.BMVert]] = []
    for r_idx, (z, rad, _) in enumerate(rings):
        row: list[bmesh.types.BMVert] = []
        for s in range(segs):
            ang = (s / segs) * math.tau
            wobble = 1.0 + jitter * (
                0.6 * math.sin(ang * 3.0 + r_idx * 1.1)
                + 0.4 * math.cos(ang * 5.0 - r_idx * 0.7)
            )
            r = rad * wobble
            row.append(bm.verts.new((r * math.cos(ang), r * math.sin(ang), z)))
        ring_verts.append(row)

    # Bottom cap
    bot_center = bm.verts.new((0.0, 0.0, rings[0][0]))
    for s in range(segs):
        s_next = (s + 1) % segs
        f = bm.faces.new((bot_center, ring_verts[0][s_next], ring_verts[0][s]))
        for loop in f.loops:
            loop[uv_layer].uv = (0.5, 0.0)

    # Side rings
    for r_idx in range(len(rings) - 1):
        v0 = rings[r_idx][2]
        v1 = rings[r_idx + 1][2]
        for s in range(segs):
            s_next = (s + 1) % segs
            u0 = (s / segs) * 3.0
            u1 = ((s + 1) / segs) * 3.0
            f = bm.faces.new(
                (
                    ring_verts[r_idx][s],
                    ring_verts[r_idx][s_next],
                    ring_verts[r_idx + 1][s_next],
                    ring_verts[r_idx + 1][s],
                )
            )
            f.smooth = True
            for loop, uv in zip(f.loops, [(u0, v0), (u1, v0), (u1, v1), (u0, v1)]):
                loop[uv_layer].uv = uv

    # Top apex cap around pole
    top_center = bm.verts.new((0.0, 0.0, rings[-1][0] + 4.0))
    for s in range(segs):
        s_next = (s + 1) % segs
        u0 = (s / segs) * 3.0
        u1 = ((s + 1) / segs) * 3.0
        f = bm.faces.new((ring_verts[-1][s], ring_verts[-1][s_next], top_center))
        f.smooth = True
        for loop, uv in zip(f.loops, [(u0, 0.96), (u1, 0.96), (0.5 * (u0 + u1), 1.0)]):
            loop[uv_layer].uv = uv

    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(mat)
    return obj


def build_lod0(preview_manifest: dict[str, dict]) -> None:
    prop_lib.reset_scene()
    m_straw, m_pole = _make_materials(preview_manifest)

    # Stepped/bulging traditional European haystack profile (skirt at Z=-6u)
    rings = [
        (-6.0, 72.0, 0.00),
        (10.0, 70.0, 0.16),
        (28.0, 72.0, 0.34),   # slight eave overhang where upper thatch rests
        (48.0, 62.0, 0.54),
        (68.0, 44.0, 0.74),
        (84.0, 26.0, 0.89),
        (96.0, 10.0, 0.98),
    ]
    body = _build_hay_dome("haystack_body", m_straw, segs=16, rings=rings, jitter=0.055)

    # Central wooden staddle pole protruding at the peak
    prop_lib.add_cylinder(
        "center_pole",
        center=(0.0, 0.0, 56.0),
        radius=5.0,
        radius_top=3.5,
        height=112.0,
        segments=8,
        material=m_pole,
        units_per_tile=64.0,
    )

    # Collision: two convex hulls that circumscribe the actual dome vertices (an inscribed hull
    # leaves the visible straw surface outside the solid, so shots and sight would cross "air").
    # The straw surface is hay, so the impact/footstep surface is grass, not wood.
    body_verts = [v.co.copy() for v in body.data.vertices]
    prop_lib.add_col_hull(
        "haystack_lower", _hay_hull_points(body_verts, [-6.0, 28.0, 48.0]), surface="grass"
    )
    prop_lib.add_col_hull(
        "haystack_upper",
        _hay_hull_points(body_verts, [48.0, 68.0, 84.0, 96.0], apex_z=rings[-1][0] + 4.0),
        surface="grass",
    )


def _hay_hull_points(
    verts: list[Vector], levels: list[float], *, apex_z: float | None = None, n_dirs: int = 8
) -> list[tuple[float, float, float]]:
    """Polygon per ring level circumscribing that ring's vertices (shared face normals keep the
    side faces planar, so the hull stays well under the 40-plane runtime cap)."""
    normals = [
        (math.cos((k + 0.5) * math.tau / n_dirs), math.sin((k + 0.5) * math.tau / n_dirs))
        for k in range(n_dirs)
    ]
    pts: list[tuple[float, float, float]] = []
    for z in levels:
        ring = [v for v in verts if abs(v.z - z) < 0.01 and (abs(v.x) > 0.01 or abs(v.y) > 0.01)]
        d = [max(v.x * nx + v.y * ny for v in ring) for nx, ny in normals]
        for k in range(n_dirs):
            (ax, ay), (bx, by) = normals[k], normals[(k + 1) % n_dirs]
            det = ax * by - ay * bx
            x = (d[k] * by - ay * d[(k + 1) % n_dirs]) / det
            y = (ax * d[(k + 1) % n_dirs] - d[k] * bx) / det
            pts.append((round(x, 3), round(y, 3), z))
    if apex_z is not None:
        pts.append((0.0, 0.0, apex_z))
    return pts


def build_lod1(preview_manifest: dict[str, dict]) -> None:
    prop_lib.reset_scene()
    m_straw, m_pole = _make_materials(preview_manifest)
    rings = [
        (-6.0, 72.0, 0.0),
        (30.0, 70.0, 0.35),
        (70.0, 40.0, 0.75),
        (96.0, 8.0, 1.0),
    ]
    _build_hay_dome("haystack_lod1", m_straw, segs=10, rings=rings, jitter=0.02)
    prop_lib.add_cylinder(
        "center_pole_lod1",
        center=(0.0, 0.0, 56.0),
        radius=4.5,
        radius_top=3.5,
        height=112.0,
        segments=6,
        material=m_pole,
        units_per_tile=64.0,
    )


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
