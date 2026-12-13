"""Generate two backface-culled spruce meshes from the Norddal winter palette."""

from math import cos, sin, tau
from pathlib import Path
from random import Random
import sys

import bmesh
from mathutils import Vector

HERE = Path(__file__).resolve().parent
PACK = HERE.parents[1]
sys.path.insert(0, str(PACK.parents[1] / ".agents/skills/etgold-prop-pipeline/scripts"))
import blender_prop_lib as lib


def spray(mesh, origin, direction, length, width, drop, depth):
    # Two ends and a flared diamond cross section, with a low drooping tip.
    v = Vector((-direction.y, direction.x, 0))
    z = Vector((0, 0, 1))
    mid = origin + direction * length * 0.51 - z * drop * 0.33
    root = mesh.verts.new(origin)
    tip = mesh.verts.new(origin + direction * length - z * drop)
    ring = [mesh.verts.new(mid + d) for d in
            (v*width, z*depth, -v*width, -z*depth)]
    for a, b in zip(ring, ring[1:]+ring[:1]):
        mesh.faces.new((root, a, b))
        mesh.faces.new((tip, b, a))


def build(far):
    lib.reset_scene()
    mats = {key:lib.make_original_material(key, HERE / f"textures/{key}.png")
            for key in ("bark", "needles", "snow")}
    lib.add_cylinder("trunk", (0, 0, 234), 10, 492, mats["bark"],
                     segments=6 if far else 10, radius_top=0.8)
    if not far:
        lib.add_col_box("trunk", (0, 0, 125), (13, 13, 274), surface="wood")
    rng = Random(1940)
    leaves, caps = bmesh.new(), bmesh.new()
    tiers = 12 if far else 14
    for i in range(tiers):
        f = i / tiers
        length = 91 * (1-f)**0.78
        count = 5 if far else 6
        for j in range(count):
            a = tau * (j/count + rng.uniform(-0.037, 0.037)) + i * 2.39
            d = Vector((cos(a), sin(a), 0))
            base = Vector((0, 0, 128 + f * 352 + rng.uniform(-8, 8)))
            size = length * rng.uniform(0.75, 1.08)
            scale = 1.24 if far else 1
            spray(leaves, base, d, size, size*0.24*scale, size*0.63, size*0.18*scale)
            if rng.random() < 0.86:
                spray(caps, base + Vector((0,0,size*0.07)), d, size*0.94,
                      size*0.22*scale, size*0.51, size*0.16*scale)
            if not far:
                for sign in (-1, 1):
                    twig = Vector((cos(a+sign*0.55), sin(a+sign*0.55), 0))
                    foot = base + size * (0.43*d - Vector((0,0,0.13)))
                    spray(leaves, foot, twig, size*0.43, size*0.1, size*0.55, size*0.12)
    for bm, name in ((leaves, "needles"), (caps, "snow")):
        bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
        obj = lib._link_mesh_object(name, bm, mats[name], recalc_normals=False)
        lib.apply_box_uv(obj, units_per_tile=72)
    suffix = "_lod1" if far else ""
    lib.render_preview_sheet(HERE / f"preview{suffix}.png", panel_size=320, samples=8,
                             show_collision_panel=not far)
    lib.export_glb(PACK / f"src/models/norddal/spruce{suffix}.glb", include_collision=not far)


for distant in (False, True):
    build(distant)
