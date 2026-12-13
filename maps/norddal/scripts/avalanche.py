"""Snow deposited across the north road when the lookout triggers the slide."""

from math import cos, sin, tau
from random import Random

from workshop import convex_brush


def bank(rng, x, y, top, length, width, yaw, depth):
    """A broken tongue of snow with a rounded crown and a buried, flared toe."""
    points = [(x, y, top)]
    for scale, drop in ((0.38, 0.08), (0.78, 0.39), (1.0, 1.0)):
        for i in range(10):
            a = tau * (i + rng.uniform(-0.16, 0.16)) / 10
            u = length * scale * cos(a) * rng.uniform(0.9, 1.1)
            v = width * scale * sin(a) * rng.uniform(0.9, 1.1)
            dx = u * cos(yaw) - v * sin(yaw)
            dy = u * sin(yaw) + v * cos(yaw)
            # Snow trails back uphill to the northeast.
            z = top + 0.15 * dx + 0.12 * dy - depth * drop * rng.uniform(0.88, 1.12)
            points.append((x + dx, y + dy, z))
    return convex_brush(points, "drift")


def avalanche_drift():
    rng = Random(19400416)
    # The leading lobes bury the road, with narrower folds where the snow
    # fans out along the valley floor. Their skirts end inside the terrain.
    pieces = [
        bank(rng, *tongue)
        for tongue in (
            (5060, 5550, 1582, 920, 612, 0.58, 924),
            (5540, 5340, 1650, 976, 586, 0.88, 840),
            (6120, 5030, 1665, 724, 520, 1.04, 760),
            (6440, 4930, 1576, 550, 325, 0.42, 534),
            (4640, 5740, 1352, 608, 256, 0.22, 690),
            (4900, 5280, 1420, 536, 284, 0.98, 670),
            (5340, 5010, 1496, 574, 220, 0.65, 578),
            (5630, 4920, 1556, 485, 238, 1.12, 538),
            (6360, 4660, 1542, 390, 176, 0.94, 402),
            # Long pressure ridges link the deposit back into the hillside.
            (5376, 5792, 1704, 1140, 318, 0.74, 742),
            (5960, 5512, 1768, 1008, 382, 1.14, 762),
            # Smaller rolls of churned snow trail off down the road.
            (4310, 5830, 1224, 428, 204, 0.18, 490),
            (4384, 5672, 1164, 348, 142, 0.06, 384),
            (4140, 5780, 1068, 266, 135, -0.44, 302),
            (4020, 5936, 982, 192, 102, 0.22, 192),
            (3896, 5880, 945, 130, 92, -0.24, 130),
        )
    ]

    # The southern tongue spills onto the north eave (Y 3760, Z 1702).
    # Connect successive cross sections so the walkable spine reaches the
    # roof without filling either end door or the passage below.
    previous = None
    for y, centre, half, z in (
        (3752, 6096, 216, 1706),
        (3860, 6072, 316, 1720),
        (4080, 6000, 432, 1744),
        (4304, 5940, 512, 1756),
        (4592, 5980, 474, 1684),
        (4896, 6100, 412, 1576),
    ):
        section = [
            (centre + half * offset, y, z - drop)
            for offset, drop in (
                (-1, 520), (-0.89, 198), (-0.64, 64), (-0.35, 12),
                (0.08, 0), (0.42, 18), (0.69, 79), (0.92, 216), (1, 520),
            )
        ]
        if previous is not None:
            pieces.append(convex_brush(previous + section, "drift"))
        previous = section
    return pieces
