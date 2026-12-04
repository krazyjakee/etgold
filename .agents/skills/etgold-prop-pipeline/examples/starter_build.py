#!/usr/bin/env python3
"""Starter Blender Python script for an ETGold static prop.

Usage:
    blender --background --python maps/<map>/props/<prop>/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/<prop>/textures.json
"""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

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


def build_geometry(preview_manifest: dict[str, dict], *, lod1: bool = False) -> None:
    prop_lib.reset_scene()

    # Stock/HD VFS-referenced materials (zero copyrighted bytes exported into .glb)
    m_wood = prop_lib.make_vfs_material(
        "textures/props/box_m01",
        fallback_srgb=(0.46, 0.36, 0.25),
        roughness=0.86,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_metal = prop_lib.make_vfs_material(
        "textures/metals_sd/detail_b",
        fallback_srgb=(0.30, 0.31, 0.30),
        roughness=0.48,
        metallic=0.85,
        preview_manifest=preview_manifest,
    )

    # Dimensions in id Tech 3 Z-up units (32 units = 1 m), ground origin at Z = 0
    lx, ly, lz = 48.0, 32.0, 32.0

    # Recessed main plank core
    prop_lib.add_box(
        "crate_core",
        center=(0.0, 0.0, lz * 0.5),
        size=(lx - 4.0, ly - 4.0, lz - 4.0),
        material=m_wood,
        units_per_tile=64.0,
    )

    if not lod1:
        # Outer timber frame battens (reads crisply at W:ET gameplay distances)
        batten = 4.0
        for sx in (-1.0, 1.0):
            for sy in (-1.0, 1.0):
                prop_lib.add_box(
                    f"corner_post_{int(sx)}_{int(sy)}",
                    center=(sx * (lx * 0.5 - batten * 0.5), sy * (ly * 0.5 - batten * 0.5), lz * 0.5),
                    size=(batten, batten, lz),
                    material=m_wood,
                    bevel_width=0.4,
                    units_per_tile=64.0,
                )
        for sz in (batten * 0.5, lz - batten * 0.5):
            for sy in (-1.0, 1.0):
                prop_lib.add_box(
                    f"rail_x_{int(sz)}_{int(sy)}",
                    center=(0.0, sy * (ly * 0.5 - batten * 0.5), sz),
                    size=(lx, batten, batten),
                    material=m_wood,
                    bevel_width=0.3,
                    units_per_tile=64.0,
                )
            for sx in (-1.0, 1.0):
                prop_lib.add_box(
                    f"rail_y_{int(sz)}_{int(sx)}",
                    center=(sx * (lx * 0.5 - batten * 0.5), 0.0, sz),
                    size=(batten, ly, batten),
                    material=m_wood,
                    bevel_width=0.3,
                    units_per_tile=64.0,
                )
        # Iron reinforcing straps
        for x_off in (-lx * 0.28, lx * 0.28):
            prop_lib.add_box(
                f"metal_strap_{int(x_off)}",
                center=(x_off, 0.0, lz * 0.5),
                size=(2.5, ly + 0.8, lz + 0.8),
                material=m_metal,
                units_per_tile=32.0,
            )

        # Convex collision hull (LOD0 only; compiled by etgold-modkit)
        prop_lib.add_col_box("body", center=(0.0, 0.0, lz * 0.5), size=(lx, ly, lz), surface="wood")
    else:
        # Simplified LOD1 silhouette, zero col_* nodes
        prop_lib.add_box(
            "crate_shell_lod1",
            center=(0.0, 0.0, lz * 0.5),
            size=(lx, ly, lz),
            material=m_wood,
            units_per_tile=64.0,
        )


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # Build LOD0, render verification sheet with preview textures, then export stripped GLB
    build_geometry(preview_manifest, lod1=False)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(PROP_DIR / "preview.png", panel_size=384, samples=16)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    # Build and export LOD1 (no collision)
    build_geometry(preview_manifest, lod1=True)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
