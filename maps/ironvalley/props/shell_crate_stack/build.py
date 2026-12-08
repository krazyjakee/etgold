"""Iron Valley interior: artillery shell crates stacked three high, half under an olive tarp.

Wall-hug, SOLID. 48 x 24 x 32u, back flush at Y = +12, faces -Y. Closed crates: scenery.
    blender --background --python maps/ironvalley/props/shell_crate_stack/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (48, 24, 32),
    "solid": True,
    "layer": "wall_hug",
    "category": "military_prop",
    "desc": "Grey-painted wooden howitzer shell crates (two-round, rope handles, generic calibre stencil) stacked three tiers against a wall, an olive tarp thrown over one end, one spare shell lying on top.",
}
CW, CD, CH = 23.0, 11.0, 9.0


def crate(k, x, y, z, rot=0.0):
    m = ik.Matrix.Translation((x, y, z)) @ ik.rot_deg(0, 0, rot)
    k["wood_grey"].box((0.0, 0.0, CH / 2), (CW, CD, CH), matrix=m, bevel=0.3)
    for sx in (-1.0, 1.0):
        k["wood_rough"].box((sx * (CW / 2 - 1.5), 0.0, CH / 2), (1.6, CD + 0.4, CH), matrix=m)
        k["rope"].box((sx * (CW / 2 + 0.25), 0.0, CH * 0.6), (0.5, 4.0, 0.7), matrix=m)
    c = m @ ik.Vector((0.0, -CD / 2, CH / 2))
    k.decal("crate_shell", c, m.to_3x3() @ ik.Vector((1, 0, 0)), (0, 0, 1), 13.0, 8.0, uv_rect=(0.1, 0.2, 0.9, 0.8), offset=0.06)


def build(k: ik.Kit) -> None:
    for x in (-12.0, 12.0):
        for y in (-5.6, 5.6):
            crate(k, x, y, 0.0)
    for x, y, r in ((-12.0, -5.4, 1.5), (12.0, 5.6, -1.0), (-12.0, 5.6, 0.0)):
        crate(k, x, y, CH, r)
    crate(k, -11.0, 5.6, 2 * CH, -2.0)
    # olive tarp thrown over the upper-left crates, hanging part-way down the front and end
    def tarp(x, y):
        top = 3 * CH + 0.5 if y > 0.6 else 2 * CH + 0.5
        top += 0.7 * math.sin(x * 0.55 + y * 0.2) + 0.5 * math.cos(y * 0.8)
        drop = max(0.0, -10.6 - y) * 2.2 + max(0.0, -23.2 - x) * 2.2 + max(0.0, x + 2.0) * 1.6
        return top - drop
    ik.drape(k["canvas_olive"], -24.6, 0.0, -11.8, 11.6, tarp, nx=14, ny=12, z0=CH + 2.0)
    # spare shell lying on the right tier
    ik.lathe(k["paint_fieldgrey"], [(0.0, 0.0), (1.7, 0.0), (1.75, 5.0), (1.3, 8.5), (0.4, 10.4), (0.0, 10.6)], seg=k.seg(10),
             center=(4.0, -6.0, CH + CH + 1.8), axis=(1.0, 0.0, 0.0))
    ik.lathe(k["brass"], [(0.0, 0.0), (1.9, 0.0), (1.9, 0.5), (1.75, 0.6), (1.75, 5.0), (0.0, 5.0)], seg=k.seg(10),
             center=(-1.0, -6.0, CH + CH + 1.8), axis=(1.0, 0.0, 0.0))
    ik.col_box("tier1", (-23.5, -11.2, 0.0), (23.5, 11.2, CH))
    ik.col_box("tier2", (-23.5, -11.2, CH), (23.5, 11.2, 2 * CH))
    ik.col_box("tier3", (-22.5, 0.2, 2 * CH), (0.5, 11.2, 3 * CH))


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
