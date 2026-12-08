"""Iron Valley interior: staved wooden butter churn with iron hoops and a dasher through the lid.

Low floor, non-solid (36u). 14 x 14 x 36u.
    blender --background --python maps/ironvalley/props/butter_churn/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (14, 14, 36),
    "solid": False,
    "layer": "floor",
    "desc": "Tall tapered dasher butter churn of oak staves with three iron hoops, a fitted lid and the dasher handle standing up through it.",
}


def build(k: ik.Kit) -> None:
    wood = k["wood_plain"]
    ik.lathe(wood, [(0.0, 0.0), (6.6, 0.0), (6.6, 0.8), (6.2, 8.0), (5.3, 20.0), (4.5, 26.0), (4.1, 26.0), (0.0, 25.4)],
             seg=k.seg(14), smooth=False)
    for z, r in ((2.4, 6.65), (13.0, 5.95), (23.5, 4.85)):
        ik.lathe(k["iron_black"], [(r, z - 0.7), (r + 0.25, z - 0.6), (r + 0.25, z + 0.6), (r - 0.1, z + 0.7)], seg=k.seg(14),
                 cap_bottom=False, cap_top=False)
    ik.lathe(k["wood_light"], [(0.0, 25.4), (4.7, 25.4), (4.8, 26.6), (1.6, 27.2), (0.0, 27.2)], seg=k.seg(14))
    k["wood_light"].cyl((0.0, 0.0, 27.0), (0.0, 0.0, 35.0), 0.7, seg=k.seg(8))
    ik.lathe(k["wood_light"], [(0.0, 34.4), (1.0, 34.6), (1.1, 35.6), (0.0, 36.0)], seg=8)
    # stave lugs / handles
    for sx in (-1.0, 1.0):
        wood.box_minmax((sx * 5.6 - 0.7, -1.2, 17.0), (sx * 5.6 + 0.7, 1.2, 20.0))


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
