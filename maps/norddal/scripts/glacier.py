"""Sculpt the ice passage from solid convex sections in the TrenchBroom world."""

from math import cos, sin, tau
from random import Random

import numpy as np
from scipy.spatial import ConvexHull

from terrain import BEND, CELL, MOUTH, NORTH, SOUTH, rim_height

# Section Y, west and east limits, crown Z, lateral displacement of the crown.
# The narrow shoulders at either end of the chamber meet the flat parts of
# the floor. Keep the middle of each approach clear for the through route.
SECTIONS = [
    (SOUTH[1], 3396, 3772, 842, 28),
    (SOUTH[1] + CELL, 3406, 3762, 824, 20),
    (-3392, 3380, 3772, 874, -32),
    (-3220, 3336, 3736, 938, -48),
    (-3040, 3364, 3760, 884, 28),
    (-2850, 3440, 3808, 848, 52),
    (BEND - 320, 3456, 3772, 900, 16),
    (-2560, 3272, 3792, 1024, -52),
    (-2464, 3008, 3824, 1096, -94),
    (BEND, 2876, 3776, 1112, -56),
    (-2256, 2816, 3656, 1080, 60),
    (-2160, 2832, 3400, 990, 56),
    (BEND + 320, 2880, 3200, 956, 22),
    (-1920, 2848, 3220, 1004, -26),
    (-1760, 2860, 3300, 1056, -52),
    (-1600, 2896, 3276, 990, -10),
    (NORTH[1] - CELL, 2890, 3254, 942, 18),
    (NORTH[1], 2884, 3260, 962, 30),
]


def solid(layout, points, material, *, snow=False):
    """Emit each hull plane once, winding its three points clockwise from outside."""
    vertices = np.rint(points).astype(int)
    hull = ConvexHull(vertices)
    seen = set()
    lines = []
    for (a, b, c), plane in zip(hull.simplices, hull.equations):
        key = tuple(plane.round(7))
        if key in seen:
            continue
        seen.add(key)
        p, q, r = vertices[[a, b, c]]
        if np.cross(r - p, q - p) @ plane[:3] < 0:
            q, r = r, q
        face = " ".join(f"( {x} {y} {z} )" for x, y, z in (p, q, r))
        texture = "drift" if snow and plane[2] > 0.44 else material
        lines.append(f"{face} textures/norddal/{texture} 0 0 0 0.5 0.5")
    layout.world.append("{\n" + "\n".join(lines) + "\n}")


def floor_height(x, y):
    if y < BEND - 320:
        return SOUTH[2]
    if y > BEND + 320:
        return NORTH[2]
    return max(SOUTH[2], min(NORTH[2], NORTH[2] - (x - 3200) / 2))


def arch(section, index):
    """Pairs of inner and outer vertices, from the west foot over to the east foot."""
    y, west, east, top, lean = section
    mid, half = (east + west) / 2, (east - west) / 2
    mouth = SOUTH if y <= SOUTH[1] + CELL else NORTH if y >= NORTH[1] - CELL else None
    ring = []
    for i in range(-6, 7):
        side = -1 if i < 0 else 1
        j = abs(i)
        u = (0, 0.33, 0.65, 0.88, 1, 0.96, 0.84)[j]
        x = mid + side * half * u + lean * (1 - u)
        base = floor_height(x, y)
        h = (1, 0.94, 0.82, 0.63, 0.39, 0.14, 0)[j]
        fold = 14 * sin(index * 1.42 + i * 1.26) + 9 * cos(i - index * 0.72)
        z = base + (top - base) * h + fold if j < 6 else base - 48
        inner = (x, y, z)
        if mouth:
            # The rear section covers all nine terrain edge samples. Pull
            # the snow cornice out over the trail at the leading section.
            cx, toe, floor, inward = mouth
            dx = side * min(MOUTH, j * CELL)
            cap = rim_height(floor, dx) + 20
            if y == toe:
                y_lip = toe - inward * (42 + fold)
                cap = z + 60
                inner = (x, toe - inward * (12 + fold * 0.5), z)
            else:
                y_lip = y
            if j >= 5:
                dx = side * (MOUTH + 24)
                cap = floor + (104 if j == 5 else -64)
            outer = (cx + dx, y_lip, cap)
        else:
            outer = (x + side * 52 * u, y, z + (54 if j < 5 else -16))
        ring.append((inner, outer))
    return ring


def spike(layout, rng, foot, length, radius, lean):
    """Uneven hexagonal prism with a long chisel point, rooted into rock or ice."""
    x, y, z = foot
    phase = rng.random() * tau
    points = []
    for j in range(6):
        a = phase + tau * j / 6
        dx, dy = radius * cos(a), radius * sin(a)
        points.append((x + dx, y + dy, z))
        t = rng.uniform(0.48, 0.76)
        r = 0.38 if length < 0 else 0.74
        points.append((x + t * lean + dx * r, y + dy * r, z + t * length))
    points.append((x + lean, y, z + length))
    solid(layout, points, "rime")


def moraine(layout, rng, x, y, z, width, height, material):
    """Slump the crown sideways and sink the downslope edge of each stone."""
    points = []
    lean = rng.uniform(-0.45, 0.45)
    for k in range(8):
        a = tau * k / 8
        dx = width * cos(a)
        dy = width * sin(a) * rng.uniform(0.65, 1.15)
        points.append((x + dx, y + dy, z - width * 0.65 - 12))
        points.append((x + dx * 0.6 + width * lean, y + dy * 0.5,
                       z + height * rng.uniform(0.48, 1.06)))
    solid(layout, points, material, snow=True)


def formations(layout, rings):
    rng = Random(19400415)
    for index, ring in enumerate(rings):
        # Icicles hang in uneven groups along the arch ribs, well above the trail.
        for k in rng.sample(range(4, 9), 2):
            x, y, z = ring[k][0]
            if index in (0, len(rings) - 1):
                # Tuck roots behind the projecting lip of the entrance.
                y = SECTIONS[index][0] + (22 if index == 0 else -22)
            length = rng.uniform(74, 162)
            for j in range(rng.randint(3, 6)):
                h = length if j == 0 else length * rng.uniform(0.34, 0.79)
                spike(layout, rng, (x + 9 * j - 12, y + rng.uniform(-6, 6), z + 52),
                      -h - 20, rng.uniform(5, 12), rng.uniform(-6, 6))

        # Keep crystal fans on the margins, away from the turning line.
        for side in (-1, 1):
            if index not in (0, len(rings) - 1) and rng.random() < 0.46:
                continue
            x, y, _ = ring[1 if side < 0 else -2][0]
            x -= side * 26
            if abs(y - BEND) < 160 and NORTH[0] - 96 < x < SOUTH[0] + 96:
                continue
            for j in range(5):
                size = rng.uniform(18, 52)
                cx, cy = x + side * rng.uniform(-8, 28), y + rng.uniform(-64, 64)
                moraine(layout, rng, cx, cy, floor_height(cx, cy), size, size,
                        "granite" if j == 0 else "vault")
            for j in range(7):
                h = rng.uniform(96, 156) if j == 0 else rng.uniform(34, 106)
                cy = y + rng.uniform(-45, 45)
                spike(layout, rng, (x, cy, floor_height(x, cy) - 14),
                      h, h * rng.uniform(0.11, 0.19), -side * h * rng.uniform(-0.12, 0.44))

    # Taller formations mark the two turns across the sloping chamber.
    for x, y in ((3376, BEND - 152), (3240, BEND + 166)):
        for dx, height, lean in ((0, 238, 30), (-23, 162, -60), (36, 105, 38), (-46, 84, -39)):
            z = floor_height(x + dx, y)
            spike(layout, rng, (x + dx, y, z - 24), height, 21, lean)

    for x, y, z, inward in (SOUTH, NORTH):
        for side in (-1, 1):
            # Broken shoulders frame the exposed edge of the cutout.
            for offset, depth, width, height in (
                (292, 8, 112, 220), (232, 34, 74, 138), (196, 87, 64, 64),
                (159, 120, 46, 32), (119, 79, 26, 18),
            ):
                moraine(layout, rng, x + side * offset, y - inward * depth, z,
                        width, height * rng.uniform(0.65, 1.34), "granite")


def passage(layout, entity, brush):
    for x, y, z, inward in (SOUTH, NORTH):
        a, b = sorted((y, y + inward * CELL))
        hole = brush(x - MOUTH + 2, a + 2, z - 8, x + MOUTH - 2, b - 2, z + 360, "trigger")
        layout.entities.append(entity("func_terrain_cutout", brushes=[hole]))
        layout.box(x - MOUTH - 24, a - 8, z - 80, x + MOUTH + 24, b + 8, z - 16, "granite")
        start, end = sorted((y, BEND - inward * 320))
        layout.box(x - MOUTH, start, z - 16, x + MOUTH, end, z, "ice")
        # Taper the ice into the snow at an irregular melt line.
        edges = (38, 72, 56, 104, 86, 48, 64)
        for i, (left, right) in enumerate(zip(edges, edges[1:])):
            points = []
            for u, depth in ((x + (i - 3) * CELL, left), (x + (i - 2) * CELL, right)):
                v = y - inward * depth
                points.extend(((u, y, z), (u, y, z - 16), (u, v, z - 3), (u, v, z - 16)))
            solid(layout, points, "ice")
        layout.location("Ice passage", x, y, z)

    for a, b in ((2752, 3200), (3200, 3456), (3456, 3904)):
        z = floor_height(a, BEND)
        layout.box(a, BEND - 320, z - 24, b, BEND + 320, z, "ice",
                   rise=floor_height(b, BEND) - z)

    rings = [arch(section, i) for i, section in enumerate(SECTIONS)]
    for i, (front, back) in enumerate(zip(rings, rings[1:])):
        for j in range(len(front) - 1):
            points = front[j] + front[j + 1] + back[j] + back[j + 1]
            solid(layout, points, "glacier", snow=i in (0, len(rings) - 2))
    formations(layout, rings)

    for x, y, z in (
        (3492, -3500, 628), (3684, -3036, 684), (3520, -2624, 640),
        (3300, BEND, 890), (2976, -2210, 752), (3170, -1820, 812), (2988, -1520, 742),
    ):
        layout.entities.append(entity("light", (x, y, z), targetname="nd_glacier",
                                      light=300, _color="0.24 0.78 1"))
