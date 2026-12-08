"""Iron Valley interior: stretcher set down on the floor with a rumpled grey blanket.

Floor scatter, non-solid. 24 x 80 x 8u, length along Y.
    blender --background --python maps/ironvalley/props/stretcher_floor/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (24, 80, 8),
    "solid": False,
    "layer": "floor",
    "category": "military_prop",
    "desc": "Field stretcher set down on its stirrup feet, khaki canvas bed with a rumpled grey wool blanket thrown back and a folded tunic as a pillow.",
}


def build(k: ik.Kit) -> None:
    wood = k["wood_light"]
    for x in (-10.5, 10.5):
        wood.cyl((x, -40.0, 3.4), (x, 40.0, 3.4), 0.8, seg=k.seg(8))
        for y0 in (-40.0, 32.0):
            k["leather_brown"].cyl((x, y0, 3.4), (x, y0 + 8.0, 3.4), 0.95, seg=6)
    for y in (-31.0, 31.0):
        k["metal_dark"].box_minmax((-10.5, y - 0.3, 3.0), (10.5, y + 0.3, 3.6))
        for x in (-10.5, 10.5):
            k["metal_dark"].box_minmax((x - 0.3, y - 2.0, 0.0), (x + 0.3, y + 2.0, 0.6))
            k["metal_dark"].box_minmax((x - 0.3, y - 0.3, 0.0), (x + 0.3, y + 0.3, 3.4))
    ik.drape(k["canvas_khaki"], -10.0, 10.0, -31.0, 31.0, lambda x, y: 3.6 - 0.8 * math.cos(x / 10.0 * 1.57), nx=4, ny=8, z0=2.8)
    # blanket, thrown back toward the foot (-Y), rumpled
    ik.drape(k["blanket_grey"], -12.0, 12.0, -30.0, 8.0,
             lambda x, y: 4.0 + 1.4 * math.sin(x * 0.45 + y * 0.12) * math.cos(y * 0.3)
             + (2.4 * math.exp(-((y + 4.0) / 3.0) ** 2)) - (1.6 if abs(x) > 10.5 else 0.0), nx=10, ny=12, z0=2.0)
    # folded tunic as a pillow
    k["wool_fieldgrey"].box_minmax((-6.0, 22.0, 3.4), (6.0, 30.0, 6.4), bevel=1.0)


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
