"""Iron Valley interior: table paraffin lamp (weighted foot, glass font, burner, tall chimney).

Tabletop, non-solid. 8 x 8 x 16u, origin at the centre of the foot. Flame/chimney centre z = 11.
    blender --background --python maps/ironvalley/props/oil_lamp_table/build.py
"""

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (8, 8, 16),
    "solid": False,
    "layer": "tabletop",
    "desc": "Paraffin table lamp: iron foot, green glass oil font, brass burner with wick key and a tall clear glass chimney.",
}


def build(k: ik.Kit) -> None:
    ik.lathe(k["iron_black"], [(0.0, 0.0), (3.4, 0.0), (4.0, 0.4), (3.6, 1.0), (1.6, 1.6), (0.9, 2.4), (0.9, 3.4), (0.0, 3.4)],
             seg=k.seg(16))
    ik.lathe(k["glass_green"], [(0.0, 3.4), (1.4, 3.5), (2.9, 4.4), (3.2, 5.6), (2.6, 6.8), (1.2, 7.4), (0.0, 7.4)],
             seg=k.seg(16))
    brass = k["brass"]
    ik.lathe(brass, [(0.0, 7.2), (1.4, 7.2), (1.8, 7.8), (2.0, 8.6), (1.6, 8.9), (0.0, 8.9)], seg=k.seg(12))
    brass.cyl((1.6, 0.0, 8.0), (3.0, 0.0, 8.0), 0.25, seg=6)
    brass.cyl((3.0, 0.0, 8.0), (3.2, 0.0, 8.0), 0.6, seg=8)
    ik.lathe(k["glass_clear"], [(1.6, 8.9), (2.1, 9.8), (2.2, 11.2), (1.4, 12.6), (1.1, 16.0)], seg=k.seg(12),
             cap_bottom=False, cap_top=False)
    ik.lathe(k["glass_clear"], [(1.0, 16.0), (1.3, 12.6), (2.05, 11.2), (1.95, 9.8), (1.5, 8.9)], seg=k.seg(12),
             cap_bottom=False, cap_top=False)
    k["wax"].box_minmax((-0.5, -0.12, 8.9), (0.5, 0.12, 9.8))  # wick


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
