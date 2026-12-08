"""Iron Valley interior: occupation tabletop - field telephone, folded map, mess tins, ration tins, canteen.

Tabletop, non-solid. 58 x 34 x 9u, origin at the table-top centre (fits the 72 x 44 cmp_table).
The field telephone is generic: a wooden-cased crank set, no markings.
    blender --background --python maps/ironvalley/props/military_tabletop_set/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (58, 34, 9),
    "solid": False,
    "layer": "tabletop",
    "desc": "Platoon-post tabletop: crank field telephone with handset, folded map and pencil, kidney mess tins with spoon, opened ration tins, felt-covered canteen and cup.",
}


def build(k: ik.Kit) -> None:
    # folded map, partly opened, with a pencil and a sheet of orders
    paper = k["map_paper"]
    paper.box((-6.0, 2.0, 0.1), (26.0, 18.0, 0.2), rot=(0, 0, -6))
    paper.box((-18.0, 3.6, 0.3), (12.0, 17.0, 0.35), rot=(0, 0, -4))
    k["paper"].box((-2.0, -8.0, 0.15), (10.0, 13.0, 0.15), rot=(0, 0, 14))
    k["red_paint"].prism((-4.0, 4.0, 0.55), (4.0, 1.5, 0.55), 0.45, 0.45)
    for x, y, a in ((-9.0, 6.0, 0.0), (0.0, -1.0, 0.0)):  # pencil marks
        k["iron_black"].box((x, y, 0.22), (5.0, 0.25, 0.02), rot=(0, 0, a + 30))
    # field telephone: wooden case, crank, handset in its cradle
    tel = (20.0, 8.0)
    case = k["wood_dark"]
    case.box_minmax((tel[0] - 5.5, tel[1] - 4.0, 0.0), (tel[0] + 5.5, tel[1] + 4.0, 6.0), bevel=0.4)
    k["leather_brown"].box_minmax((tel[0] - 5.6, tel[1] - 4.1, 5.6), (tel[0] + 5.6, tel[1] + 4.1, 6.4), bevel=0.2)
    k["steel"].box_minmax((tel[0] - 6.0, tel[1] - 1.0, 2.0), (tel[0] - 5.4, tel[1] + 1.0, 3.0))
    k["iron_black"].prism((tel[0] + 5.6, tel[1], 3.0), (tel[0] + 6.6, tel[1], 3.0), 0.4, 0.4)
    k["iron_black"].prism((tel[0] + 6.6, tel[1], 3.0), (tel[0] + 6.6, tel[1] - 2.2, 3.0), 0.4, 0.4)
    k["wood_dark"].cyl((tel[0] + 6.6, tel[1] - 2.2, 3.0), (tel[0] + 7.4, tel[1] - 2.2, 3.0), 0.45, seg=6)
    hs = k["paint_black"]
    hs.prism((tel[0] - 3.6, tel[1] - 0.5, 7.4), (tel[0] + 3.6, tel[1] - 0.5, 7.4), 1.0, 1.0)
    ik.lathe(hs, [(0.0, 0.0), (1.4, 0.0), (1.6, 0.6), (0.8, 1.4)], seg=k.seg(8), center=(tel[0] - 3.8, tel[1] - 0.5, 6.4))
    ik.lathe(hs, [(0.0, 0.0), (1.4, 0.0), (1.6, 0.6), (0.8, 1.4)], seg=k.seg(8), center=(tel[0] + 3.8, tel[1] - 0.5, 6.4))
    # field wire off the table edge
    k["rubber"].prism((tel[0] + 4.0, tel[1] + 4.0, 0.3), (tel[0] + 8.0, 17.0, 0.3), 0.4, 0.4)
    # mess tins (kidney shape: two lobes) with lid and spoon
    for cx, cy, mat in ((8.0, -10.0, "paint_fieldgrey"), (-22.0, -9.0, "paint_olive")):
        ik.lathe(k[mat], [(0.0, 0.0), (3.6, 0.0), (3.8, 0.4), (3.8, 3.4), (3.5, 3.4), (3.5, 0.6), (0.0, 0.6)],
                 seg=k.seg(14), center=(cx, cy, 0.0), scale_xy=(1.5, 1.0), cap_top=False)
        k["steel"].prism((cx - 2.0, cy, 1.0), (cx + 3.0, cy + 3.0, 4.2), 0.5, 0.15)
    k["paint_fieldgrey"].box_minmax((12.6, -12.0, 0.0), (19.6, -6.0, 1.4), bevel=0.6)  # lid off beside it
    # ration tins: one opened with the lid curled up
    tin = k["steel"]
    ik.lathe(tin, [(0.0, 0.0), (2.4, 0.0), (2.4, 3.2), (0.0, 3.2)], seg=k.seg(12), center=(-12.0, -13.0, 0.0))
    ik.lathe(tin, [(0.0, 0.0), (2.4, 0.0), (2.4, 3.2), (2.2, 3.2), (2.2, 0.4), (0.0, 0.4)], seg=k.seg(12),
             center=(-6.5, -13.5, 0.0), cap_top=False)
    tin.box((-6.5, -11.2, 4.6), (4.6, 0.12, 2.6), rot=(70, 0, 0))
    ik.lathe(k["paint_olive"], [(0.0, 0.0), (2.0, 0.0), (2.0, 2.2), (0.0, 2.2)],
             seg=k.seg(10), center=(-16.5, -12.5, 0.0))
    # canteen in felt cover, lying down, with aluminium cup
    ik.lathe(k["wool_brown"], [(0.0, 0.0), (2.6, 0.3), (3.0, 2.5), (3.0, 6.0), (2.2, 7.6), (0.0, 7.8)], seg=k.seg(12),
             center=(-27.0, 8.0, 2.0), axis=(0.0, -1.0, 0.0), scale_xy=(1.0, 0.65))
    k["paint_black"].cyl((-27.0, 0.0, 2.0), (-27.0, -1.4, 2.0), 0.9, seg=8)
    ik.lathe(k["steel"], [(0.0, 0.0), (2.2, 0.0), (2.4, 3.6), (2.2, 3.6), (2.0, 0.4), (0.0, 0.4)], seg=k.seg(12),
             center=(-21.0, 13.0, 0.0), cap_top=False)


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
