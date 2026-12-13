"""Build the freestanding winter rail in local Z-up units. Front is +X."""
from math import sin, cos, tau
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
PACK = HERE.parents[1]
sys.path.insert(0, str(PACK.parents[1] / ".agents/skills/etgold-prop-pipeline/scripts"))
import blender_prop_lib as lib
from blender_mesh_kit import Acc


def loft(acc, rings):
    """Closed shell between corresponding horizontal outlines."""
    bm = acc.bm
    rows = [[bm.verts.new(v) for v in row] for row in rings]
    for lower, upper in zip(rows, rows[1:]):
        for i in range(len(lower)):
            bm.faces.new((lower[i-1], lower[i], upper[i], upper[i-1]))
    bm.faces.new(rows[0])
    bm.faces.new(rows[-1])


def overcoat(wool, leather, brass, y, hem, far):
    # Narrow at the belted waist, opening out into pleats towards the hem.
    angles = [tau*i/(6 if far else 12) for i in range(6 if far else 12)]
    rings = [(hem, 5.8, 10.8), (42, 4, 6.4), (57, 4.6, 8), (62, 3, 4)]
    if not far:
        rings.insert(1, (hem+9, 5.2, 9))
    loft(wool, [[(1+(rx + (0.75*cos(6*a) if z < 40 else 0))*cos(a),
                  y+ry*sin(a), z) for a in angles] for z, rx, ry in rings])
    brass.prism((-4,y,64), (1,y,61), 1.4)
    for side in (-1, 1):
        cuff = (3, y+side*10.2, 31 + side)
        elbow = (1.2, y+side*9, 45)
        shoulder = (1, y+side*6, 57)
        if far:
            wool.cyl(cuff, shoulder, 2.8, 3.4, seg=4)
        else:
            wool.cyl(cuff, elbow, 2.7, 3.1, seg=6)
            wool.cyl((1.3, elbow[1], 44), shoulder, 3.2, 3.7, seg=6)
            wool.box((4.9, y+side*2.5, 58), (2.1, 3.7, 8), rot=(-side*24, 0, 0))
            wool.box((5.2, y+side*4.5, 36), (1.2, 5, 1.8), rot=(side*15, 0, 0))
    leather.box((4.9, y, 42), (1.7, 13.5, 2.8))
    if not far:
        wool.cyl((1, y, 59), (1, y, 63), 4.2, 3.5, seg=8)
        brass.box((6, y, 42), (1.2, 3, 3.3))
        for z in (37, 47, 52):
            brass.cyl((4.7,y,z), (6.2,y,z), 0.78, seg=6)


def build(far):
    lib.reset_scene()

    def fabric(key):
        mat = lib.make_original_material(key, HERE / f"textures/{key}.png")
        return Acc(key, mat, units_per_tile=32)

    parts = list(map(fabric, "oak ash navy moss linen rust saddle brass".split()))
    oak, ash, navy, moss, linen, rust, leather, brass = parts

    def board(name, pos, size):
        oak.box(pos, size)
        if not far:
            lib.add_col_box(name, pos, size, surface="wood")

    for i, y in enumerate((-42, 42)):
        board(f"post{i}", (-3, y, 42), (5, 5, 78))
        oak.box((0, y, 1.5), (22, 4.5, 3))
        if not far:
            oak.prism((-4, y, 68), (-5, y*0.77, 76), 2.3)
    board("rail", (-5, 0, 64), (3, 80, 5))
    board("shelf", (0, -11, 76), (16, 57, 2.5))
    board("ski_rest", (-6, 28.5, 76), (4, 22, 2.5))
    board("boots", (0, 0, 8), (18, 79, 2))
    if not far:
        lib.add_col_box("frame", (0, 0, 40), (19, 88, 80), clip=True)
        for y in (-27, -13, 1, 15, 36):
            brass.prism((-4, y, 63), (1, y, 64), 1.2)
            brass.prism((1, y, 63.5), (1.5, y, 68), 1)
    overcoat(navy, leather, brass, -27, 21, far)
    overcoat(moss, leather, brass, 1, 18, far)
    # Scarf with uneven ends and woven contrast bands.
    for j in range(2):
        y, low = -14.6+j*3.5, 28+j*4
        rust.box((5, y, (65+low)/2), (2.4, 3.4, 65-low))
        if not far:
            for z in (low+4, low+7):
                linen.box((6.3, y, z), (0.6, 3.45, 1.4))
    rust.prism((0,-13,65), (5,-13,64), 6, 2.5)
    linen.box((0,-21,80.3), (13,25,6.1), bevel=0 if far else 1.9)
    if not far:
        for y in (-28,-26):
            rust.box((0,y,80.3), (13.3,1,6.5))
    for y in (-30,-23):
        leather.cyl((-2,y,9), (-2,y,18.7), 2.9, 2.5, seg=5)
        leather.box((2,y,11.2), (10,5.6,4.4), bevel=0 if far else 1.3)
        if not far:
            leather.box((1,y,9.5), (12.6,5.9,1))
            brass.box((0.6,y,15), (0.6,2.5,1.3))

    # Paired ash skis with leather toe straps, swept tips and bamboo poles.
    for y in (21, 27):
        loft(ash, [[(x+dx, y+dy, z) for dx, dy in
                    ((-0.7,-w), (-0.7,w), (0.7,w), (0.7,-w))]
                   for z, x, w in ((9,7,2), (73,-3.3,2.45), (80,-1,2), (84,5,0.6))])
        leather.box((3,y,41), (2.6,4.6,11), rot=(0,-9,0))
        if not far:
            brass.box((4,y,45), (1.2,5.3,2.6))
    for y in (32,37):
        ash.prism((6,y,9), (-3.7,y,64), 1.25)
        if not far:
            leather.cyl((-2.2,y,56), (-3.7,y,63), 1.3, seg=5)
            leather.cyl((5.2,y,14), (5.1,y,15), 3.2, seg=7)
    for part in parts:
        part.link()
    suffix = "_lod1" if far else ""
    lib.render_preview_sheet(HERE / f"preview{suffix}.png", panel_size=432,
                             samples=24, show_collision_panel=not far)
    lib.export_glb(PACK / f"src/models/norddal/winter_rack{suffix}.glb",
                   include_collision=not far)


for distant in (False, True):
    build(distant)
