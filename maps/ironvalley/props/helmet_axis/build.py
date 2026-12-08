"""Iron Valley interior: dropped Axis steel helmet (flared coal-scuttle shape, plain field-grey).

Floor / tabletop, non-solid. 12 x 12 x 8u, lying tipped on its side-skirt. No insignia.
    blender --background --python maps/ironvalley/props/helmet_axis/build.py
"""

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (12, 12, 8),
    "solid": False,
    "layer": "floor",
    "desc": "Dropped field-grey steel helmet, flared skirt, tipped on its side with the leather chin strap trailing. No decals.",
}


def build(k: ik.Kit) -> None:
    # tipped ~35 degrees so the skirt rests on the floor and the crown leans over
    ik.helmet(k["paint_fieldgrey"], "axis", center=(0.4, 0.0, 2.8), axis=(-0.62, 0.0, 0.78), scale=0.9,
              seg=k.seg(18))
    k["leather_brown"].box((3.0, -3.8, 0.15), (5.0, 0.5, 0.3), rot=(0, 0, -30))


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
