"""Iron Valley interior: worn parlour armchair - skirted upholstery, rolled arms, low wings.

Wall-hug, SOLID. 32 x 28 x 40u, back flush at Y = +14, faces -Y.
    blender --background --python maps/ironvalley/props/armchair/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (32, 28, 40),
    "solid": True,
    "layer": "wall_hug",
    "category": "clutter",
    "desc": "Worn brown parlour armchair with a skirted base, loose seat cushion, rolled arms, low wings, turned front feet and a crocheted antimacassar.",
}
BACK = 14.0


def build(k: ik.Kit) -> None:
    uph = k["wool_brown"]
    # skirted base
    uph.box_minmax((-15.0, -13.0, 1.2), (15.0, BACK - 1.0, 12.0), bevel=0.8)
    for x in (-13.5, 13.5):
        ik.lathe(k["wood_polished"], [(0.0, 0.0), (1.0, 0.0), (1.3, 0.6), (1.0, 1.4), (1.2, 1.6), (0.0, 1.6)],
                 seg=k.seg(8), center=(x, -11.5, 0.0))
        k["wood_polished"].box_minmax((x - 1.0, BACK - 3.0, 0.0), (x + 1.0, BACK - 1.0, 1.6))
    # seat cushion, plumped
    ik.drape(uph, -11.0, 11.0, -13.6, 6.0, lambda x, y: 16.0 + 1.0 * math.cos(x / 11.0 * 1.5) * math.cos((y + 4.0) / 10.0 * 1.4),
             nx=8, ny=6, z0=11.6)
    # back, leaning slightly, with wings
    uph.hull([(x, y, z) for x in (-13.5, 13.5) for y in (6.0, BACK) for z in (12.0,)] +
             [(x, y, 39.0) for x in (-13.0, 13.0) for y in (9.0, BACK)])
    for sx in (-1.0, 1.0):
        uph.hull([(sx * 13.0, 5.0, 22.0), (sx * 16.0, 5.0, 22.0), (sx * 13.0, BACK, 22.0), (sx * 16.0, BACK, 22.0),
                  (sx * 13.0, 7.0, 37.0), (sx * 15.0, 7.5, 36.0), (sx * 13.0, BACK, 38.0), (sx * 15.0, BACK, 37.0)])
        # rolled arm
        x0, x1 = (11.0, 16.0) if sx > 0 else (-16.0, -11.0)
        uph.box_minmax((x0, -13.0, 12.0), (x1, 8.0, 21.0), bevel=0.8)
        uph.cyl((sx * 13.5, -13.6, 21.2), (sx * 13.5, 8.0, 21.2), 2.8, seg=k.seg(10))
        k["wood_polished"].cyl((sx * 13.5, -13.9, 21.2), (sx * 13.5, -13.5, 21.2), 2.0, seg=k.seg(10))
    # antimacassar draped over the top of the back
    k["linen_white"].box((0.0, 10.4, 37.0), (11.0, 3.2, 4.4), rot=(-8.0, 0.0, 0.0))
    # collision: base+seat, back, two arms (all hug the upholstery)
    ik.col_box("seat", (-15.0, -13.0, 0.0), (15.0, BACK - 1.0, 16.0), surface="")
    ik.col_box("back", (-13.5, 7.0, 16.0), (13.5, BACK, 38.0), surface="")
    ik.col_box("arm_l", (-16.0, -13.6, 16.0), (-11.0, 7.0, 23.5), surface="")
    ik.col_box("arm_r", (11.0, -13.6, 16.0), (16.0, 7.0, 23.5), surface="")


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
