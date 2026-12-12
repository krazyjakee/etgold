"""Dublon demolition targets. Imported by build_military.py inside Blender.

All dimensions are local to the corresponding egw_objective, in Z-up map units.
The server owns the state-dependent collision. Low debris is decorative so cleared
routes stay open, even before the timed cave-ins replace the bunker interiors.
"""

import math
import random

from mathutils import Matrix

import dublon_kit as K
from dublon_kit import Acc, prop_lib

ASHLAR = "textures/egypt_walls_sd/roughbrick01"


def link(*meshes):
    for mesh in meshes:
        K.link_acc(mesh, outward=True)


# Pairs of signs facing +/-Y and +/-X respectively (mount depth, centre Z, width).
# Keep them on the built mesh so the server's state swap removes every marking.
MARKS = {
    "oil_depot_pumps": ((58, 54, 58), (88, 62, 46)),
    "harbor_seawall_gate": ((30, 65, 64), (123, 64, 42)),
    "aa_fire_control": ((103, 25, 44), (103, 25, 44)),
    "comms_sluice_valve": ((24, 42, 42),),
    "causeway_gatehouse": ((26, 62, 64), (140, 64, 44)),
    "roro_hq_pillars": ((62, 62, 58), (62, 62, 58)),
    "citadel_bulkhead": ((76, 55, 60),),
    "hospital_rail_depot": ((59, 55, 56), (94, 54, 56)),
}


def target_plates(c, mounts):
    plate = Acc("sign_plate", c.m.factor("dublon_charcoal", (0.105, 0.095, 0.08), rough=0.8))
    yellow = c.m.factor("dublon_signal_yellow", (1.0, 0.78, 0.12), rough=0.8,
                        emissive=(0.32, 0.16, 0.005))
    paint = Acc("demolition_cross", yellow)
    bolts = Acc("sign_rivets", c.steel, units_per_tile=24)
    for axis, (depth, height, size) in enumerate(mounts):
        for side in (0, 1):
            frame = Matrix.Rotation((axis / 2 + side) * math.pi, 4, "Z")
            frame @= Matrix.Translation((0, -depth, height))
            plate.box((0, 0, 0), (size, 5, size), matrix=frame, bevel=0 if c.lod1 else 1.5)
            # One continuous stroke and two half strokes avoid coplanar yellow faces.
            length, width = size * 1.05, size * 0.18
            paint.box((0, -3, 0), (length, 2, width), rot=(0, 45, 0), matrix=frame)
            other = frame @ Matrix.Rotation(-math.pi / 4, 4, "Y")
            for s in (-1, 1):
                paint.box((s * (length + width) / 4, -3, 0),
                          ((length - width) / 2, 2, width), matrix=other)
            if not c.lod1:
                for x, z in ((-1, 0), (1, 0), (0, 1), (0, -1)):
                    bolts.box((x * size * .42, -3, z * size * .42), (3, 2, 3), matrix=frame)
    link(plate, paint, bolts)


def handwheel(c, center, radius, fallen=False):
    paint = c.m.factor("dublon_oxide_red", (0.73, 0.19, 0.095), rough=0.78)
    rim = Acc("wheel", paint)
    x, y, z = center
    count = 10 if c.lod1 else 18
    points = [(x + radius * math.cos(i * math.tau / count),
               y + radius * math.sin(i * math.tau / count), z) for i in range(count)]
    for a, b in zip(points, points[1:] + points[:1]):
        rim.cyl(a, b, 2.5, seg=6)
    for i in range(0, count, 2 if c.lod1 else 3):
        rim.cyl(center, points[i], 1.4, seg=5)
    rim.cyl((x, y, z - (4 if fallen else 6)), (x, y, z + 3), 5)
    link(rim)


def sluice(c, collide):
    base = Acc("plinth", c.conc, units_per_tile=96)
    body = Acc("valve_housing", c.steel, units_per_tile=64)
    pipe = Acc("feed_pipes", c.rust, units_per_tile=48)
    bands = Acc("flanges", c.dark, units_per_tile=48)
    base.box((0, 0, 5), (96, 64, 10))
    body.box((0, 0, 41), (46, 44, 62), bevel=2)
    for z in (14, 68):
        bands.box((0, 0, z), (50, 48, 6))
    for s in (-1, 1):
        x = s * 36
        pipe.cyl((x, 0, 10), (x, 0, 42), 11, seg=10)
        pipe.cyl((s * 22, 0, 40), (s * 37, 0, 40), 11, seg=10)
        bands.cyl((x, 0, 10), (x, 0, 14), 13)
        bands.cyl((s * 23, 0, 40), (s * 27, 0, 40), 14)
        if not c.lod1:
            for side in (-1, 1):
                bands.box((s * 20, side * 22, 41), (4, 4, 48))
    pipe.cyl((0, 0, 72), (0, 0, 80), 18, 10)
    bands.cyl((0, 0, 80), (0, 0, 91), 5)
    handwheel(c, (0, 0, 93), 27)
    link(base, body, pipe, bands)
    if collide:
        prop_lib.add_col_box("foot", (0, 0, 5), (96, 64, 10))
        prop_lib.add_col_box("housing", (0, 0, 41), (50, 48, 62), surface="metal")
        for s in (-1, 1):
            prop_lib.add_col_box(f"pipe_{s}", (s * 36, 0, 30), (22, 22, 40), surface="metal")


def gatehouse(c, collide):
    stone = Acc("ashlar", c.m.vfs(ASHLAR), units_per_tile=96)
    cap = Acc("coping", c.conc, units_per_tile=96)
    leaves = Acc("gate", c.steel, units_per_tile=96)
    iron = Acc("straps", c.dark, units_per_tile=64)
    bolts = Acc("rivets", c.rust, units_per_tile=32)
    for s in (-1, 1):
        pier = [(s * x, y, z) for z, edge, d in ((-6, 144, 32), (116, 136, 27))
                for x in (84, edge) for y in (-d, d)]
        stone.hull(pier)
        cap.box((s * 110, 0, 122), (60, 62, 12), bevel=2)
        leaves.box((s * 42, 0, 56), (84, 44, 116), bevel=1.5)
        for face in (-1, 1):
            for z in (10, 43, 78, 108):
                iron.box((s * 42, face * 23, z), (82, 4, 7))
                if not c.lod1:
                    for x in (38, 56, 74):
                        bolts.cyl((s * x, face * 24, z), (s * x, face * 27, z), 1.6, seg=6)
        if collide:
            prop_lib.add_col_hull(f"pier_{s}", pier)
            prop_lib.add_col_box(f"coping_{s}", (s * 110, 0, 122), (60, 62, 12))
    if collide:
        prop_lib.add_col_box("leaves", (0, 0, 56), (168, 44, 116), surface="metal")
    link(stone, cap, leaves, iron, bolts)


def pillars(c, collide):
    stone = Acc("pillars", c.board, units_per_tile=128)
    base = Acc("foot", c.conc, units_per_tile=96)
    steel = Acc("hoops", c.dark, units_per_tile=48)
    base.box((0, 0, 7), (128, 128, 14))
    if collide:
        prop_lib.add_col_box("foot", (0, 0, 7), (128, 128, 14))
    for s in (-1, 1):
        for t in (-1, 1):
            pts = [(s * 32 + x, t * 32 + y, z)
                   for z, r in ((14, 29), (116, 24), (120, 21))
                   for x in (-r, r) for y in (-r, r)]
            stone.hull(pts)
            if collide:
                prop_lib.add_col_hull(f"pillar_{s}_{t}", pts)
            if not c.lod1:
                for z in (40, 84):
                    steel.box((s * 49, t * 62, z), (9, 4, 14))
                    steel.box((s * 62, t * 49, z), (4, 9, 14))
        for z in (40, 84):
            steel.box((0, s * 58, z), (122, 6, 10))
            steel.box((s * 58, 0, z), (6, 110, 10))
    link(stone, base, steel)


def bulkhead(c, collide):
    # Inside the 68 u radius ribs of tunnel_vault_straight, below the caged lamp.
    arch = Acc("vault", c.conc, units_per_tile=96)
    doors = Acc("blast_doors", c.steel, units_per_tile=96)
    straps = Acc("hinges", c.dark, units_per_tile=48)
    pts = [(x, y, z) for x, z in K.vault_profile(66, 60, 0, 10, rise=54) for y in (-70, 70)]
    arch.hull(pts)
    for face in (-1, 1):
        for s in (-1, 1):
            doors.box((s * 22, face * 72, 46), (44, 4, 92), bevel=1)
            for z in (14, 84):
                straps.box((s * 22, face * 75, z), (42, 4, 6))
                straps.cyl((s * 43, face * 76, z - 7), (s * 43, face * 76, z + 7), 3)
            if not c.lod1:
                for z in range(22, 81, 10):
                    straps.box((s * 38, face * 75, z), (3, 3, 3))
    link(arch, doors, straps)
    if collide:
        prop_lib.add_col_hull("vault", pts)


def rail_depot(c, collide):
    timber = Acc("cases", c.m.vfs(K.TEX_PLANKS), units_per_tile=72)
    ties = Acc("sleepers", c.m.vfs(K.TEX_TIMBER), units_per_tile=64)
    iron = Acc("banding", c.dark, units_per_tile=48)
    rails = Acc("tracks", c.rust, units_per_tile=64)
    for x in range(-80, 81, 40):
        ties.box((x, 0, 0), (12, 126, 10))
    for s in (-1, 1):
        rails.box((0, s * 42, 8), (192, 10, 6))
    for row, z in enumerate((31.5, 73.5)):
        for x in (-62, 0, 62):
            timber.box((x, 0, z), (61, 110, 41), bevel=1)
            for s in (-1, 1):
                if row == 0:
                    iron.box((x + s * 24, 0, 53), (5, 114, 86))
                if not c.lod1:
                    for dz in (-17, 17):
                        ties.box((x, s * 56, z + dz), (60, 4, 6))
                    ties.box((x, s * 56, z), (49, 4, 5), rot=(0, 32 * s, 0))
        if collide:
            prop_lib.add_col_box(f"cases_{row}", (0, 0, z), (185, 110, 41), surface="wood")
    link(timber, ties, iron, rails)


def debris(c, half_width, half_depth, seed, *, breach=False):
    """Irregular low burnt bed with broken masonry around the perimeter."""
    bed = Acc("scorch", c.burnt, units_per_tile=80)
    rock = Acc("fragments", c.rubble, units_per_tile=64)
    soot = Acc("cinders", c.m.factor("dublon_soot", (0.16, 0.14, 0.115), rough=1))
    for side in (-1, 1):
        x = side * half_width * (0.72 if breach else 0.4)
        w = half_width * (0.29 if breach else 0.63)
        rng = random.Random(seed + side)
        bed.hull([(x + w * math.cos(a), half_depth * math.sin(a), z)
                  for i in range(11) for a in [i * math.tau / 11]
                  for z in (-4, rng.uniform(2, 6))])
        # Keep the same large pieces on both sides in the distant model.
        for i in range(8 if c.lod1 else 30):
            a = rng.uniform(0, math.tau)
            dx = x + w * math.cos(a) * rng.uniform(.45, 1.1)
            dy = half_depth * math.sin(a) * rng.uniform(.55, 1.05)
            r = rng.uniform(7, 16) if i < 12 else rng.uniform(3, 8)
            mesh = rock if i % 3 else soot
            mesh.hull([(dx + rng.uniform(-r, r), dy + rng.uniform(-r, r), z)
                       for z in (-2, r * .72) for _ in range(5)])
    link(bed, rock, soot)


def broken_gate(c, collide, *, harbor):
    width = 128 if harbor else 144
    debris(c, width, 32, width, breach=True)
    blocks = Acc("pier_stumps", c.algae if harbor else c.m.vfs(ASHLAR), units_per_tile=96)
    torn = Acc("fallen_leaves", c.dark, units_per_tile=72)
    iron = Acc("twisted_straps", c.rust, units_per_tile=48)
    for s in (-1, 1):
        x = s * (width - 23)
        if harbor:
            blocks.box((x, 0, 4), (44, 55, 16), rot=(4, s * 6, 0), bevel=2)
            torn.box((s * 75, s * 4, 9), (59, 42, 5), rot=(s * 9, -s * 18, -13))
            for y in (-16, 16):
                bend = (s * 89, y + 4, 26 + s * 5)
                iron.prism((s * 46, y, 1), bend, 5)
                iron.prism(bend, (s * 110, y - 5, 8), 5)
                if not c.lod1:
                    iron.cyl((x, y, 7), (x + 4, y, 20), 3)
        else:
            # Dislodged courses, with one coping pitched off the surviving jamb.
            blocks.box((x, 0, 6), (46, 58, 20), rot=(0, s * 4, 0), bevel=2)
            blocks.box((x + s * 5, s * 9, 20), (32, 34, 15), rot=(6, -4, s * 13))
            blocks.box((s * 89, -s * 8, 12), (40, 54, 12), rot=(5, -s * 31, 8))
            torn.box((s * 76, s * 8, 5), (44, 36, 4), rot=(6, s * 8, s * 31))
            iron.prism((s * 61, s * 29, 0), (x, s * 18, 18), 4)
    link(blocks, torn, iron)


def broken_sluice(c, collide):
    debris(c, 48, 32, 42)
    pipes = Acc("broken_pipes", c.rust, units_per_tile=48)
    sockets = Acc("pipe_ends", c.dark, units_per_tile=48)
    for s in (-1, 1):
        pipes.cyl((s * 11, 8, 3), (s * 42, s * 7, 9), 10, 8, seg=10)
        sockets.cyl((s * 41, s * 7, 9), (s * 44, s * 7, 9), 6)
    sockets.box((1, 13, 7), (33, 26, 10), rot=(18, -8, 10))
    handwheel(c, (-8, -19, 8), 23, fallen=True)
    link(pipes, sockets)


def broken_concrete(c, collide, *, bunker):
    debris(c, 56, 72 if bunker else 56, 12 if bunker else 71)
    blocks = Acc("shattered_footings", c.board, units_per_tile=80)
    iron = Acc("rebar", c.rust, units_per_tile=48)
    doors = Acc("fallen_doors", c.dark, units_per_tile=72)
    for s in (-1, 1):
        for t in (-1, 1):
            x, y = s * (49 if bunker else 34), t * 37
            blocks.box((x, y, 4), (23 if bunker else 40, 38, 11),
                       rot=(t * 9, s * 10, s * t * 14), bevel=0 if c.lod1 else 2)
            iron.prism((x, y, 8), (x + t * 4, y, 18), 2)
            iron.prism((x + t * 4, y, 18), (x + t * 13, y + s * 5, 15), 2)
        if bunker:
            doors.box((s * 22, 0, 7), (42, 92, 6), rot=(s * 6, -s * 5, s * 9))
            iron.box((s * 22, s * 33, 14), (37, 6, 3), rot=(s * 6, -s * 5, s * 9))
    link(blocks, iron, doors)


def broken_depot(c, collide):
    debris(c, 92, 60, 108)
    planks = Acc("splinters", c.m.vfs(K.TEX_PLANKS), units_per_tile=72)
    burnt = Acc("charred_boards", c.burnt, units_per_tile=96)
    iron = Acc("bent_bands", c.rust, units_per_tile=48)
    rng = random.Random(30)
    for i in range(10 if c.lod1 else 22):
        mesh = burnt if i % 3 else planks
        mesh.box((rng.uniform(-50, 50), rng.uniform(-46, 46), rng.uniform(4, 9)),
                 (rng.uniform(48, 98), rng.uniform(8, 16), 5),
                 rot=(rng.uniform(-16, 16), rng.uniform(-9, 9), rng.uniform(-30, 30)))
    for s in (-1, 1):
        iron.box((s * 5, s * 42, 4), (182, 10, 7), rot=(0, 3, s * 6))
        iron.prism((s * 58, -33, 1), (s * 42, -12, 19), 5)
        iron.prism((s * 42, -12, 19), (s * 37, 18, 4), 5)
    link(planks, burnt, iron)
