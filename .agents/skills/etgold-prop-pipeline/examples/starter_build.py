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
from blender_mesh_kit import Acc  # noqa: E402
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
        "textures/town_wood/wood_c01",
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

    # Two primitives at both distances. Keep the same outer frame, footprint,
    # grain scale and paired dark bands through the LOD transition.
    wood = Acc("timber", m_wood, units_per_tile=64.0)
    iron = Acc("bands", m_metal, units_per_tile=32.0)
    if lod1:
        wood.box((0, 0, 16), (40, 28, 28))
        for x in (-22, 22):
            wood.box((x, 0, 16), (4, 32, 32))
    else:
        # Recessed end panels sit between the four posts. The rails meet the
        # posts at their inside edges, leaving no overlapping outer faces.
        wood.box((0, 0, 15), (40, 26, 26))
        for sign in (-1, 1):
            for z in (6.25, 15, 23.75):
                wood.box((0, sign * 13.5, z), (40, 1, 8.5))
        for sign in (-1, 1):
            x = sign * 22
            wood.box((sign * 21, 0, 16), (2, 24, 24))
            # Chamfer only the exposed vertical corner. The inside edges
            # stay square against the rails and end panel.
            for side in (-1, 1):
                profile = [(20, 12), (24, 12), (24, 15.4), (23.4, 16), (20, 16)]
                wood.hull(
                    (sign * px, side * py, z)
                    for px, py in profile
                    for z in (0, 32)
                )
            for z in (2, 30):
                wood.box((x, 0, z), (4, 24, 4))

        # Three inset lid planks. Narrow seams reveal the backing below.
        for y in (-9.4, 0, 9.4):
            wood.box((0, y, 29), (40, 9.2, 2))

        prop_lib.add_col_box("body", center=(0, 0, 16), size=(48, 32, 32), surface="wood")

    # Folded straps sit against the lid and sides without filling the crate.
    for x in (-13, 13):
        iron.box((x, 0, 31), (2.5, 31.2, 2))
        iron.box((x, 0, 1), (2.5, 31.2, 2))
        for sign in (-1, 1):
            iron.box((x, sign * 14.8, 16), (2.5, 1.6, 28))
            if not lod1:
                iron.cyl((x, sign * 15.6, 16), (x, sign * 16, 16), 0.8, seg=6)
    wood.link()
    iron.link()


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # Build LOD0, render verification sheet with preview textures, then export stripped GLB
    build_geometry(preview_manifest, lod1=False)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(PROP_DIR / "preview.png", panel_size=512, samples=20)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    # Build and export LOD1 (no collision)
    build_geometry(preview_manifest, lod1=True)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(
            PROP_DIR / "preview_lod1.png", panel_size=512, samples=20, show_collision_panel=False
        )
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
