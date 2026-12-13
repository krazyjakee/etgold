"""Inline movers, solid scene changes, reinforcements and spatial sounds."""

from terrain import RAIL
from workshop import drum, newspaper, plaque

NOSE = 7040
COACH = 512


def train(layout, entity, brush):
    parts = []

    def b(x, y, z, u, v, h, material="steel", **slope):
        parts.append(brush(NOSE+x, y, RAIL+z, NOSE+u, v, RAIL+h, material, **slope))

    def round_part(axis, x, y, z, length, radius, mat, sides=12, end=None):
        parts.append(drum(axis, NOSE+x, y, RAIL+z, length, radius, mat, sides, end))

    # Ofoten 19/28 family proportions. The client turns the wheel faces and
    # coupling rods under the footplate from committed mover displacement.
    b(32,-20,30,752,20,62,"soot")
    b(26,-53,62,475,53,69,"iron")
    b(24,-58,32,36,58,55,"red")
    # Sloping frame down to the buffer beam and a central draw hook.
    b(27,-48,54,53,48,63,"iron")
    b(5,-6,34,24,6,44,"steel")
    b(3,-5,41,9,5,49,"iron")
    for y in (-50,-24,20,46):
        round_part("x",21,y,37,3,2,"iron",8)
    for y in (-37,37):
        round_part("x",6,y,43,18,6,"iron")
        round_part("x",0,y,43,6,10,"steel")
    round_part("x",52,0,115,350,42,"iron",24)
    for x in (53,118,179,249,325,385):
        round_part("x",x,0,115,5,44,"steel",24)
    round_part("x",44,0,115,8,40,"soot",24)
    round_part("x",39,0,115,5,35,"steel",24)
    round_part("x",33,0,115,6,32,"iron",24)
    round_part("x",27,0,115,6,6,"brass")
    for y in (-21,17):
        b(29,y,103,33,y+4,127,"steel")
    # Round lamp on its own bracket above the smokebox door.
    b(26,-5,143,50,5,160,"steel")
    round_part("x",12,0,157,17,13,"steel",16)
    round_part("x",9,0,157,3,12,"brass",16)
    round_part("x",7,0,157,2,10,"lamp",16)
    for x, r, h in ((76,14,188),(144,20,180),(239,17,176)):
        round_part("z",x,0,147,11,r+6,"steel",16,r)
        round_part("z",x,0,158,h-158,r,"iron",16)
        if x == 76:
            round_part("z",x,0,h-4,6,r,"steel",16,r+5)
        else:
            round_part("z",x,0,h,6,r,"iron",16,r-5)
    for sign in (-1,1):
        for z in (79,126):
            round_part("x",55,sign*46,z,342,2,"brass",8)
            for x in (68,157,236,319,380):
                round_part("y",x,min(sign*19,sign*48),z,29,2,"steel",8)
        round_part("x",99,sign*40,46,47,20,"steel",16)
        round_part("x",95,sign*40,46,4,19,"iron",16)
        round_part("x",146,sign*40,44,43,4,"iron",8)
        y = sign*53
        b(394,y-3,69,471,y+3,117,"coach")
        b(394,y-3,117,471,y+3,123,"steel")
        b(394,y-3,154,471,y+3,161,"steel")
        for x,u in ((394,400),(429,434),(463,471)):
            b(x,y-3,123,u,y+3,154,"steel")
        for x in (400,434):
            b(x,y-1,123,x+29,y+1,154,"pane")
        parts.append(plaque(brush,NOSE+432,sign*58,RAIL+94,
                            "S" if sign<0 else "N",52,16,"railway"))
    b(399,-50,69,466,50,76,"timber")
    b(438,14,76,456,43,104,"saddle")
    b(400,-37,78,410,37,109,"iron")
    round_part("z",435,0,147,10,7,"lamp")
    round_part("z",435,0,157,4,9,"brass")
    # Narrow forward lookout panes clear the boiler on either side. The
    # rear panes let the lamp pick out the cab fittings above the tender.
    for x in (392,466):
        b(x,-50,69,x+7,50,128,"iron")
        b(x,-50,153,x+7,50,161,"iron")
        for y,v in ((-50,-46),(-28,28),(46,50)):
            b(x,y,128,x+7,v,153,"iron")
        for y in (-46,28):
            b(x+2,y,128,x+4,y+18,153,"pane")
    for y in (-18,18):
        round_part("x",409,y,109,5,8,"brass",12)
        round_part("x",414,y,109,2,6,"drift",12)
        b(416,y-1,107,418,y+1,114,"soot")
    b(410,-20,81,412,20,101,"steel")
    b(412,-13,85,414,13,95,"lamp")
    for y,h,slope in ((-62,159,12),(-24,171,0),(24,171,-12)):
        b(381,y,h,499,y+(48 if y==-24 else 38),h+6,"steel",crossfall=slope)
    # High-sided riveted tender with coal showing above the rim.
    b(490,-51,48,749,51,55,"steel")
    b(495,-48,55,744,48,112,"iron")
    b(492,-51,112,747,51,117,"steel")
    for y in (-51,48):
        for x in range(500,744,40):
            b(x,y,56,x+4,y+3,111,"steel")
    for i in range(10):
        for j in range(3):
            x = 513+i*24+(j%2)*6
            round_part("y",x,-41+j*27,112,28,11+(i*13+j*7)%12,"ballast",7)
    for x in (503,558,648,707):
        b(x,-40,35,x+17,40,48,"steel")
    for y in (-41,36):
        b(501,y,26,578,y+5,35,"iron")
        b(649,y,26,726,y+5,35,"iron")

    # The 16 u threshold is below the movement step limit on both sides.
    b(768, -68, 8, 2304, 68, 16, "timber")
    b(768, -68, 16, 778, 68, 122, "coach")
    b(2294, -68, 16, 2304, 68, 62, "coach")
    b(2294, -68, 98, 2304, 68, 122, "coach")
    for y,v in ((-68,-56),(-28,28),(56,68)):
        b(2294,y,62,2304,v,98,"coach")
    b(2304, -14, 70, 2310, 14, 98, "steel")
    b(2310, -10, 74, 2314, 10, 94, "lamp")
    for v in (-56, 28):
        b(2298, v, 62, 2300, v+28, 98, "pane")
        b(2296, v+12, 60, 2302, v+16, 100, "steel")
    for car in range(3):
        x = 768 + car * COACH
        for y in (-68, 60):
            for u in (x+8, x+404):
                b(u, y, 104, u+100, y+8, 122, "coach")
            b(x+108, y, 16, x+404, y+8, 56, "coach")
            b(x+108, y, 96, x+404, y+8, 122, "coach")
            for u in range(x+108, x+397, 72):
                b(u, y, 56, u+8, y+8, 96, "coach")
        for y in (-71,68):
            b(x+7,y,10,x+505,y+3,17,"iron")
            # Entry steps stay below the existing walkable threshold.
            for u in (x+26,x+415):
                b(u,-76 if y<0 else 71,8,u+71,-71 if y<0 else 76,12,"steel")
        for y in (-70, 68):
            b(x+110, y, 49, x+402, y+2, 53, "brass")
            b(x+110, y, 99, x+402, y+2, 103, "timber")
            for u in range(x+118, x+397, 72):
                b(u, y, 54, u+60, y+2, 59, "drift")
                b(u, y, 88, u+60, y+2, 95, "timber")
            sign = -1 if y < 0 else 1
            parts.append(plaque(brush,NOSE+x+256,sign*71,RAIL+33,
                                "S" if sign<0 else "N",120,23,"coach_class"))
            for u in (x+114,x+398):
                round_part("z",u,sign*73,37,52,2,"brass",8)
                for h in (38,87):
                    round_part("y",u,-74 if sign<0 else 66,h,8,2,"brass",8)
        for u in (x+6,x+356):
            for v,h,d in ((-70,132,6),(-30,138,0),(30,138,-6)):
                b(u,v,132,u+150,v+(60 if v==-30 else 40),h+3,"drift",roof_pitch=d)
        if car == 1:
            b(x+156,-70,132,x+356,70,140,"drift")
        else:
            for v in (-70,42):
                b(x+156,v,132,x+356,v+28,136,"drift")
        # Wall seats and brass trim keep the central aisle and vestibules clear.
        for u in ((x+120,) if car == 1 else (x+120, x+280)):
            b(u, 35, 16, u+74, 59, 36, "timber")
            b(u, 53, 36, u+74, 59, 54, "red")
        # The luggage travels with the coach. Keep the doors, roof wells and
        # aisle unobstructed, including the space above standing passengers.
        b(x+119,39,98,x+199,60,101,"freight")
        for u in (x+122,x+192):
            b(u,44,101,u+3,47,122,"brass")
        case = x+133+car*5
        b(case,41,101,case+42,58,116,("saddle","canvas","navy")[car])
        for u in (case+6,case+33):
            b(u,40,102,u+3,59,117,"iron")
        b(case+14,39,108,case+28,41,111,"brass")
        if car == 1:
            parts.append(newspaper(brush,NOSE+x+132,35,RAIL+36,18))
            b(x+328,31,34,x+361,58,38,"navy")
            b(x+331,33,38,x+360,57,42,"linen")
        else:
            b(x+289,36,36,x+330,53,40,"canvas")
            b(x+295,36,40,x+327,53,44,"rust")
        for u in (x+12, x+492):
            for y in (-68, 44):
                b(u, y, 16, u+8, y+24, 104, "coach")
        if car == 1:
            b(x, -71, 122, x+512, 71, 132, "steel")
            for u, y in ((x+156, -60), (x+316, 28)):
                b(u, y, 16, u+8, y+32, 122, "timber")
                b(u+8, y, 16, u+56, y+32, 34, "timber")
        else:
            # Open roof wells and a raised step at the outboard edge of each end car.
            for u in (x, x+352):
                b(u, -71, 122, u+160, 71, 132)
            b(x+160, -71, 122, x+352, -42, 132)
            b(x+160, 42, 122, x+352, 71, 132)
            for i in range(3):
                b(x+160+24*i, -60, 16, x+184+24*i, -22, 28+i*12, "timber")
            b(x+232, -60, 16, x+336, -22, 64, "timber")
            layout.entities.append(entity("misc_mg42", (NOSE+x+284, -36, RAIL+88),
                                          model="models/multiplayer/mg42/mg42.md3",
                                          angle=270, spawnflags=2, harc=75, varc=12))
        for u in (x+64, x+128, x+384, x+438):
            round_part("z",u,0,114,8,10,"lamp")
            round_part("z",u,0,112,2,12,"brass")
    layout.entities.append(entity("func_door", (NOSE, 0, RAIL), parts, targetname="norddal_train",
                                  angle=180, dmg=0, speed=90, wait=-1, locked=1))


def scenario(layout, entity, brush):
    train(layout, entity, brush)
    box = layout.box
    # The west gallery extends over the entire consist after its run-out.
    for y in (-208, 176):
        box(-6912, y, RAIL-32, -3376, y+32, RAIL+244, "granite")
    box(-6912, -208, RAIL+244, -3376, 208, RAIL+288, "granite")
    box(-6912, -216, RAIL+288, -3376, 216, RAIL+308, "drift")
    for u in range(-6576, -3375, 400):
        for y in (-176, 156):
            box(u, y, RAIL-4, u+24, y+20, RAIL+244, "steel")
        box(u, -156, RAIL+220, u+24, 156, RAIL+244, "steel")
    # Cellar beneath the station opens to the cut in the south bank.
    box(7808, -896, 1544, 8576, -256, 1576, "granite")
    box(7808, -272, 1576, 8576, -256, 1704, "granite")
    for u in (7808, 8560):
        box(u, -896, 1576, u+16, -272, 1704, "granite")
    box(7808, -896, 1704, 8576, -256, 1720, "timber")
    layout.entities.append(entity("func_terrain_cutout", brushes=[
        brush(7810, -894, 1572, 8574, -834, 1710, "trigger")]))
    box(7808, -896, 1720, 8576, -832, 1800, "granite")
    layout.light(8192, -576, 1672)
    # The cold log pile is solid before ignition too.
    for i in range(4):
        for d in (-42, -14, 14, 42):
            if i % 2:
                box(4352+d-11, -4160, 576+16*i, 4352+d+11, -4032, 592+16*i, "timber")
            else:
                box(4288, -4107+d, 576+16*i, 4416, -4085+d, 592+16*i, "timber")
    # Start-invisible solids are linked by the server together with the visual change.
    for name, pieces in (
        ("drift", [brush(3648, 3872, 660, 4448, 4432, 1580, "drift"),
                   brush(4392, 2980, 956, 4832, 3992, 1710, "drift", roof_pitch=-180),
                   brush(4832, 3704, 1056, 5184, 3992, 1581, "drift", rise=-200)]),
        ("bell", [brush(-10, -76, 1500, 10, -67, 1520, "lamp")]),
    ):
        layout.entities.append(entity("func_static", (0, 0, 0), pieces, spawnflags=1,
                                      targetname="nd_"+name))
    # The index in this list is the one-based setspawnpt number in the game.
    starts = [
        ("Woodshed", 11264, -1024, 1890, "red"), ("Barracks", -6144, 1024, 1698, "blue"),
        ("Baggage yard", 9088, -624, 1820, "red"), ("Siding", 6464, 320, 1820, "red"),
        ("Station cellar", 8192, -576, 1604, "blue"), ("South camp", 4352, -4096, 610, "blue"),
    ]
    for i, (name, x, y, z, team) in enumerate(starts, 1):
        layout.entities.append(entity("team_WOLF_objective", (x, y, z), description=name,
                                      spawnflags=1 if team=="red" else 2))
        if i <= 2:
            continue
        for dx in range(-175, 176, 70):
            for dy in (-90, -30, 30, 90):
                if i == 6:
                    dy = (256 if dy > 0 else -256) + (abs(dy)-60)
                layout.entities.append(entity("team_CTF_"+team+"spawn", (x+dx, y+dy, z),
                                              angle=180 if team=="red" else 0, spawnflags=2,
                                              targetname=f"nd_group_{i}"))
    for name, pos in (("Ticket hall", (8192,-448,1856)), ("Bridge office", (0,0,1460)),
                      ("Telegraph", (1792,4608,576)), ("Lookout", (4864,5760,2368)),
                      ("Camp", (4352,-4096,640))):
        layout.entities.append(entity("misc_commandmap_marker", pos, message=name, shortname=name))
    for cue, pos, flags, volume in (
        ("steam", (7144,0,1824), 1, 118), ("clock", (8192,-448,1900), 1, 68),
        ("wind", (0,0,1752), 1, 116), ("wind", (4850,5744,2450), 1, 92),
        ("wheels", (7680,0,1848), 2, 210), ("key", (1792,4608,576), 1, 120),
        ("bell", (0,0,1488), 2|4|32, 200), ("fire", (4352,-4096,654), 2, 200),
        ("rumble", (3904,4150,1632), 4|32, 230), ("fall", (0,0,1600), 4|32, 255),
        ("whistle", (-3500,0,1872), 4|32, 240), ("ice", (3328,-1600,656), 1, 110),
        ("station", (8192,-448,1872), 4|32, 190), ("delivery", (0,0,1472), 4|32, 170),
        ("order", (1792,4608,576), 4|32, 180),
    ):
        layout.entities.append(entity("target_speaker", pos, targetname="nd_"+cue,
            noise=f"sound/norddal/{cue}.wav", spawnflags=flags, volume=volume, radius=1800))
