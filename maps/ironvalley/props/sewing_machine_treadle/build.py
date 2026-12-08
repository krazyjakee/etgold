"""Iron Valley interior: treadle sewing machine (cast-iron stand, wooden top, black machine head).

Wall-hug, SOLID (top + machine; the open iron stand is movement-only). 32 x 16 x 36u, back at Y = +8.
Generic: no maker's name or decals on the head.
    blender --background --python maps/ironvalley/props/sewing_machine_treadle/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (32, 16, 36),
    "solid": True,
    "layer": "wall_hug",
    "category": "clutter",
    "desc": "Treadle sewing machine: scrolled cast-iron side frames, lattice treadle and belt wheel, walnut top with drawers, black-enamel machine head with balance wheel, cloth half-sewn under the foot.",
}
BACK = 8.0
TOP = 25.0


def side_frame(k, x):
    iron = k["iron_black"]
    iron.prism((x, -6.0, 0.6), (x, -1.0, TOP - 1.0), 1.0, 0.8)
    iron.prism((x, 6.5, 0.6), (x, 1.0, TOP - 1.0), 1.0, 0.8)
    iron.box_minmax((x - 0.6, -7.0, 0.0), (x + 0.6, 7.5, 1.0))
    iron.box_minmax((x - 0.5, -6.0, TOP - 1.6), (x + 0.5, 6.5, TOP))
    ik.torus(iron, (x, 0.0, 12.0), (1.0, 0.0, 0.0), 3.0, 0.35, seg=10, rseg=3)


def build(k: ik.Kit) -> None:
    iron = k["iron_black"]
    side_frame(k, -13.0)
    side_frame(k, 13.0)
    iron.prism((-13.0, 3.0, 3.6), (13.0, 3.0, 3.6), 0.8, 0.8)  # treadle rod
    iron.hull([(x, y, z) for x in (-9.0, 9.0) for (y, z) in ((-5.0, 4.0), (-5.0, 4.8), (3.0, 2.6), (3.0, 3.4))])  # treadle
    ik.torus(iron, (12.0, 0.0, 12.0), (1.0, 0.0, 0.0), 5.5, 0.4, seg=k.seg(16), rseg=3)  # belt wheel
    k["rubber"].prism((12.4, 4.6, 14.0), (12.4, 3.0, TOP + 3.6), 0.25, 0.25)  # belt
    # walnut top with two drawers
    wood = k["wood_polished"]
    wood.box_minmax((-16.0, -7.5, TOP), (16.0, BACK, TOP + 1.4), bevel=0.3)
    wood.box_minmax((-15.0, -7.0, TOP - 6.5), (-6.0, BACK - 1.0, TOP))
    for z in (TOP - 6.0, TOP - 3.0):
        k["brass"].sphere((-10.5, -7.3, z + 1.2), 0.4, seg=6, rings=3)
        k["wood_dark"].box_minmax((-14.6, -7.2, z), (-6.4, -7.0, z + 2.6))
    # machine head: pillar, arm, needle bar, balance wheel
    head = k["paint_black"]
    z0 = TOP + 1.4
    head.box_minmax((-8.0, -3.5, z0), (10.0, 3.5, z0 + 1.6), bevel=0.5)  # bed
    head.hull([(x, y, z) for x in (5.0, 10.0) for y in (-2.4, 2.4) for z in (z0 + 1.6,)] +
              [(x, y, z0 + 9.0) for x in (5.5, 9.5) for y in (-2.0, 2.0)])
    head.hull([(x, y, z) for x in (-6.0, 9.5) for y in (-1.8, 1.8) for z in (z0 + 6.4, z0 + 9.4)])
    head.box_minmax((-8.0, -2.0, z0 + 3.0), (-5.5, 2.0, z0 + 9.4), bevel=0.4)
    k["steel"].cyl((-7.0, -1.0, z0 + 3.0), (-7.0, -1.0, z0 + 1.7), 0.25, seg=6)
    ik.lathe(k["steel"], [(0.0, 0.0), (3.4, 0.0), (3.4, 1.0), (0.0, 1.0)], seg=k.seg(14), center=(10.0, 0.0, z0 + 6.8), axis=(1.0, 0.0, 0.0))
    k["linen_white"].box((-6.0, -1.5, z0 + 1.75), (9.0, 7.0, 0.3), rot=(0.0, 0.0, 12.0))  # cloth under the foot
    ik.col_box("top", (-16.0, -7.5, TOP - 6.5), (16.0, BACK, TOP + 1.4), surface="wood")
    ik.col_box("head", (-8.0, -3.5, TOP + 1.4), (11.0, 3.5, TOP + 10.8), surface="metal")
    ik.prop_lib.add_col_box("stand", center=(0.0, 0.25, (TOP - 6.5) / 2), size=(28.0, 15.5, TOP - 6.5), clip=True)


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
