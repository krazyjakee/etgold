"""Iron Valley interior: one 32u length of black stove pipe with a socket at the top (stackable).

Non-solid. 6 x 6 x 32u, origin at the bottom centre of the pipe. Stack lengths on iron_stove_small
(its pipe socket is at z 36, centre x 0 / y +4.5 relative to the stove origin) up to the ceiling;
the topmost one can poke into the ceiling. Lengths nest: each spigot end slides 1.5u into the
socket below, so stack at a 32u pitch.
    blender --background --python maps/ironvalley/props/stove_flue_pipe/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (6, 6, 32),
    "solid": False,
    "layer": "ceiling",
    "recentre": False,
    "desc": "Stackable 32u length of sooty black stove pipe with a rolled seam, a wire stay ring and a socket at the top.",
}
R = 2.6


def build(k: ik.Kit) -> None:
    ik.lathe(k["paint_black"], [(R - 0.2, -1.5), (R, 0.0), (R, 30.4), (R + 0.35, 30.6), (R + 0.35, 32.0), (R, 32.0)],
             seg=k.seg(12), cap_bottom=False, cap_top=False)
    k["iron_black"].box_minmax((R - 0.1, -0.3, 0.0), (R + 0.2, 0.3, 30.4))  # seam
    ik.lathe(k["steel"], [(R + 0.05, 15.6), (R + 0.3, 15.8), (R + 0.3, 16.4), (R + 0.05, 16.6)], seg=k.seg(12),
             cap_bottom=False, cap_top=False)


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
