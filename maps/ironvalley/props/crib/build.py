"""Iron Valley interior: wooden child's cot with turned posts, slatted sides, mattress and quilt.

Wall-hug, SOLID end boards + mattress; slatted sides are movement-only. 40 x 20 x 32u, back at Y = +10.
    blender --background --python maps/ironvalley/props/crib/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (40, 20, 32),
    "solid": True,
    "layer": "wall_hug",
    "category": "clutter",
    "desc": "Painted pine child's cot: four turned corner posts with knobs, solid arched head and foot boards, spindle-slatted sides, straw mattress, a patchwork quilt pulled back and a rag doll left behind.",
}
BACK = 10.0


def build(k: ik.Kit) -> None:
    wood = k["wood_light"]
    paint = k["white_paint"]
    for x in (-19.0, 19.0):
        for y in (-9.0, 9.0):
            ik.lathe(paint, [(0.0, 0.0), (1.1, 0.0), (1.1, 4.0), (0.8, 5.0), (1.1, 6.0), (1.1, 28.0), (0.8, 29.0), (1.3, 30.6), (0.0, 32.0)],
                     seg=k.seg(8), center=(x, y, 0.0))
        # arched solid end boards
        paint.hull([(x + dx, y, z) for dx in (-0.5, 0.5) for y in (-8.0, 8.0) for z in (8.0, 24.0)] +
                   [(x + dx, 0.0, 28.0) for dx in (-0.5, 0.5)])
    # side rails + spindles
    for y in (-9.0, 9.0):
        for z in (9.0, 26.0):
            paint.box_minmax((-18.0, y - 0.6, z - 0.6), (18.0, y + 0.6, z + 0.6))
        for i in range(11):
            x = -15.0 + i * 3.0
            paint.cyl((x, y, 9.6), (x, y, 25.4), 0.35, seg=6)
    # mattress + quilt + doll
    wood.box_minmax((-18.0, -8.4, 8.4), (18.0, 8.4, 9.4))
    k["linen_stripe"].box_minmax((-17.6, -8.0, 9.4), (17.6, 8.0, 12.4), bevel=1.0)
    ik.drape(k["gingham_red"], -6.0, 17.6, -8.2, 8.2,
             lambda x, y: 13.2 + 0.7 * math.sin(x * 0.5) * math.cos(y * 0.4) + (1.4 * math.exp(-((x + 4.0) / 2.0) ** 2)), nx=10, ny=6, z0=11.6)
    k["linen_white"].box_minmax((-17.0, -6.0, 12.4), (-10.0, 6.0, 14.4), bevel=1.0)  # pillow
    doll = k["wool_shawl"]
    doll.sphere((-12.0, 3.0, 15.6), 1.4, seg=8, rings=5)
    doll.box((-8.5, 3.0, 15.0), (5.0, 3.0, 1.6), bevel=0.6)
    ik.col_box("head", (-19.6, -9.0, 0.0), (-18.4, 9.0, 28.0))
    ik.col_box("foot", (18.4, -9.0, 0.0), (19.6, 9.0, 28.0))
    ik.col_box("mattress", (-18.4, -8.4, 8.4), (18.4, 8.4, 12.4))
    ik.prop_lib.add_col_box("cot", center=(0.0, 0.0, 16.0), size=(40.0, 20.0, 32.0), clip=True)


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
