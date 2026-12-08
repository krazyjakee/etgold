"""Iron Valley interior: freight decimal platform scale (cast iron, beam with poise, slotted weights).

Wall-hug, SOLID. 30 x 24 x 44u: platform toward -Y, column + beam at the back (+Y).
    blender --background --python maps/ironvalley/props/platform_scale/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (30, 24, 44),
    "solid": True,
    "layer": "wall_hug",
    "category": "clutter",
    "desc": "Green cast-iron decimal freight scale: low plank platform on a frame with corner castors, rear column carrying a graduated beam, sliding poise and a weight hanger with slotted weights.",
}
BACK = 12.0


def build(k: ik.Kit) -> None:
    iron = k["paint_green"]
    # frame + platform (z 0..7)
    iron.box_minmax((-15.0, -12.0, 1.4), (15.0, 6.0, 5.6), bevel=0.4)
    k["wood_grey"].box_minmax((-14.2, -11.2, 5.6), (14.2, 5.2, 6.8))
    k["steel"].box_minmax((-14.6, -11.6, 6.4), (14.6, -10.8, 6.9))
    for x in (-13.0, 13.0):
        for y in (-10.0, 4.0):
            ik.lathe(k["iron_black"], [(0.0, 0.0), (1.4, 0.0), (1.4, 1.4), (0.0, 1.4)], seg=8, center=(x, y, 0.0))
    # rear column (z 0..34) with a swept front
    iron.hull([(x, y, z) for x in (-6.0, 6.0) for (y, z) in ((6.0, 0.0), (BACK, 0.0), (BACK, 6.0))] +
              [(x, y, 34.0) for x in (-3.0, 3.0) for y in (8.0, BACK)])
    iron.box_minmax((-4.0, 7.0, 33.0), (4.0, BACK, 37.0), bevel=0.3)
    # graduated beam across the top (decal on the front face) + poise
    iron.box_minmax((-14.0, 8.4, 37.0), (14.0, 9.6, 40.0))
    k.decal("scale_beam", (-1.0, 8.4, 38.5), (1, 0, 0), (0, 0, 1), 26.0, 3.0, uv_rect=(0.0, 0.36, 1.0, 0.64), offset=0.05)
    k["brass"].box_minmax((2.0, 7.8, 36.4), (4.4, 10.2, 40.8), bevel=0.3)
    k["iron_black"].box_minmax((13.0, 8.2, 36.0), (15.0, 9.8, 41.0))  # beam stop
    # weight hanger + slotted weights off the -X end
    iron.prism((-14.0, 9.0, 37.0), (-14.0, 9.0, 26.0), 0.4, 0.4)
    for i, r in enumerate((3.2, 2.8, 2.4)):
        ik.lathe(k["iron_black"], [(0.0, 0.0), (r, 0.0), (r, 0.9), (0.0, 0.9)], seg=k.seg(12),
                 center=(-14.0, 9.0, 24.0 + i * 1.0))
    iron.cyl((-14.0, 9.0, 23.4), (-14.0, 9.0, 24.0), 1.2, seg=8)
    # loose weights on the platform corner
    for i in range(3):
        ik.lathe(k["iron_black"], [(0.0, 0.0), (2.6, 0.0), (2.6, 1.0), (0.0, 1.0)], seg=k.seg(10), center=(10.0, -8.0, 6.8 + i * 1.0))
    ik.col_box("platform", (-15.0, -12.0, 0.0), (15.0, 6.0, 6.9), surface="metal")
    ik.col_hull("column", [(x, y, z) for x in (-6.0, 6.0) for (y, z) in ((6.0, 0.0), (BACK, 0.0), (BACK, 6.0))] +
                [(x, y, 37.0) for x in (-4.0, 4.0) for y in (7.0, BACK)], surface="metal")


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
