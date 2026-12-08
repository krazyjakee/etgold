"""Iron Valley interior: hand chain hoist hanging from a truss (top hook, gear block, chains, load hook).

Ceiling-hung, non-solid. 16 x 16 x 96u by default; origin at the TOP hook, hangs down along -Z.
The total drop is a parameter:  blender -b --python maps/ironvalley/props/chain_hoist/build.py -- --drop 96
(the load hook bottom is at z = -drop; keep it >= 88 above the floor when placing).
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

DROP = ik.arg("drop", 96.0)
SPEC = {
    "dims": (16, 16, DROP),
    "solid": False,
    "layer": "ceiling",
    "origin": "top_attachment",
    "desc": "Differential hand chain hoist: forged top hook, cast block with a chain wheel, hand-chain loop and load chain down to a swivel hook with a short sling.",
}


def chain(acc, p0, p1, pitch=2.2, r=0.75, t=0.28, phase=0.0):
    p0, p1 = ik.Vector(p0), ik.Vector(p1)
    d = p1 - p0
    n = max(1, int(d.length / pitch))
    for i in range(n):
        c = p0 + d * ((i + 0.5) / n)
        side = ik.Vector((1.0, 0.0, 0.0)) if (i % 2 == 0) else ik.Vector((0.0, 1.0, 0.0))
        ik.torus(acc, c, side, r, t, seg=6, rseg=3)


def build(k: ik.Kit) -> None:
    iron = k["iron_black"]
    paint = k["paint_green"]
    # top hook
    ik.torus(iron, (0.0, 0.0, -2.6), (0.0, 1.0, 0.0), 2.2, 0.6, seg=10, rseg=4, arc=300.0)
    iron.cyl((0.0, 0.0, -4.4), (0.0, 0.0, -7.0), 0.8, seg=8)
    # gear block z -7 .. -19 (wheel axis along Y)
    ik.lathe(paint, [(0.0, -3.0), (6.0, -3.0), (6.6, -2.2), (6.6, 2.2), (6.0, 3.0), (0.0, 3.0)], seg=k.seg(18),
             center=(0.0, 0.0, -13.0), axis=(0.0, 1.0, 0.0))
    for y in (-3.2, 3.2):
        k["steel"].cyl((0.0, y, -13.0), (0.0, y * 1.12, -13.0), 1.2, seg=8)
    # hand-chain loop: two strands off the -X side of the wheel, U-bend at the bottom
    hand_bot = -min(DROP - 18.0, 62.0)
    chain(iron, (-6.6, 0.0, -13.0), (-6.6, 0.0, hand_bot))
    chain(iron, (-3.6, 0.0, -18.0), (-3.6, 0.0, hand_bot))
    ik.torus(iron, (-5.1, 0.0, hand_bot), (0.0, 1.0, 0.0), 1.5, 0.28, seg=8, rseg=3, arc=180.0)
    # load chain to the bottom hook
    hook_top = -(DROP - 9.0)
    chain(k["steel"], (0.0, 0.0, -19.0), (0.0, 0.0, hook_top), pitch=2.6, r=0.85, t=0.32)
    # swivel + load hook (bottom at -DROP)
    paint.box_minmax((-1.6, -1.6, hook_top - 2.4), (1.6, 1.6, hook_top))
    iron.cyl((0.0, 0.0, hook_top - 2.4), (0.0, 0.0, hook_top - 3.6), 0.6, seg=8)
    ik.torus(iron, (0.0, 0.0, -(DROP - 3.0)), (0.0, 1.0, 0.0), 2.4, 0.7, seg=10, rseg=4, arc=280.0)
    # sling rope looped through the hook
    ik.torus(k["rope"], (1.0, 0.0, -(DROP - 3.4)), (1.0, 0.0, 0.0), 2.8, 0.35, seg=8, rseg=3)
    # cap to exact drop
    iron.sphere((0.0, 0.0, -(DROP - 0.6)), 0.6, seg=6, rings=3)


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
