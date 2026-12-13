"""Railway furniture and the signs of a night shift, in map units."""
from workshop import drum, newspaper, plaque
from terrain import RAIL


def lantern(layout, x, y, z, size=1):
    """Base at z. Tin oil lantern, glass chimney and a turned shade."""
    for bottom, h, r, end, mat in (
        (0,3,11,9,"steel"), (3,4,8,7,"brass"), (7,15,7,9,"lamp"),
        (22,5,15,6,"steel"), (27,4,6,5,"iron"), (31,2,6,4,"drift"),
    ):
        layout.world.append(drum("z",x,y,z+bottom*size,h*size,r*size,mat,12,end*size))
    for d in (-1,1):
        u = x+9*d*size
        layout.box(u-1,y-1,z+2*size,u+1,y+1,z+23*size,"steel")


def trunk(layout, x, y, z, w=48, d=24, h=26, colour="saddle"):
    b = layout.box
    b(x,y,z,x+w,y+d,z+h,colour)
    for delta in (7,w-10):
        b(x+delta,y-1.5,z+1,x+delta+3,y+d+1.5,z+h+1.5,"iron")
    b(x+3,y-2,z+h-7,x+w-3,y,z+h-5,"brass")
    b(x+w/2-8,y+6,z+h,x+w/2+8,y+10,z+h+4,"steel")


def cask(layout, x,y,z):
    for offset, height, r, r2, mat in (
        (0,26,19,22,"freight"), (26,26,22,19,"freight"),
        (4,4,21,21,"steel"), (24,4,23,23,"steel"), (44,4,21,21,"steel"),
        (52,2,20,18,"drift"),
    ):
        layout.world.append(drum("z",x,y,z+offset,height,r,mat,12,r2))


def bench(layout,x,y,z):
    b = layout.box
    for u in (x+5,x+100):
        b(u,y,z,u+6,y+26,z+19,"iron")
        b(u,y,z+19,u+6,y+5,z+52,"iron")
    for i in range(3):
        b(x,y+5+i*8,z+19,x+116,y+12+i*8,z+23,"freight")
        b(x,y+5,z+30+i*8,x+116,y+9,z+37+i*8,"timber")


def desk(layout,x,y,z):
    """Shift ledger, loose slips, a receiver and lamp on the work surface."""
    b = layout.box
    b(x,y,z,x+94,y+32,z+32,"timber")
    b(x-2,y-1,z+32,x+96,y+33,z+36,"freight")
    b(x+6,y+8,z+36,x+30,y+24,z+40,"saddle")
    b(x+9,y+7,z+40,x+26,y+21,z+41,"drift")
    b(x+37,y+7,z+36,x+65,y+24,z+40,"soot")
    for u in (x+43,x+58):
        layout.world.append(drum("y",u,y+8,z+47,8,7,"brass"))
    b(x+39,y+21,z+40,x+62,y+23,z+44,"iron")
    lantern(layout,x+81,y+14,z+36,0.66)


def station(layout,brush):
    z = RAIL
    b = layout.box
    def sign(x,y,h,side,w,d,name):
        layout.world.append(plaque(brush,x,y,z+h,side,w,d,name))

    # A low loading apron with old footprints in the snow.
    for x in (7180,8728):
        b(x,-490,z-6,x+480,-348,z+2,"platform")
    # Station boards above the end doors. The waiting room faces the railway.
    for x,side in ((7674,"W"),(8710,"E")):
        sign(x,-448,144,side,208,40,"station")
    sign(8192,-247,128,"N",144,26,"tickets")
    sign(7976,-275,126,"S",116,26,"route")
    sign(8407,-275,126,"S",104,26,"post")
    sign(8192,-645,133,"S",180,30,"station")
    sign(8192,-623,125,"N",164,28,"tickets")
    for x in (7780,8604):
        layout.world.append(drum("z",x,-562,z+96,17,10,"lamp",12,8))
        layout.world.append(drum("z",x,-562,z+113,6,16,"brass",12,6))
        layout.world.append(drum("z",x,-562,z+119,31,2,"iron",8))
    for x in (7980,8404):
        layout.world.append(drum("z",x,-448,z+116,16,12,"lamp",12,9))
        layout.world.append(drum("z",x,-448,z+132,6,19,"steel",12,6))
        layout.world.append(drum("z",x,-448,z+138,12,2,"brass",8))
    for u in (7720,8400):
        bench(layout,u,-622,z+6)
        bench(layout,u,-246,z+8)
    trunk(layout,7740,-236,z+31)
    trunk(layout,8444,-612,z+29,42,19,31,"coach")
    desk(layout,7728,-312,z+6)
    layout.world.append(newspaper(brush,7734,-612,z+29,19))
    # Clerks' counters with ticket grilles, ledger piles and posting slots.
    for x in (7856,8304):
        b(x-3,-475,z+46,x+227,-421,z+51,"freight")
        for off in (8,64,152,208):
            b(x+off,-471,z+51,x+off+4,-467,z+108,"brass")
        b(x,-473,z+108,x+224,-465,z+115,"timber")
        b(x+81,-471,z+51,x+140,-467,z+56,"brass")
        b(x+12,-457,z+51,x+44,-433,z+55,"coach")
        b(x+16,-455,z+55,x+47,-436,z+58,"drift")
        lantern(layout,x+187,-448,z+51,0.8)
    # Slatted baggage cart parked parallel to the station wall.
    for x,y in ((7480,-396),(8816,-380)):
        for u in (x+14,x+93):
            for v in (y-6,y+49):
                layout.world.append(drum("y",u,v,z+13,7,14,"steel"))
                layout.world.append(drum("y",u,v-1,z+13,9,6,"brass"))
        b(x,y,z+20,x+108,y+50,z+27,"freight")
        for v in (y+4,y+41):
            b(x-41,v,z+38,x+4,v+5,z+43,"iron",rise=-18)
        trunk(layout,x+3,y+7,z+27,48,36,37)
        trunk(layout,x+56,y+4,z+27,48,39,28,"canvas")
        trunk(layout,x+23,y+10,z+64,42,28,22,"coach")
    for x,y in ((7450,-338),(7504,-330),(8900,-322),(8960,-385),(9012,-370),
                (7048,-239),(7096,-233),(7168,-232),(9276,-228)):
        cask(layout,x,y,z+(8 if y>-256 else 0))
    for x in (7200,9112):
        bench(layout,x,-246,z+8)
        trunk(layout,x+11,-236,z+31,50,24,29,"canvas")
    # Narrow, repeated canopy ribs and diagonal braces.
    for x in range(7664,8730,64):
        b(x,-251,z+139,x+6,-113,z+148,"timber")
    # Short and long icicles at the breaks in the canopy drip edge.
    for i in range(14):
        x = 7665+i*78
        for j in range(1+(i*11)%4):
            length = 7+(i*13+j*5)%19
            layout.world.append(drum("z",x+j*7,-111,z+152-length,length,0.6,"drift",6,3))
    for x in (7712,7968,8416,8672):
        for start,rise in ((x-53,-40),(x+6,40)):
            b(start,-215,z+(140 if rise<0 else 100),
              start+47,-205,z+(146 if rise<0 else 106),"timber",rise=rise)
        lantern(layout,x,-168,z+107)
        b(x-1,-169,z+140,x+1,-167,z+148,"steel")
    # A waiting parcel and folded newspapers left in the lee of the porch.
    trunk(layout,8560,-243,z+8,68,29,42,"canvas")
    b(8564,-237,z+50,8587,-219,z+52,"drift")
    layout.world.append(newspaper(brush,8569,-239,z+52,18))
    for x in (7296,7552,8832,9088):
        layout.world.append(drum("z",x,-208,z+8,23,11,"steel",12,7))
        layout.world.append(drum("z",x,-208,z+31,125,5,"iron",12,3.5))
        layout.world.append(drum("z",x,-208,z+156,7,7,"brass"))
        lantern(layout,x,-208,z+163,1.5)
    # Short loading fence, with gaps for baggage-yard access.
    for x in (7056,8848):
        for i in range(4):
            b(x+i*133,-827,z-8,x+i*133+10,-817,z+58,"timber")
        for h in (21,45):
            b(x,-817,z+h,x+409,-811,z+h+8,"freight")
    # Unpowered contact line masts along the approach. Keep train roofs clear.
    poles = (3216,4144,5200,6240,6960,7776,8592,9408)
    for x in poles:
        y = 160
        b(x-10,y-10,z-16,x+10,y+10,z+34,"granite")
        b(x-5,y-5,z+34,x+5,y+5,z+308,"iron")
        b(x-4,-36,z+268,x+4,y+7,z+275,"steel")
        b(x-3,58,z+268,x+3,155,z+274,"iron",crossfall=-62)
        for v in (-16,34):
            layout.world.append(drum("z",x,v,z+275,15,4,"steel",8))
            for n in range(3):
                layout.world.append(drum("z",x,v,z+277+n*5,3,8,"drift",8))
    for x,u in zip(poles,poles[1:]):
        b(x,-1,z+257,u,1,z+259,"soot")
        b(x,33,z+290,(x+u)//2,35,z+292,"steel",rise=-18)
        b((x+u)//2,33,z+272,u,35,z+274,"steel",rise=18)
        b(x-1,-1,z+259,x+1,1,z+268,"iron")


def outposts(layout,brush):
    # Dispatch office furniture moves with the falling centre bay (see trestle).
    for x,y,z in ((1792,4608,512),(4096,-768,1664),(4864,5760,2304)):
        desk(layout,x-104,y+58,z+6)
        bench(layout,x-102,y-94,z+6)
    layout.world.append(plaque(brush,1642,4608,663,"W",168,36,"telegraph"))
    layout.world.append(plaque(brush,1942,4608,663,"E",168,36,"telegraph"))
    layout.world.append(plaque(brush,6464,173,1940,"S",144,27,"freight_office"))
    for x,y,z in ((11264,-1024,1856),(-6144,1024,1664)):
        for dx in (-296,-148,70):
            bench(layout,x+dx,y-210,z+6)
        desk(layout,x+94,y+176,z+6)
        trunk(layout,x-322,y+172,z+6,72,42,38)
        for dx in (-304,-244,-184):
            cask(layout,x+dx,y-292,z)
    for y in (-4352,-3840):
        lantern(layout,4077,y+108,576,1.3)
        trunk(layout,4160,y+85,582,66,34,40,"canvas")
        trunk(layout,4432,y-119,582,78,30,32,"saddle")
    # Paired stacks of cordwood on the lee side of the clearing.
    for x in (3912,4788):
        for tier in range(4):
            for i in range(5-tier):
                layout.world.append(drum("y",x+22*i+tier*11,-4180,586+18*tier,152,11,"freight"))

