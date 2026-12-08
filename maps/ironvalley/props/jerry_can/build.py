"""Iron Valley interior: 20 L pressed-steel fuel can (three handles, X-pressed sides, cam spout).

Low floor, non-solid (19u > step). 14 x 7 x 19u, broad faces toward -Y/+Y. Generic, no markings.
    blender --background --python maps/ironvalley/props/jerry_can/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (14, 7, 19),
    "solid": False,
    "layer": "floor",
    "desc": "Field-grey 20-litre pressed-steel fuel can with X-pressed side panels, raised seam, triple carry handle and cam-lever spout.",
}


def build(k: ik.Kit) -> None:
    body = k["paint_fieldgrey"]
    body.box_minmax((-6.8, -3.2, 0.0), (6.8, 3.2, 16.6), bevel=0.9)
    body.box_minmax((-7.0, -0.3, 0.6), (7.0, 0.3, 16.4), bevel=0.2)  # welded seam rib
    # X pressings on both broad faces
    for sy in (-1.0, 1.0):
        y = sy * 3.25
        for a, b in (((-5.4, 1.6), (5.4, 14.6)), ((-5.4, 14.6), (5.4, 1.6))):
            body.prism((a[0], y, a[1]), (b[0], y, b[1]), 0.9, 0.35)
        body.box_minmax((-5.6, y - 0.18, 1.4), (5.6, y + 0.18, 15.0))  # recessed border plate
    # three handles over the top
    for x in (-3.4, 0.0, 3.4):
        body.box_minmax((x - 0.5, -2.2, 16.6), (x + 0.5, 2.2, 17.4))
        body.box_minmax((x - 0.5, -0.4, 17.4), (x + 0.5, 0.4, 19.0))
    body.box_minmax((-4.0, -0.6, 18.2), (4.0, 0.6, 19.0), bevel=0.2)
    # spout with cam lever at the +X corner
    steel = k["steel"]
    steel.cyl((5.0, 0.0, 16.4), (5.6, 0.0, 18.0), 1.4, seg=k.seg(10))
    steel.cyl((5.6, 0.0, 18.0), (5.8, 0.0, 18.6), 1.6, seg=k.seg(10))
    steel.prism((4.2, 0.0, 18.5), (3.0, 0.0, 18.8), 0.5, 0.5)


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
