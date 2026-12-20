"""Railway furniture and the signs of a night shift, positioned relative to terrain anchors."""

from terrain import PADS
from workshop import drum, newspaper, plaque


def lantern(layout, x, y, z, size=1):
    """Base at z. Tin oil lantern, glass chimney and a turned shade."""
    for bottom, h, r, end, mat in (
        (0, 3, 11, 9, "steel"),
        (3, 4, 8, 7, "brass"),
        (7, 15, 7, 9, "lamp"),
        (22, 5, 15, 6, "steel"),
        (27, 4, 6, 5, "iron"),
        (31, 2, 6, 4, "drift"),
    ):
        layout.world.append(drum("z", x, y, z + bottom * size, h * size, r * size, mat, 12, end * size))
    for d in (-1, 1):
        u = x + 9 * d * size
        layout.box(u - 1, y - 1, z + 2 * size, u + 1, y + 1, z + 23 * size, "steel")


def trunk(layout, x, y, z, w=48, d=24, h=26, colour="saddle"):
    b = layout.box
    b(x, y, z, x + w, y + d, z + h, colour)
    for delta in (7, w - 10):
        b(x + delta, y - 1.5, z + 1, x + delta + 3, y + d + 1.5, z + h + 1.5, "iron")
    b(x + 3, y - 2, z + h - 7, x + w - 3, y, z + h - 5, "brass")
    b(x + w / 2 - 8, y + 6, z + h, x + w / 2 + 8, y + 10, z + h + 4, "steel")


def cask(layout, x, y, z):
    for offset, height, r, r2, mat in (
        (0, 26, 19, 22, "freight"),
        (26, 26, 22, 19, "freight"),
        (4, 4, 21, 21, "steel"),
        (24, 4, 23, 23, "steel"),
        (44, 4, 21, 21, "steel"),
        (52, 2, 20, 18, "drift"),
    ):
        layout.world.append(drum("z", x, y, z + offset, height, r, mat, 12, r2))


def bench(layout, x, y, z):
    b = layout.box
    for u in (x + 5, x + 100):
        b(u, y, z, u + 6, y + 26, z + 19, "iron")
        b(u, y, z + 19, u + 6, y + 5, z + 52, "iron")
    for i in range(3):
        b(x, y + 5 + i * 8, z + 19, x + 116, y + 12 + i * 8, z + 23, "freight")
        b(x, y + 5, z + 30 + i * 8, x + 116, y + 9, z + 37 + i * 8, "timber")


def blasting_box(layout, x, y, z):
    """Raised T-plunger on the lookout desk, facing the aisle to the south."""
    b = layout.box
    b(x - 16, y - 11, z, x + 16, y + 11, z + 3, "steel")
    b(x - 15, y - 10, z + 3, x + 15, y + 10, z + 21, "red")
    b(x - 16, y - 11, z + 21, x + 16, y + 11, z + 24, "steel")
    for u in (-12, 9):
        b(x + u, y - 12, z + 3, x + u + 3, y - 10, z + 21, "brass")
        b(x + u, y - 7, z + 24, x + u + 3, y - 4, z + 28, "brass")
    layout.world.append(drum("z", x, y, z + 24, 4, 6, "brass"))
    layout.world.append(drum("z", x, y, z + 28, 16, 2, "steel"))
    layout.world.append(drum("x", x - 18, y, z + 46, 36, 4, "red"))
    for u in (-20, 18):
        layout.world.append(drum("x", x + u, y, z + 46, 2, 5, "iron"))


def desk(layout, x, y, z, hero_telegraph=False, *, detonator=False):
    """Only the two usable line terminals get a Morse set in place of the filing trays."""
    b = layout.box
    b(x, y, z, x + 94, y + 32, z + 32, "timber")
    b(x - 2, y - 1, z + 32, x + 96, y + 33, z + 36, "freight")
    if detonator:
        blasting_box(layout, x + 49, y + 16, z + 36)
        lantern(layout, x + 81, y + 14, z + 36, 0.66)
    elif hero_telegraph:
        b(x + 3, y + 7, z + 36, x + 25, y + 23, z + 40, "saddle")
        b(x + 6, y + 6, z + 40, x + 22, y + 20, z + 41, "drift")
        layout.telegraph_set(x + 51, y + 17, z + 36, yaw=270)
        lantern(layout, x + 83, y + 14, z + 36, 0.66)
    else:
        b(x + 6, y + 8, z + 36, x + 30, y + 24, z + 40, "saddle")
        b(x + 9, y + 7, z + 40, x + 26, y + 21, z + 41, "drift")
        # Open-front wooden in-tray with a stack of waybills and a leather folio.
        b(x + 37, y + 5, z + 36, x + 67, y + 27, z + 38, "timber")
        for u in (x + 37, x + 65):
            b(u, y + 5, z + 38, u + 2, y + 27, z + 47, "timber")
        b(x + 39, y + 25, z + 38, x + 65, y + 27, z + 47, "timber")
        b(x + 40, y + 6, z + 38, x + 64, y + 24, z + 42, "drift")
        b(x + 41, y + 4, z + 42, x + 62, y + 23, z + 44, "saddle")
        lantern(layout, x + 81, y + 14, z + 36, 0.66)


def station(layout, brush):
    """Furnish Norddal Ticket Hall & platform centered at PADS['Ticket hall']."""
    sx, sy, _, _, z = PADS["Ticket hall"]
    # Legacy relative frame: old station was at (8192, -448); track centerline at y_track = sy + 448.
    dx = sx - 8192
    dy = sy - (-448)
    b = layout.box

    def box(x0, y0, z0, x1, y1, z1, mat, **kw):
        b(x0 + dx, y0 + dy, z0, x1 + dx, y1 + dy, z1, mat, **kw)

    def sign(x, y, h, side, w, d, name):
        layout.world.append(plaque(brush, x + dx, y + dy, z + h, side, w, d, name))

    for x in (7180, 8728):
        box(x, -490, z - 6, x + 480, -348, z + 2, "platform")
    for x, side in ((7674, "W"), (8710, "E")):
        sign(x, -448, 144, side, 208, 40, "station")
    sign(8192, -247, 128, "N", 144, 26, "tickets")
    sign(7976, -275, 126, "S", 116, 26, "route")
    sign(8407, -275, 126, "S", 104, 26, "post")
    sign(8192, -645, 133, "S", 180, 30, "station")
    sign(8192, -623, 125, "N", 164, 28, "tickets")

    for x in (7780, 8604):
        layout.world.append(drum("z", x + dx, -562 + dy, z + 96, 17, 10, "lamp", 12, 8))
        layout.world.append(drum("z", x + dx, -562 + dy, z + 113, 6, 16, "brass", 12, 6))
        layout.world.append(drum("z", x + dx, -562 + dy, z + 119, 31, 2, "iron", 8))
    for x in (7980, 8404):
        layout.world.append(drum("z", x + dx, -448 + dy, z + 116, 16, 12, "lamp", 12, 9))
        layout.world.append(drum("z", x + dx, -448 + dy, z + 132, 6, 19, "steel", 12, 6))
        layout.world.append(drum("z", x + dx, -448 + dy, z + 138, 12, 2, "brass", 8))
    for u in (7720, 8400):
        bench(layout, u + dx, -622 + dy, z + 6)
        bench(layout, u + dx, -246 + dy, z + 8)
    trunk(layout, 7740 + dx, -236 + dy, z + 31)
    trunk(layout, 8444 + dx, -612 + dy, z + 29, 42, 19, 31, "coach")
    desk(layout, 7728 + dx, -312 + dy, z + 6)
    layout.world.append(newspaper(brush, 7734 + dx, -612 + dy, z + 29, 19))

    for x in (7856, 8304):
        box(x - 3, -475, z + 46, x + 227, -421, z + 51, "freight")
        for off in (8, 64, 152, 208):
            box(x + off, -471, z + 51, x + off + 4, -467, z + 108, "brass")
        box(x, -473, z + 108, x + 224, -465, z + 115, "timber")
        box(x + 81, -471, z + 51, x + 140, -467, z + 56, "brass")
        box(x + 12, -457, z + 51, x + 44, -433, z + 55, "coach")
        box(x + 16, -455, z + 55, x + 47, -436, z + 58, "drift")
        lantern(layout, x + 187 + dx, -448 + dy, z + 51, 0.8)

    for x, y in ((7480, -396), (8816, -380)):
        for u in (x + 14, x + 93):
            for v in (y - 6, y + 49):
                layout.world.append(drum("y", u + dx, v + dy, z + 13, 7, 14, "steel"))
                layout.world.append(drum("y", u + dx, v - 1 + dy, z + 13, 9, 6, "brass"))
        box(x, y, z + 20, x + 108, y + 50, z + 27, "freight")
        for v in (y + 4, y + 41):
            box(x - 41, v, z + 38, x + 4, v + 5, z + 43, "iron", rise=-18)
        trunk(layout, x + 3 + dx, y + 7 + dy, z + 27, 48, 36, 37)
        trunk(layout, x + 56 + dx, y + 4 + dy, z + 27, 48, 39, 28, "canvas")
        trunk(layout, x + 23 + dx, y + 10 + dy, z + 64, 42, 28, 22, "coach")

    for x, y in (
        (7450, -338),
        (7504, -330),
        (8900, -322),
        (8960, -385),
        (9012, -370),
        (7048, -239),
        (7096, -233),
        (7168, -232),
        (9276, -228),
    ):
        cask(layout, x + dx, y + dy, z + (8 if y > -256 else 0))

    for x in (7200, 9112):
        bench(layout, x + dx, -246 + dy, z + 8)
        trunk(layout, x + 11 + dx, -236 + dy, z + 31, 50, 24, 29, "canvas")

    for x in range(7664, 8730, 64):
        box(x, -251, z + 139, x + 6, -113, z + 148, "timber")
    for i in range(14):
        x = 7665 + i * 78
        for j in range(1 + (i * 11) % 4):
            length = 7 + (i * 13 + j * 5) % 19
            layout.world.append(drum("z", x + j * 7 + dx, -111 + dy, z + 152 - length, length, 0.6, "drift", 6, 3))
    for x in (7712, 7968, 8416, 8672):
        for start, rise in ((x - 53, -40), (x + 6, 40)):
            box(
                start,
                -215,
                z + (140 if rise < 0 else 100),
                start + 47,
                -205,
                z + (146 if rise < 0 else 106),
                "timber",
                rise=rise,
            )
        lantern(layout, x + dx, -168 + dy, z + 107)
        box(x - 1, -169, z + 140, x + 1, -167, z + 148, "steel")

    trunk(layout, 8560 + dx, -243 + dy, z + 8, 68, 29, 42, "canvas")
    box(8564, -237, z + 50, 8587, -219, z + 52, "drift")
    layout.world.append(newspaper(brush, 8569 + dx, -239 + dy, z + 52, 18))

    for x in (7296, 7552, 8832, 9088):
        layout.bridge_lamp(x + dx, -208 + dy, z + 8, yaw=90)

    for x in (7056, 8848):
        for i in range(4):
            box(x + i * 133, -827, z - 8, x + i * 133 + 10, -817, z + 58, "timber")
        for h in (21, 45):
            box(x, -817, z + h, x + 409, -811, z + h + 8, "freight")


def outposts(layout, brush):
    for name in ("Telegraph hut", "Watch hut", "Avalanche lookout"):
        x, y, _, _, z = PADS[name]
        desk(layout, x - 104, y + 58, z + 6,
             hero_telegraph=(name == "Telegraph hut"), detonator=(name == "Avalanche lookout"))
        bench(layout, x - 102, y - 94, z + 6)
    tx, ty, _, _, tz = PADS["Telegraph hut"]
    layout.world.append(plaque(brush, tx - 150, ty, tz + 151, "W", 168, 36, "telegraph"))
    layout.world.append(plaque(brush, tx + 150, ty, tz + 151, "E", 168, 36, "telegraph"))
    sx, sy, _, _, sz = PADS["Siding"]
    layout.world.append(plaque(brush, sx, sy - 147, sz + 148, "S", 144, 27, "freight_office"))
    for name in ("Woodshed", "Barracks"):
        x, y, _, _, z = PADS[name]
        for dx in (-296, -148, 70):
            bench(layout, x + dx, y - 210, z + 6)
        desk(layout, x + 94, y + 176, z + 6)
        trunk(layout, x - 322, y + 172, z + 6, 72, 42, 38)
        for dx in (-304, -244, -184):
            cask(layout, x + dx, y - 292, z)

    cx, cy, _, _, cz = PADS["Tent camp"]
    for dy in (-256, 256):
        lantern(layout, cx - 275, cy + dy + 108, cz, 1.3)
        trunk(layout, cx - 192, cy + dy + 85, cz + 6, 66, 34, 40, "canvas")
        trunk(layout, cx + 80, cy + dy - 119, cz + 6, 78, 30, 32, "saddle")
    for x in (cx - 440, cx + 436):
        for tier in range(4):
            for i in range(5 - tier):
                layout.world.append(drum("y", x + 22 * i + tier * 11, cy - 84, cz + 10 + 18 * tier, 152, 11, "freight"))
