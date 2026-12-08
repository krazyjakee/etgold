"""Iron Valley interior: hanging paraffin lamp (smoke bell, chains, glass chimney, brass font).

Ceiling-hung, non-solid. 10 x 10 x 24u; origin at the TOP hook, hangs down along -Z (z 0 .. -24).
Glass chimney centre is at z = -12.5 if a light is attached.
    blender --background --python maps/ironvalley/props/oil_lamp_hanging/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (10, 10, 24),
    "solid": False,
    "layer": "ceiling",
    "origin": "top_attachment",
    "desc": "Hanging paraffin lamp: ceiling hook, three chains to a smoke bell, glass chimney and a brass oil font with a turned drop finial.",
}


def build(k: ik.Kit) -> None:
    brass = k["brass"]
    iron = k["iron_black"]
    # hook + ring
    ik.torus(iron, (0.0, 0.0, -0.9), (1.0, 0.0, 0.0), 0.8, 0.18, seg=k.seg(8), rseg=4)
    iron.cyl((0.0, 0.0, -1.7), (0.0, 0.0, -2.6), 0.25, seg=6)
    # three chains to the bell (z -2.6 .. -8)
    for i in range(3):
        a = 2 * math.pi * i / 3 + 0.5
        iron.prism((0.0, 0.0, -2.6), (math.cos(a) * 3.2, math.sin(a) * 3.2, -8.0), 0.22, 0.22)
    # smoke bell
    ik.lathe(brass, [(0.0, -7.2), (0.6, -7.2), (1.6, -7.8), (3.4, -8.8), (3.6, -9.2), (0.0, -9.2)], seg=k.seg(14))
    # chimney (glass) z -9.2 .. -16
    ik.lathe(k["glass_clear"], [(1.2, -16.0), (2.4, -15.2), (2.5, -13.2), (1.5, -11.6), (1.1, -9.6)], seg=k.seg(12))
    # burner gallery
    ik.lathe(brass, [(2.6, -17.2), (2.8, -16.6), (2.4, -16.0), (0.0, -16.0)], seg=k.seg(12), cap_bottom=True)
    # ring frame holding the font: 10u wide with three arms up to the bell
    ik.torus(brass, (0.0, 0.0, -17.6), (0.0, 0.0, 1.0), 4.7, 0.28, seg=k.seg(16), rseg=4)
    for i in range(3):
        a = 2 * math.pi * i / 3 + 0.5
        brass.prism((math.cos(a) * 4.7, math.sin(a) * 4.7, -17.6), (math.cos(a) * 3.2, math.sin(a) * 3.2, -8.8), 0.3, 0.3)
    # oil font
    ik.lathe(brass, [(0.0, -21.6), (1.6, -21.0), (3.6, -19.6), (4.0, -18.4), (3.0, -17.2), (0.0, -17.2)], seg=k.seg(14))
    # drop finial
    ik.lathe(brass, [(0.0, -24.0), (0.6, -23.4), (0.9, -22.4), (0.5, -21.6), (0.0, -21.6)], seg=k.seg(8))


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
