"""Iron Valley interior: dropped Allied steel helmet (shallow bowl, wide brim, plain olive).

Floor / tabletop, non-solid. 12 x 12 x 8u, lying upside-down with the liner and net showing. No insignia.
    blender --background --python maps/ironvalley/props/helmet_allied/build.py
"""

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (12, 12, 8),
    "solid": False,
    "layer": "floor",
    "desc": "Dropped olive wide-brim steel helmet with a camouflage net, lying tilted on its brim with the chin strap out. No decals.",
}


def build(k: ik.Kit) -> None:
    # resting on one edge of the brim, tilted up ~25 degrees
    ik.helmet(k["paint_olive"], "allied", center=(0.0, 0.0, 2.2), axis=(0.0, 0.42, 0.9), scale=0.97, seg=k.seg(18))
    # scrim net bands over the crown
    for a in (-1, 0, 1):
        k["canvas_olive"].box((a * 1.6, 0.9, 4.4 - abs(a) * 0.5), (0.4, 7.0, 0.3), rot=(-25, 0, a * 10))
    k["leather_brown"].box((0.0, -5.6, 0.12), (7.0, 0.5, 0.24), rot=(0, 0, 8))


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
