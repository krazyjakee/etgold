"""Iron Valley interior: civilian peg rail - tweed coat, red shawl, flat cap, wicker basket.

Wall-mounted, non-solid. 48 x 10 x 40u, back flush at Y = +5, faces -Y.
    blender --background --python maps/ironvalley/props/coat_peg_rail_civilian/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (48, 10, 40),
    "solid": False,
    "layer": "wall",
    "desc": "Farmhouse peg rail left behind at the evacuation: long tweed coat, knitted red shawl, flat cap and a wicker shopping basket.",
}
BACK = 5.0


def build(k: ik.Kit) -> None:
    tips = ik.peg_rail(k["wood_light"], k["wood_dark"], width=48.0, z=37.5, back_y=BACK, n=4, board_h=5.0)
    # 1: long tweed coat
    x, _, z = tips[0]
    ik.coat(k["tweed_dark"], peg=(x + 2.0, 0, z), length=35.0, shoulder=12.0, hem=11.5, depth=5.5, seed=0.7,
            back_y=BACK - 0.6, collar=k["tweed_dark"])
    # 2: knitted shawl folded over the peg (two tails of uneven length)
    x, _, z = tips[1]
    sh = k["wool_shawl"]
    ik.hanging_cloth(sh, top_center=(x - 1.5, 0, z + 0.8), width_top=4.0, width_bottom=7.0, length=19.0, depth=3.6,
                     folds=2, fold_amp=0.7, seed=1.3, back_y=BACK - 1.2)
    ik.hanging_cloth(sh, top_center=(x + 1.8, 0, z + 0.8), width_top=3.5, width_bottom=6.0, length=13.0, depth=4.4,
                     folds=2, fold_amp=0.6, seed=2.1, back_y=BACK - 1.0)
    for i in range(5):  # fringe
        sh.box_minmax((x - 4.6 + i * 1.6, BACK - 3.0, z - 20.6), (x - 4.0 + i * 1.6, BACK - 2.4, z - 18.0))
    # 3: flat cap hanging by its peak
    x, _, z = tips[2]
    cap = k["tweed_dark"]
    ik.lathe(cap, [(0.0, 0.0), (4.0, 0.2), (4.3, 1.0), (3.4, 1.8), (0.0, 2.0)], seg=k.seg(12),
             center=(x, BACK - 3.0, z - 4.0), axis=(0.0, -0.35, 1.0), scale_xy=(1.0, 0.85))
    cap.box((x, BACK - 4.8, z - 0.6), (6.0, 2.6, 0.5), rot=(-70.0, 0.0, 0.0))
    # 4: wicker basket hung by its handle
    x, _, z = tips[3]
    bask = k["straw_basket"]
    bz = z - 17.0
    ik.lathe(bask, [(3.2, 0.0), (4.2, 0.6), (4.8, 3.0), (5.0, 6.5), (4.4, 6.5), (4.2, 1.0), (0.0, 1.0)],
             seg=k.seg(14), center=(x, BACK - 5.0, bz), scale_xy=(1.0, 0.75), cap_top=False)
    ik.torus(bask, (x, BACK - 5.0, bz + 6.5), (0.0, -1.0, 0.0), 4.6, 0.45, seg=k.seg(12), rseg=4, arc=180.0)
    for i in range(3):  # weave bands
        ik.torus(k["wood_light"], (x, BACK - 5.0, bz + 1.5 + i * 1.9), (0.0, 0.0, 1.0), 4.6 + i * 0.12, 0.22,
                 seg=k.seg(14), rseg=3)
    # cloth bundle peeking out of the basket
    k["linen_white"].sphere((x + 0.5, BACK - 5.0, bz + 6.4), 2.6, scale=(1.3, 0.8, 0.55), seg=8, rings=5)


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
