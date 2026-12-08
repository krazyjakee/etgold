"""Iron Valley interior: half-packed suitcase lying open, clothes spilling over the front edge.

Low floor, non-solid. 26 x 18 x 18u; lid hinged at the back (+Y), spill toward -Y.
    blender --background --python maps/ironvalley/props/suitcase_open/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (26, 18, 18),
    "solid": False,
    "layer": "floor",
    "desc": "Fibreboard suitcase abandoned open: lid thrown back, folded shirts and a cardigan half-packed, a shirt and stocking spilling onto the floor.",
}
D = 11.0  # base depth
BY0 = -4.5  # base front edge y; hinge at BY0 + D


def build(k: ik.Kit) -> None:
    case = k["leather_brown"]
    hinge_y = BY0 + D
    # base tray (open box)
    case.box_minmax((-13.0, BY0, 0.0), (13.0, hinge_y, 1.0), bevel=0.2)
    case.box_minmax((-13.0, BY0, 1.0), (-12.4, hinge_y, 6.4))
    case.box_minmax((12.4, BY0, 1.0), (13.0, hinge_y, 6.4))
    case.box_minmax((-13.0, BY0, 1.0), (13.0, BY0 + 0.6, 6.4))
    case.box_minmax((-13.0, hinge_y - 0.6, 1.0), (13.0, hinge_y, 6.4))
    # lid thrown back past vertical (~100 deg), hinge along X at (hinge_y, 6.4)
    a = math.radians(100.0)
    t = 6.0  # lid wall depth
    cz, sz = math.cos(a), math.sin(a)

    def lid(px, dy, dz):  # dy along the lid away from the hinge, dz along its outer normal
        return (px, hinge_y - dy * cz + dz * sz, 6.4 + dy * sz + dz * cz)

    pts = [lid(x, d, z) for x in (-13.0, 13.0) for d in (0.0, D) for z in (0.0, 0.8)]
    case.hull(pts)
    for d0, d1 in ((0.0, 0.6), (D - 0.6, D)):
        case.hull([lid(x, d, z) for x in (-13.0, 13.0) for d in (d0, d1) for z in (0.0, -5.0)])
    for x0, x1 in ((-13.0, -12.4), (12.4, 13.0)):
        case.hull([lid(x, d, z) for x in (x0, x1) for d in (0.0, D) for z in (0.0, -1.0)])
    k["linen_stripe"].hull([lid(x, d, z) for x in (-12.2, 12.2) for d in (0.8, D - 0.8) for z in (-0.3, -0.1)])  # lining
    k["brass"].box_minmax((-8.0, BY0 - 0.3, 4.6), (-6.4, BY0, 6.2))
    k["brass"].box_minmax((6.4, BY0 - 0.3, 4.6), (8.0, BY0, 6.2))
    # packed clothes: folded shirts and a cardigan heap
    k["linen_white"].box_minmax((-12.0, BY0 + 1.0, 1.0), (-1.0, hinge_y - 1.0, 4.2), bevel=0.6)
    k["linen_stripe"].box_minmax((-11.0, BY0 + 1.6, 4.2), (-2.4, hinge_y - 1.8, 5.6), bevel=0.5)
    ik.drape(k["wool_shawl"], 0.0, 12.2, BY0 + 0.8, hinge_y - 0.8,
             lambda x, y: 4.0 + 1.6 * math.sin(x * 0.7) * math.cos(y * 0.9) + 1.2 * math.sin(x * 0.25), nx=8, ny=6, z0=1.0)
    # shirt spilling over the front wall onto the floor, in three pieces so no cloth passes
    # through the case wall: inside on the packed clothes, a thin fold over the rim (wall top at
    # z 6.4), and the part hanging down the outside of the front face (y < BY0).
    def ripple(x, y):
        return 0.35 * math.sin(x * 1.3 + y)

    shirt = k["linen_white"]
    ik.drape(shirt, -6.0, 4.0, BY0 + 0.6, BY0 + 3.0, lambda x, y: 6.9 + ripple(x, y),
             nx=8, ny=3, z0=4.0)
    ik.drape(shirt, -6.0, 4.0, BY0 - 0.15, BY0 + 0.6, lambda x, y: 6.9 + ripple(x, y),
             nx=8, ny=2, z0=6.45)
    gap = BY0 - 0.15  # outer face of the front wall, plus clearance
    ik.drape(shirt, -6.0, 4.0, BY0 - 6.0, gap,
             lambda x, y: max(0.35, 6.9 - (gap - y) * 2.2) + ripple(x, y), nx=8, ny=10)
    # stocking trailing on the floor
    k["wool_brown"].prism((6.0, BY0 - 1.0, 0.4), (11.0, BY0 - 5.0, 0.4), 1.4, 0.7)


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
