"""Iron Valley interior: bunker fold-up wall bunk, folded down on its chains, with mattress and blanket.

Wall-hug, SOLID (only the bed slab z 15..24; open underneath). 72 x 24 x 56u, back at Y = +12.
    blender --background --python maps/ironvalley/props/fold_bunk/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (72, 24, 56),
    "solid": True,
    "layer": "wall_hug",
    "category": "military_prop",
    "lod1": True,
    "desc": "Steel-tube fold-up bunker bunk lowered on two chains from wall eyes: wire-spring frame, striped ticking mattress, grey wool blanket folded at the foot, a kit bag on the pillow end.",
}
BACK = 12.0
BED_Z = 16.0


def build(k: ik.Kit) -> None:
    steel = k["paint_fieldgrey"]
    iron = k["iron_black"]
    # wall rail + hinges
    steel.box_minmax((-36.0, BACK - 1.5, BED_Z - 3.0), (36.0, BACK, BED_Z + 1.0))
    # tube frame
    for y in (-11.0, BACK - 2.0):
        steel.cyl((-35.0, y, BED_Z), (35.0, y, BED_Z), 0.9, seg=8)
    for x in (-35.0, 35.0):
        steel.cyl((x, -11.0, BED_Z), (x, BACK - 2.0, BED_Z), 0.9, seg=8)
    for i in range(9):  # spring straps
        x = -32.0 + i * 8.0
        iron.box_minmax((x - 0.6, -10.5, BED_Z - 0.4), (x + 0.6, BACK - 2.5, BED_Z))
    # chains from wall eyes to the front corners
    for x in (-34.0, 34.0):
        iron.sphere((x, BACK - 0.6, 54.0), 1.0, seg=6, rings=4)
        p0 = ik.Vector((x, BACK - 1.0, 53.0))
        p1 = ik.Vector((x, -11.0, BED_Z + 1.0))
        n = int((p1 - p0).length / 2.0)
        for i in range(n):
            c = p0 + (p1 - p0) * ((i + 0.5) / n)
            ik.torus(iron, c, (1.0, 0.0, 0.0) if i % 2 else (0.0, 0.6, 0.8), 0.7, 0.22, seg=6, rseg=3)
    # mattress (ticking) + pillow end kit bag + folded blanket
    ik.drape(k["linen_stripe"], -34.0, 34.0, -10.4, BACK - 2.6,
             lambda x, y: BED_Z + 4.4 + 0.5 * math.cos(x * 0.15) * math.cos(y * 0.3) - (0.8 if abs(x) > 32 or y < -9.6 or y > 8.6 else 0.0),
             nx=14, ny=6, z0=BED_Z + 0.2)
    k["blanket_grey"].box_minmax((18.0, -9.6, BED_Z + 4.2), (33.0, BACK - 3.4, BED_Z + 7.6), bevel=1.0)
    k["blanket_grey"].box_minmax((19.0, -9.0, BED_Z + 7.4), (32.0, BACK - 4.0, BED_Z + 9.0), bevel=0.6)
    ik.lathe(k["canvas_olive"], [(0.0, 0.0), (3.6, 0.3), (4.2, 4.0), (4.2, 10.0), (3.0, 12.5), (0.0, 13.0)], seg=k.seg(10),
             center=(-33.0, -1.0, BED_Z + 7.4), axis=(1.0, 0.0, 0.0), scale_xy=(0.75, 1.0))
    ik.col_box("bed", (-36.0, -12.0, BED_Z - 1.0), (36.0, BACK, BED_Z + 5.0), surface="metal")


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
