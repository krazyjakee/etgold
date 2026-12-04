#!/usr/bin/env python3
"""Deterministic Blender builder for `command_post` (Iron Valley constructible objective, built).

A sandbagged forward radio tent: an olive ridge tent (ridge along local X, open door on the +X
gable) inside a U of waist-high sandbags (open on +X), with a field table carrying a stock W:ET
radio set (`models/mapobjects/radios_sd/command*`) and field telephone, a map board on an easel
against the back wall, a field chair, ammo crates and a tall guyed whip antenna.

Origin: ground level at the footprint centre; entrance faces +X. Footprint x -136..136,
y -120..120; tent ridge 124 u; antenna tip 300 u.

`command_post_unbuilt/build.py` reuses `sandbag_wall()` / `make_materials()` from this file.

Usage:
    blender --background --python maps/iron_valley/props/command_post/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/command_post/textures.json
"""

from __future__ import annotations

import argparse
import math
import sys
from pathlib import Path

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
import blender_mesh_kit as kit  # noqa: E402

TARP_DIR = PROP_DIR.parent / "tarp_cargo_stack" / "textures"

# Sandbag U (outer extents)
BAG_X0, BAG_X1 = -136.0, 120.0
BAG_HY = 120.0
BAG_H = 40.0
BAG_T = 28.0
# Tent
TENT_X0, TENT_X1 = -100.0, 72.0
TENT_HY = 74.0
EAVE_Z = 62.0
RIDGE_Z = 124.0
DOOR_HW = 30.0
DOOR_H = 90.0


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def make_materials(manifest: dict, *, canvas: bool | str = True) -> dict:
    v = prop_lib.make_vfs_material
    mats = {
        "bags": v("textures/props/bags_m01", fallback_srgb=(0.20, 0.17, 0.13), roughness=0.95, preview_manifest=manifest),
        "wood": v("textures/wood/wood_m02", fallback_srgb=(0.1927, 0.1549, 0.1237), roughness=0.88, preview_manifest=manifest),
        "crate": v("textures/props/box_m01", fallback_srgb=(0.1033, 0.0879, 0.0604), roughness=0.86, preview_manifest=manifest),
        "metal": v("textures/metals_sd/detail_b", fallback_srgb=(0.1316, 0.1345, 0.1054), roughness=0.55, metallic=0.7, preview_manifest=manifest),
        "radio": v("models/mapobjects/radios_sd/command6", fallback_srgb=(0.30, 0.31, 0.33), roughness=0.6, metallic=0.4, preview_manifest=manifest),
        "radio_face": v("models/mapobjects/radios_sd/command1", fallback_srgb=(0.32, 0.33, 0.35), roughness=0.5, metallic=0.4, preview_manifest=manifest),
        "board": v("textures/props_sd/board_cl01m", fallback_srgb=(0.45, 0.40, 0.33), roughness=0.9, preview_manifest=manifest),
    }
    if canvas == "lod1":
        # Distant LOD: plain olive canvas factor (no embedded textures keeps the LOD1 tiny).
        m = bpy.data.materials.new("iron_valley_canvas_lod1")
        m.use_nodes = True
        bsdf = m.node_tree.nodes.get("Principled BSDF")
        bsdf.inputs["Base Color"].default_value = (0.052, 0.068, 0.030, 1.0)
        bsdf.inputs["Roughness"].default_value = 0.9
        m.use_backface_culling = False
        mats["canvas"] = m
    elif canvas:
        mats["canvas"] = prop_lib.make_original_material(
            "iron_valley_tarp_canvas",
            TARP_DIR / "tarp_canvas_albedo.png",
            normal_path=TARP_DIR / "tarp_canvas_n.png",
            orm_path=TARP_DIR / "tarp_canvas_orm.png",
            roughness=0.9,
            double_sided=True,
        )
    return mats


def sandbag_wall(acc: kit.Acc, p0, p1, *, h: float = BAG_H, t: float = BAG_T, seed: float = 0.0, lod1: bool = False) -> None:
    """Straight sandbag wall (rounded, slightly sagging top) from p0 to p1 on the ground."""
    p0, p1 = Vector((p0[0], p0[1], 0.0)), Vector((p1[0], p1[1], 0.0))
    d = p1 - p0
    length = d.length
    if length < 1.0:
        return
    fwd = d / length
    side = Vector((-fwd.y, fwd.x, 0.0))
    ht = t * 0.5
    prof = [(-ht, -4.0), (-ht, h * 0.7), (-ht * 0.72, h - 3.0), (0.0, h), (ht * 0.72, h - 3.0), (ht, h * 0.7), (ht, -4.0)]
    n = 1 if lod1 else max(1, int(length // 24.0))
    rings = []
    for i in range(n + 1):
        s = i / n
        sag = 0.0 if lod1 else (kit.hash01(seed, i, 5.0) - 0.5) * 4.0
        base = p0 + d * s
        rings.append([acc.bm.verts.new(base + side * y + Vector((0.0, 0.0, z + (sag if z > h * 0.5 else 0.0)))) for y, z in prof])
    for a, b in zip(rings[:-1], rings[1:]):
        for k in range(len(prof) - 1):
            acc.bm.faces.new([a[k], b[k], b[k + 1], a[k + 1]])
        acc.bm.faces.new([a[-1], b[-1], b[0], a[0]])
    acc.bm.faces.new(list(reversed(rings[0])))
    acc.bm.faces.new(rings[-1])


def crate(acc: kit.Acc, metal: kit.Acc | None, center, size, yaw: float = 0.0) -> None:
    acc.box(center, size, rot=(0.0, 0.0, yaw), bevel=0.8)


def add_sandbags(acc: kit.Acc, *, lod1: bool) -> None:
    c = BAG_T * 0.5
    # back wall + two side walls; short wing stubs either side of the +X entrance
    sandbag_wall(acc, (BAG_X0 + c, -BAG_HY + c), (BAG_X0 + c, BAG_HY - c), seed=1.0, lod1=lod1)
    sandbag_wall(acc, (BAG_X0 + c, BAG_HY - c), (BAG_X1 - c, BAG_HY - c), seed=2.0, lod1=lod1)
    sandbag_wall(acc, (BAG_X0 + c, -BAG_HY + c), (BAG_X1 - c, -BAG_HY + c), seed=3.0, lod1=lod1)
    sandbag_wall(acc, (BAG_X1 - c, BAG_HY - c), (BAG_X1 - c, 52.0), seed=4.0, lod1=lod1)
    sandbag_wall(acc, (BAG_X1 - c, -BAG_HY + c), (BAG_X1 - c, -52.0), seed=5.0, lod1=lod1)


def add_tent(canvas: kit.Acc, wood: kit.Acc, *, lod1: bool) -> None:
    x0, x1, hy = TENT_X0, TENT_X1, TENT_HY
    ov = 10.0  # roof overhang past the walls
    eave_out = EAVE_Z - 6.0
    for s in (-1.0, 1.0):
        # roof slope (eave overhang -> ridge)
        canvas.poly([(x0 - 6, s * (hy + ov), eave_out), (x1 + 6, s * (hy + ov), eave_out), (x1 + 6, 0.0, RIDGE_Z), (x0 - 6, 0.0, RIDGE_Z)])
        # vertical side wall
        canvas.poly([(x0, s * hy, 0.0), (x1, s * hy, 0.0), (x1, s * hy, EAVE_Z), (x0, s * hy, EAVE_Z)])
    # back gable (closed)
    canvas.poly([(x0, -hy, 0.0), (x0, hy, 0.0), (x0, hy, EAVE_Z), (x0, 0.0, RIDGE_Z), (x0, -hy, EAVE_Z)])
    # front gable with door opening
    for s in (-1.0, 1.0):
        canvas.poly([(x1, s * DOOR_HW, 0.0), (x1, s * hy, 0.0), (x1, s * hy, EAVE_Z), (x1, s * DOOR_HW, DOOR_H)])
    canvas.poly([(x1, -DOOR_HW, DOOR_H), (x1, -hy, EAVE_Z), (x1, 0.0, RIDGE_Z), (x1, hy, EAVE_Z), (x1, DOOR_HW, DOOR_H)])
    if not lod1:
        # rolled-up door flaps
        for s in (-1.0, 1.0):
            canvas.cyl((x1 + 4.0, s * (DOOR_HW + 4.0), 4.0), (x1 + 4.0, s * (DOOR_HW + 10.0), DOOR_H - 4.0), 5.0, seg=6)
        # guy ropes to pegs (thin canvas-coloured strips) along both eaves
        for s in (-1.0, 1.0):
            for x in (x0 + 8.0, (x0 + x1) * 0.5, x1 - 8.0):
                top = Vector((x, s * (hy + ov), eave_out))
                peg = Vector((x, s * (hy + 40.0), 0.0))
                wood.prism(top, peg, 1.2)
                wood.box((peg.x, peg.y, 3.0), (3.0, 3.0, 10.0))
    # poles + ridge beam
    for x in (x0 + 2.0, x1 - 2.0):
        wood.box((x, 0.0, RIDGE_Z * 0.5), (5.0, 5.0, RIDGE_Z))
    wood.box(((x0 + x1) * 0.5, 0.0, RIDGE_Z - 4.0), (x1 - x0 + 10.0, 5.0, 5.0))


def add_interior(accs: dict, *, lod1: bool) -> None:
    wood, crate_acc, metal, radio, face, board = (accs[k] for k in ("wood", "crate", "metal", "radio", "radio_face", "board"))
    # Field table (along Y, against the back half of the tent)
    tx, ty, tz = -40.0, -10.0, 30.0
    wood.box((tx, ty, tz), (40.0, 84.0, 3.0))
    if not lod1:
        for sx in (-1.0, 1.0):
            for sy in (-1.0, 1.0):
                wood.box((tx + sx * 16.0, ty + sy * 38.0, tz * 0.5), (3.0, 3.0, tz))
        # field chair
        wood.box((tx + 30.0, ty + 18.0, 17.0), (16.0, 16.0, 2.5))
        wood.box((tx + 38.0, ty + 18.0, 26.0), (2.5, 16.0, 18.0))
        for sx in (-1.0, 1.0):
            for sy in (-1.0, 1.0):
                wood.box((tx + 30.0 + sx * 6.5, ty + 18.0 + sy * 6.5, 8.5), (2.0, 2.0, 17.0))
    # Radio set on the table (stock W:ET command-post panels), facing +X
    rx, ry = tx - 6.0, ty - 18.0
    radio.box((rx, ry, tz + 13.0), (16.0, 30.0, 24.0))
    face.poly(
        [(rx + 8.1, ry - 14.0, tz + 2.5), (rx + 8.1, ry + 14.0, tz + 2.5), (rx + 8.1, ry + 14.0, tz + 23.5), (rx + 8.1, ry - 14.0, tz + 23.5)],
        [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)],
    )
    if not lod1:
        radio.box((rx - 1.0, ry + 30.0, tz + 7.0), (12.0, 18.0, 12.0))  # field telephone / battery box
        metal.cyl((rx + 2.0, ry - 12.0, tz + 25.0), (rx + 2.0, ry - 12.0, tz + 60.0), 0.8, 0.5, seg=5)  # set whip
        metal.box((rx + 5.0, ry + 10.0, tz + 3.0), (8.0, 10.0, 3.0))  # handset
    # Map board on an easel against the back wall, facing +X
    bx = TENT_X0 + 12.0
    board.poly(
        [(bx, 34.0, 34.0), (bx, -34.0, 34.0), (bx, -34.0, 84.0), (bx, 34.0, 84.0)],
        [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)],
    )
    wood.box((bx - 1.5, 0.0, 59.0), (2.0, 72.0, 54.0))
    if not lod1:
        for sy in (-1.0, 1.0):
            wood.prism((bx - 2.0, sy * 30.0, 0.0), (bx - 2.0, sy * 30.0, 92.0), 3.0)
    # Ammo / supply crates by the entrance
    crate_acc.box((TENT_X1 + 26.0, 76.0, 12.0), (30.0, 22.0, 24.0), bevel=0.8)
    crate_acc.box((TENT_X1 + 26.0, 76.0, 36.0), (26.0, 20.0, 24.0), rot=(0.0, 0.0, 12.0), bevel=0.8)
    if not lod1:
        crate_acc.box((TENT_X1 + 26.0, -80.0, 10.0), (34.0, 20.0, 20.0), rot=(0.0, 0.0, -8.0), bevel=0.8)
        crate_acc.box((-60.0, 56.0, 11.0), (36.0, 22.0, 22.0), bevel=0.8)


def add_antenna(metal: kit.Acc, wood: kit.Acc, *, lod1: bool) -> None:
    base = Vector((-112.0, -96.0, 40.0))
    tip = Vector((-112.0, -96.0, 300.0))
    wood.box((base.x, base.y, 20.0), (8.0, 8.0, 52.0))
    metal.cyl(base, tip, 2.2, 0.8, seg=6)
    if not lod1:
        metal.cyl((tip.x, tip.y, 280.0), (tip.x, tip.y, 286.0), 4.0, 4.0, seg=6)
        for ang in (30.0, 150.0, 270.0):
            a = math.radians(ang)
            anchor = Vector((base.x + math.cos(a) * 90.0, base.y + math.sin(a) * 90.0, 0.0))
            # keep anchors inside the footprint
            anchor.x = max(-136.0, min(136.0, anchor.x))
            anchor.y = max(-120.0, min(120.0, anchor.y))
            metal.prism(Vector((tip.x, tip.y, 230.0)), anchor, 0.7)
        # coax cable from mast foot to the tent
        metal.prism(Vector((base.x + 2.0, base.y + 4.0, 26.0)), Vector((TENT_X0, -40.0, 30.0)), 1.0)


def add_collision() -> None:
    c = BAG_T * 0.5
    kit.col_box_minmax("bags_back", (BAG_X0, -BAG_HY, -4.0), (BAG_X0 + BAG_T, BAG_HY, BAG_H - 2.0))
    kit.col_box_minmax("bags_north", (BAG_X0 + BAG_T, BAG_HY - BAG_T, -4.0), (BAG_X1, BAG_HY, BAG_H - 2.0))
    kit.col_box_minmax("bags_south", (BAG_X0 + BAG_T, -BAG_HY, -4.0), (BAG_X1, -BAG_HY + BAG_T, BAG_H - 2.0))
    kit.col_box_minmax("bags_wing_n", (BAG_X1 - BAG_T, 52.0 - c, -4.0), (BAG_X1, BAG_HY - BAG_T, BAG_H - 2.0))
    kit.col_box_minmax("bags_wing_s", (BAG_X1 - BAG_T, -BAG_HY + BAG_T, -4.0), (BAG_X1, -52.0 + c, BAG_H - 2.0))
    # canvas walls (stop players walking through the tent sides / back)
    kit.col_box_minmax("tent_back", (TENT_X0 - 2.0, -TENT_HY, 0.0), (TENT_X0 + 2.0, TENT_HY, EAVE_Z), surface="")
    for s, name in ((-1.0, "tent_south"), (1.0, "tent_north")):
        kit.col_box_minmax(name, (TENT_X0, s * TENT_HY - 2.0, 0.0), (TENT_X1, s * TENT_HY + 2.0, EAVE_Z))
    for s, name in ((-1.0, "tent_front_s"), (1.0, "tent_front_n")):
        lo, hi = sorted((s * DOOR_HW, s * TENT_HY))
        kit.col_box_minmax(name, (TENT_X1 - 2.0, lo, 0.0), (TENT_X1 + 2.0, hi, EAVE_Z))
    # Field table (see add_interior): the volume under the top is movement-only clip so shots and
    # sight pass between the legs; the top, legs and the radio sets on it are solid.
    tx, ty, tz = -40.0, -10.0, 30.0
    prop_lib.add_col_box("table", center=(-40.0, -10.0, 16.0), size=(40.0, 84.0, 32.0), surface="wood", clip=True)
    prop_lib.add_col_box("table_top", center=(tx, ty, tz), size=(40.0, 84.0, 3.0), surface="wood")
    for i, (sx, sy) in enumerate(((-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0))):
        prop_lib.add_col_box(
            f"table_leg_{i}", center=(tx + sx * 16.0, ty + sy * 38.0, tz * 0.5), size=(3.0, 3.0, tz), surface="wood"
        )
    rx, ry = tx - 6.0, ty - 18.0
    prop_lib.add_col_box("radio", center=(rx + 0.05, ry, tz + 13.0), size=(16.1, 30.0, 24.0), surface="metal")
    prop_lib.add_col_box("radio_battery", center=(rx - 1.0, ry + 30.0, tz + 7.0), size=(12.0, 18.0, 12.0), surface="metal")
    kit.col_box_minmax("crates_n", (TENT_X1 + 10.0, 64.0, 0.0), (TENT_X1 + 42.0, 88.0, 48.0), surface="wood")


def build(manifest: dict, *, lod1: bool) -> None:
    prop_lib.reset_scene()
    mats = make_materials(manifest, canvas="lod1" if lod1 else True)
    sfx = "_lod1" if lod1 else ""
    accs = {
        "bags": kit.Acc("cp_sandbags" + sfx, mats["bags"], units_per_tile=44.0),
        "canvas": kit.Acc("cp_canvas" + sfx, mats["canvas"], units_per_tile=96.0),
        "wood": kit.Acc("cp_wood" + sfx, mats["wood"], units_per_tile=64.0),
        "crate": kit.Acc("cp_crates" + sfx, mats["crate"], units_per_tile=28.0),
        "metal": kit.Acc("cp_metal" + sfx, mats["metal"], units_per_tile=32.0),
        "radio": kit.Acc("cp_radio" + sfx, mats["radio"], units_per_tile=28.0),
        "radio_face": kit.Acc("cp_radio_face" + sfx, mats["radio_face"], box_uv=False),
        "board": kit.Acc("cp_mapboard" + sfx, mats["board"], box_uv=False),
    }
    add_sandbags(accs["bags"], lod1=lod1)
    add_tent(accs["canvas"], accs["wood"], lod1=lod1)
    add_interior(accs, lod1=lod1)
    add_antenna(accs["metal"], accs["wood"], lod1=lod1)
    for a in accs.values():
        a.link()
    if not lod1:
        add_collision()


def main() -> None:
    args = parse_args()
    manifest = prop_lib.load_preview_manifest(args.preview_manifest)
    build(manifest, lod1=False)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(PROP_DIR / "preview.png", panel_size=384, samples=12)
    prop_lib.export_glb(PROP_DIR / "command_post.glb", include_collision=True)
    build(manifest, lod1=True)
    prop_lib.export_glb(PROP_DIR / "command_post_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
