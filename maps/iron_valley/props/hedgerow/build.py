#!/usr/bin/env python3
"""Deterministic Blender builder for `hedgerow` (Iron Valley bocage hedge segment).

A dense Central European field hedge (hawthorn / hornbeam / blackthorn) 512 u long (local X),
~96 u deep (local Y) and ~128 u tall. An opaque leafy core (`textures/temperate_sd/grass_dense1`)
blocks sight completely; alpha-masked stock leaf cards (`leaves_temperate2`) break up the
silhouette and a grass skirt (`models/foliage/grassfoliage1`) grounds it. One convex
`col_grass_hedge` box blocks movement and bullets.

Origin: ground level at the segment centre. Segments tile end-to-end every 512 u along local X
(leaf cards overlap the seam by ~16 u). The core is sunk to Z = -10 so it sits flush on slopes.

`hedgerow_gap/build.py` imports `build_hedge_section()` from this file to build the gate variant.

Usage:
    blender --background --python maps/iron_valley/props/hedgerow/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/hedgerow/textures.json
"""

from __future__ import annotations

import argparse
import math
import sys
from pathlib import Path

from mathutils import Vector

PROP_DIR = Path(__file__).resolve().parent
REPO_ROOT = PROP_DIR
for candidate in [PROP_DIR, *PROP_DIR.parents, Path.cwd()]:
    if (candidate / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts").is_dir():
        REPO_ROOT = candidate
        break
sys.path.insert(0, str(REPO_ROOT / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts"))
import blender_prop_lib as prop_lib  # noqa: E402
import blender_mesh_kit as kit  # noqa: E402

VFS_CORE = "textures/temperate_sd/grass_dense1"
VFS_LEAVES = "models/mapobjects/tree_temperate_sd/leaves_temperate2"
VFS_GRASS = "models/foliage/grassfoliage1"

HALF_LEN = 256.0
HALF_DEPTH = 46.0
HEIGHT = 124.0
SINK = -10.0
COL_HALF_DEPTH = 42.0
COL_TOP = 120.0

# Crown region of leaves_temperate2 (the stock texture is a whole shrub; V < 0.36 is its stem).
LEAF_UV = (0.04, 0.38, 0.96, 0.98)
GRASS_UV = (0.02, 0.0, 0.98, 0.92)


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def make_materials(preview_manifest: dict) -> dict:
    return {
        "core": prop_lib.make_vfs_material(
            VFS_CORE, fallback_srgb=(0.123, 0.133, 0.045), roughness=0.95, preview_manifest=preview_manifest
        ),
        "leaves": prop_lib.make_vfs_material(
            VFS_LEAVES, fallback_srgb=(0.0999, 0.1085, 0.0693), roughness=0.88,
            alpha_mode="MASK", double_sided=True, preview_manifest=preview_manifest,
        ),
        "grass": prop_lib.make_vfs_material(
            VFS_GRASS, fallback_srgb=(0.127, 0.133, 0.066), roughness=0.9,
            alpha_mode="MASK", double_sided=True, preview_manifest=preview_manifest,
        ),
    }


def _profile(t: float, seed: float, end_scale: float) -> list[tuple[float, float]]:
    """Closed loaf cross-section (y, z) at station parameter `t` (counter-clockwise from -Y base)."""
    ws = (0.93 + 0.12 * kit.hash01(seed, t, 1.0)) * end_scale
    top = (HEIGHT - 10.0 + 16.0 * kit.hash01(seed, t, 2.0)) * (0.82 + 0.18 * end_scale)
    lean = (kit.hash01(seed, t, 3.0) - 0.5) * 6.0
    half = [
        (HALF_DEPTH - 6.0, SINK),
        (HALF_DEPTH, 36.0),
        (HALF_DEPTH - 1.0, 74.0),
        (HALF_DEPTH - 9.0, top - 18.0),
        (HALF_DEPTH - 26.0, top - 3.0),
    ]
    right = [(lean + y * ws, z) for y, z in half]
    left = [(lean - y * ws, z) for y, z in reversed(half)]
    return [(y, z) for y, z in right] + [(lean, top + 2.0)] + left


def add_core(acc: kit.Acc, x0: float, x1: float, *, step: float, seed: float, round_start: bool, round_end: bool) -> None:
    n = max(2, int(round((x1 - x0) / step)))
    rings = []
    xs = [x0 + (x1 - x0) * i / n for i in range(n + 1)]
    for i, x in enumerate(xs):
        end_scale = 1.0
        if (i == 0 and round_start) or (i == n and round_end):
            end_scale = 0.62
        elif i == 0 or i == n:
            end_scale = 0.9
        rings.append([Vector((x, y, z)) for y, z in _profile(x, seed, end_scale)])
    # extra rounded nose beyond rounded ends
    if round_start:
        rings.insert(0, [Vector((x0 - 14.0, y * 0.35, z * 0.75 if z > 0 else z)) for y, z in _profile(x0, seed, 1.0)])
    if round_end:
        rings.append([Vector((x1 + 14.0, y * 0.35, z * 0.75 if z > 0 else z)) for y, z in _profile(x1, seed, 1.0)])
    vr = [[acc.bm.verts.new(p) for p in ring] for ring in rings]
    m = len(vr[0])
    for a, b in zip(vr[:-1], vr[1:]):
        for k in range(m):
            kn = (k + 1) % m
            f = acc.bm.faces.new([a[k], b[k], b[kn], a[kn]])
            f.smooth = True
    acc.bm.faces.new(list(reversed(vr[0])))
    acc.bm.faces.new(vr[-1])


def add_leaf_cards(acc: kit.Acc, x0: float, x1: float, *, step: float, seed: float, lod1: bool) -> None:
    n = max(1, int(round((x1 - x0) / step)))
    step = (x1 - x0) / n
    up = Vector((0.0, 0.0, 1.0))
    for i in range(n + 1):
        x = x0 + (x1 - x0) * i / n
        for side in (-1.0, 1.0):
            heights = (74.0,) if lod1 else (38.0, 84.0)
            for j, zc in enumerate(heights):
                h = kit.hash01(seed, x, side, zc)
                yaw = math.radians((h - 0.5) * 50.0)
                nrm = Vector((math.sin(yaw), side * math.cos(yaw), 0.18 + 0.2 * h)).normalized()
                right = up.cross(nrm).normalized()
                card_up = nrm.cross(right).normalized()
                w = (96.0 if lod1 else 74.0) + 22.0 * h
                hh = (92.0 if lod1 else 66.0) + 18.0 * kit.hash01(seed, x, zc)
                stagger = 0.0 if lod1 else (j * 0.5 - 0.25) * step
                c = Vector((x + stagger + (h - 0.5) * 22.0, side * (HALF_DEPTH - 6.0), zc + (h - 0.5) * 28.0))
                u0, v0, u1, v1 = LEAF_UV
                uv = (u1, v0, u0, v1) if h > 0.5 else LEAF_UV
                acc.card(c, right, card_up, w, hh, uv, bend=0.0 if lod1 else 10.0)
        # crest: two outward-leaning cards + one ridge card poking above the core
        top = HEIGHT - 4.0 + 10.0 * kit.hash01(seed, x, 7.0)
        for side in ((-1.0, 1.0) if not lod1 else (0.0,)):
            h = kit.hash01(seed, x, side, 11.0)
            if side == 0.0:
                nrm = Vector((0.0, 1.0, 0.0))
            else:
                nrm = Vector((0.0, side * math.cos(math.radians(55.0)), math.sin(math.radians(55.0))))
            right = Vector((1.0, 0.0, 0.0))
            card_up = nrm.cross(right).normalized()
            if card_up.z < 0.0:
                card_up = -card_up
            c = Vector((x + (h - 0.5) * 20.0, side * 18.0, top - (6.0 if side else 2.0)))
            acc.card(c, right, card_up, 88.0 + 20.0 * h, 56.0 + 14.0 * h, LEAF_UV, bend=0.0 if lod1 else 8.0)
        if not lod1 and i < n:
            xm = x + (x1 - x0) / n * 0.5
            h = kit.hash01(seed, xm, 13.0)
            c = Vector((xm, (h - 0.5) * 16.0, HEIGHT + 4.0 + 10.0 * h))
            acc.card(c, Vector((1.0, 0.15 * (h - 0.5), 0.0)), up, 70.0 + 16.0 * h, 46.0 + 10.0 * h, LEAF_UV)


def add_grass_skirt(acc: kit.Acc, x0: float, x1: float, *, step: float, seed: float) -> None:
    n = max(1, int(round((x1 - x0) / step)))
    up = Vector((0.0, 0.0, 1.0))
    for i in range(n + 1):
        x = x0 + (x1 - x0) * i / n
        for side in (-1.0, 1.0):
            h = kit.hash01(seed, x, side, 21.0)
            yaw = math.radians((h - 0.5) * 70.0)
            nrm = Vector((math.sin(yaw), side * math.cos(yaw), 0.0))
            right = up.cross(nrm).normalized()
            c = Vector((x + (h - 0.5) * 24.0, side * (HALF_DEPTH + 2.0), 14.0 + 4.0 * h))
            acc.card(c, right, up, 56.0 + 16.0 * h, 34.0 + 8.0 * h, GRASS_UV)


def build_hedge_section(
    accs: dict,
    x0: float,
    x1: float,
    *,
    lod1: bool,
    seed: float,
    round_start: bool = False,
    round_end: bool = False,
    col_label: str | None = "hedge",
) -> None:
    """Add one hedge run from `x0` to `x1` (local X) to the accumulators (+ its collision box)."""
    add_core(accs["core"], x0, x1, step=64.0 if lod1 else 32.0, seed=seed, round_start=round_start, round_end=round_end)
    pad = 6.0
    add_leaf_cards(accs["leaves"], x0 + pad, x1 - pad, step=64.0 if lod1 else 36.0, seed=seed, lod1=lod1)
    if not lod1:
        add_grass_skirt(accs["grass"], x0 + 8.0, x1 - 8.0, step=40.0, seed=seed)
    if col_label and not lod1:
        lo_x = x0 - (8.0 if round_start else 0.0)
        hi_x = x1 + (8.0 if round_end else 0.0)
        kit.col_box_minmax(col_label, (lo_x, -COL_HALF_DEPTH, SINK), (hi_x, COL_HALF_DEPTH, COL_TOP), surface="grass")


def new_accs(mats: dict, suffix: str) -> dict:
    return {
        "core": kit.Acc(f"hedge_core{suffix}", mats["core"], units_per_tile=96.0),
        "leaves": kit.Acc(f"hedge_leaves{suffix}", mats["leaves"], box_uv=False),
        "grass": kit.Acc(f"hedge_grass{suffix}", mats["grass"], box_uv=False),
    }


def link_accs(accs: dict, *, lod1: bool) -> None:
    accs["core"].link()
    leaves = accs["leaves"].link()
    grass = accs["grass"].link()
    if not lod1:
        if leaves is not None:
            prop_lib.apply_foliage_sway_weights(leaves, z_min=30.0, z_max=150.0, power=1.3, max_weight=0.35)
        if grass is not None:
            prop_lib.apply_foliage_sway_weights(grass, z_min=4.0, z_max=40.0, power=1.2, max_weight=0.3)


def build(preview_manifest: dict, *, lod1: bool) -> None:
    prop_lib.reset_scene()
    mats = make_materials(preview_manifest)
    accs = new_accs(mats, "_lod1" if lod1 else "")
    build_hedge_section(accs, -HALF_LEN, HALF_LEN, lod1=lod1, seed=1.0)
    link_accs(accs, lod1=lod1)


def main() -> None:
    args = parse_args()
    manifest = prop_lib.load_preview_manifest(args.preview_manifest)
    build(manifest, lod1=False)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(PROP_DIR / "preview.png", panel_size=384, samples=12)
    prop_lib.export_glb(PROP_DIR / "hedgerow.glb", include_collision=True)
    build(manifest, lod1=True)
    prop_lib.export_glb(PROP_DIR / "hedgerow_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
