"""Iron Valley interior: bedroom washstand - cupboard base, marble top, splashback, basin and pitcher.

Wall-hug, SOLID. 30 x 16 x 36u, back flush at Y = +8, faces -Y.
    blender --background --python maps/ironvalley/props/washstand/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (30, 16, 36),
    "solid": True,
    "layer": "wall_hug",
    "category": "clutter",
    "desc": "Pine washstand with a two-door cupboard, pale marble top and shaped splashback, white enamel basin with pitcher, soap dish and a towel over the side rail.",
}
BACK = 8.0


def build(k: ik.Kit) -> None:
    wood = k["wood_light"]
    dark = k["wood_dark"]
    # cupboard carcass on a plinth
    dark.box_minmax((-14.0, -7.0, 0.0), (14.0, BACK, 2.0))
    wood.box_minmax((-14.5, -7.5, 2.0), (14.5, BACK, 27.0), bevel=0.3)
    for x0, x1 in ((-13.6, -0.3), (0.3, 13.6)):  # door panels
        wood.box_minmax((x0, -7.9, 4.0), (x1, -7.5, 25.0), bevel=0.2)
        dark.box_minmax((x0 + 2.0, -8.0, 6.0), (x1 - 2.0, -7.85, 23.0))
    k["brass"].sphere((-1.6, -8.2, 16.0), 0.6, seg=6, rings=4)
    k["brass"].sphere((1.6, -8.2, 16.0), 0.6, seg=6, rings=4)
    # marble top + splashback
    marble = k["white_paint"]
    marble.box_minmax((-15.0, -8.0, 27.0), (15.0, BACK, 28.6), bevel=0.3)
    marble.box_minmax((-15.0, BACK - 1.2, 28.6), (15.0, BACK, 33.0))
    marble.hull([(x, y, z) for x in (-9.0, 9.0) for y in (BACK - 1.2, BACK) for z in (33.0,)] +
                [(x, y, 36.0) for x in (-5.0, 5.0) for y in (BACK - 1.2, BACK)])
    # basin + pitcher standing in it
    enamel = k["enamel_white"]
    ik.lathe(enamel, [(0.0, 0.0), (3.4, 0.0), (6.0, 2.2), (7.0, 3.6), (6.6, 3.8), (5.6, 2.6), (3.0, 0.8), (0.0, 0.8)],
             seg=k.seg(18), center=(-3.0, -1.0, 28.6), cap_top=False)
    ik.lathe(enamel, [(0.0, 0.0), (2.4, 0.0), (2.8, 1.6), (3.0, 3.6), (2.0, 5.4), (1.7, 6.2), (2.2, 7.0), (0.0, 7.0)],
             seg=k.seg(14), center=(-3.0, -1.0, 29.4))
    ik.torus(enamel, (-0.2, -1.0, 33.0), (0.0, 1.0, 0.0), 1.6, 0.35, seg=k.seg(8), rseg=4, arc=180.0)
    k["crockery_blue"].cyl((-3.0, -1.0, 35.9), (-3.0, -1.0, 36.0), 2.1, seg=k.seg(14))
    # soap dish + soap
    k["enamel_white"].box_minmax((7.0, -2.5, 28.6), (11.0, 0.5, 29.2), bevel=0.2)
    k["wax"].box_minmax((7.8, -1.8, 29.2), (10.2, -0.2, 30.0), bevel=0.3)
    # side towel rail + towel
    wood.box_minmax((14.5, -5.0, 22.0), (15.0, 5.0, 22.6))
    ik.grid_solid(k["linen_stripe"], 6, 4,
                  lambda u, v: (15.6 + 0.3 * math.sin(u * 9.0), -4.5 + 9.0 * u, 23.0 - 11.0 * v),
                  lambda u, v: (14.9, -4.5 + 9.0 * u, 23.0 - 11.0 * v))
    ik.col_box("cabinet", (-15.0, -8.0, 0.0), (15.0, BACK, 28.6), surface="wood")


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
