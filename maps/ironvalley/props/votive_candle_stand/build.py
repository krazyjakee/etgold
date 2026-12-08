"""Iron Valley interior: wrought-iron votive candle stand on an offering chest, candles burnt down.

Wall-hug, SOLID (chest only; the candle rack above is open). 24 x 12 x 40u, back at Y = +6.
    blender --background --python maps/ironvalley/props/votive_candle_stand/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (24, 12, 40),
    "solid": True,
    "layer": "wall_hug",
    "category": "clutter",
    "desc": "Oak offering chest with a coin slot and iron strap, carrying a two-tier wrought-iron votive rack of sand trays and burnt-down candles with wax runs.",
}
BACK = 6.0


def build(k: ik.Kit) -> None:
    oak = k["wood_dark"]
    oak.box_minmax((-11.0, -5.5, 0.0), (11.0, BACK, 22.0), bevel=0.4)
    k["iron_black"].box_minmax((-11.1, -5.7, 16.0), (11.1, -5.4, 17.0))
    k["iron_black"].box_minmax((-2.0, -5.8, 17.8), (2.0, -5.5, 19.6))
    k["iron_black"].box_minmax((-1.2, -5.9, 18.4), (1.2, -5.75, 18.8))  # slot
    oak.box_minmax((-12.0, -6.0, 22.0), (12.0, BACK, 23.4), bevel=0.3)
    iron = k["iron_black"]
    # two tiers of trays: low front, high back
    tiers = ((-2.5, 26.0, 22.0), (2.5, 31.0, 18.0))
    for y, z, w in tiers:
        iron.box_minmax((-w / 2, y - 2.4, z), (w / 2, y + 2.4, z + 0.6))
        iron.box_minmax((-w / 2, y - 2.6, z + 0.6), (w / 2, y - 2.3, z + 1.5))
        k["map_paper"].box_minmax((-w / 2 + 0.4, y - 2.2, z + 0.6), (w / 2 - 0.4, y + 2.2, z + 1.1))  # sand
        for sx in (-1.0, 1.0):
            iron.prism((sx * w / 2, y, 23.4), (sx * w / 2, y, z), 0.5, 0.5)
    for i in range(7):  # candles
        x = -9.0 + i * 3.0
        h = 1.2 + 3.5 * ik.hash01(i, 1.0)
        k["wax"].cyl((x, -2.5, 26.6), (x, -2.5, 26.6 + h), 0.55, seg=6)
        k["flame_dark"].cyl((x, -2.5, 26.6 + h), (x, -2.5, 27.0 + h), 0.08, seg=3)
    for i in range(5):
        x = -7.0 + i * 3.5
        h = 2.0 + 5.0 * ik.hash01(i, 2.0)
        k["wax"].cyl((x, 2.5, 31.6), (x, 2.5, 31.6 + h), 0.7, seg=6)
    # scrolled crest on the back upright
    iron.prism((0.0, 4.6, 23.4), (0.0, 4.6, 38.0), 0.6, 0.6)
    ik.torus(iron, (-2.0, 4.6, 38.0), (0.0, 1.0, 0.0), 2.0, 0.3, seg=10, rseg=3, arc=200.0)
    ik.torus(iron, (2.0, 4.6, 38.0), (0.0, -1.0, 0.0), 2.0, 0.3, seg=10, rseg=3, arc=200.0)
    ik.col_box("chest", (-12.0, -6.0, 0.0), (12.0, BACK, 23.4))


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
