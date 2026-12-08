"""Iron Valley interior: spare tank road wheels and track sections leaning against a wall.

Wall-hug, SOLID. 48 x 16 x 40u, back flush at Y = +8. Generic interleaved-wheel / track-link shapes.
    blender --background --python maps/ironvalley/props/tank_spare_parts/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (48, 16, 40),
    "solid": True,
    "layer": "wall_hug",
    "category": "military_prop",
    "desc": "Depot spares: two dished steel road wheels with rubber tyres leaning on the wall, a third lying flat, and a stood-up run of cast track links with guide horns.",
}
BACK = 8.0


def wheel(k, c, axis, *, r=12.5, w=3.6):
    ik.lathe(k["metal_dark"], [(0.0, -w / 2), (3.0, -w / 2), (4.0, -w / 2 + 0.8), (9.6, -w / 2 + 0.6), (10.2, -w / 2), (10.6, -w / 2),
                               (10.6, w / 2), (10.2, w / 2), (9.6, w / 2 - 0.6), (4.0, w / 2 - 0.8), (3.0, w / 2), (0.0, w / 2)],
             seg=k.seg(16), center=c, axis=axis)
    ik.lathe(k["rubber"], [(10.6, -w / 2 + 0.2), (r, -w / 2 + 0.4), (r, w / 2 - 0.4), (10.6, w / 2 - 0.2)], seg=k.seg(16),
             center=c, axis=axis, cap_bottom=False, cap_top=False)
    ax = ik.Vector(axis).normalized()
    ik.lathe(k["steel"], [(0.0, 0.0), (2.4, 0.0), (2.0, 1.4), (0.0, 1.6)], seg=k.seg(8), center=ik.Vector(c) - ax * (w / 2), axis=-ax)
    ik.lathe(k["steel"], [(0.0, 0.0), (2.4, 0.0), (2.0, 1.4), (0.0, 1.6)], seg=k.seg(8), center=ik.Vector(c) + ax * (w / 2), axis=ax)


def build(k: ik.Kit) -> None:
    lean = math.radians(14.0)
    ax = (0.0, -math.cos(lean), math.sin(lean))  # wheel axle tilted: disc leans back on the wall
    wheel(k, (-12.0, BACK - 6.0, 15.0), ax)
    wheel(k, (-9.5, BACK - 10.0, 14.2), (0.0, -math.cos(lean * 0.75), math.sin(lean * 0.75)))
    # track run stood against the wall: 9 links, 4.4 pitch, leaning back
    tl = math.radians(9.0)
    for i in range(9):
        s = 2.5 + i * 4.3
        y = BACK - 2.0 - (40.0 - s) * math.sin(tl) * 0.15 - 1.2
        z = s * math.cos(tl)
        base = (17.0, y, z)
        m = ik.Matrix.Translation(base) @ ik.rot_deg(-math.degrees(tl), 0, 0)
        k["metal_rust"].box((0.0, 0.0, 0.0), (13.0, 1.6, 3.8), matrix=m, bevel=0.3)
        for gx in (-5.2, 5.2):
            k["metal_rust"].box((gx, 0.4, 0.0), (1.6, 2.0, 4.2), matrix=m)
        k["metal_rust"].box((0.0, -1.6, 0.0), (2.4, 2.6, 2.6), matrix=m)  # guide horn
        k["steel"].box((0.0, 0.2, 2.1), (14.0, 0.6, 0.6), matrix=m)  # pin
    ik.col_hull("wheels", [(x, y, z) for x in (-23.5, 2.0) for (y, z) in ((BACK - 14.0, 0.0), (BACK - 0.6, 0.0), (BACK - 6.5, 27.4), (BACK - 1.0, 27.4))],
                surface="metal")
    ik.col_hull("track", [(x, y, z) for x in (10.5, 23.5) for (y, z) in ((BACK - 3.4, 0.0), (BACK - 0.4, 0.0), (BACK - 3.4, 40.0), (BACK - 0.4, 40.0))],
                surface="metal")


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
