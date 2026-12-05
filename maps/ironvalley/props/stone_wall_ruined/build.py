#!/usr/bin/env python3
"""Deterministic Blender Python build script for Iron Valley prop `stone_wall_ruined`.

Weathered European dry-stone field wall (~224x36x56u) along local X with an
intact waist-high central section, flat capstones, stepped breached ends, and
fallen rubble blocks along the base. Sunk skirt at Z=-6u prevents slope gaps.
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

VFS_WALL = "textures/town_wall/town_c38a"
VFS_ROCK = "textures/temperate_sd/rock_grayvar"


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def _make_materials(preview_manifest: dict[str, dict]):
    m_wall = prop_lib.make_vfs_material(
        VFS_WALL,
        fallback_srgb=(0.224, 0.2132, 0.1927),
        roughness=0.94,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_rock = prop_lib.make_vfs_material(
        VFS_ROCK,
        fallback_srgb=(0.3198, 0.2563, 0.2008),
        roughness=0.93,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    return m_wall, m_rock


def build_lod0(preview_manifest: dict[str, dict]) -> None:
    prop_lib.reset_scene()
    m_wall, m_rock = _make_materials(preview_manifest)

    # Intact waist-high center masonry (Z = -6..47 -> height 53, center z = 20.5)
    prop_lib.add_box(
        "wall_center",
        center=(0.0, 0.0, 20.5),
        size=(112.0, 28.0, 53.0),
        material=m_wall,
        bevel_width=1.4,
        units_per_tile=96.0,
    )

    # Flat overhanging coping capstones along intact center (Z = 47..56 -> height 9, center z = 51.5)
    for i, cx in enumerate((-37.0, 0.0, 37.0)):
        prop_lib.add_box(
            f"capstone_{i}",
            center=(cx, 0.0, 51.5),
            size=(35.0, 33.0, 9.0),
            material=m_rock,
            bevel_width=1.2,
            rotation_deg=(0.0, (i - 1) * 1.5, (i % 2 - 0.5) * 2.0),
            units_per_tile=96.0,
        )

    # Stepped breached wing sections at -X and +X
    wing_blocks = [
        ("wing_w_hi", (-74.0, 0.0, 14.0), (38.0, 27.0, 40.0), (0.0, -3.0, 1.5)),
        ("wing_w_lo", (-99.0, 1.0, 6.0), (26.0, 25.0, 24.0), (2.0, -6.0, -3.0)),
        ("wing_e_hi", (73.0, 0.0, 15.0), (36.0, 27.0, 42.0), (0.0, 4.0, -1.5)),
        ("wing_e_lo", (98.0, -1.0, 7.0), (28.0, 24.0, 26.0), (-2.0, 5.0, 4.0)),
    ]
    for name, c, s, rot in wing_blocks:
        prop_lib.add_box(
            name,
            center=c,
            size=s,
            material=m_wall,
            bevel_width=1.5,
            rotation_deg=rot,
            units_per_tile=96.0,
        )

    # Fallen rubble blocks scattered along the breached ends and base
    rubble_blocks = [
        ((-104.0, -11.0, 3.0), (16.0, 12.0, 11.0), (12.0, -8.0, 22.0)),
        ((-90.0, 12.0, 4.0), (18.0, 13.0, 12.0), (-8.0, 14.0, -30.0)),
        ((-64.0, -12.0, 3.0), (14.0, 11.0, 10.0), (6.0, 11.0, 48.0)),
        ((66.0, 12.0, 3.0), (15.0, 11.0, 10.0), (-9.0, 7.0, 35.0)),
        ((94.0, -11.0, 4.0), (17.0, 12.0, 12.0), (10.0, -12.0, -24.0)),
        ((106.0, 9.0, 2.5), (15.0, 11.0, 9.0), (-6.0, 9.0, 15.0)),
    ]
    for idx, (c, s, rot) in enumerate(rubble_blocks):
        prop_lib.add_box(
            f"rubble_stone_{idx}",
            center=c,
            size=s,
            material=m_rock,
            bevel_width=1.4,
            rotation_deg=rot,
            units_per_tile=64.0,
        )

    # Solid convex collision hulls (center waist-high + lower stepped wings)
    prop_lib.add_col_box("center", center=(0.0, 0.0, 27.0), size=(114.0, 30.0, 54.0), surface="rubble")
    prop_lib.add_col_box("west_breach", center=(-84.0, 0.0, 15.0), size=(54.0, 28.0, 30.0), surface="rubble")
    prop_lib.add_col_box("east_breach", center=(84.0, 0.0, 15.0), size=(54.0, 28.0, 30.0), surface="rubble")


def build_lod1(preview_manifest: dict[str, dict]) -> None:
    prop_lib.reset_scene()
    m_wall, m_rock = _make_materials(preview_manifest)
    prop_lib.add_box(
        "wall_center_lod1",
        center=(0.0, 0.0, 20.5),
        size=(112.0, 28.0, 53.0),
        material=m_wall,
        units_per_tile=96.0,
    )
    prop_lib.add_box(
        "capstone_lod1",
        center=(0.0, 0.0, 51.5),
        size=(110.0, 32.0, 9.0),
        material=m_rock,
        units_per_tile=96.0,
    )
    prop_lib.add_box(
        "wing_w_lod1",
        center=(-84.0, 0.0, 12.0),
        size=(56.0, 26.0, 36.0),
        material=m_wall,
        units_per_tile=96.0,
    )
    prop_lib.add_box(
        "wing_e_lod1",
        center=(84.0, 0.0, 12.0),
        size=(56.0, 26.0, 36.0),
        material=m_wall,
        units_per_tile=96.0,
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
