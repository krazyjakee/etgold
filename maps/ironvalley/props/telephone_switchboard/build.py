"""Iron Valley interior: field telephone switchboard cabinet (jack field, drops, cords and plugs).

Wall-hug, SOLID. 30 x 16 x 40u, back flush at Y = +8, faces -Y. Generic, no makers' marks.
    blender --background --python maps/ironvalley/props/telephone_switchboard/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (30, 16, 40),
    "solid": True,
    "layer": "wall_hug",
    "category": "military_prop",
    "desc": "Wooden field switchboard on a cupboard base: 40-line jack field with drop shutters, cord shelf with plugs and keys, operator's headset and field wire bundles to the back.",
}
BACK = 8.0


def build(k: ik.Kit) -> None:
    wood = k["wood_dark"]
    # base cupboard z 0..20
    wood.box_minmax((-15.0, -8.0, 0.0), (15.0, BACK, 20.0), bevel=0.4)
    k["wood_polished"].box_minmax((-13.6, -8.3, 2.0), (13.6, -8.0, 18.0))
    # cord shelf (sloped key shelf)
    k["wood_polished"].hull([(x, y, z) for x in (-15.0, 15.0) for y, z in ((-8.0, 20.0), (-8.0, 21.4), (2.0, 23.0), (2.0, 20.0))])
    # upright jack panel z 21..40
    wood.box_minmax((-15.0, 2.0, 20.0), (15.0, BACK, 40.0), bevel=0.4)
    k.decal("switchboard_panel", (0.0, 2.0, 30.5), (1, 0, 0), (0, 0, 1), 27.0, 17.5, offset=0.05)
    # plugs standing in the shelf + a few patched cords drooping to the panel
    black = k["rubber"]
    brass = k["brass"]
    for i in range(8):
        x = -11.0 + i * 3.1
        black.cyl((x, -3.0, 22.0), (x, -3.0, 24.4), 0.5, seg=6)
        brass.cyl((x, -3.0, 24.4), (x, -3.0, 25.4), 0.25, seg=6)
        k["iron_black"].box_minmax((x - 0.4, -6.4, 21.0), (x + 0.4, -5.6, 22.2))  # keys
    for x0, (x1, z1) in ((-8.0, (-4.0, 33.0)), (1.3, (9.0, 27.0)), (7.5, (-10.0, 36.0))):
        black.prism((x0, -3.0, 24.0), ((x0 + x1) / 2, -3.6, min(z1, 24.0) - 1.0), 0.35, 0.35)
        black.prism(((x0 + x1) / 2, -3.6, min(z1, 24.0) - 1.0), (x1, 1.6, z1), 0.35, 0.35)
    # headset hung on the corner
    ik.torus(k["metal_dark"], (13.5, 0.0, 37.0), (1.0, 0.0, 0.0), 3.0, 0.3, seg=k.seg(10), rseg=3, arc=180.0)
    k["paint_black"].cyl((13.5, -3.0, 37.0), (13.5, -3.0, 34.6), 1.3, seg=k.seg(10)) if False else         k["paint_black"].cyl((15.0, -3.0, 35.6), (15.0, -3.0, 37.6), 1.3, seg=k.seg(10))
    # wire bundles out the top back
    for x in (-10.0, -4.0, 4.0, 10.0):
        black.prism((x, 6.0, 40.0), (x + 1.0, 7.5, 40.0), 0.6, 0.6)
    ik.col_box("base", (-15.0, -8.0, 0.0), (15.0, BACK, 21.4), surface="wood")
    ik.col_box("panel", (-15.0, 2.0, 21.4), (15.0, BACK, 40.0), surface="wood")


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
