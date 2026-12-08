"""Iron Valley interior: canvas field stretcher stood on end, leaning against the wall.

Wall-hug, SOLID (one thin tilted hull hugging poles + canvas). 24 x 8 x 80u, top resting on the
wall at +Y, feet out at -Y.
    blender --background --python maps/ironvalley/props/stretcher_leaning/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (24, 8, 80),
    "solid": True,
    "layer": "wall_hug",
    "category": "military_prop",
    "desc": "Folding field stretcher stood on its handles against the wall: two ash poles, stained khaki canvas bed, steel stirrup feet and spreader bars, strap hanging loose.",
}
LEAN = math.radians(4.0)
BOT_Y = -2.6


def P(x: float, s: float, d: float = 0.0):
    """Point along the stretcher: x across, s up its length (0..80), d out of the canvas toward -Y."""
    return (x, BOT_Y + s * math.sin(LEAN) - d * math.cos(LEAN) + 1.2, s * math.cos(LEAN) + d * math.sin(LEAN))


def build(k: ik.Kit) -> None:
    wood = k["wood_light"]
    for x in (-10.5, 10.5):
        wood.prism(P(x, 0.4), P(x, 80.0), 1.5, 1.5)
        ik.lathe(k["leather_brown"], [(0.0, 0.0), (0.95, 0.0), (0.95, 7.0), (0.0, 7.0)], seg=6,
                 center=P(x, 0.4), axis=tuple(b - a for a, b in zip(P(0, 0), P(0, 1))))  # hand grips
        ik.lathe(k["leather_brown"], [(0.0, 0.0), (0.95, 0.0), (0.95, 7.0), (0.0, 7.0)], seg=6,
                 center=P(x, 72.6), axis=tuple(b - a for a, b in zip(P(0, 0), P(0, 1))))
    # canvas bed between the poles (sags a little toward the wall)
    ik.grid_solid(k["canvas_khaki"], 4, 10,
                  lambda u, v: P(-10.0 + 20.0 * u, 9.0 + 62.0 * v, -0.2 - 0.6 * math.sin(math.pi * u)),
                  lambda u, v: P(-10.0 + 20.0 * u, 9.0 + 62.0 * v, 0.25 - 0.6 * math.sin(math.pi * u)))
    for s in (9.0, 71.0):  # steel spreaders + stirrup feet
        k["metal_dark"].prism(P(-10.5, s, 1.0), P(10.5, s, 1.0), 0.6, 0.6)
        for x in (-10.5, 10.5):
            k["metal_dark"].prism(P(x, s, 0.5), P(x, s, 2.4), 0.5, 0.5)
            k["metal_dark"].prism(P(x, s - 2.0, 2.4), P(x, s + 2.0, 2.4), 0.5, 0.5)
    # blood-dark stain + loose strap
    k["leather_brown"].prism(P(6.0, 40.0, 0.5), P(8.0, 22.0, 2.2), 1.2, 0.2)
    ik.col_hull("stretcher", [P(x, s, d) for x in (-11.3, 11.3) for s in (0.4, 80.0) for d in (-0.8, 1.2)], surface="wood")


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
