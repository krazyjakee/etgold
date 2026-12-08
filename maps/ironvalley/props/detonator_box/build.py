"""Iron Valley interior: plunger detonator (wooden box, T-handle raised, two terminals, wires).

Tabletop / floor, non-solid. 10 x 8 x 10u. Generic, unmarked.
    blender --background --python maps/ironvalley/props/detonator_box/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (10, 8, 10),
    "solid": False,
    "layer": "tabletop",
    "category": "military_prop",
    "desc": "Engineers' plunger exploder: dovetailed wooden box with leather carrying strap, T-handle drawn up, two brass terminals with the firing cable attached.",
}


def build(k: ik.Kit) -> None:
    k["wood_dark"].box_minmax((-4.2, -3.2, 0.0), (4.2, 3.2, 6.0), bevel=0.4)
    k["iron_black"].box_minmax((-4.3, -3.3, 5.6), (4.3, 3.3, 6.2))
    k["steel"].cyl((0.0, 0.0, 6.2), (0.0, 0.0, 8.8), 0.45, seg=8)
    k["wood_polished"].cyl((-4.0, 0.0, 9.0), (4.0, 0.0, 9.0), 0.7, seg=k.seg(10))
    k["steel"].box_minmax((-0.9, -0.9, 8.4), (0.9, 0.9, 9.6))
    for x in (-2.4, 2.4):
        k["brass"].cyl((x, -2.2, 6.2), (x, -2.2, 7.2), 0.5, seg=8)
        k["rubber"].prism((x, -2.2, 7.0), (x * 1.2, -4.2, 0.4), 0.4, 0.4)


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
