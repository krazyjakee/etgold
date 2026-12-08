"""Iron Valley interior: small cast-iron box stove on legs with a flue collar and first pipe length.

Wall-hug, SOLID (stove body). 20 x 18 x 36u: the stove pipe rises to z = 36 and ends in an open
socket; stack stove_flue_pipe (32u lengths, socket on top) on it up to the ceiling.
    blender --background --python maps/ironvalley/props/iron_stove_small/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (20, 18, 36),
    "solid": True,
    "layer": "wall_hug",
    "category": "clutter",
    "desc": "Squat cast-iron box stove on four cabriole legs: hinged fire door with draught spinner, hot plate with lid rings, ash lip, a coal scuttle-shaped hod beside it and the first length of flue pipe rising from the rear collar.",
}
PIPE_X, PIPE_Y = 0.0, 4.5
PIPE_R = 2.6


def build(k: ik.Kit) -> None:
    iron = k["metal_black"]
    for x in (-8.0, 8.0):
        for y in (-6.0, 6.5):
            k["iron_black"].hull([(x - 1.0, y - 1.0, 4.0), (x + 1.0, y - 1.0, 4.0), (x - 1.0, y + 1.0, 4.0), (x + 1.0, y + 1.0, 4.0),
                                  (x * 1.08, y * 1.08, 0.0)])
    iron.box_minmax((-9.5, -7.5, 4.0), (9.5, 8.0, 21.0), bevel=0.6)
    iron.box_minmax((-10.0, -8.0, 21.0), (10.0, 8.6, 22.6), bevel=0.4)  # hot plate
    for x in (-4.5, 4.5):
        ik.torus(k["iron_black"], (x, -1.0, 22.7), (0.0, 0.0, 1.0), 3.0, 0.25, seg=k.seg(12), rseg=3)
    iron.box_minmax((-10.0, -8.4, 4.0), (10.0, -7.4, 5.4))  # ash lip
    # fire door + spinner + handle
    k["iron_black"].box_minmax((-5.5, -8.0, 8.0), (5.5, -7.4, 17.0), bevel=0.3)
    ik.lathe(k["iron_black"], [(0.0, 0.0), (2.0, 0.0), (2.0, 0.5), (0.0, 0.6)], seg=k.seg(10), center=(0.0, -8.0, 12.5), axis=(0.0, -1.0, 0.0))
    k["steel"].box_minmax((3.4, -9.0, 11.6), (5.0, -8.0, 13.4))
    # flue collar + first pipe length to z 36 with an open socket
    ik.lathe(iron, [(PIPE_R + 0.8, 22.6), (PIPE_R + 0.8, 24.0), (PIPE_R, 24.6)], seg=k.seg(12), center=(PIPE_X, PIPE_Y, 0.0),
             cap_bottom=False, cap_top=False)
    ik.lathe(k["paint_black"], [(PIPE_R, 22.6), (PIPE_R, 34.4), (PIPE_R + 0.35, 34.6), (PIPE_R + 0.35, 36.0), (PIPE_R, 36.0)],
             seg=k.seg(12), center=(PIPE_X, PIPE_Y, 0.0), cap_bottom=False, cap_top=False)
    k["steel"].cyl((PIPE_X - PIPE_R - 0.3, PIPE_Y, 29.0), (PIPE_X + PIPE_R + 0.3, PIPE_Y, 29.0), 0.25, seg=6)  # damper spindle
    k["steel"].box_minmax((PIPE_X + PIPE_R + 0.3, PIPE_Y - 0.25, 28.0), (PIPE_X + PIPE_R + 0.6, PIPE_Y + 0.25, 30.5))
    ik.col_box("stove", (-10.0, -8.4, 0.0), (10.0, 8.6, 22.6), surface="metal")


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
