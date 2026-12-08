"""Iron Valley interior: small village church pipe organ (cabinet, keydesk, three pipe towers).

Wall-hug, SOLID. 64 x 24 x 96u, back flush at Y = +12, faces -Y (gallery west wall).
    blender --background --python maps/ironvalley/props/organ_case/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (64, 24, 96),
    "solid": True,
    "layer": "wall_hug",
    "category": "clutter",
    "lod1": True,
    "desc": "Small village chamber organ in a dark oak case: panelled base with a recessed single-manual keydesk and stop knobs, three towers of tin front pipes, carved cornices and pierced pipe shades.",
}
BACK = 12.0


def pipe(k, x, y, z0, length, r):
    tin = k["pipe_tin"]
    foot = min(9.0, length * 0.3)
    ik.lathe(tin, [(0.0, 0.0), (r * 0.25, 0.0), (r, foot), (r, length), (0.0, length)], seg=k.seg(10), center=(x, y, z0))
    k["iron_black"].box_minmax((x - r * 0.6, y - r - 0.05, z0 + foot + 0.4), (x + r * 0.6, y - r + 0.2, z0 + foot + 1.6))  # mouth


def build(k: ik.Kit) -> None:
    oak = k["wood_dark"]
    pol = k["wood_polished"]
    # base cabinet z 0..40, full depth
    oak.box_minmax((-32.0, -12.0, 0.0), (32.0, BACK, 3.0), bevel=0.4)
    oak.box_minmax((-31.0, -11.0, 3.0), (31.0, BACK, 22.0), bevel=0.4)
    oak.box_minmax((-13.0, -3.0, 22.0), (13.0, BACK, 40.0))  # keydesk recess back
    oak.box_minmax((-31.0, -11.0, 22.0), (-13.0, BACK, 40.0), bevel=0.3)
    oak.box_minmax((13.0, -11.0, 22.0), (31.0, BACK, 40.0), bevel=0.3)
    for x0 in (-29.0, 13.0):
        pol.box_minmax((x0, -11.4, 6.0), (x0 + 16.0, -11.0, 34.0), bevel=0.2)
    # keydesk recess x -12..12, z 24..38
    oak.box_minmax((-13.0, -11.5, 22.0), (13.0, -3.0, 24.0))  # key shelf
    k["white_paint"].box_minmax((-11.5, -11.2, 24.0), (11.5, -6.0, 25.0))  # keys
    for i in range(16):
        k["iron_black"].box_minmax((-11.0 + i * 1.45, -9.0, 25.0), (-10.4 + i * 1.45, -6.0, 25.6))
    pol.box_minmax((-12.0, -4.0, 25.0), (12.0, -3.0, 38.0))  # music desk back
    k["paper"].box((0.0, -4.6, 31.0), (10.0, 0.3, 7.0), rot=(-12.0, 0.0, 0.0))
    for i, x in enumerate((-10.0, -7.6, 7.6, 10.0)):
        k["white_paint"].cyl((x, -3.0, 34.0 if abs(x) > 9 else 36.0), (x, -4.4, 34.0 if abs(x) > 9 else 36.0), 0.6, seg=6)
    oak.box_minmax((-32.0, -12.6, 39.0), (32.0, BACK, 42.0), bevel=0.4)  # impost cornice
    # upper case z 42..96, shallower (depth 18)
    oak.box_minmax((-31.0, -4.0, 42.0), (31.0, BACK, 92.0))
    for x in (-31.0, -12.0, 12.0, 31.0):
        pol.box_minmax((x - 1.6, -6.0, 42.0), (x + 1.6, -3.0, 92.0), bevel=0.3)  # stiles
    # pipe towers: flats either side, centre tower tallest
    for x0, x1, top, n in ((-29.5, -13.5, 76.0, 6), (-10.5, 10.5, 86.0, 7), (13.5, 29.5, 76.0, 6)):
        for i in range(n):
            x = x0 + (x1 - x0) * (i + 0.5) / n
            mid = (x0 + x1) / 2
            arc = 1.0 - ((x - mid) / ((x1 - x0) / 2)) ** 2 * 0.25
            length = (top - 44.0) * (arc if top < 80 else (1.15 - 0.15 * arc))
            pipe(k, x, -5.2, 43.0, length, 1.05 if top < 80 else 1.25)
    # pierced pipe shades + crowning cornices
    for x0, x1, z in ((-29.5, -13.5, 78.0), (-10.5, 10.5, 88.0), (13.5, 29.5, 78.0)):
        oak.box_minmax((x0, -6.6, z), (x1, -3.0, z + 3.5))
        for i in range(4):
            xx = x0 + (x1 - x0) * (i + 0.5) / 4
            k["iron_black"].box_minmax((xx - 1.2, -6.75, z + 0.8), (xx + 1.2, -6.6, z + 2.6))
    oak.box_minmax((-32.5, -7.0, 92.0), (32.5, BACK, 94.0), bevel=0.4)
    oak.hull([(x, y, z) for x in (-8.0, 8.0) for y in (-6.0, BACK) for z in (94.0,)] +
             [(x, y, 96.0) for x in (-4.0, 4.0) for y in (-5.0, BACK)])
    ik.col_box("base", (-32.0, -12.6, 0.0), (32.0, BACK, 42.0))
    ik.col_box("upper", (-32.5, -6.6, 42.0), (32.5, BACK, 94.0))


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
