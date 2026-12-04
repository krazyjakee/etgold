#!/usr/bin/env python3
"""Deterministic Blender builder for `assault_footbridge` (+ `assault_footbridge_unbuilt`).

A timber trestle infantry footbridge thrown across the river by engineers: 600 u long along
local X (the river-crossing direction, -X = west bank, +X = east bank), 96 u wide, plank deck
top at Z = +72 on six log-pile trestle bents (x = -250 .. +250, every 100 u) whose piles reach
down to Z = -200 so they stand in the riverbed, with simple timber hand rails.

Origin: deck centre line, Z = 0 is 72 u below the walking surface (grade both landings to
origin.z + 72). The deck ends flush at x = +-300.

The unbuilt variant (`assault_footbridge_unbuilt`, same origin) keeps only the two land-side
bents with a short deck stub at each end, sawn-off pile stubs between them and a stack of
planks + spare trestle timbers on the -X stub.

Usage:
    blender --background --python maps/iron_valley/props/assault_footbridge/build.py -- \
      [--variant built|unbuilt] [--preview-manifest /tmp/.../textures.json]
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

HALF_LEN = 300.0
HALF_W = 48.0
DECK_TOP = 72.0
DECK_T = 6.0
PILE_BOTTOM = -200.0
PILE_R = 7.0
PILE_Y = 40.0
BENT_XS = (-250.0, -150.0, -50.0, 50.0, 150.0, 250.0)
CAP_Z = DECK_TOP - DECK_T - 12.0  # stringers sit on the cap
RAIL_Y = HALF_W - 3.0
RAIL_TOP = DECK_TOP + 38.0
STUB_LEN = 70.0  # unbuilt: deck stub length at each end


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest")
    p.add_argument("--skip-preview", action="store_true")
    p.add_argument("--variant", choices=("built", "unbuilt", "both"), default="both")
    return p.parse_args(argv)


def make_accs(manifest: dict, sfx: str) -> dict:
    v = prop_lib.make_vfs_material
    return {
        "pile": kit.Acc("fb_piles" + sfx, v("models/mapobjects/tree_temperate_sd/trunk_temperate", fallback_srgb=(0.1179, 0.0993, 0.0761), roughness=0.92, preview_manifest=manifest), units_per_tile=96.0),
        "deck": kit.Acc("fb_deck" + sfx, v("textures/wood/wood_m06a", fallback_srgb=(0.149, 0.1054, 0.0741), roughness=0.88, preview_manifest=manifest), units_per_tile=96.0),
        "beam": kit.Acc("fb_beams" + sfx, v("textures/wood/wood_m02", fallback_srgb=(0.194, 0.159, 0.1256), roughness=0.88, preview_manifest=manifest), units_per_tile=64.0),
        "rail": kit.Acc("fb_rails" + sfx, v("textures/town_wood/wood_c01", fallback_srgb=(0.1943, 0.1788, 0.1791), roughness=0.9, preview_manifest=manifest), units_per_tile=64.0),
        "metal": kit.Acc("fb_metal" + sfx, v("textures/metals_sd/detail_b", fallback_srgb=(0.1316, 0.1345, 0.1054), roughness=0.55, metallic=0.7, preview_manifest=manifest), units_per_tile=32.0),
    }


def add_bent(accs: dict, x: float, *, lod1: bool, top: float | None = None, seed: float = 0.0) -> None:
    """One trestle bent: two log piles, a cap beam and X bracing. `top` cuts the piles (stubs)."""
    stub = top is not None
    for sy in (-1.0, 1.0):
        lean = (kit.hash01(seed, x, sy) - 0.5) * 3.0
        z1 = top + (kit.hash01(seed, x, sy, 2.0) - 0.5) * 14.0 if stub else CAP_Z
        accs["pile"].cyl((x + lean, sy * PILE_Y, PILE_BOTTOM), (x, sy * PILE_Y, z1), PILE_R + 1.0, PILE_R, seg=6 if lod1 else 8)
        if stub and not lod1:
            accs["beam"].cyl((x, sy * PILE_Y, z1), (x, sy * PILE_Y, z1 + 0.6), PILE_R - 0.5, PILE_R - 0.5, seg=8)  # sawn face
    if stub:
        return
    accs["beam"].box((x, 0.0, CAP_Z + 5.0), (14.0, 2.0 * PILE_Y + 26.0, 10.0))
    if not lod1:
        for s in (-1.0, 1.0):
            accs["beam"].prism((x + 4.0 * s, -s * PILE_Y, -30.0), (x + 4.0 * s, s * PILE_Y, CAP_Z - 6.0), 4.0, 6.0)
        accs["beam"].box((x, 0.0, -24.0), (8.0, 2.0 * PILE_Y + 14.0, 6.0))
        for sy in (-1.0, 1.0):
            accs["metal"].box((x, sy * PILE_Y, CAP_Z + 5.0), (15.0, 3.0, 12.0))


def add_deck(accs: dict, x0: float, x1: float, *, lod1: bool, rails: bool = True) -> None:
    accs["deck"].box_minmax((x0, -HALF_W, DECK_TOP - DECK_T), (x1, HALF_W, DECK_TOP))
    if not lod1:
        # plank seams: thin raised cleats every ~48 u keep the planked read at a distance
        n = int((x1 - x0) // 48.0)
        for i in range(1, n + 1):
            x = x0 + (x1 - x0) * i / (n + 1)
            accs["deck"].box((x, 0.0, DECK_TOP + 0.4), (3.0, 2.0 * HALF_W - 6.0, 0.8))
    for y in ((-30.0, 0.0, 30.0) if not lod1 else (-30.0, 30.0)):
        accs["beam"].box_minmax((x0, y - 5.0, CAP_Z + 10.0), (x1, y + 5.0, DECK_TOP - DECK_T))
    if not rails:
        return
    post_xs = [x0 + 6.0 + (x1 - x0 - 12.0) * i / max(1, round((x1 - x0) / 100.0)) for i in range(int(round((x1 - x0) / 100.0)) + 1)]
    for sy in (-1.0, 1.0):
        for x in post_xs:
            accs["rail"].box((x, sy * RAIL_Y, (DECK_TOP + RAIL_TOP) * 0.5 - 4.0), (6.0, 6.0, RAIL_TOP - DECK_TOP + 8.0))
            if not lod1:
                # outrigger brace from post top to the deck edge beam below
                accs["rail"].prism((x, sy * RAIL_Y, DECK_TOP + 18.0), (x, sy * (HALF_W + 14.0), DECK_TOP - DECK_T - 2.0), 3.0)
        accs["rail"].box_minmax((x0, sy * RAIL_Y - 2.5, RAIL_TOP - 5.0), (x1, sy * RAIL_Y + 2.5, RAIL_TOP))
        if not lod1:
            accs["rail"].box_minmax((x0, sy * RAIL_Y - 1.5, DECK_TOP + 16.0), (x1, sy * RAIL_Y + 1.5, DECK_TOP + 20.0))


def build_built(accs: dict, *, lod1: bool) -> None:
    for i, x in enumerate(BENT_XS):
        add_bent(accs, x, lod1=lod1, seed=float(i))
    add_deck(accs, -HALF_LEN, HALF_LEN, lod1=lod1)


def build_unbuilt(accs: dict, *, lod1: bool) -> None:
    # Land-side bents + deck stubs at both ends
    for x in (BENT_XS[0], BENT_XS[-1]):
        add_bent(accs, x, lod1=lod1, seed=1.0)
    add_deck(accs, -HALF_LEN, -HALF_LEN + STUB_LEN, lod1=lod1, rails=False)
    add_deck(accs, HALF_LEN - STUB_LEN, HALF_LEN, lod1=lod1, rails=False)
    # Sawn pile stubs standing in the river where the inner bents will go
    for i, x in enumerate(BENT_XS[1:-1]):
        add_bent(accs, x, lod1=lod1, top=26.0 - 10.0 * (i % 2), seed=float(i) + 4.0)
    # Plank stack + spare trestle timbers on the -X stub
    x0 = -HALF_LEN + 8.0
    for i in range(3 if lod1 else 6):
        accs["deck"].box((x0 + 30.0 + (i % 2) * 3.0, 0.0 + (i % 3 - 1) * 2.0, DECK_TOP + 2.5 + i * 5.0), (52.0, 2.0 * HALF_W - 22.0, 4.5), rot=(0.0, 0.0, (i - 2) * 1.5))
    if not lod1:
        for dy in (-24.0, -12.0, 12.0):
            accs["beam"].box((x0 + 32.0, dy, DECK_TOP + 36.0), (60.0, 8.0, 8.0), rot=(0.0, 0.0, dy * 0.15))
        accs["metal"].box((x0 + 56.0, 30.0, DECK_TOP + 4.0), (14.0, 10.0, 8.0))  # bolt / spike box


def add_collision(*, unbuilt: bool) -> None:
    if unbuilt:
        for x0 in (-HALF_LEN, HALF_LEN - STUB_LEN):
            kit.col_box_minmax(f"deck_{'w' if x0 < 0 else 'e'}", (x0, -HALF_W, DECK_TOP - DECK_T - 8.0), (x0 + STUB_LEN, HALF_W, DECK_TOP), surface="wood")
        kit.col_box_minmax("plank_stack", (-HALF_LEN + 8.0, -36.0, DECK_TOP), (-HALF_LEN + 70.0, 36.0, DECK_TOP + 32.0), surface="wood")
        for x in BENT_XS:
            for sy in (-1.0, 1.0):
                top = CAP_Z if x in (BENT_XS[0], BENT_XS[-1]) else 30.0
                kit.col_box_minmax(f"pile_{int(x + 300)}_{'n' if sy > 0 else 's'}", (x - PILE_R, sy * PILE_Y - PILE_R, PILE_BOTTOM), (x + PILE_R, sy * PILE_Y + PILE_R, top), surface="wood")
        return
    kit.col_box_minmax("deck", (-HALF_LEN, -HALF_W, DECK_TOP - DECK_T - 8.0), (HALF_LEN, HALF_W, DECK_TOP), surface="wood")
    post_xs = [-HALF_LEN + 6.0 + (2.0 * HALF_LEN - 12.0) * i / 6 for i in range(7)]  # add_deck posts
    for sy, name in ((-1.0, "rail_s"), (1.0, "rail_n")):
        # The railing is mostly air: the full-height volume only blocks movement (col_clip_*),
        # and thin solid boxes hug the top rail, mid rail and posts for bullets / sight.
        y = sy * RAIL_Y
        prop_lib.add_col_box(name, (0.0, y, (DECK_TOP + RAIL_TOP) * 0.5), (2.0 * HALF_LEN, 6.0, RAIL_TOP - DECK_TOP), surface="wood", clip=True)
        prop_lib.add_col_box(f"{name}_top", (0.0, y, RAIL_TOP - 2.5), (2.0 * HALF_LEN, 5.0, 5.0), surface="wood")
        prop_lib.add_col_box(f"{name}_mid", (0.0, y, DECK_TOP + 18.0), (2.0 * HALF_LEN, 3.0, 4.0), surface="wood")
        for i, x in enumerate(post_xs):
            prop_lib.add_col_box(f"{name}_post{i}", (x, y, (DECK_TOP + RAIL_TOP - 5.0) * 0.5), (6.0, 6.0, RAIL_TOP - 5.0 - DECK_TOP), surface="wood")
    for x in BENT_XS:
        for sy in (-1.0, 1.0):
            kit.col_box_minmax(f"pile_{int(x + 300)}_{'n' if sy > 0 else 's'}", (x - PILE_R, sy * PILE_Y - PILE_R, PILE_BOTTOM), (x + PILE_R, sy * PILE_Y + PILE_R, CAP_Z), surface="wood")


def build(manifest: dict, *, lod1: bool, unbuilt: bool) -> None:
    prop_lib.reset_scene()
    accs = make_accs(manifest, "_lod1" if lod1 else "")
    (build_unbuilt if unbuilt else build_built)(accs, lod1=lod1)
    for a in accs.values():
        a.link()
    if not lod1:
        add_collision(unbuilt=unbuilt)


def export_variant(manifest: dict, *, unbuilt: bool, preview: bool) -> None:
    name = "assault_footbridge_unbuilt" if unbuilt else "assault_footbridge"
    out_dir = PROP_DIR.parent / name
    out_dir.mkdir(exist_ok=True)
    build(manifest, lod1=False, unbuilt=unbuilt)
    if preview:
        prop_lib.render_preview_sheet(out_dir / "preview.png", panel_size=384, samples=12)
    prop_lib.export_glb(out_dir / f"{name}.glb", include_collision=True)
    build(manifest, lod1=True, unbuilt=unbuilt)
    prop_lib.export_glb(out_dir / f"{name}_lod1.glb", include_collision=False)


def main() -> None:
    args = parse_args()
    manifest = prop_lib.load_preview_manifest(args.preview_manifest)
    if args.variant in ("built", "both"):
        export_variant(manifest, unbuilt=False, preview=not args.skip_preview)
    if args.variant in ("unbuilt", "both"):
        export_variant(manifest, unbuilt=True, preview=not args.skip_preview)


if __name__ == "__main__":
    main()
