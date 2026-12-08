"""Iron Valley interior: engineers' demolition charge crates, stencilled, stacked against a wall.

Wall-hug, SOLID. 40 x 20 x 32u, back flush at Y = +10, stencils face -Y. Closed crates: scenery.
    blender --background --python maps/ironvalley/props/explosive_crate_stack/build.py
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
    "category": "military_prop",
    "desc": "Three nailed plank crates of engineers' demolition charges, olive stencils reading SPRENGMITTEL / VORSICHT, rope beckets, one crate set crooked on top.",
}


def crate(k: ik.Kit, lo, hi, rot_z: float = 0.0) -> None:
    cx, cy = (lo[0] + hi[0]) / 2, (lo[1] + hi[1]) / 2
    w, d, h = hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]
    m = ik.Matrix.Translation((cx, cy, lo[2])) @ ik.rot_deg(0, 0, rot_z)
    wood = k["wood_plain"]
    wood.box((0.0, 0.0, h / 2), (w, d, h), matrix=m, bevel=0.3)
    for sx in (-1.0, 1.0):  # corner battens
        for sy in (-1.0, 1.0):
            k["wood_rough"].box((sx * (w / 2 - 0.8), sy * (d / 2 + 0.15), h / 2), (1.6, 0.4, h), matrix=m)
    k["wood_rough"].box((0.0, 0.0, h + 0.15), (w, d * 0.3, 0.3), matrix=m)  # lid batten
    for sx in (-1.0, 1.0):  # rope beckets on the ends
        k["rope"].box((sx * (w / 2 + 0.3), 0.0, h * 0.62), (0.6, d * 0.4, 0.7), matrix=m)
    c = m @ ik.Vector((0.0, -d / 2, h / 2))
    r = (m.to_3x3() @ ik.Vector((1.0, 0.0, 0.0)))
    k.decal("crate_spreng", c, r, (0, 0, 1), min(w - 4.0, h - 1.0), min(w - 4.0, h - 1.0), offset=0.06)


def build(k: ik.Kit) -> None:
    crate(k, (-20.0, -9.0, 0.0), (-0.5, 10.0, 14.0))
    crate(k, (0.5, -9.0, 0.0), (20.0, 10.0, 14.0))
    crate(k, (-10.0, -7.0, 14.6), (9.0, 9.0, 28.6), rot_z=-5.0)
    # loose coil of detonating cord on top
    ik.torus(k["red_paint"], (2.0, 1.0, 29.2), (0.0, 0.0, 1.0), 3.0, 0.4, seg=k.seg(12), rseg=4)
    ik.torus(k["red_paint"], (2.0, 1.0, 29.9), (0.0, 0.0, 1.0), 2.6, 0.4, seg=k.seg(12), rseg=4)
    ik.col_box("lower", (-20.0, -9.0, 0.0), (20.0, 10.0, 14.0))
    ik.col_box("upper", (-9.6, -6.6, 14.0), (8.6, 8.6, 28.9), rot_z=-5.0)


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
