"""Write the Norddal TrenchBroom layout using the shared railway alignment."""

from math import cos, radians, sin

from interiors import furnish
from railway import scenario
from station import desk, outposts, station
from terrain import BEND, CELL, ICE_PROFILE, ICE_WIDTH, MOUTH, NORTH, PADS, ROOT, SOUTH
from track import EAST, RAIL, TOTAL_TRAVEL, WEST, track_frame
from workshop import drum, plaque

WALK = 1408
STEEL = "steel"
WOOD = "timber"
ROCK = "granite"
SNOW = "drift"
ICE = "vault"


def brush(x0, y0, bottom, x1, y1, top, material, *, rise=0, crossfall=0, roof_pitch=0):
    """Six clockwise Quake planes. Rise and crossfall translate the two far edges."""
    texture = "textures/norddal/" + material
    if material == "trigger":
        texture = "textures/common/trigger"

    def point(x, y, z):
        return f"( {x:g} {y:g} {z:g} )"

    def corners(z, slope):
        return (
            point(x0, y0, z),
            point(x1, y0, z + rise),
            point(x0, y1, z + slope),
            point(x1, y1, z + rise + slope),
        )

    a, b, c, d = corners(bottom, crossfall)
    e, f, g, _ = corners(top, crossfall + roof_pitch)
    faces = [(a, c, e), (b, f, d), (a, e, b), (c, d, g), (a, b, c), (e, g, f)]
    return "{\n" + "".join(f"{u} {v} {w} {texture} 0 0 0 0.5 0.5\n" for u, v, w in faces) + "}"


def rotated_box(cx, cy, z0, z1, hx, hy, yaw_deg, material):
    """Axis-vertical convex 6-plane box rotated by yaw_deg in XY (for curved rails & sleepers)."""
    texture = "textures/norddal/" + material
    rad = radians(yaw_deg)
    c, s = cos(rad), sin(rad)

    def pt(lx, ly, z):
        wx = cx + lx * c - ly * s
        wy = cy + lx * s + ly * c
        return f"( {wx:.2f} {wy:.2f} {z:.2f} )"

    a = pt(-hx, -hy, z0)
    b = pt(hx, -hy, z0)
    c_ = pt(-hx, hy, z0)
    d = pt(hx, hy, z0)
    e = pt(-hx, -hy, z1)
    f = pt(hx, -hy, z1)
    g = pt(-hx, hy, z1)
    faces = [(a, c_, e), (b, f, d), (a, e, b), (c_, d, g), (a, b, c_), (e, g, f)]
    return "{\n" + "".join(f"{u} {v} {w} {texture} 0 0 0 0.5 0.5\n" for u, v, w in faces) + "}"


def entity(kind, origin=None, brushes=(), **props):
    lines = ["{", f'"classname" "{kind}"']
    if origin is not None:
        props["origin"] = " ".join(f"{v:g}" if isinstance(v, float) else str(v) for v in origin)
    lines.extend(f'"{key}" "{value}"' for key, value in props.items())
    return "\n".join([*lines, *brushes, "}"])


def sash_wall(box, axis, edge, lo, hi, z, top, material, centres, half=36, base=6):
    """Split masonry around every window opening with recessed pane & framing."""
    def section(a, b, bottom, cap, mat=material, near=0, far=12):
        if a >= b:
            return
        if axis == "x":
            box(a, edge + near, z + bottom, b, edge + far, z + cap, mat)
        else:
            box(edge + near, a, z + bottom, edge + far, b, z + cap, mat)

    cursor = lo
    for centre in centres:
        left, right = centre - half, centre + half
        if left < lo or right > hi:
            continue
        section(cursor, left, base, top)
        section(left, right, base, 53)
        section(left, right, 116, top)
        section(left, right, 54, 112, "pane", 5, 7)
        section(left - 4, right + 4, 48, 54, "freight", -4, 16)
        section(left, right, 112, 116, STEEL, 1, 11)
        section(centre - 2, centre + 2, 54, 112, STEEL, 2, 10)
        section(left - 2, right + 2, 87, 91, STEEL, 1, 11)
        cursor = right
    section(cursor, hi, base, top)


class Layout:
    def __init__(self):
        self.world = []
        self.entities = []

    def box(self, *args, **kwargs):
        self.world.append(brush(*args, **kwargs))

    def light(self, x, y, z, strength=240, color="1 0.64 0.32"):
        self.entities.append(entity("light", (x, y, z), light=strength, _color=color))

    def location(self, name, x, y, floor):
        self.entities.append(entity("target_location", (x, y, floor + 48), message=name))

    def fixture_light(self, kind, x, y, z):
        self.entities.append(
            entity("light", (x, y, z), targetname="nd_" + kind, light=180, _color="1 0.64 0.32")
        )

    def bridge_lamp(self, x, y, z, yaw=0):
        self.fixture_light("post", x, y, z + 76)
        self.entities.append(
            entity(
                "misc_gltf_prop",
                (x, y, z),
                angle=yaw,
                model="models/norddal/bridge_lamp.glb",
                lod1_model="models/norddal/bridge_lamp_lod1.glb",
                lod1_dist=2400,
            )
        )

    def wall_lamp(self, x, y, z, yaw=0):
        a = radians(yaw)
        self.fixture_light("wall", x + 21 * cos(a), y + 21 * sin(a), z - 16)
        self.entities.append(
            entity(
                "misc_gltf_prop",
                (x, y, z),
                angle=yaw,
                model="models/norddal/wall_lamp.glb",
                lod1_model="models/norddal/wall_lamp_lod1.glb",
                lod1_dist=1800,
            )
        )

    def station_clock(self, x, y, z, yaw=0):
        self.entities.append(
            entity(
                "misc_gltf_prop",
                (x, y, z),
                angle=yaw,
                model="models/norddal/station_clock.glb",
                lod1_model="models/norddal/station_clock_lod1.glb",
                lod1_dist=2800,
            )
        )

    def telegraph_set(self, x, y, z, yaw=270):
        self.entities.append(
            entity(
                "misc_gltf_prop",
                (x, y, z),
                angle=yaw,
                model="models/norddal/telegraph_set.glb",
                lod1_model="models/norddal/telegraph_set_lod1.glb",
                lod1_dist=1400,
            )
        )

    def permanent_way(self):
        """Lay timber sleepers, steel rails and idle catenary masts along the curved railway."""
        # Sleepers every 96 u along the full track (skip open middle bridge span where trestle owns them).
        s = -3456.0
        s_end = TOTAL_TRAVEL + 4416.0
        while s <= s_end:
            x, y, fx, fy, rx, ry, yaw = track_frame(s)
            in_span = WEST - 48 <= x <= EAST + 48 and abs(y) < 300.0
            if not in_span:
                self.world.append(rotated_box(x, y, RAIL - 2, RAIL + 2, 7.0, 48.0, yaw, WOOD))
            s += 96.0

        # Continuous segmented twin steel rails (step 256 u smoothly hugs R = 4608 curves).
        s = -3456.0
        step = 256.0
        while s < s_end:
            seg_len = min(step, s_end - s)
            s_mid = s + seg_len * 0.5
            x, y, fx, fy, rx, ry, yaw = track_frame(s_mid)
            # Trim to the bridge joints so neither rail stops short of the trestle.
            if abs(y) < 300.0:
                lo, hi = x - seg_len / 2, x + seg_len / 2
                if hi > EAST:
                    lo = max(lo, EAST)
                elif lo < WEST:
                    hi = min(hi, WEST)
                else:
                    s += step
                    continue
                x, seg_len = (lo + hi) / 2, hi - lo
            if seg_len > 0.0:
                for side in (-24.0, 24.0):
                    self.world.append(
                        rotated_box(x + rx * side, y + ry * side, RAIL + 2, RAIL + 6, seg_len * 0.5 + 4.0, 3.0, yaw, STEEL)
                    )
            s += step

        # Overhead contact-line masts along the curved mountain line (outside bridge & tunnel).
        s = -2200.0
        while s < TOTAL_TRAVEL - 2500.0:
            x, y, fx, fy, rx, ry, yaw = track_frame(s)
            on_bridge = WEST - 320 <= x <= EAST + 320 and abs(y) < 350.0
            if x > WEST - 2200 and not on_bridge and not 11000 <= s <= 14000:
                mx = x + rx * 176.0
                my = y + ry * 176.0
                self.world.append(rotated_box(mx, my, RAIL - 16, RAIL + 36, 12.0, 12.0, yaw, ROCK))
                self.world.append(rotated_box(mx, my, RAIL + 36, RAIL + 312, 6.0, 6.0, yaw, "iron"))
                # Cantilever arm reaching over the rail centerline (clearance > 268 u above RAIL).
                ax = x + rx * 76.0
                ay = y + ry * 76.0
                self.world.append(rotated_box(ax, ay, RAIL + 272, RAIL + 279, 5.0, 108.0, yaw, STEEL))
            s += 1152.0

        # Alpine mountain bend rock-cut snow-shed canopy along the cliff ledge (s = 11200..13800).
        s = 11200.0
        while s <= 13800.0:
            x, y, fx, fy, rx, ry, yaw = track_frame(s)
            # Heavy granite cliff-side piers (inner side, -right) and open valley timber bents (+right).
            ix, iy = x - rx * 168.0, y - ry * 168.0
            ox, oy = x + rx * 172.0, y + ry * 172.0
            self.world.append(rotated_box(ix, iy, RAIL - 16, RAIL + 244, 16.0, 16.0, yaw, ROCK))
            self.world.append(rotated_box(ox, oy, RAIL - 16, RAIL + 228, 12.0, 12.0, yaw, WOOD))
            self.world.append(rotated_box(x, y, RAIL + 228, RAIL + 244, 12.0, 184.0, yaw, WOOD))
            if s + 320 <= 13800.0:
                xm, ym, _, _, _, _, yawm = track_frame(s + 160.0)
                self.world.append(rotated_box(xm, ym, RAIL + 244, RAIL + 260, 164.0, 190.0, yawm, SNOW))
            s += 320.0

    def trestle(self):
        # Split deck members at central pier lines so only the centre bay + office fall on Allied victory.
        span = []

        def box(x, y, z, u, v, h, material, **opts):
            seams = [x] + [s for s in (-576, 576) if x < s < u] + [u]
            for a, b in zip(seams, seams[1:]):
                dest = span if a >= -576 and b <= 576 and z >= WALK - 24 else self.world
                dest.append(brush(a, y, z, b, v, h, material, **opts))

        box(WEST, -224, RAIL - 32, EAST, 224, RAIL, STEEL)
        for x in range(WEST + 24, EAST, 48):
            box(x - 6, -46, RAIL - 2, x + 6, 46, RAIL + 2, WOOD)
        for y in (-24, 24):
            box(WEST, y - 3, RAIL + 2, EAST, y + 3, RAIL + 6, STEEL)
        box(WEST, 214, RAIL, EAST, 224, RAIL + 48, STEEL)
        box(-2688, -224, RAIL, 2688, -214, RAIL + 48, STEEL)

        for x in range(-2496, 2497, 512):
            if abs(x) <= 576:  # Static post models cannot ride the collapsing centre span.
                continue
            for y, yaw in ((-219, 90), (219, 270)):
                self.bridge_lamp(x, y, RAIL + 48, yaw=yaw)

        # Five equal bays with Warren trusses.
        for y in (-204, 184):
            box(WEST + 64, y, 1560, EAST - 64, y + 20, 1580, STEEL)
            for i, x in enumerate(range(WEST, EAST, 288)):
                z, rise = (1580, 160) if i % 2 == 0 else (1740, -160)
                box(x, y, z, x + 288, y + 20, z + 20, STEEL, rise=rise)

        for x in (-1728, -576, 576, 1728):
            base = 0 if abs(x) == 576 else 448
            box(x - 128, -208, base - 48, x + 128, 208, base + 40, ROCK)
            for y in (-176, 144):
                for u in (x - 100, x + 68):
                    box(u, y, base + 40, u + 32, y + 32, WALK - 24, STEEL)
                step = (WALK - 24 - base - 40) // 4
                for i in range(4):
                    z = base + 40 + i * step
                    rise = step - 32
                    if i % 2:
                        z, rise = z + rise, -rise
                    box(x - 68, y, z, x + 68, y + 32, z + 32, STEEL, rise=rise)
            for y in (-136, 104):
                box(x - 28, y, WALK, x + 28, y + 32, RAIL - 32, STEEL)

        box(-1920, -224, WALK - 24, 1920, 224, WALK, STEEL)
        box(-1920, 216, WALK, 1920, 224, WALK + 44, STEEL)
        box(-1728, -224, WALK, 1728, -216, WALK + 44, STEEL)
        for side in (-1, 1):
            def flight(start, end, y0, y1, z0, z1, rise=0):
                if side == 1:
                    box(start, y0, z0, end, y1, z1, STEEL, rise=rise)
                else:
                    box(-end, y0, z0 + rise, -start, y1, z1 + rise, STEEL, rise=-rise)

            flight(2816, 2880, -384, 224, 1344, RAIL - 32)
            flight(2688, 2880, -400, -224, RAIL - 32, RAIL)
            flight(2688, 2880, -400, -392, RAIL, RAIL + 48)
            flight(1728, 1920, -400, -224, WALK - 24, WALK)
            flight(1728, 1920, -400, -392, WALK, WALK + 48)
            flight(1728, 1736, -392, -224, WALK, WALK + 48)
            flight(1912, 1920, -224, 216, WALK, WALK + 44)
            for i in range(32):
                z = WALK + 12 * i
                flight(1920 + 24 * i, 1944 + 24 * i, -400, -224, z - 28, z)
            for y in (-400, -232):
                flight(1920, 2688, y, y + 8, WALK - 8, WALK + 44, RAIL - WALK)
            for x, z in ((1760, WALK), (2816, RAIL)):
                self.bridge_lamp(side * x, -392, z + 48, yaw=90)
                self.light(side * x, -348, z + 128, 280)

        # Bridge dispatch office with offset doors & outside bypass.
        for edge in (-88, 140):
            sash_wall(box, "x", edge, -224, 224, WALK, 128, WOOD, (-156, 156), 36, 0)
        for x, centre in ((-224, -12), (212, 76)):
            box(x, -76, WALK, x + 12, centre - 48, WALK + 128, WOOD)
            box(x, centre + 48, WALK, x + 12, 140, WALK + 128, WOOD)
            box(x, centre - 48, WALK + 100, x + 12, centre + 48, WALK + 128, WOOD)
        box(-232, -96, WALK + 128, 232, 160, WALK + 140, STEEL)
        office = Layout()
        desk(office, -48, 100, WALK)
        span.extend(office.world)
        span.append(plaque(brush, 0, 154, 1499, "N", 124, 26, "dispatch"))
        self.entities.append(entity("func_static", (0, 0, 0), span, targetname="nd_span"))
        self.location("Bridge office", 0, 0, WALK)
        self.light(0, 24, WALK + 96)
        self.location("Rail deck", 0, 0, RAIL)

    def gallery(self):
        box = self.box
        for (a, z), (b, h) in zip(ICE_PROFILE, ICE_PROFILE[1:]):
            box(-ICE_WIDTH, a, z - 32, ICE_WIDTH, b, z, "ice", crossfall=h - z)
        self.location("Frozen fjord", 0, 0, 0)

        low, high = SOUTH[2], NORTH[2]
        left, right = NORTH[0] + 128, SOUTH[0] - 128
        for x, y, z, inward in (SOUTH, NORTH):
            rim = y + inward * CELL
            a, b = sorted((y, rim))
            hole = brush(x - MOUTH + 2, a + 2, z - 8, x + MOUTH - 2, b - 2, z + 160, "trigger")
            self.entities.append(entity("func_terrain_cutout", brushes=[hole]))
            box(x - MOUTH - 24, a - 8, z - 80, x + MOUTH + 24, b + 8, z - 16, ROCK)
            lip = z + 196
            box(
                x - MOUTH - 16,
                a,
                z + 160,
                x + MOUTH + 16,
                b,
                lip if inward > 0 else 1184,
                ICE,
                roof_pitch=inward * (1184 - lip),
            )
            for u, v in ((x - MOUTH - 16, x - 96), (x + 96, x + MOUTH + 16)):
                box(u, a, z, v, b, z + 160, ICE)
            for u in (x - MOUTH - 16, x + 128):
                box(u, a, z - 16, u + 80, b, z, ICE)
            start, stop = sorted((rim, BEND - inward * 128))
            box(x - 128, min(y, start), z - 16, x + 128, max(y, stop), z, ICE)
            box(x - 128, start, z + 160, x + 128, stop, z + 184, ICE)
            for u in (x - 128, x + 96):
                box(u, start, z, u + 32, stop, z + 160, ICE)
            self.light(x, BEND - inward * 384, z + 112, 200, "0.27 0.63 0.94")
            self.location("Ice passage", x, y, z)

        for x0, x1, z, rise in (
            (left - 256, left, high, 0),
            (left, right, high, low - high),
            (right, right + 256, low, 0),
        ):
            box(x0, BEND - 128, z - 16, x1, BEND + 128, z, ICE, rise=rise)
            box(x0, BEND - 128, z + 160, x1, BEND + 128, z + 184, ICE, rise=rise)
            if x0 < right:
                box(x0, BEND - 128, z, x1, BEND - 96, z + 160, ICE, rise=rise)
            if x1 > left:
                box(x0, BEND + 96, z, x1, BEND + 128, z + 160, ICE, rise=rise)
        for x, z in ((left - 256, high), (right + 224, low)):
            box(x, BEND - 96, z, x + 32, BEND + 96, z + 160, ICE)
        for x, y, z in ((left - 256, BEND + 96, high), (right, BEND - 128, low)):
            for u in (x, x + 224):
                box(u, y, z, u + 32, y + 32, z + 160, ICE)
        self.light(3328, BEND, 688, 280, "0.37 0.74 1")

    def shelter(self, x, y, z, hx, hy, material=WOOD, *, cross_doors=False, omit_lamps=False):
        """Through building with raised floor, wide end doors, pitched snow roof and gooseneck lamps."""
        box = self.box
        box(x - hx, y - hy, z - 32, x + hx, y + hy, z + 6, material)
        for u in (x - hx, x + hx - 12):
            lights = (y - hy + 46, y + hy - 46) if hy >= 170 else ()
            for v, w in ((y - hy, y - 72), (y + 72, y + hy)):
                sash_wall(box, "y", u, v, w, z, 150, material, lights, 24)
            box(u, y - 72, z + 114, u + 12, y + 72, z + 150, material)
        windows = range(x - hx + 64, x + hx - 50, 128) if material != "canvas" else ()
        for v in (y - hy, y + hy - 12):
            edges = [(x - hx + 12, x + hx - 12)]
            if cross_doors:
                edges = [(x - hx + 12, x - 80), (x + 80, x + hx - 12)]
                box(x - 80, v, z + 114, x + 80, v + 12, z + 150, material)
            for lo, hi in edges:
                sash_wall(box, "x", v, lo, hi, z, 150, material, windows)
        for v, base, delta in ((y - hy, 0, 64), (y, 64, -64)):
            box(x - hx, v, z + 150, x + hx, v + hy, z + 162 + base, material, roof_pitch=delta)
            box(x - hx - 16, v, z + 162 + base, x + hx + 16, v + hy, z + 172 + base, SNOW, crossfall=delta)

        if not cross_doors and not omit_lamps and material != "canvas":
            self.wall_lamp(x - hx, y, z + 138, yaw=180)
            self.wall_lamp(x + hx, y, z + 138, yaw=0)

        for u in (x - hx - 4, x + hx):
            for v in (y - 80, y + 72):
                box(u, v, z + 4, u + 4, v + 8, z + 144, SNOW)
            for v, base, delta in ((y - hy, 0, 64), (y, 64, -64)):
                box(u, v, z + 151 + base, u + 4, v + hy, z + 161 + base, SNOW, crossfall=delta)
        if material != "canvas":
            for v in (y - hy - 5, y + hy):
                for u in windows:
                    if not cross_doors or abs(u - x) >= 124:
                        box(u - 39, v, z + 53, u + 39, v + 5, z + 56, SNOW)
            u = x + hx - 80
            box(u, y + 26, z + 162, u + 36, y + 62, z + 282, ROCK)
            box(u - 4, y + 22, z + 282, u + 40, y + 66, z + 292, STEEL)
            self.entities.append(entity("info_null", (u + 18, y + 44, z + 292), targetname="nd_chimney"))
        if cross_doors:
            for u in range(x - 448, x + 449, 128):
                box(u, y - hy + 13, z + 134, u + 10, y + hy - 13, z + 150, "freight")
        self.fixture_light("room", x, y, z + 106)

    def settlement(self):
        box = self.box
        for name, (x, y, hx, hy, z) in PADS.items():
            self.location(name, x, y, z)
            if name in ("Barracks", "Woodshed"):
                self.shelter(x, y, z, 352, 240)
                axis = name == "Woodshed"
                spawn = "team_CTF_redspawn" if axis else "team_CTF_bluespawn"
                for dx in range(-200, 201, 80):
                    for dy in range(-120, 121, 80):
                        self.entities.append(
                            entity(spawn, (x + dx, y + dy, z + 34), angle=180 if axis else 0, spawnflags=2)
                        )
            elif name == "Ticket hall":
                self.shelter(x, y, z, 512, 192, cross_doors=True)
                # Platform stretches along the track just north of the ticket hall (y + 192..y + 352).
                box(x - hx, y + 192, z - 24, x + hx, y + 352, z + 8, "platform")
                station(self, brush)
                for edge in (x - 530, x + 512):
                    box(edge, y - 80, z - 6, edge + 18, y + 80, z + 4, "platform")
                self.entities.append(entity("info_player_start", (x + 960, y + 296, z + 36), angle=180))
                for u in (x - 336, x + 112):
                    box(u, y - 24, z + 6, u + 224, y + 24, z + 46, WOOD)
                # Station canopy.
                box(x - 544, y + 194, z + 148, x + 544, y + 336, z + 156, STEEL)
                box(x - 546, y + 195, z + 156, x + 546, y + 338, z + 164, SNOW)
                for u in (-480, -224, 224, 480):
                    box(x + u - 6, y + 232, z + 8, x + u + 6, y + 244, z + 148, STEEL)
                    self.fixture_light("platform", x + u, y + 280, z + 106)
                # Clock tower above the ridge.
                box(x - 76, y - 76, z + 184, x + 76, y + 76, z + 356, "coach")
                # Corner timber pilasters & molded cornice.
                for u in (x - 78, x + 68):
                    for v in (y - 78, y + 68):
                        box(u, v, z + 184, u + 10, v + 10, z + 356, WOOD)
                box(x - 88, y - 88, z + 356, x + 88, y + 88, z + 368, STEEL)
                # Stepped pyramidal slate/snow spire & iron finial.
                box(x - 78, y - 78, z + 368, x + 78, y + 78, z + 392, STEEL)
                box(x - 56, y - 56, z + 392, x + 56, y + 56, z + 420, SNOW)
                box(x - 30, y - 30, z + 420, x + 30, y + 30, z + 448, STEEL)
                self.world.append(drum("z", x, y, z + 448, 42, 4, "iron", 8, 1))
                # Mount each dial facing out from the tower.
                self.station_clock(x + 76, y, z + 292, yaw=0)
                self.station_clock(x - 76, y, z + 292, yaw=180)
                self.station_clock(x, y + 76, z + 292, yaw=90)
                self.station_clock(x, y - 76, z + 292, yaw=270)
                for u in (-412, -212, 212, 412):
                    self.fixture_light("hall", x + u, y, z + 98)
            elif name == "Siding":
                box(x - 256, y + 176, z - 18, x + 256, y + 200, z + 144, WOOD)
                for u in (x - 256, x + 232):
                    box(u, y - 128, z - 18, u + 24, y + 176, z + 144, WOOD)
                box(x - 264, y - 144, z + 144, x + 264, y + 208, z + 160, SNOW)
                self.wall_lamp(x + 256, y + 20, z + 124, yaw=0)
                self.wall_lamp(x - 256, y + 20, z + 124, yaw=180)
            elif name == "Water tower":
                for u in (x - 80, x + 56):
                    for v in (y - 80, y + 56):
                        box(u, v, z - 18, u + 24, v + 24, z + 320, STEEL)
                self.world.append(drum("z", x, y, z + 320, 192, 116, WOOD, 24))
                for h in (336, 415, 484):
                    self.world.append(drum("z", x, y, z + h, 12, 120, STEEL, 24))
                for v in (y - 76, y + 66):
                    box(x - 70, v, z + 60, x + 70, v + 10, z + 72, STEEL, rise=182)
                    box(x - 70, v - 1, z + 242, x + 70, v + 11, z + 254, STEEL, rise=-182)
                self.world.append(drum("z", x, y, z + 512, 58, 132, SNOW, 24, 8))
                self.world.append(drum("z", x, y, z + 570, 12, 9, STEEL, 12))
            elif name == "Tent camp":
                for dy in (-256, 256):
                    self.shelter(x, y + dy, z, 256, 144, "canvas")
                for u in (x - 448, x + 384):
                    for v in (y - 400, y + 160):
                        box(u, v, z - 16, u + 64, v + 240, z + 72, WOOD)
            elif name == "West fort":
                self.shelter(x, y, z, 288, 176, ROCK)
            elif name == "Snow shed":
                self.shelter(x, y, z, 320, 160)
            else:
                self.shelter(x, y, z, 144, 112, omit_lamps=(name == "Telegraph hut"))

    def write(self):
        path = ROOT / "maps/norddal.map"
        path.parent.mkdir(exist_ok=True)
        briefing = (
            "AXIS: Capture the Norddal Ticket Hall (15s), then escort the relief train "
            "around Mount Norddal and across the steel trestle into the Narvik tunnel. "
            "ALLIES: Hold the Telegraph Hut across the northern ice (90s), carry the "
            "demolition orders to the Bridge Office under the trestle, and trigger the "
            "35s bridge countdown."
        )
        world = entity(
            "worldspawn",
            brushes=self.world,
            message=briefing,
            sky="textures/norddal/polar_night",
            egw_command_map="auto",
        )
        camera = entity("info_player_intermission", (0, -4800, 2500), angles="13 90 0")
        parts = ["// Generated by scripts/greybox.py", world, camera, *self.entities]
        path.write_text("\n".join(parts) + "\n", encoding="utf-8")


if __name__ == "__main__":
    layout = Layout()
    layout.permanent_way()
    layout.trestle()
    layout.gallery()
    layout.settlement()
    outposts(layout, brush)
    scenario(layout, entity, brush)
    furnish(layout, entity)
    layout.write()
    print(f"Wrote {len(layout.world)} world brushes and {len(layout.entities)} entities")
