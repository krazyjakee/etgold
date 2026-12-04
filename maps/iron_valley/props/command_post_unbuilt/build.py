#!/usr/bin/env python3
"""Deterministic Blender builder for `command_post_unbuilt` (Iron Valley constructible, unbuilt).

The marked-out construction site of `command_post`: four corner stakes with marker rope tracing
the built footprint, the stock W:ET construction pennant (`models/mapobjects/cmarker/cflagneutral`,
the hammer-and-wrench engineer flag) on a pole, a stack of supply crates
(`models/mapobjects/cmarker/neutral_crate`), a low pile of filled sandbags, a timber plank stack
and the folded olive tent bundle with its poles.

Origin and orientation match `command_post` (ground at footprint centre, entrance side +X), so
both models share one `egw_objective` origin/angle.

Usage:
    blender --background --python maps/iron_valley/props/command_post_unbuilt/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/command_post/textures.json
"""

from __future__ import annotations

import importlib.util
import math
import sys
from pathlib import Path

from mathutils import Vector

PROP_DIR = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("command_post_build", PROP_DIR.parent / "command_post" / "build.py")
cp = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(cp)

import blender_prop_lib as prop_lib  # noqa: E402
import blender_mesh_kit as kit  # noqa: E402

STAKE_X0, STAKE_X1 = cp.BAG_X0 + 8.0, cp.BAG_X1 - 8.0
STAKE_HY = cp.BAG_HY - 8.0


def add_flag(pole: kit.Acc, flag: kit.Acc, base: Vector, *, lod1: bool) -> None:
    top = base + Vector((0.0, 0.0, 96.0))
    pole.cyl(base + Vector((0.0, 0.0, -6.0)), top, 1.6, 1.2, seg=6)
    # Pennant hangs off the pole toward +Y, pointing away (UV: hoist at u = 0).
    h = 36.0
    length = 52.0
    z0 = top.z - h - 2.0
    sag = 0.0 if lod1 else 4.0
    flag.poly(
        [(base.x, base.y, z0), (base.x + sag, base.y + length, z0 + 4.0), (base.x + sag, base.y + length, z0 + h + 4.0), (base.x, base.y, z0 + h)],
        [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)],
    )


def build(manifest: dict, *, lod1: bool) -> None:
    prop_lib.reset_scene()
    mats = cp.make_materials(manifest, canvas="lod1")
    v = prop_lib.make_vfs_material
    m_crate = v("models/mapobjects/cmarker/neutral_crate", fallback_srgb=(0.20, 0.17, 0.12), roughness=0.86, preview_manifest=manifest)
    m_flag = v("models/mapobjects/cmarker/cflagneutral", fallback_srgb=(0.45, 0.45, 0.47), roughness=0.9,
               alpha_mode="MASK", double_sided=True, preview_manifest=manifest)
    m_rope = v("textures/props/rope_m01", fallback_srgb=(0.30, 0.26, 0.17), roughness=0.95, preview_manifest=manifest)
    sfx = "_lod1" if lod1 else ""
    bags = kit.Acc("cpu_sandbags" + sfx, mats["bags"], units_per_tile=44.0)
    wood = kit.Acc("cpu_wood" + sfx, mats["wood"], units_per_tile=64.0)
    crates = kit.Acc("cpu_crates" + sfx, m_crate, units_per_tile=32.0)
    canvas = kit.Acc("cpu_canvas" + sfx, mats["canvas"], units_per_tile=64.0)
    rope = kit.Acc("cpu_rope" + sfx, m_rope, units_per_tile=32.0)
    flag = kit.Acc("cpu_flag" + sfx, m_flag, box_uv=False)
    metal = kit.Acc("cpu_metal" + sfx, mats["metal"], units_per_tile=32.0)

    # Corner stakes + marker rope around the footprint
    corners = [Vector((STAKE_X0, -STAKE_HY, 0.0)), Vector((STAKE_X1, -STAKE_HY, 0.0)),
               Vector((STAKE_X1, STAKE_HY, 0.0)), Vector((STAKE_X0, STAKE_HY, 0.0))]
    for c in corners:
        wood.box((c.x, c.y, 14.0), (4.0, 4.0, 36.0))
    if not lod1:
        for a, b in zip(corners, corners[1:] + corners[:1]):
            rope.prism(a + Vector((0.0, 0.0, 26.0)), b + Vector((0.0, 0.0, 26.0)), 1.0)
        # intermediate stakes on the long sides
        for c in (Vector((-8.0, -STAKE_HY, 0.0)), Vector((-8.0, STAKE_HY, 0.0))):
            wood.box((c.x, c.y, 14.0), (4.0, 4.0, 36.0))

    # Construction pennant (stock engineer flag) near the entrance corner
    add_flag(metal, flag, Vector((STAKE_X1 - 28.0, -STAKE_HY + 26.0, 0.0)), lod1=lod1)

    # Supply crate stack
    crates.box((-40.0, -40.0, 14.0), (40.0, 28.0, 28.0), bevel=0.8)
    crates.box((-40.0, -40.0, 42.0), (34.0, 26.0, 28.0), rot=(0.0, 0.0, 9.0), bevel=0.8)
    crates.box((-40.0, -6.0, 12.0), (30.0, 32.0, 24.0), rot=(0.0, 0.0, -6.0), bevel=0.8)
    if not lod1:
        crates.box((-6.0, -46.0, 10.0), (24.0, 22.0, 20.0), rot=(0.0, 0.0, 24.0), bevel=0.8)

    # Low pile of filled sandbags (two courses)
    cp.sandbag_wall(bags, (10.0, 40.0), (74.0, 40.0), h=18.0, t=30.0, seed=7.0, lod1=lod1)
    cp.sandbag_wall(bags, (10.0, 70.0), (60.0, 74.0), h=18.0, t=30.0, seed=8.0, lod1=lod1)
    if not lod1:
        cp.sandbag_wall(bags, (18.0, 54.0), (62.0, 56.0), h=30.0, t=26.0, seed=9.0)

    # Timber plank stack (tent frame / table timbers)
    for i in range(3 if lod1 else 5):
        wood.box((-64.0, 54.0 + (i % 2) * 2.0, 3.0 + i * 6.0), (112.0, 12.0 + (i % 3) * 2.0, 5.0), rot=(0.0, 0.0, (i - 2) * 1.5))
    # Folded tent bundle with rolled canvas and poles on top
    canvas.box((-62.0, 84.0, 9.0), (70.0, 30.0, 18.0), bevel=0.0 if lod1 else 4.0)
    if not lod1:
        canvas.cyl((-98.0, 84.0, 24.0), (-26.0, 84.0, 24.0), 7.0, seg=8)
        for dy in (-8.0, 0.0, 8.0):
            wood.prism((-96.0, 84.0 + dy, 33.0), (20.0, 84.0 + dy * 1.4, 30.0), 3.0)
        # a shovel leaning on the crates
        wood.prism((-18.0, -40.0, 0.0), (-24.0, -40.0, 46.0), 2.0)
        metal.box((-17.0, -40.0, 4.0), (2.0, 9.0, 12.0), rot=(0.0, -8.0, 0.0))

    for acc in (bags, wood, crates, canvas, rope, flag, metal):
        acc.link()

    if not lod1:
        kit.col_box_minmax("crates", (-62.0, -56.0, 0.0), (-20.0, 12.0, 54.0), surface="wood")
        kit.col_box_minmax("sandbags", (-6.0, 24.0, -4.0), (90.0, 90.0, 26.0))
        kit.col_box_minmax("planks", (-122.0, 46.0, 0.0), (-6.0, 100.0, 28.0), surface="wood")


def main() -> None:
    args = cp.parse_args()
    manifest = prop_lib.load_preview_manifest(args.preview_manifest)
    build(manifest, lod1=False)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(PROP_DIR / "preview.png", panel_size=384, samples=12)
    prop_lib.export_glb(PROP_DIR / "command_post_unbuilt.glb", include_collision=True)
    build(manifest, lod1=True)
    prop_lib.export_glb(PROP_DIR / "command_post_unbuilt_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
