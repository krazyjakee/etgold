"""Floor-relative furnishings for Norddal's railway buildings and camp (anchored to PADS)."""

from station import bench, desk, lantern, trunk
from terrain import PADS
from workshop import drum


def pendant(layout, entity, x, y, floor, ceiling=144):
    """Place the actual light just below an enamel shade and milk glass bulb."""
    z = floor + ceiling - 42
    for h, length, r1, r2, mat in (
        (0, 9, 6, 5, "lamp"),
        (9, 6, 14, 4, "coach"),
        (15, 4, 4, 3, "brass"),
        (19, 23, 1, 1, "steel"),
    ):
        layout.world.append(drum("z", x, y, z + h, length, r1, mat, 12, r2))
    layout.entities.append(
        entity("light", (x, y, z - 5), targetname="nd_pendant", light=220, _color="1 0.68 0.4")
    )


def rail(layout, entity, x, y, z, yaw=270):
    layout.entities.append(
        entity(
            "misc_gltf_prop",
            (x, y, z),
            angle=yaw,
            model="models/norddal/winter_rack.glb",
            gameplay_occluder=1,
            lod1_model="models/norddal/winter_rack_lod1.glb",
            lod1_dist=1300,
        )
    )


def bunk(layout, x, y, z, cover="navy", double=True):
    b = layout.box
    for u in (x, x + 83):
        for v in (y, y + 34):
            b(u, v, z, u + 4, v + 4, z + (84 if double else 32), "freight")
    for tier in range(2 if double else 1):
        h = z + 16 + 46 * tier
        b(x + 3, y + 1, h - 5, x + 84, y + 37, h, "timber")
        b(x + 4, y + 2, h, x + 83, y + 36, h + 6, "linen")
        b(x + 5, y + 7, h + 6, x + 21, y + 31, h + 11, "linen", rise=-2)
        fold = x + (34 if tier else 24)
        b(fold, y + 1, h + 6, x + 83, y + 37, h + 8, cover)
        b(fold, y - 1, h - 3, x + 83, y + 1, h + 8, cover)
        b(fold, y - 1, h + 8, fold + 7, y + 37, h + 10, cover)
        for u in (x + 64, x + 70):
            b(u, y - 2, h - 3, u + 3, y + 37, h + 9, "linen")
        b(x, y + 4, h + 8, x + 4, y + 34, h + 15, "freight")
    if double:
        b(x + 4, y, h + 12, x + 60, y + 3, h + 16, "freight")
        b(x + 57, y, h, x + 61, y + 3, h + 12, "freight")
        for u in (x + 62, x + 81):
            b(u, y - 6, z, u + 3, y - 3, z + 70, "freight")
            b(u, y - 3, z + 58, u + 3, y + 2, z + 61, "iron")
        for step in range(10, 67, 12):
            b(x + 65, y - 6, z + step, x + 81, y - 3, z + step + 3, "freight")


def cup(layout, x, y, z):
    for h, r, mat in ((0, 4, "linen"), (7, 4.5, "navy"), (8, 3.6, "soot")):
        layout.world.append(drum("z", x, y, z + h, 7 if h == 0 else 1, r, mat, 10))
    for h in (1, 5):
        layout.box(x + 3, y - 1, z + h, x + 7, y + 1, z + h + 1, "linen")
    layout.box(x + 6, y - 1, z + 2, x + 7, y + 1, z + 5, "linen")


def chair(layout, x, y, z):
    b = layout.box
    for u in (x, x + 19):
        b(u, y, z, u + 3, y + 3, z + 44, "timber")
        b(u, y + 18, z, u + 3, y + 21, z + 17, "timber")
    b(x - 1, y + 3, z + 17, x + 23, y + 22, z + 20, "freight")
    for h in (28, 36):
        b(x + 3, y, z + h, x + 19, y + 3, z + h + 5, "freight")


def table(layout, x, y, z):
    b = layout.box
    for u in (x + 3, x + 83):
        for v in (y + 3, y + 31):
            b(u, v, z, u + 5, v + 5, z + 29, "timber")
    b(x, y, z + 29, x + 92, y + 39, z + 33, "freight")
    b(x + 30, y + 4, z + 33, x + 64, y + 32, z + 34, "linen")
    b(x + 37, y + 8, z + 34, x + 58, y + 21, z + 36, "saddle")
    cup(layout, x + 17, y + 11, z + 33)
    cup(layout, x + 72, y + 10, z + 33)
    chair(layout, x + 10, y - 13, z)
    chair(layout, x + 60, y - 24, z)


def equipment(layout, x, y, z):
    b = layout.box
    b(x - 30, y - 8, z, x + 30, y + 8, z + 3, "timber")
    for dx in (-29, 26):
        b(x + dx, y + 4, z + 3, x + dx + 3, y + 8, z + 46, "freight")
    b(x - 26, y + 4, z + 38, x + 26, y + 8, z + 45, "timber")
    for u, w, h, mat in ((x - 12, 13, 60, "iron"), (x + 14, 9, 66, "coach")):
        b(u - w, y, z + 3, u + w, y + 3, z + 20, mat)
        for v in (u - w, u + w - 2):
            b(v, y - 5, z + 3, v + 2, y, z + 19, mat)
        b(u - w, y - 6, z + 3, u + w, y, z + 5, "steel")
        layout.world.append(drum("z", u, y + 2, z + 16, h - 16, 1.65, "freight", 8))
        layout.world.append(drum("z", u, y + 2, z + 13, 12, 2.5, "steel", 8))
        b(u - 5, y + 1, z + h, u + 5, y + 3, z + h + 2, "steel")
        for v in (u - 5, u + 3):
            b(v, y + 1, z + h + 2, v + 2, y + 3, z + h + 8, "steel")
        layout.world.append(drum("x", u - 5, y + 2, z + h + 8, 10, 1.7, "saddle", 8))


def runner(layout, x, y, z):
    b = layout.box
    b(x, y, z, x + 256, y + 64, z + 2, "runner")
    for u in (x - 4, x + 256):
        for j in range(0, 64, 8):
            b(u, y + j, z, u + 4, y + j + 4, z + 1, "linen")


def stove(layout, entity, x, y, z, chimney_y):
    b = layout.box
    b(x - 22, y - 25, z, x + 22, y + 20, z + 2, "steel")
    for u in (x - 12, x + 8):
        for v in (y - 12, y + 8):
            b(u, v, z + 2, u + 4, v + 4, z + 10, "iron")
    for h, length, r, end, mat in (
        (9, 4, 18, 18, "iron"),
        (13, 15, 16, 19, "soot"),
        (28, 18, 19, 14, "soot"),
        (46, 3, 17, 17, "iron"),
        (49, 3, 8, 6, "brass"),
        (52, 74, 5, 5, "steel"),
        (88, 3, 6, 6, "iron"),
        (119, 4, 6, 6, "iron"),
    ):
        layout.world.append(drum("z", x, y, z + h, length, r, mat, 12, end))
    layout.world.append(drum("y", x, chimney_y, z + 126, y - chimney_y + 3, 5, "steel"))
    layout.world.append(drum("z", x, chimney_y, z + 124, 20, 5, "steel"))
    b(x - 11, y - 19, z + 17, x + 11, y - 11, z + 37, "iron")
    b(x - 8, y - 20, z + 20, x + 8, y - 19, z + 33, "soot")
    for u in range(-6, 7, 4):
        b(x + u - 1, y - 21, z + 22, x + u + 1, y - 20, z + 31, "lamp")
    b(x + 9, y - 22, z + 26, x + 15, y - 18, z + 29, "brass")
    layout.entities.append(
        entity("light", (x, y - 35, z + 25), targetname="nd_stove", light=88, _color="1 0.44 0.12")
    )
    layout.world.append(drum("z", x - 10, y, z + 49, 8, 5, "iron", 10, 4))
    layout.world.append(drum("z", x - 10, y, z + 57, 2, 2, "soot", 8))
    for v in (y - 5, y + 4):
        b(x - 11, v, z + 54, x - 9, v + 1, z + 63, "steel")
    b(x - 11, y - 4, z + 62, x - 9, y + 4, z + 64, "steel")


def pigeonholes(layout, x, y, z, reverse=False):
    def b(x0, y0, z0, x1, y1, z1, mat):
        if reverse:
            y0, y1 = 2 * y + 18 - y1, 2 * y + 18 - y0
        layout.box(x0, y0, z0, x1, y1, z1, mat)

    b(x, y, z, x + 74, y + 18, z + 33, "coach")
    b(x - 2, y - 6, z + 33, x + 76, y + 19, z + 36, "freight")
    b(x, y + 16, z + 36, x + 74, y + 18, z + 76, "timber")
    for i in range(5):
        b(x + 18 * i, y, z + 36, x + 18 * i + 2, y + 16, z + 76, "freight")
    for row in range(3):
        h = z + 36 + row * 13
        b(x, y, h + 11, x + 74, y + 16, h + 13, "freight")
        for col in range(4):
            if (row + 2 * col) % 5 == 1:
                continue
            u = x + 18 * col + 4
            b(u, y - 1, h, u + 12, y + 12, h + 3 + col, "linen")
            b(u + 7, y - 2, h, u + 9, y + 13, h + 4 + col, "saddle")
    b(x - 1, y - 1, z + 76, x + 75, y + 19, z + 79, "timber")


def quarters(layout, entity):
    for name in ("Barracks", "Woodshed"):
        x, y, _, _, base = PADS[name]
        z = base + 6
        rail(layout, entity, x - 94, y + 207, z)
        pendant(layout, entity, x - 88, y + 121, z)
        pendant(layout, entity, x + 208, y - 114, z)
        pendant(layout, entity, x + 214, y + 109, z)
        runner(layout, x - 230, y + 94, z)
        stove(layout, entity, x + 290, y + 115, z, y + 44)
        equipment(layout, x + 298, y + 193, z)
        chair(layout, x + 116, y + 147, z)
        if name == "Barracks":
            bunk(layout, x - 40, y + 179, z)
            bunk(layout, x - 237, y + 179, z, "canvas")
            bunk(layout, x + 222, y - 217, z, "rust")
            trunk(layout, x + 48, y + 170, z, 41, 24, 19, "coach")
        else:
            table(layout, x - 34, y + 182, z)
            for tier in range(5):
                for i in range(5 - tier):
                    layout.world.append(
                        drum("y", x + 224 + 18 * i + 9 * tier, y - 219, z + 9 + 16 * tier, 65, 9.2, "freight", 10)
                    )
            for u in (-227, -187):
                trunk(layout, x + u, y + 167, z, 34, 46, 31, "coach")
            lantern(layout, x - 168, y + 182, z + 31, 0.76)


def waiting_room(layout, entity):
    sx, sy, _, _, base = PADS["Ticket hall"]
    dx = sx - 8192
    dy = sy - (-448)
    z = base + 6
    rail(layout, entity, 7928 + dx, -608 + dy, z, 90)
    table(layout, 8514 + dx, -315 + dy, z)
    lantern(layout, 8595 + dx, -285 + dy, z + 33, 0.66)
    pigeonholes(layout, 8412 + dx, -291 + dy, z)
    chair(layout, 7748 + dx, -339 + dy, z)
    runner(layout, 7792 + dx, -563 + dy, z)
    runner(layout, 8336 + dx, -563 + dy, z)
    equipment(layout, 8646 + dx, -594 + dy, z)
    stove(layout, entity, 8642 + dx, -340 + dy, z, -404 + dy)
    pendant(layout, entity, 7952 + dx, -553 + dy, z)
    pendant(layout, entity, 8416 + dx, -355 + dy, z)
    trunk(layout, 7988 + dx, -615 + dy, z, 60, 29, 26, "coach")
    cup(layout, 8005 + dx, -597 + dy, z + 26)
    # Station cellar below Ticket Hall.
    rail(layout, entity, 7944 + dx, -300 + dy, 1576)
    pendant(layout, entity, 7984 + dx, -386 + dy, 1576, 128)
    pendant(layout, entity, 8400 + dx, -404 + dy, 1576, 128)
    equipment(layout, 8352 + dx, -311 + dy, 1576)
    for i in range(3):
        trunk(layout, 7840 + dx, -530 - i * 65 + dy, 1576, 80, 48, 38, "canvas")
        trunk(layout, 8456 + dx, -558 - i * 74 + dy, 1576, 77, 51, 42, "saddle")
    bench(layout, 8024 + dx, -309 + dy, 1576)
    table(layout, 8194 + dx, -338 + dy, 1576)


def shelters(layout, entity):
    for name in ("Watch hut", "Telegraph hut", "Avalanche lookout"):
        x, y, _, _, base = PADS[name]
        z = base + 6
        stove(layout, entity, x + 82, y + 75, z, y + 44)
        chair(layout, x - 82, y + 34, z)
        if name == "Telegraph hut":
            pigeonholes(layout, x + 36, y - 94, z, reverse=True)
        elif name == "Watch hut":
            rail(layout, entity, x + 71, y - 81, z, 90)
        else:
            equipment(layout, x + 70, y - 82, z)
        for u in (x + 26, x + 39):
            layout.world.append(drum("y", u, y + 58, z + 6, 32, 6, "freight", 8))

    x, y, _, _, base = PADS["Snow shed"]
    z = base + 6
    pendant(layout, entity, x - 130, y + 51, z)
    pendant(layout, entity, x + 130, y + 52, z)
    rail(layout, entity, x - 128, y + 123, z)
    stove(layout, entity, x + 258, y + 101, z, y + 44)
    bench(layout, x - 234, y - 139, z)
    equipment(layout, x + 135, y + 122, z)
    table(layout, x - 27, y + 99, z)
    runner(layout, x - 190, y + 28, z)
    for j in range(3):
        trunk(layout, x + 8 + 66 * j, y - 138, z, 59, 32, 40, "canvas")

    x, y, _, _, base = PADS["West fort"]
    z = base + 6
    pendant(layout, entity, x - 145, y + 61, z)
    pendant(layout, entity, x + 132, y - 56, z)
    bunk(layout, x - 237, y + 112, z, "canvas")
    bunk(layout, x - 130, y + 112, z)
    table(layout, x + 16, y + 114, z)
    stove(layout, entity, x + 226, y + 112, z, y + 44)
    bench(layout, x + 40, y - 152, z)
    desk(layout, x - 183, y - 150, z)
    equipment(layout, x + 198, y - 132, z)

    # Mountain siding shelter.
    sx, sy, _, _, sz = PADS["Siding"]
    pendant(layout, entity, sx, sy + 71, sz, 144)
    bench(layout, sx - 210, sy + 133, sz)
    equipment(layout, sx + 44, sy + 146, sz)
    trunk(layout, sx + 146, sy + 130, sz, 60, 34, 32, "canvas")

    # South bonfire camp tents.
    cx, cy, _, _, cz = PADS["Tent camp"]
    for dy in (-256, 256):
        ty = cy + dy
        pendant(layout, entity, cx - 92, ty + 18, cz + 6)
        pendant(layout, entity, cx + 74, ty, cz + 6)
        bunk(layout, cx - 96, ty + 86, cz + 6, "rust", False)
        bunk(layout, cx + 16, ty + 86, cz + 6, "canvas", False)
        rail(layout, entity, cx - 64, ty - 111, cz + 6, 90)
        trunk(layout, cx + 140, ty + 83, cz + 6, 62, 34, 30, "coach")
        cup(layout, cx + 158, ty + 105, cz + 36)


def furnish(layout, entity):
    quarters(layout, entity)
    waiting_room(layout, entity)
    shelters(layout, entity)
