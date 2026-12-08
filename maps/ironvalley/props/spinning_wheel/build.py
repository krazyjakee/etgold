"""Iron Valley interior: Saxony spinning wheel (slanted bench, spoked wheel, flyer, treadle).

Wall-hug corner, SOLID (solid bench + movement-only clip volume, the spoked wheel is see-through).
36 x 20 x 40u, wheel plane faces -Y.
    blender --background --python maps/ironvalley/props/spinning_wheel/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (36, 20, 40),
    "solid": True,
    "layer": "wall_hug",
    "category": "clutter",
    "desc": "Turned-wood Saxony spinning wheel: slanted bench on three splayed legs, 12-spoke drive wheel, flyer with a bobbin of spun wool, distaff and treadle.",
}


def build(k: ik.Kit) -> None:
    wood = k["wood_light"]
    turned = k["wood_polished"]
    # slanted bench: low at the wheel end (+X), high at the flyer end (-X)
    wood.hull([(x, y, z) for x, z in ((14.0, 10.0), (-16.0, 15.0)) for y in (-3.5, 3.5) for dz in (0.0, 2.4) for z in (z + dz,)])
    # three splayed legs
    for top, foot in (((12.0, -2.5, 10.0), (15.5, -8.0, 0.6)), ((12.0, 2.5, 10.0), (15.5, 8.0, 0.6)), ((-14.0, 0.0, 15.0), (-17.5, 0.0, 0.6))):
        turned.cyl(foot, top, 1.0, 0.8, seg=k.seg(8))
    # wheel uprights + wheel (r 12, axle at x 8, z 26)
    ax = (8.0, 0.0, 26.0)
    for y in (-2.6, 2.6):
        turned.cyl((8.0, y, 11.5), (8.0, y, 27.5), 0.75, seg=k.seg(8))
    ik.torus(wood, ax, (0.0, 1.0, 0.0), 12.0, 0.9, seg=k.seg(28), rseg=5)
    for i in range(12):
        a = 2 * math.pi * i / 12
        turned.prism((ax[0] + math.cos(a) * 1.5, 0.0, ax[2] + math.sin(a) * 1.5),
                     (ax[0] + math.cos(a) * 11.4, 0.0, ax[2] + math.sin(a) * 11.4), 0.35, 0.35)
    turned.cyl((8.0, -1.4, 26.0), (8.0, 1.4, 26.0), 1.4, seg=k.seg(10))
    k["iron_black"].prism((8.0, -3.5, 26.0), (10.5, -3.5, 22.5), 0.4, 0.4)  # crank
    # mother-of-all + flyer at the high end
    for x in (-15.0, -8.0):
        turned.cyl((x, 0.0, 17.0), (x, 0.0, 25.0), 0.6, seg=6)
    turned.box_minmax((-16.5, -1.2, 17.2), (-6.5, 1.2, 18.6))
    turned.cyl((-15.0, 0.0, 22.5), (-8.0, 0.0, 22.5), 0.25, seg=6)
    ik.lathe(k["linen_white"], [(0.0, 0.0), (1.2, 0.0), (2.0, 1.2), (2.0, 4.0), (1.2, 5.0), (0.0, 5.0)],
             seg=k.seg(10), center=(-14.0, 0.0, 22.5), axis=(1.0, 0.0, 0.0))
    turned.box_minmax((-13.5, -2.6, 21.8), (-9.0, -2.0, 23.2))  # flyer arms
    turned.box_minmax((-13.5, 2.0, 21.8), (-9.0, 2.6, 23.2))
    k["rope"].prism((-9.5, 0.0, 22.5), (8.0, 0.0, 37.8), 0.2, 0.2)  # drive band
    k["rope"].prism((-9.5, 0.0, 22.5), (8.0, 0.0, 14.2), 0.2, 0.2)
    # distaff with a hank of wool
    turned.cyl((-16.0, 3.0, 17.0), (-17.0, 4.0, 38.0), 0.45, seg=6)
    ik.lathe(k["linen_white"], [(0.0, 0.0), (1.8, 1.0), (2.4, 4.0), (1.6, 7.0), (0.0, 8.0)], seg=k.seg(8), center=(-16.9, 3.9, 30.0))
    # treadle + footman
    wood.box_minmax((6.0, -6.0, 0.4), (16.0, 6.0, 1.4))
    turned.prism((10.0, -3.5, 1.4), (10.5, -3.5, 22.5), 0.4, 0.4)
    # collision: solid bench, movement-only volume around the wheel and frame
    ik.col_hull("bench", [(x, y, z) for x, z in ((14.0, 10.0), (-16.0, 15.0)) for y in (-3.5, 3.5) for dz in (0.0, 2.4) for z in (z + dz,)], surface="wood")
    ik.col_box("frame", (-18.0, -8.5, 0.0), (20.5, 8.5, 38.5), surface="", clip=True) if False else         ik.prop_lib.add_col_box("frame", center=(1.25, 0.0, 19.25), size=(37.5, 17.0, 38.5), clip=True)


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
