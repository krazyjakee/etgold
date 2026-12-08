"""Iron Valley interior: pallet of stencilled flour and rye sacks, four layers, interlocked.

Wall-hug, SOLID. 48 x 24 x 36u, back flush at Y = +12, faces -Y.
    blender --background --python maps/ironvalley/props/sack_pallet/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (48, 24, 36),
    "solid": True,
    "layer": "wall_hug",
    "category": "clutter",
    "desc": "Plank pallet stacked four layers high with plump jute flour (MEHL) and rye (ROGGEN) sacks, stencilled ends facing out, top layer slumped.",
}


def sack(k, cx, cy, z, length, along_x, stencil, seed):
    w = 12.5
    h = 7.6
    sx, sy = (length, w) if along_x else (w, length)
    a = k["burlap_plain"]
    # Bevel 1.6 leaves a 9.3 x 4.4 flat end face for the stencil (a heavier bevel let the
    # card float in front of the rounded edges).
    a.box((cx, cy, z + h / 2), (sx, sy, h), bevel=1.6, rot=(0.0, 0.0, (seed - 0.5) * 6.0))
    # Tied ears: both ends of crosswise sacks; only the back (+Y) end of end-facing sacks, whose
    # sewn front end carries the stencil.
    for s in (-1.0, 1.0):
        if not along_x and s < 0.0:
            continue
        p = (cx + s * (sx / 2 + 0.4), cy, z + h / 2) if along_x else (cx, cy + s * (sy / 2 + 0.4), z + h / 2)
        a.sphere(p, 1.4, scale=(0.8, 1.6, 0.9) if along_x else (1.6, 0.8, 0.9), seg=6, rings=4)
    # Stencil cards sit 0.45 u proud so the +-3 deg sack jitter never buries their corners.
    if not along_x:  # end faces -Y
        k.decal(stencil, (cx, cy - sy / 2 - 0.45, z + h / 2), (1, 0, 0), (0, 0, 1), 8.0, 4.2, uv_rect=(0.12, 0.28, 0.88, 0.72))
    elif cy < 0.0:  # front crosswise sack only (the back one's long face is hidden)
        k.decal(stencil, (cx, cy - sy / 2 - 0.45, z + h / 2), (1, 0, 0), (0, 0, 1), 9.5, 4.2, uv_rect=(0.03, 0.30, 0.97, 0.72))


def build(k: ik.Kit) -> None:
    wood = k["wood_rough"]
    for y in (-10.5, 0.0, 10.5):
        wood.box_minmax((-24.0, y - 1.5, 0.0), (24.0, y + 1.5, 2.6))
    for x in range(7):
        wood.box_minmax((-24.0 + x * 7.07, -12.0, 2.6), (-24.0 + x * 7.07 + 5.6, 12.0, 3.6))
    z = 3.6
    for layer in range(4):
        if layer % 2 == 0:  # three sacks lengthwise in Y (ends face out)
            for i, x in enumerate((-16.0, 0.0, 16.0)):
                sack(k, x, 0.0, z, 17.0, False, "sack_mehl" if (i + layer) % 3 else "sack_roggen", ik.hash01(x, layer))
        else:  # two sacks crosswise in X
            for i, y in enumerate((-5.4, 5.4)):
                sack(k, 0.0, y, z, 41.0, True, "sack_mehl" if i == 0 else "sack_roggen", ik.hash01(y, layer))
        z += 7.6 if layer < 3 else 0.0
    ik.col_box("stack", (-24.0, -12.0, 0.0), (24.0, 12.0, 34.0), surface="")


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
