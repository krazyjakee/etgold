"""Iron Valley interior: closed fibreboard suitcase standing on end, strapped, with a tied bundle.

Low floor, non-solid. 26 x 10 x 18u (suitcase 26 x 8 x 18 standing upright; handle on top).
    blender --background --python maps/ironvalley/props/suitcase_closed/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (26, 10, 18),
    "solid": False,
    "layer": "floor",
    "desc": "Evacuee's brown fibreboard suitcase standing upright, two leather straps, brass corners and catches, with a string-tied cloth bundle leaning on it.",
}


def build(k: ik.Kit) -> None:
    case = k["leather_brown"]
    case.box_minmax((-12.5, -3.6, 0.0), (12.5, 3.6, 16.5), bevel=0.8)
    k["wood_dark"].box_minmax((-12.7, -3.8, 8.0), (12.7, 3.8, 8.6))  # lid seam rim
    brass = k["brass"]
    for x in (-12.4, 12.4):
        for z in (0.5, 16.0):
            brass.sphere((x, -3.5, z), 0.7, seg=6, rings=4)
            brass.sphere((x, 3.5, z), 0.7, seg=6, rings=4)
    for x in (-7.0, 7.0):
        brass.box_minmax((x - 0.8, -3.8, 8.6), (x + 0.8, -3.5, 10.2))  # catches
        k["wood_dark"].box_minmax((x + 2.0 - 0.9, -3.75, -0.01), (x + 2.0 + 0.9, 3.75, 16.6))  # straps
    # handle
    k["wood_dark"].box_minmax((-3.2, -0.7, 16.5), (-2.4, 0.7, 17.4))
    k["wood_dark"].box_minmax((2.4, -0.7, 16.5), (3.2, 0.7, 17.4))
    k["leather_brown"].box_minmax((-3.4, -0.9, 17.2), (3.4, 0.9, 18.0), bevel=0.3)
    # tied cloth bundle leaning on the front face
    ik.lathe(k["linen_stripe"], [(0.0, 0.0), (3.4, 0.6), (4.2, 3.0), (3.6, 5.6), (1.0, 7.2), (0.0, 7.4)], seg=k.seg(10),
             center=(7.0, -5.0, 0.0), scale_xy=(1.0, 0.7))
    ik.torus(k["rope"], (7.0, -5.0, 5.8), (0.0, 0.0, 1.0), 2.9, 0.25, seg=k.seg(10), rseg=3)


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
