"""Articulated 4-unit steam relief train, solid scene changes, spawns and spatial audio.

Each consist unit (norddal_loco, norddal_car1, norddal_car2, norddal_car3) is its own
inline `func_door` mover pivoted at its center so the train articulates smoothly around
the 60-degree mountain bends.

Coach thresholds sit flush with the floor. Both rear windows are open.
"""

from avalanche import avalanche_drift
from track import ESCORT, RAIL, START_X, START_Y
from workshop import drum, newspaper, plaque

COACH = 512

# Arc-length offsets (behind nose at s) for each unit's center pivot.
LOCO_PIVOT_OFF = ESCORT["units"][0]["pivot"]
CAR_PIVOT_OFFS = tuple(unit["pivot"] for unit in ESCORT["units"][1:])


def _locomotive(layout, entity, brush):
    """Build norddal_loco (locomotive + riveted tender) centered at (START_X + 384, START_Y, RAIL)."""
    ox = START_X + LOCO_PIVOT_OFF
    oy = START_Y
    oz = RAIL
    parts = []

    # Helper takes train-nose-relative x (0..768), y, z above RAIL.
    def b(x, y, z, u, v, h, material="steel", **slope):
        parts.append(brush(START_X + x, oy + y, oz + z, START_X + u, oy + v, oz + h, material, **slope))

    def round_part(axis, x, y, z, length, radius, mat, sides=12, end=None):
        parts.append(drum(axis, START_X + x, oy + y, oz + z, length, radius, mat, sides, end))

    # Ofoten 19/28 steam locomotive + high-sided riveted coal tender.
    b(32, -20, 30, 752, 20, 62, "soot")
    b(26, -53, 62, 475, 53, 69, "iron")
    b(24, -58, 32, 36, 58, 55, "red")
    b(27, -48, 54, 53, 48, 63, "iron")
    b(5, -6, 34, 24, 6, 44, "steel")
    b(3, -5, 41, 9, 5, 49, "iron")
    for y in (-50, -24, 20, 46):
        round_part("x", 21, y, 37, 3, 2, "iron", 8)
    for y in (-37, 37):
        round_part("x", 6, y, 43, 18, 6, "iron")
        round_part("x", 0, y, 43, 6, 10, "steel")
    round_part("x", 52, 0, 115, 350, 42, "iron", 24)
    for x in (53, 118, 179, 249, 325, 385):
        round_part("x", x, 0, 115, 5, 44, "steel", 24)
    round_part("x", 44, 0, 115, 8, 40, "soot", 24)
    round_part("x", 39, 0, 115, 5, 35, "steel", 24)
    round_part("x", 33, 0, 115, 6, 32, "iron", 24)
    round_part("x", 27, 0, 115, 6, 6, "brass")
    for y in (-21, 17):
        b(29, y, 103, 33, y + 4, 127, "steel")
    # Headlamp on bracket above smokebox door.
    b(26, -5, 143, 50, 5, 160, "steel")
    round_part("x", 12, 0, 157, 17, 13, "steel", 16)
    round_part("x", 9, 0, 157, 3, 12, "brass", 16)
    round_part("x", 7, 0, 157, 2, 10, "lamp", 16)
    for x, r, h in ((76, 14, 188), (144, 20, 180), (239, 17, 176)):
        round_part("z", x, 0, 147, 11, r + 6, "steel", 16, r)
        round_part("z", x, 0, 158, h - 158, r, "iron", 16)
        if x == 76:
            round_part("z", x, 0, h - 4, 6, r, "steel", 16, r + 5)
        else:
            round_part("z", x, 0, h, 6, r, "iron", 16, r - 5)
    for sign in (-1, 1):
        for z in (79, 126):
            round_part("x", 55, sign * 46, z, 342, 2, "brass", 8)
            for x in (68, 157, 236, 319, 380):
                round_part("y", x, min(sign * 19, sign * 48), z, 29, 2, "steel", 8)
        round_part("x", 99, sign * 40, 46, 47, 20, "steel", 16)
        round_part("x", 95, sign * 40, 46, 4, 19, "iron", 16)
        round_part("x", 146, sign * 40, 44, 43, 4, "iron", 8)
        y = sign * 53
        b(394, y - 3, 69, 471, y + 3, 117, "coach")
        b(394, y - 3, 117, 471, y + 3, 123, "steel")
        b(394, y - 3, 154, 471, y + 3, 161, "steel")
        for x, u in ((394, 400), (429, 434), (463, 471)):
            b(x, y - 3, 123, u, y + 3, 154, "steel")
        parts.append(
            plaque(
                brush,
                START_X + 432,
                oy + sign * 58,
                oz + 94,
                "S" if sign < 0 else "N",
                52,
                16,
                "railway",
            )
        )
    b(399, -50, 69, 466, 50, 76, "timber")
    b(438, 14, 76, 456, 43, 104, "saddle")
    b(400, -37, 78, 410, 37, 109, "iron")
    round_part("z", 435, 0, 147, 10, 7, "lamp")
    round_part("z", 435, 0, 157, 4, 9, "brass")
    # Cab front & rear walls with open lookout apertures (shoot-through, no solid glass).
    for x in (392, 466):
        b(x, -50, 69, x + 7, 50, 128, "iron")
        b(x, -50, 153, x + 7, 50, 161, "iron")
        for y, v in ((-50, -46), (-28, 28), (46, 50)):
            b(x, y, 128, x + 7, v, 153, "iron")
    for y in (-18, 18):
        round_part("x", 409, y, 109, 5, 8, "brass", 12)
        round_part("x", 414, y, 109, 2, 6, "drift", 12)
        b(416, y - 1, 107, 418, y + 1, 114, "soot")
    b(410, -20, 81, 412, 20, 101, "steel")
    b(412, -13, 85, 414, 13, 95, "lamp")
    for y, h, slope in ((-62, 159, 12), (-24, 171, 0), (24, 171, -12)):
        b(381, y, h, 499, y + (48 if y == -24 else 38), h + 6, "steel", crossfall=slope)
    # Riveted tender with coal load.
    b(490, -51, 48, 749, 51, 55, "steel")
    b(495, -48, 55, 744, 48, 112, "iron")
    b(492, -51, 112, 747, 51, 117, "steel")
    for y in (-51, 48):
        for x in range(500, 744, 40):
            b(x, y, 56, x + 4, y + 3, 111, "steel")
    for i in range(10):
        for j in range(3):
            x = 513 + i * 24 + (j % 2) * 6
            round_part("y", x, -41 + j * 27, 112, 28, 11 + (i * 13 + j * 7) % 12, "ballast", 7)
    for x in (503, 558, 648, 707):
        b(x, -40, 35, x + 17, 40, 48, "steel")
    for y in (-41, 36):
        b(501, y, 26, 578, y + 5, 35, "iron")
        b(649, y, 26, 726, y + 5, 35, "iron")

    layout.entities.append(
        entity(
            "func_door",
            (ox, oy, oz),
            parts,
            targetname=ESCORT["units"][0]["target"],
            angle=180,
            dmg=0,
            speed=90,
            wait=-1,
            locked=1,
        )
    )


def _coach(layout, entity, brush, car):
    """Build a coach with 112 u clear at the side doors and 120 u to the roof."""
    pivot_off = CAR_PIVOT_OFFS[car]
    ox = START_X + pivot_off
    oy = START_Y
    oz = RAIL
    # Car spans local x in [-256, +256], corresponding to nose-relative [x0, x0 + 512].
    x_start = int(pivot_off - COACH // 2)
    parts = []

    def b(x, y, z, u, v, h, material="steel", **slope):
        parts.append(brush(START_X + x, oy + y, oz + z, START_X + u, oy + v, oz + h, material, **slope))

    def round_part(axis, x, y, z, length, radius, mat, sides=12, end=None):
        parts.append(drum(axis, START_X + x, oy + y, oz + z, length, radius, mat, sides, end))

    # A recessed apron covers the wedge between turning coaches without
    # putting two coplanar floor surfaces on top of one another.
    b(x_start, -68, 8, x_start + COACH, 68, 16, "timber")
    if car != 2:
        b(x_start + COACH, -64, 8, x_start + COACH + 12, 64, 14, "iron")

    # Front bulkhead on car 0 (facing tender).
    if car == 0:
        b(x_start, -68, 16, x_start + 10, 68, 136, "coach")

    # Keep both rear apertures free of pane brushes.
    if car == 2:
        rx = x_start + COACH - 10
        b(rx, -68, 16, rx + 10, 68, 60, "coach")
        b(rx, -68, 108, rx + 10, 68, 136, "coach")
        for y, v in ((-68, -56), (-22, 22), (56, 68)):
            b(rx, y, 60, rx + 10, v, 108, "coach")
        for v in (-56, 22):
            b(rx - 1, v, 57, rx + 11, v + 34, 60, "brass")
        # Rear red tail lamp housing mounted on center pier.
        b(rx + 10, -14, 72, rx + 16, 14, 102, "steel")
        b(rx + 16, -10, 76, rx + 20, 10, 98, "lamp")

    # Side doors extend from floor Z 16 to lintel Z 128.
    for y in (-68, 60):
        for u in (x_start + 8, x_start + 404):
            b(u, y, 128, u + 100, y + 8, 136, "coach")
        b(x_start + 108, y, 16, x_start + 404, y + 8, 58, "coach")
        b(x_start + 108, y, 108, x_start + 404, y + 8, 136, "coach")
        for u in range(x_start + 108, x_start + 397, 72):
            b(u, y, 58, u + 8, y + 8, 108, "coach")

    # Keep the outer skirt flush with the timber floor.
    for y in (-71, 68):
        b(x_start + 7, y, 10, x_start + 505, y + 3, 16, "iron")
        for u in (x_start + 24, x_start + 414):
            b(u, -77 if y < 0 else 71, 8, u + 74, -71 if y < 0 else 77, 12, "steel")

    # Exterior brass belt, window trim, NSB 3. KLASSE plaque and grab rails.
    for y in (-70, 68):
        b(x_start + 110, y, 51, x_start + 402, y + 2, 55, "brass")
        b(x_start + 110, y, 111, x_start + 402, y + 2, 115, "timber")
        for u in range(x_start + 118, x_start + 397, 72):
            b(u, y, 56, u + 60, y + 2, 61, "drift")
            b(u, y, 101, u + 60, y + 2, 107, "timber")
        sign = -1 if y < 0 else 1
        parts.append(
            plaque(
                brush,
                START_X + x_start + 256,
                oy + sign * 71,
                oz + 34,
                "S" if sign < 0 else "N",
                120,
                23,
                "coach_class",
            )
        )
        for u in (x_start + 114, x_start + 398):
            round_part("z", u, sign * 73, 37, 56, 2, "brass", 8)
            for h in (38, 91):
                round_part("y", u, -74 if sign < 0 else 66, h, 8, 2, "brass", 8)

    # Snow-laden pitched coach roof (continuous across the full closed coach above z = 146).
    for v, h, d in ((-70, 146, 6), (-30, 152, 0), (30, 152, -6)):
        end_y = v + (60 if v == -30 else 40)
        b(x_start + 6, v, 146, x_start + COACH - 6, end_y, h + 3, "drift", roof_pitch=d)

    # Interior seats & overhead luggage rack (high at z = 112..136, well clear of aisle & doors).
    for u in ((x_start + 120,) if car == 1 else (x_start + 120, x_start + 280)):
        b(u, 35, 16, u + 74, 59, 36, "timber")
        b(u, 53, 36, u + 74, 59, 54, "red")
    b(x_start + 119, 41, 112, x_start + 199, 60, 115, "freight")
    for u in (x_start + 122, x_start + 192):
        b(u, 45, 115, u + 3, 48, 136, "brass")
    case = x_start + 133 + car * 5
    b(case, 42, 115, case + 42, 58, 130, ("saddle", "canvas", "navy")[car])
    for u in (case + 6, case + 33):
        b(u, 41, 116, u + 3, 59, 131, "iron")
    b(case + 14, 40, 122, case + 28, 42, 125, "brass")
    if car == 1:
        parts.append(newspaper(brush, START_X + x_start + 132, oy + 35, oz + 36, 18))
        b(x_start + 328, 31, 34, x_start + 361, 58, 38, "navy")
        b(x_start + 331, 33, 38, x_start + 360, 57, 42, "linen")
    else:
        b(x_start + 289, 36, 36, x_start + 330, 53, 40, "canvas")
        b(x_start + 295, 36, 40, x_start + 327, 53, 44, "rust")

    # Vestibule end pillars (leave a wide 88 u x 120 u open walkthrough between coaches).
    # The exterior end walls already close the first and last vestibules.
    # Avoid adding a post in front of either rear window.
    for u in (x_start + 12, x_start + 492):
        if (car == 0 and u == x_start + 12) or (car == 2 and u == x_start + 492):
            continue
        for y in (-68, 44):
            b(u, y, 16, u + 8, y + 24, 128, "coach")

    # Full closed steel roof slab & interior layout.
    b(x_start, -71, 136, x_start + COACH, 71, 146, "steel")
    if car == 1:
        for u, y in ((x_start + 156, -60), (x_start + 316, 28)):
            b(u, y, 16, u + 8, y + 32, 136, "timber")
            b(u + 8, y, 16, u + 56, y + 32, 34, "timber")
    else:
        # Bolted steel pintle pedestal centered in south window bay 3 (x = 260..324, sill z = 58).
        # Gunner stands on the coach floor (z = 16, ps.origin.z = 40); gun receiver sits at z = 68
        # (def.origin.z = 44 + 24) flush atop the z = 67 pintle stem, firing cleanly out the window.
        mx = x_start + 292
        my = -48
        round_part("z", mx, my, 16, 3, 10, "iron", 12)
        round_part("z", mx, my, 19, 10, 7, "iron", 12, 4)
        round_part("z", mx, my, 29, 29, 3, "steel", 12)
        b(mx - 3, -60, 50, mx + 3, my, 56, "iron")
        round_part("z", mx, my, 58, 3, 5, "brass", 12)
        round_part("z", mx, my, 61, 6, 3, "iron", 12)
        layout.entities.append(
            entity(
                "misc_mg42",
                (START_X + mx, oy + my, oz + 44),
                model="models/multiplayer/mg42/mg42.md3",
                angle=270,
                spawnflags=2,
                harc=60,
                varc=12,
            )
        )

    # Interior brass ceiling lamps set high at z = 128..136 (112 u above floor).
    for u in (x_start + 64, x_start + 128, x_start + 256, x_start + 384, x_start + 438):
        round_part("z", u, 0, 128, 8, 10, "lamp")
        round_part("z", u, 0, 126, 2, 12, "brass")

    layout.entities.append(
        entity(
            "func_door",
            (ox, oy, oz),
            parts,
            targetname=ESCORT["units"][car + 1]["target"],
            angle=180,
            dmg=0,
            speed=90,
            wait=-1,
            locked=1,
        )
    )


def train(layout, entity, brush):
    _locomotive(layout, entity, brush)
    for car in range(3):
        _coach(layout, entity, brush, car)


def scenario(layout, entity, brush):
    train(layout, entity, brush)
    box = layout.box

    # West Narvik tunnel gallery extends well past the finish line for the victory run-out.
    for y in (-224, 192):
        box(-12672, y, RAIL - 32, -5376, y + 32, RAIL + 264, "granite")
    box(-12672, -224, RAIL + 264, -5376, 224, RAIL + 312, "granite")
    box(-12672, -232, RAIL + 312, -5376, 232, RAIL + 336, "drift")
    for u in range(-12288, -5375, 448):
        for y in (-192, 172):
            box(u, y, RAIL - 4, u + 24, y + 20, RAIL + 264, "steel")
        box(u, -172, RAIL + 240, u + 24, 172, RAIL + 264, "steel")

    # Cellar beneath Norddal Station Ticket Hall (Allied opening spawn).
    tx, ty = 21632, -9920
    box(tx - 384, ty - 448, 1544, tx + 384, ty + 192, 1576, "granite")
    box(tx - 384, ty + 176, 1576, tx + 384, ty + 192, 1704, "granite")
    for u in (tx - 384, tx + 368):
        box(u, ty - 448, 1576, u + 16, ty + 176, 1704, "granite")
    box(tx - 384, ty - 448, 1704, tx + 384, ty + 192, 1720, "timber")
    layout.entities.append(
        entity(
            "func_terrain_cutout",
            brushes=[brush(tx - 382, ty - 446, 1572, tx + 382, ty - 386, 1710, "trigger")],
        )
    )
    box(tx - 384, ty - 448, 1720, tx + 384, ty - 384, 1800, "granite")
    layout.light(tx, ty - 128, 1672)

    # Cold log pile at South Bonfire Camp (solid before ignition).
    cx, cy, cz = 8448, -10496, 640
    for i in range(4):
        for d in (-42, -14, 14, 42):
            if i % 2:
                box(cx + d - 11, cy - 64, cz + 16 * i, cx + d + 11, cy + 64, cz + 16 + 16 * i, "timber")
            else:
                box(cx - 64, cy - 11 + d, cz + 16 * i, cx + 64, cy + 11 + d, cz + 16 + 16 * i, "timber")

    # Start-invisible solids toggled by the server when avalanche/bell events fire.
    for name, pieces in (
        ("drift", avalanche_drift()),
        ("bell", [brush(-10, -76, 1500, 10, -67, 1520, "lamp")]),
    ):
        layout.entities.append(
            entity("func_static", (0, 0, 0), pieces, spawnflags=1, targetname="nd_" + name)
        )

    # 1-based setspawnpt groups (in scenario.toml order):
    # 1 Woodshed (Axis main), 2 Barracks (Allies main), 3 Baggage yard (Axis station fwd),
    # 4 Mountain siding (Axis bend fwd), 5 East bridgehead (Axis bridge fwd),
    # 6 Station cellar, 7 South camp, 8 West fort (Allied telegraph reinforcement).
    starts = [
        (24832, -10496, 1890),
        (-9728, 1536, 1698),
        (20032, -9920, 1820),
        (10176, -3456, 1820),
        (3648, -896, 1692),
        (21632, -10048, 1604),
        (8448, -10496, 674),
        (-5120, 736, 1820),
    ]
    for i, ((x, y, z), spawn) in enumerate(zip(starts, ESCORT["spawns"], strict=True), 1):
        name = spawn["name"]
        team = "red" if spawn["team"] == "axis" else "blue"
        layout.entities.append(
            entity("team_WOLF_objective", (x, y, z), description=name, spawnflags=1 if team == "red" else 2)
        )
        if i <= 2:
            continue
        for dx in range(-175, 176, 70):
            # Fit four rows on the clear south apron between the fort and the pad edge.
            for dy in ((-72, -24, 24, 72) if i == 8 else (-90, -30, 30, 90)):
                if i == 7:
                    dy = (256 if dy > 0 else -256) + (abs(dy) - 60)
                layout.entities.append(
                    entity(
                        "team_CTF_" + team + "spawn",
                        (x + dx, y + dy, z),
                        angle=180 if team == "red" else 0,
                        spawnflags=2,
                        targetname=f"nd_group_{i}",
                    )
                )

    for name, pos in (
        ("Ticket hall", (21632, -9920, 1856)),
        ("Mountain bend", (10496, -4096, 1856)),
        ("Bridge office", (0, 0, 1460)),
        ("Telegraph hut", (2048, 6656, 576)),
        ("Avalanche lookout", (6656, 7424, 2496)),
        ("South camp", (8448, -10496, 704)),
    ):
        layout.entities.append(entity("misc_commandmap_marker", pos, message=name, shortname=name))

    # Scenario speakers. Wind, ice and other environmental sounds live in norddal.sps.
    layout.entities.append(
        entity(
            "target_speaker",
            (3, 117, 1456),
            targetname="nd_receiver",
            noise="sound/norddal/key.wav",
            spawnflags=2,
            volume=152,
            radius=640,
        )
    )
    for cue, pos, flags, volume in (
        ("steam", (START_X + 104, START_Y, 1824), 1, 138),
        ("clock", (21632, -9920, 1960), 1, 72),
        ("wheels", (START_X + 640, START_Y, 1848), 2, 225),
        ("key", (1995, 6731, 566), 1, 152),
        ("bell", (0, 0, 1488), 2 | 4 | 32, 210),
        ("fire", (8448, -10496, 718), 2, 200),
        ("rumble", (5632, 5376, 1700), 4 | 32, 230),
        ("fall", (0, 0, 1600), 4 | 32, 255),
        ("whistle", (-6400, 0, 1872), 4 | 32, 240),
        ("station", (21632, -9920, 1872), 4 | 32, 210),
        ("delivery", (0, 0, 1472), 4 | 32, 180),
        ("order", (2048, 6656, 576), 4 | 32, 185),
    ):
        layout.entities.append(
            entity(
                "target_speaker",
                pos,
                targetname="nd_" + cue,
                noise=f"sound/norddal/{cue}.wav",
                spawnflags=flags,
                volume=volume,
                radius=2400,
            )
        )
    for idx, pivot_off in enumerate(CAR_PIVOT_OFFS, 1):
        layout.entities.append(
            entity(
                "target_speaker",
                (START_X + pivot_off, START_Y, 1808),
                targetname=f"nd_bogies_{idx}",
                noise="sound/norddal/bogies.wav",
                spawnflags=2,
                volume=165,
                radius=1400,
            )
        )
