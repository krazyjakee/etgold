"""Iron Valley interior: small wooden firing-cable reel, fully wound, with a crank.

Low floor, SOLID (16u, step-over). 16 x 12 x 16u, standing on its flanges, axle along Y.
    blender --background --python maps/ironvalley/props/cable_reel_small/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (16, 12, 16),
    "solid": True,
    "layer": "floor",
    "category": "military_prop",
    "desc": "Engineers' hand reel of black firing cable: two plank flanges on a steel axle, cable wound full, crank handle and the free end trailing to the floor.",
}


def build(k: ik.Kit) -> None:
    wood = k["wood_plain"]
    c = (0.0, 0.0, 8.0)
    for y in (-5.0, 3.6):
        ik.lathe(wood, [(0.0, 0.0), (7.9, 0.0), (7.9, 1.4), (0.0, 1.4)], seg=k.seg(14), center=(0.0, y, 8.0),
                 axis=(0.0, 1.0, 0.0), smooth=False)
        for i in range(4):
            a = math.pi / 4 + i * math.pi / 2
            k["iron_black"].sphere((math.cos(a) * 5.0, y + (1.5 if y > 0 else -0.1), 8.0 + math.sin(a) * 5.0), 0.4, seg=6, rings=3)
    ik.lathe(k["rubber"], [(0.0, 0.0), (6.9, 0.0), (7.1, 4.3), (6.9, 8.6), (0.0, 8.6)], seg=k.seg(16), center=(0.0, -3.6, 8.0),
             axis=(0.0, 1.0, 0.0))
    for i in range(5):
        ik.torus(k["rubber"], (0.0, -3.2 + i * 1.95, 8.0), (0.0, 1.0, 0.0), 7.0, 0.35, seg=k.seg(16), rseg=3)
    steel = k["steel"]
    steel.cyl((0.0, -6.0, 8.0), (0.0, 6.0, 8.0), 0.6, seg=8)
    steel.prism((0.0, 5.6, 8.0), (3.4, 5.6, 9.4), 0.6, 0.5)
    k["wood_dark"].cyl((3.4, 5.4, 9.4), (3.4, 6.0, 9.4), 0.7, seg=6)
    # free end trailing to the floor
    k["rubber"].prism((6.0, -1.0, 4.0), (7.6, -2.0, 0.4), 0.7, 0.7)
    k["rubber"].prism((7.6, -2.0, 0.4), (7.8, -5.6, 0.4), 0.7, 0.7)
    pts = []
    for i in range(10):
        a = 2 * math.pi * i / 10
        for y in (-5.0, 5.0):
            pts.append((math.cos(a) * 7.9, y, 8.0 + math.sin(a) * 7.9))
    ik.col_hull("reel", pts, surface="wood")


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
