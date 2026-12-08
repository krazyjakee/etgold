"""Iron Valley interior: pendulum wall clock, hands stopped at 4:47 (the hour of the evacuation).

Wall-mounted, non-solid. 14 x 6 x 40u, back flush at Y = +3, dial faces -Y.
    blender --background --python maps/ironvalley/props/wall_clock/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (14, 6, 40),
    "solid": False,
    "layer": "wall",
    "category": "clutter",
    "desc": "Carved pendulum wall clock with a cream Roman-numeral dial, hands stopped at 4:47, brass pendulum in an open lower case.",
}

BACK = 3.0


def build(k: ik.Kit) -> None:
    case = k["wood_polished"]
    dark = k["wood_dark"]
    brass = k["brass"]
    # back board, full height, flush to the wall
    case.box_minmax((-5.5, BACK - 0.8, 2.0), (5.5, BACK, 37.0))
    # dial head: z 23..34
    case.box_minmax((-6.0, -2.2, 23.0), (6.0, BACK - 0.8, 34.0), bevel=0.3)
    # cornice + carved crown
    dark.box_minmax((-7.0, -3.0, 34.0), (7.0, BACK, 35.6), bevel=0.3)
    dark.hull([(x, y, z) for x in (-6.0, 6.0) for y in (-2.4, BACK) for z in (35.6,)] +
              [(x, y, 39.2) for x in (-1.2, 1.2) for y in (-2.0, BACK)] +
              [(x, y, 37.2) for x in (-4.8, 4.8) for y in (-2.2, BACK)])
    k["brass"].sphere((0.0, -0.6, 39.3), 0.7, seg=8, rings=4)
    # waist moulding + lower pendulum case z 4..23 (open front frame)
    dark.box_minmax((-6.4, -2.6, 22.0), (6.4, BACK, 23.0), bevel=0.2)
    case.box_minmax((-5.5, -2.0, 4.0), (-4.3, BACK - 0.8, 22.0))
    case.box_minmax((4.3, -2.0, 4.0), (5.5, BACK - 0.8, 22.0))
    case.box_minmax((-5.5, -2.0, 4.0), (5.5, BACK - 0.8, 5.4))
    case.box_minmax((-5.5, -2.0, 20.6), (5.5, BACK - 0.8, 22.0))
    # dark recessed back panel inside the lower case
    k["wood_dark"].box_minmax((-4.3, BACK - 1.6, 5.4), (4.3, BACK - 0.8, 20.6))
    # bottom moulding + turned finial
    dark.box_minmax((-6.0, -2.4, 3.0), (6.0, BACK, 4.0), bevel=0.2)
    ik.lathe(dark, [(3.0, 3.0), (2.2, 2.2), (1.6, 1.2), (0.6, 0.0)], seg=k.seg(10), center=(0.0, 0.0, 0.0))
    # dial: bezel ring + dial decal
    ik.torus(brass, (0.0, -2.25, 28.5), (0.0, -1.0, 0.0), 4.7, 0.35, seg=k.seg(20), rseg=5)
    k.decal("clock_dial", (0.0, -2.2, 28.5), (1, 0, 0), (0, 0, 1), 9.4, 9.4)
    # hands stopped at 4:47 (clockwise from 12 as seen from the front, -Y)
    black = k["iron_black"]
    for ang, length, w in ((math.radians((4 + 47 / 60) * 30), 2.8, 0.45), (math.radians(47 * 6), 4.0, 0.3)):
        tip = (math.sin(ang) * length, -2.45, 28.5 + math.cos(ang) * length)
        black.prism((0.0, -2.45, 28.5), tip, w, 0.12)
    brass.cyl((0.0, -2.3, 28.5), (0.0, -2.6, 28.5), 0.4, seg=6)
    # winding holes
    black.cyl((-1.9, -2.25, 27.4), (-1.9, -2.3, 27.4), 0.25, seg=6)
    black.cyl((1.9, -2.25, 27.4), (1.9, -2.3, 27.4), 0.25, seg=6)
    # pendulum: rod + bob, hanging still
    brass.box_minmax((-0.2, 0.6, 9.0), (0.2, 0.9, 22.5))
    ik.lathe(brass, [(0.0, -0.6), (2.0, -0.35), (2.2, 0.0), (2.0, 0.35), (0.0, 0.6)], seg=k.seg(14),
             center=(0.0, 0.4, 9.0), axis=(0.0, -1.0, 0.0))


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
