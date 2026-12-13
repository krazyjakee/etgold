"""Write Norddal's TrenchBroom layout. Coordinates and floors live in terrain.py."""

from interiors import furnish
from railway import scenario
from station import station, outposts, desk
from workshop import drum, plaque
from terrain import (
    BEND, CELL, EAST, ICE_PROFILE, ICE_WIDTH, MOUTH, NORTH,
    PADS, RAIL, ROOT, SOUTH, WEST,
)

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
        return (point(x0, y0, z), point(x1, y0, z + rise),
                point(x0, y1, z + slope), point(x1, y1, z + rise + slope))

    a, b, c, d = corners(bottom, crossfall)
    e, f, g, _ = corners(top, crossfall + roof_pitch)
    faces = [(a, c, e), (b, f, d), (a, e, b), (c, d, g), (a, b, c), (e, g, f)]
    return "{\n" + "".join(f"{u} {v} {w} {texture} 0 0 0 0.5 0.5\n" for u, v, w in faces) + "}"


def entity(kind, origin=None, brushes=(), **props):
    lines = ["{", f'"classname" "{kind}"']
    if origin is not None:
        props["origin"] = " ".join(map(str, origin))
    lines.extend(f'"{key}" "{value}"' for key, value in props.items())
    return "\n".join([*lines, *brushes, "}"])


def sash_wall(box, axis, edge, lo, hi, z, top, material, centres, half=36, base=6):
    """Split the masonry around every opening. One recessed pane serves both sides."""
    def section(a, b, bottom, cap, mat=material, near=0, far=12):
        if a >= b:
            return
        if axis == "x":
            box(a, edge+near, z+bottom, b, edge+far, z+cap, mat)
        else:
            box(edge+near, a, z+bottom, edge+far, b, z+cap, mat)

    cursor = lo
    for centre in centres:
        left, right = centre-half, centre+half
        if left < lo or right > hi:
            continue
        section(cursor, left, base, top)
        section(left, right, base, 53)
        section(left, right, 116, top)
        section(left, right, 54, 112, "pane", 5, 7)
        section(left-4, right+4, 48, 54, "freight", -4, 16)
        section(left, right, 112, 116, STEEL, 1, 11)
        section(centre-2, centre+2, 54, 112, STEEL, 2, 10)
        section(left-2, right+2, 87, 91, STEEL, 1, 11)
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

    def trestle(self):
        # Split every continuous deck member at the central pier lines. Only the
        # middle bay and its office can fall in the Allied ending.
        span = []
        def box(x, y, z, u, v, h, material, **opts):
            seams = [x] + [s for s in (-576, 576) if x < s < u] + [u]
            for a, b in zip(seams, seams[1:]):
                dest = span if a >= -576 and b <= 576 and z >= WALK-24 else self.world
                dest.append(brush(a, y, z, b, v, h, material, **opts))
        box(WEST, -224, RAIL-32, EAST, 224, RAIL, STEEL)
        # Low timber sleepers leave the continuous side paths clear.
        for x in range(-6704, 10080, 48):
            box(x-6, -46, RAIL-2, x+6, 46, RAIL+2, WOOD)
        for y in (-24, 24):
            box(-6720, y-3, RAIL+2, 10080, y+3, RAIL+6, STEEL)
        box(WEST, 214, RAIL, EAST, 224, RAIL+48, STEEL)
        box(-2688, -224, RAIL, 2688, -214, RAIL+48, STEEL)

        for x in range(-2496, 2497, 384):
            for y in (-219, 219):
                box(x-4, y-4, RAIL+48, x+4, y+4, RAIL+74, STEEL)
                box(x-7, y-7, RAIL+74, x+7, y+7, RAIL+86, "lamp")
                box(x-9, y-9, RAIL+86, x+9, y+9, RAIL+90, STEEL)

        # Five equal bays with Warren trusses. Leave both side paths open above.
        for y in (-204, 184):
            box(WEST+64, y, 1560, EAST-64, y+20, 1580, STEEL)
            for i, x in enumerate(range(WEST, EAST, 288)):
                z, rise = (1580, 160) if i % 2 == 0 else (1740, -160)
                box(x, y, z, x+288, y+20, z+20, STEEL, rise=rise)

        # The two inner piers stand on ice. The outer pair sit on the quarry benches.
        for x in (-1728, -576, 576, 1728):
            base = 0 if abs(x) == 576 else 448
            box(x-128, -208, base-48, x+128, 208, base+40, ROCK)
            for y in (-176, 144):
                for u in (x-100, x+68):
                    box(u, y, base+40, u+32, y+32, WALK-24, STEEL)
                step = (WALK-24-base-40) // 4
                for i in range(4):
                    z = base+40 + i*step
                    rise = step - 32
                    if i % 2:
                        z, rise = z + rise, -rise
                    box(x-68, y, z, x+68, y+32, z+32, STEEL, rise=rise)
            for y in (-136, 104):
                box(x-28, y, WALK, x+28, y+32, RAIL-32, STEEL)

        box(-1920, -224, WALK-24, 1920, 224, WALK, STEEL)
        box(-1920, 216, WALK, 1920, 224, WALK+44, STEEL)
        box(-1728, -224, WALK, 1728, -216, WALK+44, STEEL)
        for side in (-1, 1):
            def flight(start, end, y0, y1, z0, z1, rise=0):
                # Reflect both endpoints and grade about X=0 for the west flight.
                if side == 1:
                    box(start, y0, z0, end, y1, z1, STEEL, rise=rise)
                else:
                    box(-end, y0, z0+rise, -start, y1, z1+rise, STEEL, rise=-rise)

            flight(2816, 2880, -384, 224, 1344, RAIL-32)
            flight(2688, 2880, -400, -224, RAIL-32, RAIL)
            flight(2688, 2880, -400, -392, RAIL, RAIL+48)
            flight(1728, 1920, -400, -224, WALK-24, WALK)
            flight(1728, 1920, -400, -392, WALK, WALK+48)
            flight(1728, 1736, -392, -224, WALK, WALK+48)
            flight(1912, 1920, -224, 216, WALK, WALK+44)
            for i in range(32):
                z = WALK + 12 * i
                flight(1920 + 24*i, 1944 + 24*i, -400, -224, z-28, z)
            for y in (-400, -232):
                flight(1920, 2688, y, y+8, WALK-8, WALK+44, RAIL-WALK)
            for x, z in ((1760, WALK), (2816, RAIL)):
                flight(x-6, x+6, -398, -386, z+48, z+120)
                box(side*x-12, -404, z+120, side*x+12, -380, z+152, "lamp")
                self.light(side*x, -348, z+128, 280)

        # An offset door in each end leaves a 128 u outside bypass to the south.
        for edge in (-88, 140):
            sash_wall(box, "x", edge, -224, 224, WALK, 128, WOOD, (-156,156), 36, 0)
        for x, centre in ((-224, -12), (212, 76)):
            box(x, -76, WALK, x+12, centre-48, WALK+128, WOOD)
            box(x, centre+48, WALK, x+12, 140, WALK+128, WOOD)
            box(x, centre-48, WALK+100, x+12, centre+48, WALK+128, WOOD)
        box(-232, -96, WALK+128, 232, 160, WALK+140, STEEL)
        office = Layout()
        desk(office,-48,100,WALK)
        span.extend(office.world)
        span.append(plaque(brush,0,154,1499,"N",124,26,"dispatch"))
        self.entities.append(entity("func_static", (0, 0, 0), span, targetname="nd_span"))
        self.location("Bridge office", 0, 0, WALK)
        self.light(0, 24, WALK+96)
        self.location("Rail deck", 0, 0, RAIL)

    def gallery(self):
        box = self.box
        for (a, z), (b, h) in zip(ICE_PROFILE, ICE_PROFILE[1:]):
            box(-ICE_WIDTH, a, z-32, ICE_WIDTH, b, z, "ice", crossfall=h-z)
        self.location("Frozen channel", 0, 0, 0)
        # The chamber has a 256 u long east-west ramp between flat landings.
        low, high = SOUTH[2], NORTH[2]
        left, right = NORTH[0] + 128, SOUTH[0] - 128
        for x, y, z, inward in (SOUTH, NORTH):
            rim = y + inward * CELL
            a, b = sorted((y, rim))
            hole = brush(x-MOUTH+2, a+2, z-8, x+MOUTH-2, b-2, z+160, "trigger")
            self.entities.append(entity("func_terrain_cutout", brushes=[hole]))
            # Seat the shoulders in the uncut cells and seal above the high rim.
            box(x-MOUTH-24, a-8, z-80, x+MOUTH+24, b+8, z-16, ROCK)
            lip = z+196
            box(x-MOUTH-16, a, z+160, x+MOUTH+16, b, lip if inward > 0 else 1120,
                ICE, roof_pitch=inward * (1120-lip))
            for u, v in ((x-MOUTH-16, x-96), (x+96, x+MOUTH+16)):
                box(u, a, z, v, b, z+160, ICE)
            for u in (x-MOUTH-16, x+128):
                box(u, a, z-16, u+80, b, z, ICE)
            start, stop = sorted((rim, BEND - inward * 128))
            box(x-128, min(y, start), z-16, x+128, max(y, stop), z, ICE)
            box(x-128, start, z+160, x+128, stop, z+184, ICE)
            for u in (x-128, x+96):
                box(u, start, z, u+32, stop, z+160, ICE)
            self.light(x, BEND-inward*384, z+112, 200, "0.27 0.63 0.94")
            self.location("Ice passage", x, y, z)

        for x0, x1, z, rise in ((left-256, left, high, 0), (left, right, high, low-high),
                                (right, right+256, low, 0)):
            box(x0, BEND-128, z-16, x1, BEND+128, z, ICE, rise=rise)
            box(x0, BEND-128, z+160, x1, BEND+128, z+184, ICE, rise=rise)
            if x0 < right:
                box(x0, BEND-128, z, x1, BEND-96, z+160, ICE, rise=rise)
            if x1 > left:
                box(x0, BEND+96, z, x1, BEND+128, z+160, ICE, rise=rise)
        for x, z in ((left-256, high), (right+224, low)):
            box(x, BEND-96, z, x+32, BEND+96, z+160, ICE)
        # Close short returns where each gallery opens into the chamber.
        for x, y, z in ((left-256, BEND+96, high), (right, BEND-128, low)):
            for u in (x, x+224):
                box(u, y, z, u+32, y+32, z+160, ICE)
        self.light(3328, BEND, 688, 280, "0.37 0.74 1")

    def shelter(self, x, y, z, hx, hy, material=WOOD, *, cross_doors=False):
        """Through building with a raised floor, wide end doors and a pitched snow roof."""
        box = self.box
        box(x-hx, y-hy, z-32, x+hx, y+hy, z+6, material)
        for u in (x-hx, x+hx-12):
            lights = (y-hy+46, y+hy-46) if hy >= 170 else ()
            for v, w in ((y-hy, y-72), (y+72, y+hy)):
                sash_wall(box, "y", u, v, w, z, 150, material, lights, 24)
            box(u, y-72, z+114, u+12, y+72, z+150, material)
        windows = range(x-hx+64, x+hx-50, 128) if material != "canvas" else ()
        for v in (y-hy, y+hy-12):
            edges = [(x-hx+12,x+hx-12)]
            if cross_doors:
                edges = [(x-hx+12,x-80),(x+80,x+hx-12)]
                box(x-80, v, z+114, x+80, v+12, z+150, material)
            for lo,hi in edges:
                sash_wall(box,"x",v,lo,hi,z,150,material,windows)
        for v, base, delta in ((y-hy, 0, 64), (y, 64, -64)):
            box(x-hx, v, z+150, x+hx, v+hy, z+162+base, material, roof_pitch=delta)
            box(x-hx-16, v, z+162+base, x+hx+16, v+hy, z+172+base,
                SNOW, crossfall=delta)
        for u in (() if cross_doors or (x,y)==(1792,4608) else (x-hx-6, x+hx)):
            box(u, y-12, z+118, u+6, y+12, z+142, "lamp")
        # Whitewashed gable trim, framed sash windows and a stove flue.
        for u in (x-hx-4, x+hx):
            for v in (y-80, y+72):
                box(u, v, z+4, u+4, v+8, z+144, SNOW)
            for v, base, delta in ((y-hy, 0, 64), (y, 64, -64)):
                box(u, v, z+151+base, u+4, v+hy, z+161+base, SNOW, crossfall=delta)
        if material != "canvas":
            for v in (y-hy-5, y+hy):
                for u in windows:
                    if not cross_doors or abs(u-x) >= 124:
                        box(u-39, v, z+53, u+39, v+5, z+56, SNOW)
            u = x+hx-80
            box(u, y+26, z+162, u+36, y+62, z+282, ROCK)
            box(u-4, y+22, z+282, u+40, y+66, z+292, STEEL)
        if cross_doors:
            for u in range(x-448,x+449,128):
                box(u,y-hy+13,z+134,u+10,y+hy-13,z+150,"freight")
        self.light(x, y, z+106)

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
                        self.entities.append(entity(spawn, (x+dx, y+dy, z+34),
                                                    angle=180 if axis else 0, spawnflags=2))
            elif name == "Ticket hall":
                self.shelter(x, y, z, 512, 192, cross_doors=True)
                box(x-hx, -256, z-24, x+hx, -96, z+8, "platform")
                station(self,brush)
                for edge in (x-530,x+512):
                    box(edge,y-80,z-6,edge+18,y+80,z+4,"platform")
                self.entities.append(entity("info_player_start", (x+1088, -152, z+36), angle=180))
                for u in (x-336, x+112):
                    box(u, y-24, z+6, u+224, y+24, z+46, WOOD)
                # Station canopy, luggage trolleys and a clock tower.
                box(x-544, -254, z+148, x+544, -112, z+156, STEEL)
                box(x-546, -253, z+156, x+546, -110, z+164, SNOW)
                for u in (-480, -224, 224, 480):
                    box(x+u-6, -216, z+8, x+u+6, -204, z+148, STEEL)
                    self.light(x+u, -168, z+124, 244)
                box(x-74, y-74, z+190, x+74, y+74, z+344, "coach")
                box(x-86, y-86, z+344, x+86, y+86, z+354, STEEL)
                box(x-90, y-90, z+354, x+90, y+90, z+364, SNOW)
                for v in (y-78, y+74):
                    box(x-38, v, z+248, x+38, v+4, z+324, "lamp")
                    box(x-3, v-3, z+283, x+3, v+7, z+317, STEEL)
                    box(x, v-4, z+283, x+23, v+8, z+289, STEEL)
                for u in (x-78,x+74):
                    box(u,y-38,z+248,u+4,y+38,z+324,"lamp")
                    box(u-3,y-3,z+284,u+7,y+3,z+317,STEEL)
                    box(u-4,y,z+283,u+8,y+24,z+289,STEEL)
                for u in (x-896, x-640, x+640, x+896):
                    self.light(u, -160, z+172, 312)
            elif name == "Siding":
                box(x-256, y+176, z-18, x+256, y+200, z+144, WOOD)
                for u in (x-256, x+232):
                    box(u, y-128, z-18, u+24, y+176, z+144, WOOD)
                box(x-264, y-144, z+144, x+264, y+208, z+160, SNOW)
            elif name == "Water tower":
                for u in (x-80, x+56):
                    for v in (y-80, y+56):
                        box(u, v, z-18, u+24, v+24, z+320, STEEL)
                self.world.append(drum("z",x,y,z+320,192,116,WOOD,24))
                for h in (336, 415, 484):
                    self.world.append(drum("z",x,y,z+h,12,120,STEEL,24))
                for v in (y-76, y+66):
                    box(x-70, v, z+60, x+70, v+10, z+72, STEEL, rise=182)
                    box(x-70, v-1, z+242, x+70, v+11, z+254, STEEL, rise=-182)
                self.world.append(drum("z",x,y,z+512,58,132,SNOW,24,8))
                self.world.append(drum("z",x,y,z+570,12,9,STEEL,12))
            elif name == "Tent camp":
                for dy in (-256, 256):
                    self.shelter(x, y+dy, z, 256, 144, "canvas")
                for u in (x-448, x+384):
                    for v in (y-400, y+160):
                        box(u, v, z-16, u+64, v+240, z+72, WOOD)
            elif name == "West fort":
                self.shelter(x, y, z, 288, 176, ROCK)
            elif name == "Snow shed":
                self.shelter(x, y, z, 320, 160)
            else:
                self.shelter(x, y, z, 144, 112)

    def write(self):
        path = ROOT / "maps/norddal.map"
        path.parent.mkdir(exist_ok=True)
        world = entity("worldspawn", brushes=self.world, message="Norddal",
                       sky="textures/norddal/polar_night", egw_command_map="auto")
        camera = entity("info_player_intermission", (0, -4800, 2500), angles="13 90 0")
        parts = ["// Generated by scripts/greybox.py", world, camera, *self.entities]
        path.write_text("\n".join(parts) + "\n", encoding="utf-8")


if __name__ == "__main__":
    layout = Layout()
    layout.trestle()
    layout.gallery()
    layout.settlement()
    outposts(layout, brush)
    scenario(layout, entity, brush)
    furnish(layout, entity)
    layout.write()
