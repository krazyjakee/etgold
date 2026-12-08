"""Iron Valley interior: inline six engine block on a steel repair stand (motor pool rear corner).

Wall-hug corner, SOLID (engine hull; the open stand frame is movement-only). 32 x 24 x 40u.
Generic, no maker's casting marks.
    blender --background --python maps/ironvalley/props/engine_stand/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (32, 24, 40),
    "solid": True,
    "layer": "wall_hug",
    "category": "military_prop",
    "desc": "Stripped inline-six engine block bolted to a four-legged steel repair stand: rocker cover, exhaust manifold, flywheel and starter, oil-dark sump, a spanner left on the frame.",
}


def build(k: ik.Kit) -> None:
    frame = k["paint_olive"]
    # stand: two A-frames along Y + cross tube
    for x in (-13.0, 13.0):
        frame.prism((x, -10.0, 0.4), (x, 0.0, 16.0), 1.4, 1.4)
        frame.prism((x, 10.0, 0.4), (x, 0.0, 16.0), 1.4, 1.4)
        frame.box_minmax((x - 0.8, -11.5, 0.0), (x + 0.8, 11.5, 0.8))
    frame.prism((-13.0, 0.0, 16.0), (13.0, 0.0, 16.0), 1.8, 1.8)
    # engine block z 17..32 + head to 36 + rocker cover to 39
    block = k["paint_fieldgrey"]
    block.box_minmax((-12.0, -6.0, 17.0), (12.0, 6.0, 31.0), bevel=0.6)
    k["metal_black"].box_minmax((-11.0, -4.5, 13.0), (11.0, 4.5, 17.0), bevel=0.8)  # sump
    block.box_minmax((-12.0, -5.5, 31.0), (12.0, 5.5, 35.0), bevel=0.4)
    k["paint_black"].box_minmax((-11.0, -3.5, 35.0), (11.0, 3.5, 38.5), bevel=1.0)
    for i in range(6):  # spark plugs / head bolts
        k["white_paint"].cyl((-9.0 + i * 3.6, -5.5, 33.5), (-9.0 + i * 3.6, -7.2, 34.6), 0.5, seg=6)
    # exhaust manifold on +Y side
    for i in range(6):
        k["metal_rust"].prism((-9.0 + i * 3.6, 5.5, 29.0), (-9.0 + i * 3.6, 8.5, 26.5), 1.3, 1.3)
    k["metal_rust"].prism((-12.0, 8.6, 26.0), (12.0, 8.6, 26.0), 2.4, 2.4)
    # flywheel (+X) and timing cover / pulley (-X)
    ik.lathe(k["metal_dark"], [(0.0, 0.0), (8.0, 0.0), (8.0, 2.2), (0.0, 2.2)], seg=k.seg(18), center=(12.0, 0.0, 25.0), axis=(1.0, 0.0, 0.0))
    ik.lathe(k["metal_dark"], [(0.0, 0.0), (3.4, 0.0), (3.4, 1.4), (0.0, 1.4)], seg=k.seg(12), center=(-12.0, 0.0, 22.0), axis=(-1.0, 0.0, 0.0))
    k["paint_black"].cyl((7.0, -6.0, 21.0), (12.0, -6.0, 21.0), 1.8, seg=k.seg(10))  # starter
    k["steel"].box((0.0, -10.0, 1.0), (7.0, 1.0, 0.4), rot=(0.0, 0.0, 20.0))  # spanner on the foot
    ik.col_box("engine", (-12.0, -6.0, 13.0), (12.0, 6.0, 38.5), surface="metal")
    ik.col_hull("flywheel", [(12.0, 8.0 * math.cos(a), 25.0 + 8.0 * math.sin(a)) for a in [i * math.pi / 4 for i in range(8)]] +
                [(14.2, 8.0 * math.cos(a), 25.0 + 8.0 * math.sin(a)) for a in [i * math.pi / 4 for i in range(8)]], surface="metal")
    ik.prop_lib.add_col_box("stand", center=(0.0, 0.0, 6.5), size=(28.0, 23.0, 13.0), clip=True)


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
