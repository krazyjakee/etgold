#!/usr/bin/env python3
"""Build Iron Valley's field generator in id Tech 3 Z-up, with the flywheel facing +X.

    blender --background --python maps/ironvalley/props/field_generator/build.py
"""

import math
import sys
import tomllib
from pathlib import Path

from mathutils import Vector

PROP_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(PROP_DIR.parents[3] / ".agents/skills/etgold-prop-pipeline/scripts"))
import blender_mesh_kit as kit  # noqa: E402
import blender_prop_lib as prop_lib  # noqa: E402


def circle(segments):
    for i in range(segments):
        angle = math.tau * i / segments
        yield math.cos(angle), math.sin(angle)


def ring(acc, center, axis, outer, inner, width, segments=16):
    """Revolve a rectangular section to leave the bore open on both ends."""
    frame = kit.frame_from_axis(Vector(axis))
    half = width / 2
    profile = [(outer, -half), (outer, half), (inner, half), (inner, -half)]
    rows = []
    for c, s in circle(segments):
        rows.append([
            acc.bm.verts.new(Vector(center) + frame @ Vector((r * c, r * s, z)))
            for r, z in profile
        ])
    for i, row in enumerate(rows):
        prev = rows[i - 1]
        for j in range(4):
            acc.bm.faces.new((prev[j - 1], row[j - 1], row[j], prev[j]))


def skids(steel, deck, lod1):
    # The rails taper at both ends. Leave the outward-facing channel open on LOD0.
    section = [(9.5, 0), (13.5, 0)]
    if not lod1:
        section += [(13.5, 0.95), (11.25, 0.95), (11.25, 4.65), (13.5, 4.65)]
    section += [(13.5, 5.6), (9.5, 5.6)]
    for side in (-1, 1):
        ends = []
        for end in (-1, 1):
            verts = [
                steel.bm.verts.new((end * (24.5 + 1.25 * z), side * y, z))
                for y, z in section
            ]
            steel.bm.faces.new(verts)
            ends.append(verts)
        left, right = ends
        for i in range(len(section)):
            steel.bm.faces.new((left[i - 1], left[i], right[i], right[i - 1]))

    deck.box((0, 0, 4.9), (39, 20.6, 1.8))
    if lod1:
        return
    for x in (-18.5, 18.5):
        steel.box((x, 0, 3.4), (3.6, 23, 3.8))
    for x in (-13.5, 11.5):
        for side in (-1, 1):
            steel.box((x, side * 11.5, 6.2), (4.4, 3.8, 1.4))
            steel.box((x, side * 10.4, 8.4), (4.4, 1.5, 3))
            steel.cyl((x, side * 12.2, 6.65), (x, side * 12.2, 7.75), 0.65, seg=6)


def housing(body, steel, lod1):
    shoulders = [(11.5, 28.4), (9, 31.3)] if lod1 else [(11.5, 28), (10.6, 30), (8.6, 31.3)]
    body.hull(
        (x, side * y, z)
        for x in (-18, 16)
        for side in (-1, 1)
        for y, z in [(11.5, 5.5), *shoulders]
    )
    if lod1:
        return

    body.box((-1, 0, 27.5), (34.5, 23.5, 1))
    for side in (-1, 1):
        body.box((-1, side * 11.55, 17.2), (30.4, 0.9, 21.4))
        for x in (-17.8, 15.8):
            body.box((x, side * 11.3, 16.6), (1.2, 1.2, 22.2))
        for i in range(4):
            body.box((16.05, side * 4.8, 22.8 + i * 1.85), (1.1, 7.2, 0.95), rot=(0, -18, 0))
    for i in range(7):
        z = 10.6 + i * 2.25
        body.box((6.2, -12.05, z), (12.2, 1.2, 1.05), rot=(18, 0, 0))
        body.box((3, 12.05, z), (16.5, 1.2, 1.05), rot=(-18, 0, 0))
    body.box((-18.15, 0, 16), (1.1, 16, 16.5))
    for i in range(5):
        body.box((-18.75, 0, 10.5 + i * 2), (1, 11.5, 0.95), rot=(0, 18, 0))

    steel.cyl((1, 0, 31), (1, 0, 32), 2.4, seg=10)
    ring(steel, (1, 0, 33.4), (0, 1, 0), 2.58, 1.42, 1.16, 12)


def alternator(iron, steel, lod1):
    if lod1:
        iron.cyl((15.6, 0, 14), (20.8, 0, 14), 8.5, seg=10)
        steel.cyl((20.6, 0, 14), (22.9, 0, 14), 8.3, seg=10)
        return
    # Step the drum in slightly so its outer faces don't coincide with the flywheel rim.
    iron.cyl((15.6, 0, 14), (20.8, 0, 14), 8.2, seg=16)
    iron.cyl((15.65, 0, 14), (16.95, 0, 14), 8.9, seg=16)
    ring(steel, (21.75, 0, 14), (1, 0, 0), 8.4, 6.4, 2.3)
    steel.cyl((20.4, 0, 14), (23.2, 0, 14), 2.9, seg=12)
    steel.cyl((22.9, 0, 14), (24, 0, 14), 1.35, seg=6)
    for i, (c, s) in enumerate(circle(5)):
        steel.box((21.45, -4.5 * s, 14 + 4.5 * c), (1.5, 1.55, 5.2), rot=(72 * i, 0, 0))


def fuel_tank(tank, steel, lod1):
    tank.cyl((-21.2, -10.8, 34.4), (-21.2, 10.8, 34.4), 5.6, seg=10 if lod1 else 16)
    if lod1:
        tank.cyl((-21.2, 0, 39.8), (-21.2, 0, 41.6), 2)
        return
    tank.cyl((-21.2, 0, 39.8), (-21.2, 0, 41.2), 1.9, seg=12)
    tank.cyl((-21.2, 0, 41.05), (-21.2, 0, 41.75), 2.25, seg=12)
    for side in (-1, 1):
        ring(tank, (-21.2, side * 10.6, 34.4), (0, 1, 0), 5.85, 4.9, 0.9)
        ring(steel, (-21.2, side * 6.2, 34.4), (0, 1, 0), 5.95, 5.35, 1.35)
        steel.hull(
            (x, side * y, z)
            for y in (5.2, 7.2)
            for x, z in [(-26.4, 29.8), (-17.2, 29.8), (-17.2, 24.5), (-25.2, 28.2)]
        )
    steel.cyl((-19.3, 0, 24.5), (-19.3, 0, 30.7), 0.55)
    steel.cyl((-19.4, 0, 25), (-16.2, 0, 25), 0.55)


def exhaust(iron, lod1):
    seg = 6 if lod1 else 10
    iron.cyl((-10.5, 10.7, 15.2), (-10.5, 15.3, 15.2), 1.35, seg=seg)
    iron.cyl((-10.5, 14.8, 15.2), (-10.5, 14.8, 22.4), 1.35, seg=seg)
    iron.cyl((-10.5, 14.8, 21.8), (-10.5, 14.8, 37.8), 2.6, seg=8 if lod1 else 12)
    iron.cyl((-10.5, 14.8, 37.7), (-10.5, 14.8, 46.3 if lod1 else 45.9), 1.45, seg=seg)
    if lod1:
        return
    iron.sphere((-10.5, 14.8, 15.2), 1.45, seg=10)
    for z in (22, 37.6):
        iron.cyl((-10.5, 14.8, z - 0.5), (-10.5, 14.8, z + 0.5), 2.95, seg=12)
    iron.box((-10.5, 12.8, 31), (1.8, 4.4, 1.4))
    iron.box((-10.5, 16.05, 45.45), (1.2, 1.4, 1.2))
    iron.cyl((-10.5, 14.73, 46.23), (-10.5, 14.97, 46.67), 1.85, seg=10)


def controls(body, panel, steel, lod1):
    # Map the whole gauge texture onto the -Y face, independent of the housing's tile scale.
    panel.box((-7.2, -16.65, 20.8), (8.4, 0.5, 10.2))
    for face in panel.bm.faces:
        for loop in face.loops:
            x, _, z = loop.vert.co
            loop[panel.uv].uv = ((x + 11.4) / 8.4, (z - 15.7) / 10.2)
    if lod1:
        body.box((-7.2, -14.1, 20.8), (11.4, 5.4, 13))
        return
    body.box((-7.2, -13.9, 20.8), (11, 5, 12.8))
    body.box((-7.2, -16.25, 20.8), (11.4, 0.85, 13.2))
    for z in (17.2, 24.4):
        body.box((-1.6, -15.4, z), (1.4, 1.6, 2))
    for x in (-9.4, -5):
        body.cyl((x, -13.9, 12.8), (x, -13.9, 14.8), 0.75)
    ring(steel, (-7.2, -17, 23.4), (0, 1, 0), 2.3, 1.65, 0.9, 12)
    steel.box((-7.4, -16.95, 23.7), (0.35, 0.35, 1.6), rot=(0, -35, 0))
    steel.cyl((-7.2, -17.25, 18), (-7.2, -16.55, 18), 1.15, seg=10)
    steel.box((-7.2, -17.3, 17.3), (0.75, 0.85, 2.5))


def collision():
    for label, center, size in [
        ("skid_l", (0, 11.5, 2.8), (58, 4, 5.6)),
        ("skid_r", (0, -11.5, 2.8), (58, 4, 5.6)),
        ("housing", (-1, 0, 17.65), (34, 23, 27.3)),
        ("ctrlbox", (-7.2, -14.1, 20.8), (11.4, 5.3, 13)),
        ("muffler", (-10.5, 14.8, 29.8), (5.2, 5.2, 16)),
    ]:
        prop_lib.add_col_box(label, center, size, surface="metal")
    prop_lib.add_col_hull(
        "alternator",
        [(x, 8.4 * c, 14 + 8.4 * s) for x in (15.8, 23) for c, s in circle(8)],
        surface="metal",
    )
    prop_lib.add_col_hull(
        "fueltank",
        [(-21.2 + 5.6 * c, y, 34.4 + 5.6 * s) for y in (-10.8, 10.8) for c, s in circle(8)],
        surface="metal",
    )


def build_geometry(manifest, *, lod1):
    prop_lib.reset_scene()
    with (PROP_DIR / "prop.toml").open("rb") as source:
        materials = tomllib.load(source)["material"]
    parts = {}
    for entry in materials:
        slot = entry["slot"]
        material = prop_lib.make_vfs_material(
            entry["vfs_path"],
            fallback_srgb=entry["fallback_srgb"],
            metallic=entry["metallic"],
            roughness=entry["roughness"],
            preview_manifest=manifest,
        )
        parts[slot] = kit.Acc(slot, material, box_uv=slot != "control_panel")

    steel = parts["steel_hardware"]
    body = parts["engine_housing"]
    iron = parts["alternator_cast_iron"]
    skids(steel, parts["skid_deck"], lod1)
    housing(body, steel, lod1)
    alternator(iron, steel, lod1)
    fuel_tank(parts["fuel_tank"], steel, lod1)
    exhaust(iron, lod1)
    controls(body, parts["control_panel"], steel, lod1)
    for part in parts.values():
        part.link()
    if not lod1:
        collision()


if __name__ == "__main__":
    prop_lib.build_static_prop(PROP_DIR, PROP_DIR.name, build_geometry)
