"""Iron Valley interior: two-wheel sack truck (hand trolley) parked leaning against a pilaster.

Wall-hug, non-solid. 20 x 12 x 48u: handles resting on the wall (+Y), nose plate on the floor
out at -Y.
    blender --background --python maps/ironvalley/props/sack_truck/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (20, 12, 48),
    "solid": False,
    "layer": "wall_hug",
    "desc": "Railway-goods sack truck: ash frame with curved iron-shod rails, steel nose plate, two iron-spoked wheels, parked tilted back against a pilaster.",
}
LEAN = math.radians(9.0)
FOOT_Y = -5.0


def P(x, s, d=0.0):
    """x across; s up the frame (0..48); d out of the frame plane toward -Y."""
    return (x, FOOT_Y + s * math.sin(LEAN) - d * math.cos(LEAN), 0.1 + s * math.cos(LEAN) + d * math.sin(LEAN))


def build(k: ik.Kit) -> None:
    wood = k["wood_light"]
    for x in (-6.0, 6.0):
        wood.prism(P(x, 0.0), P(x, 44.0), 1.5, 1.4)
        wood.prism(P(x, 44.0), P(x * 1.1, 47.5, 1.4), 1.3, 1.3)  # handle horns
        k["leather_brown"].cyl(P(x * 1.1, 46.0, 1.1), P(x * 1.1, 47.6, 1.5), 0.9, seg=6)
    for s in (12.0, 24.0, 36.0):
        wood.prism(P(-6.0, s), P(6.0, s), 1.0, 1.0)
    iron = k["iron_black"]
    # nose plate
    iron.hull([P(x, s, d) for x in (-7.5, 7.5) for s in (0.0, 0.6) for d in (0.0, 5.0)])
    # axle + wheels behind the frame
    ax0, ax1 = P(-9.0, 7.0, -3.0), P(9.0, 7.0, -3.0)
    iron.prism(ax0, ax1, 0.6, 0.6)
    for sx, p in ((-1.0, ax0), (1.0, ax1)):
        c = (p[0] - sx * 0.4, p[1], p[2])
        ik.torus(iron, c, (1.0, 0.0, 0.0), 5.2, 0.7, seg=k.seg(16), rseg=4)
        for i in range(6):
            a = 2 * math.pi * i / 6
            iron.prism(c, (c[0], c[1] + math.cos(a) * 5.0, c[2] + math.sin(a) * 5.0), 0.35, 0.35)
        iron.cyl((c[0] - 0.8, c[1], c[2]), (c[0] + 0.8, c[1], c[2]), 1.0, seg=8)


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
