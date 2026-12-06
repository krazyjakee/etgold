#!/usr/bin/env python3
"""Deterministic Blender builder for `hedgerow_gap` (Iron Valley hedge segment with a field gate).

Same 512 u segment as `hedgerow` (local X, tiles end-to-end with it) with a 160 u wide gap at the
centre (x = -80..+80) between two oak gate posts. A weathered five-bar field gate hangs open on
the -X post, swung ~100 degrees out to the -Y side, so infantry and light vehicles pass freely.

Origin: ground level at the segment centre. Collision: one `col_grass_*` box per hedge half,
`col_wood_*` boxes for both posts, a movement-only `col_clip_wood_gate` slab for the open gate
plus thin solid boxes on its bars, stiles and brace. The gap itself is clear.

Usage:
    blender --background --python maps/ironvalley/props/hedgerow_gap/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/hedgerow/textures.json
"""

from __future__ import annotations

import importlib.util
import math
import sys
from pathlib import Path

from mathutils import Vector

PROP_DIR = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("hedgerow_build", PROP_DIR.parent / "hedgerow" / "build.py")
hedge = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(hedge)  # also puts the pipeline scripts dir on sys.path

import blender_prop_lib as prop_lib  # noqa: E402
import blender_mesh_kit as kit  # noqa: E402

VFS_GATE = "textures/town_wood/wood_c01"
VFS_POST = "models/mapobjects/tree_temperate_sd/trunk_temperate"

GAP_HALF = 80.0
POST_HALF = 6.0
GATE_LEN = GAP_HALF * 2.0 - POST_HALF * 2.0 - 6.0
GATE_OPEN_DEG = -100.0  # rotation about the hinge post (closed gate runs along +X)


def gate_frame(u: float, v: float, z: float) -> Vector:
    a = math.radians(GATE_OPEN_DEG)
    hinge = Vector((-GAP_HALF + POST_HALF + 2.0, 0.0, 0.0))
    return hinge + Vector((math.cos(a) * u - math.sin(a) * v, math.sin(a) * u + math.cos(a) * v, z))


def add_gate(acc: kit.Acc, posts: kit.Acc, *, lod1: bool) -> None:
    # Oak gate posts (squared, slightly proud of the gate top)
    for sx in (-1.0, 1.0):
        x = sx * (GAP_HALF - POST_HALF)
        posts.box((x, 0.0, 44.0), (POST_HALF * 2.0, POST_HALF * 2.0, 112.0))
        if not lod1:
            posts.box((x, 0.0, 101.0), (POST_HALF * 2.0 + 2.0, POST_HALF * 2.0 + 2.0, 3.0))
    # Five-bar gate (stiles, rails, diagonal brace)
    bars = (12.0, 22.0, 32.0, 42.0, 53.0) if not lod1 else (12.0, 32.0, 53.0)
    for z in bars:
        acc.prism(gate_frame(0.0, 0.0, z), gate_frame(GATE_LEN, 0.0, z), 3.0, 4.5)
    acc.prism(gate_frame(2.0, 0.0, 6.0), gate_frame(2.0, 0.0, 60.0), 5.0, 5.0)
    acc.prism(gate_frame(GATE_LEN - 2.0, 0.0, 6.0), gate_frame(GATE_LEN - 2.0, 0.0, 58.0), 4.0, 4.0)
    acc.prism(gate_frame(4.0, 0.0, 14.0), gate_frame(GATE_LEN * 0.62, 0.0, 52.0), 3.0, 4.0)
    if not lod1:
        acc.prism(gate_frame(GATE_LEN * 0.5, 0.0, 8.0), gate_frame(GATE_LEN * 0.5, 0.0, 56.0), 3.0, 4.0)
        # iron hinge straps
        for z in (14.0, 50.0):
            acc.box(gate_frame(8.0, 0.0, z), (14.0, 5.0, 2.0), rot=(0.0, 0.0, GATE_OPEN_DEG))


def build(preview_manifest: dict, *, lod1: bool) -> None:
    prop_lib.reset_scene()
    mats = hedge.make_materials(preview_manifest)
    m_gate = prop_lib.make_vfs_material(VFS_GATE, fallback_srgb=(0.27, 0.25, 0.22), roughness=0.9, preview_manifest=preview_manifest)
    m_post = prop_lib.make_vfs_material(VFS_POST, fallback_srgb=(0.1179, 0.0993, 0.0761), roughness=0.92, preview_manifest=preview_manifest)
    suffix = "_lod1" if lod1 else ""
    accs = hedge.new_accs(mats, suffix)
    hedge.build_hedge_section(accs, -hedge.HALF_LEN, -GAP_HALF - 10.0, lod1=lod1, seed=3.0, round_end=True, col_label="hedge_west")
    hedge.build_hedge_section(accs, GAP_HALF + 10.0, hedge.HALF_LEN, lod1=lod1, seed=5.0, round_start=True, col_label="hedge_east")
    hedge.link_accs(accs, lod1=lod1)
    gate = kit.Acc(f"gate{suffix}", m_gate, units_per_tile=64.0)
    posts = kit.Acc(f"gate_posts{suffix}", m_post, units_per_tile=96.0)
    add_gate(gate, posts, lod1=lod1)
    gate.link()
    posts.link()
    if not lod1:
        for sx, name in ((-1.0, "post_west"), (1.0, "post_east")):
            x = sx * (GAP_HALF - POST_HALF)
            kit.col_box_minmax(name, (x - POST_HALF, -POST_HALF, -10.0), (x + POST_HALF, POST_HALF, 100.0), surface="wood")
        add_gate_collision()


def add_gate_collision() -> None:
    """Open five-bar gate: the waist-high slab is movement-only clip (shots and sight pass between
    the bars); the bars, stiles and brace of `add_gate` (LOD0) are thin solid boxes."""
    mid = gate_frame(GATE_LEN * 0.5, 0.0, 0.0)
    prop_lib.add_col_box(
        "gate", center=(mid.x, mid.y, 31.0), size=(GATE_LEN, 6.0, 54.0), surface="wood",
        rotation_deg=(0.0, 0.0, GATE_OPEN_DEG), clip=True,
    )

    def member(label: str, u0: float, z0: float, u1: float, z1: float, thick: float) -> None:
        a, b = gate_frame(u0, 0.0, z0), gate_frame(u1, 0.0, z1)
        du, dz = u1 - u0, z1 - z0
        length = math.hypot(du, dz)
        pitch = -math.degrees(math.atan2(dz, du))
        prop_lib.add_col_box(
            label, center=tuple((a + b) * 0.5), size=(length, thick, thick), surface="wood",
            rotation_deg=(0.0, pitch, GATE_OPEN_DEG),
        )

    for i, z in enumerate((12.0, 22.0, 32.0, 42.0, 53.0)):
        member(f"gate_bar_{i}", 0.0, z, GATE_LEN, z, 4.5)
    for label, u, z0, z1, thick in (
        ("gate_stile_hinge", 2.0, 6.0, 60.0, 5.0),
        ("gate_stile_head", GATE_LEN - 2.0, 6.0, 58.0, 4.0),
        ("gate_stile_mid", GATE_LEN * 0.5, 8.0, 56.0, 4.0),
    ):
        prop_lib.add_col_box(
            label, center=tuple(gate_frame(u, 0.0, (z0 + z1) * 0.5)), size=(thick, thick, z1 - z0),
            surface="wood", rotation_deg=(0.0, 0.0, GATE_OPEN_DEG),
        )
    member("gate_brace", 4.0, 14.0, GATE_LEN * 0.62, 52.0, 4.0)


def main() -> None:
    import bpy

    args = hedge.parse_args()
    manifest = prop_lib.load_preview_manifest(args.preview_manifest)
    build(manifest, lod1=False)
    if not args.skip_preview:
        bpy.context.scene.cycles.transparent_max_bounces = 48
        prop_lib.render_preview_sheet(PROP_DIR / "preview.png", panel_size=384, samples=14)
    lod0_path = prop_lib.export_glb(PROP_DIR / "hedgerow_gap.glb", include_collision=True)
    hedge.ensure_glb_foliage_alpha_mask(lod0_path)
    build(manifest, lod1=True)
    lod1_path = prop_lib.export_glb(PROP_DIR / "hedgerow_gap_lod1.glb", include_collision=False)
    hedge.ensure_glb_foliage_alpha_mask(lod1_path)


if __name__ == "__main__":
    main()
