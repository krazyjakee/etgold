"""Iron Valley interior: spare millstone leaning against a wall on a wooden chock.

Wall-hug, SOLID. 48 x 12 x 48u, back at Y = +6, dressed face toward -Y.
    blender --background --python maps/ironvalley/props/spare_millstone/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (48, 12, 48),
    "solid": True,
    "layer": "wall_hug",
    "category": "clutter",
    "desc": "Spare runner millstone of grey burr stone, iron binding hoop, square eye and cut harp furrows on its face, leaning back against the wall on an oak chock.",
}
R = 23.0
T = 7.0
LEAN = math.radians(5.0)


def build(k: ik.Kit) -> None:
    axis = (0.0, -math.cos(LEAN), math.sin(LEAN))  # face normal: out of the wall, tipped up
    c = ik.Vector((0.0, -1.0, R + 1.6))
    ax = ik.Vector(axis)
    back = c - ax * (T / 2)
    ik.lathe(k["stone_mill"], [(0.0, 0.0), (R, 0.0), (R + 0.3, 0.6), (R + 0.3, T - 0.6), (R, T), (4.6, T), (3.0, T - 1.2), (0.0, T - 1.2)],
             seg=k.seg(24), center=back, axis=axis, smooth=False)
    ik.lathe(k["iron_black"], [(R + 0.25, 1.6), (R + 0.75, 1.8), (R + 0.75, T - 1.8), (R + 0.25, T - 1.6)], seg=k.seg(24),
             center=back, axis=axis, cap_bottom=False, cap_top=False)
    # harp furrows on the face (shallow dark grooves)
    face = back + ax * (T + 0.03)
    u = ik.Vector((1.0, 0.0, 0.0))
    v = ax.cross(u).normalized()
    for q in range(8):
        a = q * math.pi / 4
        du = u * math.cos(a) + v * math.sin(a)
        dv = u * -math.sin(a) + v * math.cos(a)
        for j in range(3):
            p0 = face + du * (6.0 + j * 2.0) + dv * (j * 2.6)
            p1 = face + du * (R - 1.5) + dv * (j * 2.6 + 5.0)
            k["iron_black"].prism(p0, p1, 0.7, 0.12, up=ax)
    # oak chock under the front edge
    k["wood_plain"].hull([(x, y, z) for x in (-9.0, 9.0) for (y, z) in ((-7.5, 0.0), (-2.5, 0.0), (-2.5, 2.6), (-5.0, 2.6))])
    pts = []
    for i in range(12):
        a = 2 * math.pi * i / 12
        rim = u * math.cos(a) * (R + 0.7) + v * math.sin(a) * (R + 0.7)
        pts += [tuple(back + rim), tuple(back + ax * T + rim)]
    ik.col_hull("stone", pts)


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
