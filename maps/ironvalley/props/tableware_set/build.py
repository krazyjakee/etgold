"""Iron Valley interior: abandoned civilian meal - cloth, enamel plates, mugs, bread, cheese, bottle.

Tabletop, non-solid. 58 x 34 x 10u, origin at the table-top centre (fits the 72 x 44 cmp_table).
    blender --background --python maps/ironvalley/props/tableware_set/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (58, 34, 10),
    "solid": False,
    "layer": "tabletop",
    "desc": "A meal left mid-way at the evacuation: checked cloth, enamel plates, mugs, a cut rye loaf on a board, cheese, knife and a green bottle.",
}

PLATE = [(0.0, 0.0), (2.4, 0.0), (3.4, 0.35), (4.2, 0.65), (4.0, 0.75), (3.1, 0.5), (0.0, 0.42)]
MUG = [(0.0, 0.0), (1.5, 0.0), (1.6, 0.3), (1.6, 3.2), (1.4, 3.2), (1.4, 0.4), (0.0, 0.4)]


def mug(k, x, y, mat, handle_ang):
    ik.lathe(k[mat], MUG, seg=k.seg(12), center=(x, y, 0.2), cap_top=False)
    ik.torus(k[mat], (x + math.cos(handle_ang) * 1.9, y + math.sin(handle_ang) * 1.9, 1.9),
             (-math.sin(handle_ang), math.cos(handle_ang), 0.0), 0.9, 0.22, seg=k.seg(8), rseg=4)


def build(k: ik.Kit) -> None:
    # checked cloth, slightly askew, overhanging nothing (stays on the 72 x 44 top)
    k["gingham_red"].box((0.0, 0.0, 0.1), (54.0, 30.0, 0.2), rot=(0.0, 0.0, 3.0))
    # plates: three set, one pushed aside
    for x, y in ((-18.0, -7.0), (0.0, -8.5), (17.0, 7.0)):
        ik.lathe(k["enamel_white"], PLATE, seg=k.seg(16), center=(x, y, 0.2))
    # food scraps on two plates
    k["bread"].box((-17.5, -6.5, 1.1), (2.6, 1.8, 1.0), rot=(0, 0, 25))
    k["cheese"].hull([(16.0, 6.0, 0.7), (19.0, 6.5, 0.7), (16.6, 8.6, 0.7), (16.0, 6.0, 2.0), (19.0, 6.5, 2.0), (16.6, 8.6, 2.0)])
    # cutting board with the rye loaf, a sliced end and knife
    k["wood_light"].box((-3.0, 8.0, 0.65), (16.0, 9.0, 0.9), bevel=0.2)
    loaf = k["bread_crust"]
    ik.lathe(loaf, [(0.0, 0.0), (3.4, 0.0), (3.6, 1.2), (3.2, 2.8), (2.0, 3.7), (0.0, 4.0)], seg=k.seg(12),
             center=(-6.0, 8.0, 1.1), scale_xy=(1.7, 1.0))
    k["bread"].box((-0.6, 8.0, 3.2), (0.8, 6.0, 4.0), rot=(0, 12, 0))  # cut slice leaning
    k["steel"].box((4.0, 6.4, 1.25), (6.0, 0.8, 0.12), rot=(0, 0, -20))
    k["wood_dark"].box((0.6, 7.6, 1.35), (2.6, 0.9, 0.5), rot=(0, 0, -20))
    # mugs (one tipped over)
    mug(k, -9.0, -10.5, "enamel_white", 0.3)
    mug(k, 9.0, -6.0, "crockery_blue", 2.6)
    ik.lathe(k["crockery_brown"], MUG, seg=k.seg(12), center=(-23.0, 8.0, 1.75), axis=(0.0, 1.0, 0.0), cap_top=False)
    # bottle, cork, and a tin cup beside it
    ik.lathe(k["glass_green"], [(0.0, 0.0), (1.6, 0.0), (1.7, 0.4), (1.7, 6.0), (1.2, 7.2), (0.55, 7.8), (0.55, 9.4), (0.0, 9.4)],
             seg=k.seg(12), center=(23.0, -9.0, 0.2))
    k["wood_light"].cyl((23.0, -9.0, 9.4), (23.0, -9.0, 9.8), 0.5, seg=6)
    # spoons
    for x, y, a in ((-13.0, -6.5, 80.0), (5.0, -8.5, 95.0)):
        k["steel"].box((x, y, 0.32), (4.0, 0.4, 0.1), rot=(0, 0, a))


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
