"""Iron Valley interior: a sidecar motorcycle hidden under an olive tarp (generic silhouette).

Wall-hug, SOLID. 90 x 40 x 44u: machine along X (front +X), sidecar toward the room (-Y),
back flush at Y = +20. Only the front wheel, a handlebar end and the sidecar nose peek out.
    blender --background --python maps/ironvalley/props/tarp_motorcycle/build.py
"""

import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "_interior"))
import interior_kit as ik  # noqa: E402

SPEC = {
    "dims": (90, 40, 44),
    "solid": True,
    "layer": "wall_hug",
    "category": "military_prop",
    "lod1": True,
    "desc": "Olive canvas tarp roped over a solo-plus-sidecar motorcycle in a barn stall: handlebars, tank, saddle and sidecar tub read through the cloth, front tyre and a handlebar grip peeking out. Unbranded.",
}
BIKE_Y = 9.0     # bike centre line (toward the wall)
CAR_Y = -9.0     # sidecar centre line


def smax(a: float, b: float, k: float = 4.0) -> float:
    h = max(0.0, min(1.0, 0.5 + 0.5 * (a - b) / k))
    return a * h + b * (1 - h) + k * h * (1 - h)


def bump(x, y, cx, cy, rx, ry, top, fall=6.0):
    """Rounded-box mound: height top inside the footprint, falling to zero over fall units."""
    dx = max(0.0, abs(x - cx) - rx)
    dy = max(0.0, abs(y - cy) - ry)
    d = math.hypot(dx, dy)
    return top - (d / fall) ** 1.6 * top


def height(x: float, y: float) -> float:
    h = 0.0
    # bike: rear fender, saddle, tank, headlamp/handlebars (cloth stretched between them)
    h = smax(h, bump(x, y, -30.0, BIKE_Y, 6.0, 2.5, 25.0, fall=13.0), 6.0)
    h = smax(h, bump(x, y, -12.0, BIKE_Y, 5.0, 3.5, 31.0, fall=14.0), 6.0)
    h = smax(h, bump(x, y, 8.0, BIKE_Y, 7.0, 3.0, 35.0, fall=14.0), 6.0)
    h = smax(h, bump(x, y, 24.0, BIKE_Y, 2.0, 9.5, 41.0, fall=9.0), 5.0)
    h = smax(h, bump(x, y, 34.0, BIKE_Y, 3.0, 2.0, 29.0, fall=11.0), 5.0)
    # sidecar tub with spare wheel on its tail
    h = smax(h, bump(x, y, -6.0, CAR_Y, 17.0, 4.0, 23.0, fall=10.0), 6.0)
    h = smax(h, bump(x, y, 18.0, CAR_Y + 1.0, 5.0, 2.0, 17.0, fall=10.0), 5.0)
    h = smax(h, bump(x, y, -29.0, CAR_Y, 2.0, 5.0, 23.0, fall=8.0), 5.0)
    # hem: the cloth settles onto the floor near the footprint edge
    edge = min(x + 43.0, 42.0 - x, y + 19.0, 19.5 - y)
    h *= max(0.0, min(1.0, edge / 7.0)) ** 0.6
    # folds
    h += 0.9 * math.sin(x * 0.31 + y * 0.12) * math.cos(y * 0.27) * min(1.0, h / 10.0)
    return max(0.0, h)


def build(k: ik.Kit) -> None:
    ik.drape(k["canvas_olive"], -43.0, 42.0, -19.0, 19.5, height, nx=40, ny=20)
    # front wheel peeking out under the tarp hem
    ik.torus(k["rubber"], (38.0, BIKE_Y, 9.4), (0.0, 1.0, 0.0), 7.6, 1.8, seg=k.seg(16), rseg=6)
    k["metal_dark"].cyl((38.0, BIKE_Y - 1.2, 9.4), (38.0, BIKE_Y + 1.2, 9.4), 2.0, seg=k.seg(10))
    for i in range(8):
        a = 2 * math.pi * i / 8
        k["steel"].prism((38.0, BIKE_Y, 9.4), (38.0 + math.cos(a) * 6.6, BIKE_Y, 9.4 + math.sin(a) * 6.6), 0.25, 0.25)
    k["metal_dark"].hull([(32.0, BIKE_Y + s, 22.0) for s in (-2.5, 2.5)] + [(43.0, BIKE_Y + s, 16.0) for s in (-2.5, 2.5)] +
                         [(32.0, BIKE_Y + s, 20.0) for s in (-2.5, 2.5)] + [(43.0, BIKE_Y + s, 13.5) for s in (-2.5, 2.5)])  # fender
    # handlebar grip out of the tarp edge
    k["rubber"].cyl((24.0, BIKE_Y - 10.5, 41.0), (24.0, BIKE_Y - 14.5, 40.4), 0.9, seg=8)
    # rope lashing over the tarp
    for x in (-12.0, 10.0):
        pts = [(x, -19.0 + 38.5 * t / 12.0) for t in range(13)]
        for (xa, ya), (xb, yb) in zip(pts, pts[1:]):
            k["rope"].prism((xa, ya, height(xa, ya) + 0.3), (xb, yb, height(xb, yb) + 0.3), 0.45, 0.45)
    # collision: one convex envelope over the bump tops (every ray through it crosses the tarp)
    tops = [(-30.0, BIKE_Y, 6.0, 2.5), (-12.0, BIKE_Y, 5.0, 3.5), (8.0, BIKE_Y, 7.0, 3.0), (24.0, BIKE_Y, 2.0, 9.5),
            (34.0, BIKE_Y, 3.0, 2.0), (-6.0, CAR_Y, 17.0, 4.0), (18.0, CAR_Y + 1.0, 5.0, 2.0), (-29.0, CAR_Y, 2.0, 5.0)]
    pts = []
    for cx, cy, rx, ry in tops:
        for x in (cx - rx, cx + rx):
            for y in (cy - ry, cy + ry):
                pts.append((x, y, height(x, y) - 0.6))
    pts += [(-41.0, -17.0, 0.0), (40.0, -17.0, 0.0), (-41.0, 18.0, 0.0), (40.0, 18.0, 0.0)]
    ik.col_hull("tarp", pts)

if __name__ == "__main__":
    ik.run(__file__, SPEC, build)
