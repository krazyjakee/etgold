"""Iron Valley interior: military peg rail - field-grey greatcoat, helmet by its strap, webbing, bread bag.

Wall-mounted, non-solid. 48 x 10 x 40u, back flush at Y = +5, faces -Y. Plain field-grey/olive
kit, no insignia.
    blender --background --python maps/ironvalley/props/coat_peg_rail_military/build.py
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
    "desc": "Billet peg rail: field-grey greatcoat, steel helmet hanging by its chin strap, leather belt with pouches, canvas bread bag and canteen.",
}
BACK = 5.0


def build(k: ik.Kit) -> None:
    tips = ik.peg_rail(k["wood_plain"], k["wood_dark"], width=48.0, z=37.5, back_y=BACK, n=4, board_h=5.0)
    # 1: greatcoat, long and heavy, with turned-down collar and two button rows
    x, _, z = tips[0]
    ik.coat(k["wool_fieldgrey"], peg=(x + 2.0, 0, z), length=36.5, shoulder=13.0, hem=13.0, depth=6.0, seed=0.4,
            back_y=BACK - 0.6, collar=k["wool_fieldgrey"])
    for row in (-1.6, 1.6):
        for i in range(4):
            k["iron_black"].sphere((x + 2.0 + row, BACK - 6.6, z - 9.0 - i * 4.0), 0.4, seg=6, rings=3)
    # 2: helmet hanging by the chin strap
    x, _, z = tips[1]
    leather = k["leather_brown"]
    leather.prism((x - 2.2, BACK - 4.0, z), (x - 3.0, BACK - 4.4, z - 6.0), 0.5, 0.2)
    leather.prism((x + 2.2, BACK - 4.0, z), (x + 3.0, BACK - 4.4, z - 6.0), 0.5, 0.2)
    ik.helmet(k["paint_fieldgrey"], "axis", center=(x, BACK - 4.4, z - 6.0), axis=(0.0, -0.45, -1.0),
              seg=k.seg(16))
    # 3: belt with ammo pouches and Y-straps hanging in a loop
    x, _, z = tips[2]
    leather.prism((x - 0.6, BACK - 3.0, z), (x - 4.0, BACK - 2.6, z - 20.0), 1.6, 0.3)
    leather.prism((x + 0.6, BACK - 3.0, z), (x + 4.0, BACK - 2.6, z - 20.0), 1.6, 0.3)
    leather.box_minmax((x - 5.5, BACK - 3.4, z - 22.0), (x + 5.5, BACK - 2.2, z - 20.2))
    for dx in (-3.6, -0.0, 3.6):
        leather.box_minmax((x + dx - 1.4, BACK - 5.6, z - 25.2), (x + dx + 1.4, BACK - 2.6, z - 20.6), bevel=0.3)
    k["steel"].box_minmax((x - 1.0, BACK - 3.6, z - 21.8), (x + 1.0, BACK - 3.3, z - 20.4))
    # 4: canvas bread bag + canteen with felt cover
    x, _, z = tips[3]
    canvas = k["canvas_olive"]
    canvas.prism((x - 1.0, BACK - 3.0, z), (x - 4.0, BACK - 3.4, z - 12.0), 0.8, 0.2)
    canvas.prism((x + 1.0, BACK - 3.0, z), (x + 4.0, BACK - 3.4, z - 12.0), 0.8, 0.2)
    canvas.box_minmax((x - 5.5, BACK - 4.6, z - 22.0), (x + 5.5, BACK - 1.0, z - 12.0), bevel=0.9)
    canvas.box_minmax((x - 5.6, BACK - 4.9, z - 16.5), (x + 5.6, BACK - 1.0, z - 11.8), bevel=0.6)  # flap
    leather.box_minmax((x - 3.8, BACK - 5.0, z - 17.5), (x - 3.0, BACK - 4.7, z - 12.5))
    leather.box_minmax((x + 3.0, BACK - 5.0, z - 17.5), (x + 3.8, BACK - 4.7, z - 12.5))
    ik.lathe(k["wool_brown"], [(0.0, 0.0), (2.4, 0.3), (2.8, 2.5), (2.8, 6.0), (2.0, 7.4), (0.0, 7.6)],
             seg=k.seg(12), center=(x + 2.8, BACK - 6.6, z - 30.0), scale_xy=(1.0, 0.6))
    k["paint_black"].cyl((x + 2.8, BACK - 6.6, z - 22.4), (x + 2.8, BACK - 6.6, z - 21.0), 0.9, seg=8)
    leather.prism((x + 2.8, BACK - 6.0, z - 21.0), (x + 4.4, BACK - 4.2, z - 13.0), 0.5, 0.2)


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
