"""Iron Valley interior: small steel machine-gun belt box, lid latched, folded carry handle.

Low floor, SOLID (8u, step-over). 12 x 6 x 8u. Generic stencil (calibre + count), closed: scenery only.
    blender --background --python maps/ironvalley/props/ammo_box_mg/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (12, 6, 8),
    "solid": True,
    "layer": "floor",
    "category": "military_prop",
    "desc": "Closed pressed-steel MG belt box with ribbed sides, hinged latched lid, folded wire carry handle and a pale stencil. Stackable step-over height.",
}


def build(k: ik.Kit) -> None:
    body = k["paint_fieldgrey"]
    body.box_minmax((-5.6, -2.8, 0.0), (5.6, 2.8, 6.6), bevel=0.35)
    body.box_minmax((-5.8, -3.0, 6.2), (5.8, 3.0, 7.2), bevel=0.3)  # lid
    for x in (-3.0, 3.0):  # pressed ribs on the broad faces
        for y in (-2.85, 2.85):
            body.box_minmax((x - 0.35, y - 0.15, 0.8), (x + 0.35, y + 0.15, 5.8))
    steel = k["steel"]
    steel.box_minmax((-0.8, -3.25, 4.6), (0.8, -2.95, 6.8))  # latch
    steel.box_minmax((-3.5, -0.25, 7.2), (3.5, 0.25, 7.5))  # folded handle
    steel.box_minmax((-3.5, -0.25, 7.2), (-3.0, 0.25, 8.0))
    steel.box_minmax((3.0, -0.25, 7.2), (3.5, 0.25, 8.0))
    k.decal("ammo_box_stencil", (-0.2, -2.8, 3.2), (1, 0, 0), (0, 0, 1), 4.6, 4.6, offset=0.06)
    ik.col_box("box", (-5.8, -3.0, 0.0), (5.8, 3.0, 7.5), surface="metal")


if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
