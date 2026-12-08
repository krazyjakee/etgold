"""Iron Valley interior: heavy blackout curtain, drawn aside and tied back, on an iron rod.

Wall-mounted, non-solid. 48 x 4 x 64u, back flush at Y = +2. Place it BESIDE a window opening
(the whole 48u width is cloth); it never crosses the opening.
    blender --background --python maps/ironvalley/props/blackout_curtain/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (48, 4, 64),
    "solid": False,
    "layer": "wall",
    "desc": "Black wool blackout curtain pulled aside and gathered with a cord tie-back, hanging from rings on a wrought-iron rod with finials.",
}
BACK = 2.0


def width(v: float) -> float:
    """Gathered panel width down the drop (v = 0 top .. 1 hem): full at the rod, pinched at the tie-back."""
    tie = 0.55
    if v < tie:
        return 40.0 - (40.0 - 13.0) * (v / tie) ** 1.4
    return 13.0 + (22.0 - 13.0) * ((v - tie) / (1.0 - tie)) ** 0.8


def build(k: ik.Kit) -> None:
    cloth = k["wool_blackout"]
    top = 60.0
    length = 59.0

    def front(u, v):
        w = width(v)
        x = 2.0 + (u - 0.5) * w
        z = top - v * length
        folds = 7 if v < 0.55 else 5
        f = 0.5 + 0.5 * math.sin(u * folds * 2.0 * math.pi)
        y = BACK - 0.5 - (0.6 + 1.6 * f) * (0.75 + 0.25 * math.sin(math.pi * u))
        return (x, y, z + (0.8 * math.sin(u * 9.0) if v > 0.97 else 0.0))

    def back(u, v):
        x, _, z = front(u, v)
        return (x, BACK - 0.3, z)

    ik.grid_solid(cloth, 28, 12, front, back)
    # tie-back cord around the pinch + tassel
    rope = k["rope"]
    zt = top - 0.55 * length
    rope.prism((-5.4, BACK - 0.3, zt), (-5.4, BACK - 3.8, zt - 0.4), 0.5, 0.5)
    rope.prism((-5.4, BACK - 3.8, zt - 0.4), (9.4, BACK - 3.8, zt - 0.4), 0.5, 0.5)
    rope.prism((9.4, BACK - 3.8, zt - 0.4), (12.0, BACK - 0.3, zt), 0.5, 0.5)
    ik.lathe(rope, [(0.0, 0.0), (0.9, 0.4), (0.6, 3.2), (0.3, 3.6), (0.0, 3.8)], seg=6, center=(10.0, BACK - 3.8, zt - 4.4))
    k["iron_black"].box_minmax((11.8, BACK - 0.6, zt - 0.8), (12.6, BACK, zt + 0.8))  # hook
    # rod with brackets, rings and finials
    iron = k["iron_black"]
    iron.cyl((-22.5, BACK - 2.4, 62.0), (22.5, BACK - 2.4, 62.0), 0.5, seg=8)
    for x in (-21.0, 21.0):
        iron.box_minmax((x - 0.4, BACK - 2.6, 61.6), (x + 0.4, BACK, 62.4))
        iron.box_minmax((x - 0.8, BACK - 0.4, 60.6), (x + 0.8, BACK, 63.4))
    for sx in (-1.0, 1.0):
        iron.sphere((sx * 23.2, BACK - 2.4, 62.0), 0.9, seg=8, rings=5)
    for i in range(9):
        x = 2.0 - 19.5 + i * (39.0 / 8.0)
        ik.torus(iron, (x, BACK - 2.4, 62.0), (1.0, 0.0, 0.0), 0.95, 0.18, seg=8, rseg=3)


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
