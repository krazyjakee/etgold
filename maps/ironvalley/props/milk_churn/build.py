"""Iron Valley interior: galvanised milk churn with mushroom lid and side handles.

Low floor, non-solid (28u). 12 x 12 x 28u.
    blender --background --python maps/ironvalley/props/milk_churn/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (12, 12, 28),
    "solid": False,
    "layer": "floor",
    "desc": "Dented galvanised steel milk churn: rolled foot ring, reinforcing bands, sloped shoulder, neck with mushroom plug lid and two side grab handles.",
}


def build(k: ik.Kit) -> None:
    tin = k["pipe_tin"]
    ik.lathe(tin, [(0.0, 0.0), (5.2, 0.0), (5.6, 0.6), (5.4, 1.2), (5.5, 2.0), (5.5, 9.0), (5.75, 9.4), (5.5, 9.8),
                   (5.5, 16.0), (5.75, 16.4), (5.5, 16.8), (5.4, 18.0), (4.2, 20.6), (3.0, 22.0), (3.0, 24.8),
                   (3.4, 25.2), (0.0, 25.2)], seg=k.seg(18))
    # mushroom lid
    ik.lathe(k["steel"], [(0.0, 25.0), (3.6, 25.0), (4.0, 25.8), (3.4, 26.8), (1.2, 27.2), (0.8, 27.4), (1.0, 28.0), (0.0, 28.0)],
             seg=k.seg(14))
    # side handles at the shoulder
    for sx in (-1.0, 1.0):
        ik.torus(k["steel"], (sx * 5.0, 0.0, 18.2), (0.0, 1.0, 0.0), 1.6, 0.3, seg=k.seg(8), rseg=4, arc=180.0)
        k["steel"].box_minmax((sx * 5.0 - 0.6, -0.5, 17.2), (sx * 5.0 + 0.6, 0.5, 18.4))


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
