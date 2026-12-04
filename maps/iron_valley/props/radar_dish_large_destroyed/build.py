#!/usr/bin/env python3
"""Deterministic Blender builder for `radar_dish_large_destroyed` (Iron Valley).

The demolished state of `radar_dish_large` (egw_objective destructible, effect radar_intel):
the same octagonal plinth and lattice pedestal, its top section buckled over toward -X, while
the whole head (turntable, operator cabin, yoke, counterweight and the wire-mesh parabolic dish)
has toppled off and lies tipped face-down on its rim on the +X side, the reflector crumpled and
torn open. Snapped girders and concrete chunks litter the plinth.

Geometry and materials come straight from `../radar_dish_large/build.py`, so both states match
exactly (same origin at the plinth centre on the ground, same stock VFS materials).

Footprint (local): x -100..+300, y -130..+130 (the fallen head lies on +X), max Z ~ 230.

Usage:
    blender --background --python maps/iron_valley/props/radar_dish_large_destroyed/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/radar_dish_large/textures.json
"""

from __future__ import annotations

import importlib.util
import math
import sys
from pathlib import Path

import bmesh
import bpy
from mathutils import Matrix, Vector

PROP_DIR = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("radar_dish_large_build", PROP_DIR.parent / "radar_dish_large" / "build.py")
rd = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(rd)

import blender_prop_lib as prop_lib  # noqa: E402
import blender_mesh_kit as kit  # noqa: E402

BREAK_Z = 132.0  # the pedestal buckles above this height
BEND_DEG = 32.0  # lean of the buckled top section (toward -X)
HEAD_HOME = Vector((175.0, 10.0, 0.0))  # where the toppled head comes to rest (x, y)
# reflector collision shell around the crumpled paraboloid (crumple noise is +-2.5u)
DISH_SHELL_FRONT = 3.0
DISH_SHELL_BACK = 7.0


def head_matrix() -> Matrix:
    """Pose of the toppled head: tipped ~70 deg face-down onto its rim, yawed and rolled."""
    pivot = rd.DISH_PIVOT
    rot = kit.rot_deg(0.0, 0.0, 28.0) @ kit.rot_deg(-10.0, 70.0, 0.0)
    return Matrix.Translation(HEAD_HOME) @ rot @ Matrix.Translation(-pivot)


def bend_tower(bm: bmesh.BMesh) -> None:
    """Buckle every vertex above BREAK_Z: rotate about a hinge line on the -X face."""
    for v in bm.verts:
        v.co = bent_point(v.co)


def bent_point(co: Vector) -> Vector:
    """Where `bend_tower` moves a pedestal point."""
    if co.z <= BREAK_Z:
        return co
    hinge = Vector((-rd.TOWER_HALF_BOT, 0.0, BREAK_Z))
    rot = Matrix.Rotation(math.radians(-BEND_DEG), 3, "Y")
    t = min(1.0, (co.z - BREAK_Z) / 18.0)  # short crumple zone above the break
    bent = hinge + rot @ (co - hinge)
    return co.lerp(bent, t)


def crumple(bm: bmesh.BMesh, amp: float, seed: float) -> None:
    for v in bm.verts:
        c = v.co
        v.co = c + Vector(
            (
                (kit.hash01(seed, c.x, c.y, c.z) - 0.5) * amp,
                (kit.hash01(seed + 1.0, c.x, c.y, c.z) - 0.5) * amp,
                (kit.hash01(seed + 2.0, c.x, c.y, c.z) - 0.5) * amp,
            )
        )


def tear_wire_mesh(obj: bpy.types.Object, *, keep: float) -> None:
    bm = bmesh.new()
    bm.from_mesh(obj.data)
    doomed = [f for f in bm.faces if kit.hash01(7.0, *f.calc_center_median()) > keep]
    bmesh.ops.delete(bm, geom=doomed, context="FACES")
    bm.to_mesh(obj.data)
    bm.free()


def ground_to(bms: list[bmesh.BMesh], objs: list[bpy.types.Object], z_floor: float) -> float:
    """Shift the toppled head so its lowest point rests at `z_floor`; returns the applied dz."""
    lo = min([v.co.z for bm in bms for v in bm.verts] + [(o.matrix_world @ v.co).z for o in objs for v in o.data.vertices])
    dz = z_floor - lo
    for bm in bms:
        bmesh.ops.translate(bm, vec=(0.0, 0.0, dz), verts=bm.verts)
    for o in objs:
        o.location.z += dz
    return dz


def make_materials(manifest: dict) -> dict:
    v = prop_lib.make_vfs_material
    return {
        "concrete": v("textures/miltary_wall/concrete_m01", fallback_srgb=(0.1904, 0.1924, 0.2054), roughness=0.92, preview_manifest=manifest),
        "frame": v("textures/metals_sd/detail_b", fallback_srgb=(0.1316, 0.1345, 0.1054), roughness=0.62, metallic=0.45, preview_manifest=manifest),
        "plate": v("textures/factory_sd/metal_wall1", fallback_srgb=(0.1570, 0.1573, 0.1757), roughness=0.68, metallic=0.35, preview_manifest=manifest),
        "mesh": v("textures/alpha/fence_m01", fallback_srgb=(0.0279, 0.0152, 0.0108), roughness=0.58, metallic=0.45,
                  alpha_mode="MASK", double_sided=True, preview_manifest=manifest),
    }


def build(manifest: dict, *, lod1: bool) -> None:
    prop_lib.reset_scene()
    m = make_materials(manifest)
    sfx = "_lod1" if lod1 else ""

    # --- Standing base: plinth + buckled pedestal -------------------------------------------
    bm_conc, bm_tower = bmesh.new(), bmesh.new()
    rd.add_plinth(bm_conc, bm_tower, lod1=lod1)
    rd.add_pedestal_tower(bm_tower, lod1=lod1)
    bend_tower(bm_tower)

    # --- Toppled head ------------------------------------------------------------------------
    bm_head_frame, bm_head_plate = bmesh.new(), bmesh.new()
    rd.add_turntable_and_cabin(bm_head_frame, bm_head_plate, lod1=lod1)
    rd.add_yoke_and_trunnion(bm_head_frame, bm_head_plate, lod1=lod1)
    rd.add_counterweight(bm_head_frame, bm_head_plate, lod1=lod1)
    rd.add_parabolic_dish(bm_head_frame, bm_head_plate, m["mesh"], lod1=lod1)
    wire = bpy.data.objects.get("radar_wire_mesh")
    wire.name = "radar_wire_mesh" + sfx
    hm = head_matrix()
    bmesh.ops.transform(bm_head_frame, matrix=hm, verts=bm_head_frame.verts)
    bmesh.ops.transform(bm_head_plate, matrix=hm, verts=bm_head_plate.verts)
    wire.data.transform(hm)
    if not lod1:
        crumple(bm_head_frame, 3.0, 11.0)
        crumple(bm_head_plate, 2.0, 12.0)
        tear_wire_mesh(wire, keep=0.62)
        crumple_bm = bmesh.new()
        crumple_bm.from_mesh(wire.data)
        crumple(crumple_bm, 5.0, 13.0)
        crumple_bm.to_mesh(wire.data)
        crumple_bm.free()
    else:
        tear_wire_mesh(wire, keep=0.75)
    dz = ground_to([bm_head_frame, bm_head_plate], [wire], -6.0)

    # --- Debris: snapped girders and concrete chunks ------------------------------------------
    debris = kit.Acc("radar_debris" + sfx, m["frame"], units_per_tile=64.0)
    rubble = kit.Acc("radar_rubble" + sfx, m["concrete"], units_per_tile=96.0)
    n_gird = 3 if lod1 else 7
    for i in range(n_gird):
        a = kit.hash01(i, 1.0) * math.tau
        r = 70.0 + 120.0 * kit.hash01(i, 2.0)
        p0 = Vector((math.cos(a) * r * 0.6 + 40.0, math.sin(a) * r * 0.6, 2.0 + 30.0 * (rd.PLINTH_H / 28.0) * (r < 90.0)))
        p1 = p0 + Vector((math.cos(a + 1.3) * 60.0, math.sin(a + 1.3) * 60.0, 6.0 + 10.0 * kit.hash01(i, 3.0)))
        debris.prism(p0, p1, 5.0, 5.0)
    if not lod1:
        for i in range(9):
            a = kit.hash01(i, 4.0) * math.tau
            r = 92.0 + 50.0 * kit.hash01(i, 5.0)
            c = Vector((math.cos(a) * r, math.sin(a) * r, 0.0))
            s = 8.0 + 10.0 * kit.hash01(i, 6.0)
            rubble.hull([(c.x + s * (kit.hash01(i, k, 7.0) - 0.5) * 2, c.y + s * (kit.hash01(i, k, 8.0) - 0.5) * 2, -2.0 + s * kit.hash01(i, k, 9.0)) for k in range(8)])

    rd.finalize_bmesh_object("radar_concrete" + sfx, bm_conc, m["concrete"], units_per_tile=96.0)
    rd.finalize_bmesh_object("radar_tower" + sfx, bm_tower, m["frame"], units_per_tile=64.0)
    rd.finalize_bmesh_object("radar_head_frame" + sfx, bm_head_frame, m["frame"], units_per_tile=64.0)
    rd.finalize_bmesh_object("radar_head_plate" + sfx, bm_head_plate, m["plate"], units_per_tile=96.0)
    debris.link()
    rubble.link()

    if not lod1:
        add_collision(hm, dz)


def add_collision(hm: Matrix, dz: float) -> None:
    r_oct = rd.PLINTH_FLAT_W / (2.0 * math.cos(math.pi / 8.0))
    pts = []
    for z in (0.0, rd.PLINTH_H):
        for i in range(8):
            a = math.radians(22.5 + i * 45.0)
            pts.append((r_oct * math.cos(a), r_oct * math.sin(a), z))
    prop_lib.add_col_hull("plinth", pts, surface="")
    # standing lower pedestal frustum (to the break)
    t = (BREAK_Z - rd.TOWER_Z0) / (rd.TOWER_Z1 - rd.TOWER_Z0)
    half_break = rd.TOWER_HALF_BOT + (rd.TOWER_HALF_TOP - rd.TOWER_HALF_BOT) * t
    ped = []
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            ped.append((sx * (rd.TOWER_HALF_BOT + 3.0), sy * (rd.TOWER_HALF_BOT + 3.0), rd.PLINTH_H))
            ped.append((sx * (half_break + 3.0), sy * (half_break + 3.0), BREAK_Z))
    # the stump is an open X-braced lattice: movement-only frustum + solid corner legs (whole
    # legs, their tops buckled with the pedestal like `bend_tower` does to the render boxes)
    prop_lib.add_col_hull("pedestal", ped, surface="metal", clip=True)
    for label, leg in rd.pedestal_leg_hulls():
        prop_lib.add_col_hull(label, [tuple(bent_point(Vector(p))) for p in leg], surface="metal")
    # toppled head in its fallen pose: thin shell pieces around the crumpled reflector (a slab
    # across the bowl would be solid air in front of it). The wire mesh is torn open, so the
    # shell is movement-only; the solid dished hub plate + mounting drum stops shots.
    shift = Matrix.Translation((0.0, 0.0, dz)) @ hm
    for label, pts in rd.dish_shell_hulls(front=DISH_SHELL_FRONT, back=DISH_SHELL_BACK):
        prop_lib.add_col_hull(label, [tuple(shift @ p) for p in pts], surface="metal", clip=label != "dish_hub")
    cab = []
    for x in (-33.0, 35.0):
        for y in (-38.0, 38.0):
            for z in (200.0, 272.0):
                cab.append(tuple(shift @ Vector((x, y, z))))
    prop_lib.add_col_hull("cabin", cab, surface="metal")


def main() -> None:
    args = rd.parse_args()
    manifest = prop_lib.load_preview_manifest(args.preview_manifest)
    build(manifest, lod1=False)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(PROP_DIR / "preview.png", panel_size=384, samples=12)
    prop_lib.export_glb(PROP_DIR / "radar_dish_large_destroyed.glb", include_collision=True)
    build(manifest, lod1=True)
    prop_lib.export_glb(PROP_DIR / "radar_dish_large_destroyed_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
