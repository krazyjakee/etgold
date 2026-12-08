"""Iron Valley interior: wall-mounted rifle rack with three bolt-action rifles (generic, unmarked).

Wall-mounted, non-solid. 40 x 10 x 48u, back flush at Y = +5, faces -Y. Mount with z >= 24.
    blender --background --python maps/ironvalley/props/rifle_rack_wall/build.py
"""

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (40, 10, 48),
    "solid": False,
    "layer": "wall",
    "desc": "Plank wall rack with a notched upper bar and butt trough holding three generic bolt-action rifles with slings.",
}
BACK = 5.0


def rifle(k: ik.Kit, x: float, y: float, tilt: float) -> None:
    """Upright rifle, butt at z ~ 2, muzzle near z 46; `tilt` leans the muzzle along X."""
    wood = k["wood_polished"]
    steel = k["metal_black"]
    top = (x + tilt, y, 46.5)
    # butt stock (wider, tapering into the wrist)
    wood.hull([(x - 1.6, y - 1.0, 1.5), (x + 2.0, y - 1.0, 1.5), (x - 1.6, y + 1.0, 1.5), (x + 2.0, y + 1.0, 1.5),
               (x - 0.4 + tilt * 0.2, y - 0.8, 12.0), (x + 0.9 + tilt * 0.2, y - 0.8, 12.0),
               (x - 0.4 + tilt * 0.2, y + 0.8, 12.0), (x + 0.9 + tilt * 0.2, y + 0.8, 12.0)])
    k["steel"].box_minmax((x - 1.65, y - 1.02, 1.1), (x + 2.05, y + 1.02, 1.6))  # butt plate
    # fore stock to the nose cap
    f0 = (x + 0.2 + tilt * 0.25, y, 12.0)
    f1 = (x + tilt * 0.82, y, 38.5)
    wood.prism(f0, f1, 1.6, 1.5)
    # receiver + bolt handle
    steel.prism((x + 0.1 + tilt * 0.27, y, 12.5), (x + tilt * 0.4, y, 19.5), 1.3, 1.3)
    steel.prism((x + tilt * 0.33, y - 0.5, 16.5), (x + tilt * 0.33, y - 2.0, 15.8), 0.3, 0.3)
    k["steel"].sphere((x + tilt * 0.33, y - 2.1, 15.7), 0.4, seg=6, rings=4)
    # barrel
    steel.prism(f1, top, 0.7, 0.7)
    k["steel"].prism((x + tilt * 0.6, y, 30.0), (x + tilt * 0.6, y, 30.8), 1.8, 1.7)  # band
    # sling hanging from the band to the butt, bowing toward the room
    k["leather_brown"].prism((x + tilt * 0.6, y - 0.6, 30.0), (x + 0.6, y - 1.8, 15.0), 0.7, 0.15)
    k["leather_brown"].prism((x + 0.6, y - 1.8, 15.0), (x + 0.4, y - 0.8, 4.0), 0.7, 0.15)


def build(k: ik.Kit) -> None:
    wood = k["wood_plain"]
    # two wall boards carrying the bars
    wood.box_minmax((-20.0, BACK - 1.2, 35.0), (20.0, BACK, 43.0), bevel=0.2)
    wood.box_minmax((-20.0, BACK - 1.2, 0.0), (20.0, BACK, 7.0), bevel=0.2)
    for x in (-20.0, 20.0):  # end brackets under the top bar
        wood.hull([(x - 0.6 * (x / abs(x)), BACK - 1.2, 35.0), (x - 0.6 * (x / abs(x)), BACK - 4.2, 38.0),
                   (x - 0.6 * (x / abs(x)), BACK - 1.2, 38.0), (x - 1.8 * (x / abs(x)), BACK - 1.2, 35.0),
                   (x - 1.8 * (x / abs(x)), BACK - 4.2, 38.0), (x - 1.8 * (x / abs(x)), BACK - 1.2, 38.0)])
    # notched top bar (z 38..41) and the butt trough (z 0..4)
    wood.box_minmax((-20.0, BACK - 4.2, 38.0), (20.0, BACK - 1.2, 40.5), bevel=0.25)
    wood.box_minmax((-20.0, BACK - 6.0, 0.0), (20.0, BACK - 1.2, 1.2), bevel=0.2)
    wood.box_minmax((-20.0, BACK - 6.0, 1.2), (20.0, BACK - 5.2, 4.0), bevel=0.2)
    for i, x in enumerate((-11.0, 0.0, 11.0)):
        rifle(k, x, BACK - 3.0, (-0.6, 0.4, 0.9)[i])


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
