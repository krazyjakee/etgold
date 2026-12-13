"""Generate Norddal's 1940 railway Morse telegraph apparatus GLB (+ LOD1).

Coordinate convention (id Tech 3 Z-up):
- Origin (0, 0, 0) at bottom center of brass feet, resting flush on the desk surface.
- Front faces +X (toward operator). Operator's right hand is +Y (Morse straight key),
  operator's left hand is -Y (galvanometer, knife switch, porcelain wire insulators).
- Footprint: ~22 u deep (X) x 42 u wide (Y) x 30 u tall (Z).
"""

from math import cos, pi, radians, sin, tau
from pathlib import Path
import sys

import bmesh
from mathutils import Matrix, Vector

HERE = Path(__file__).resolve().parent
PACK = HERE.parents[1]
OUT_MODELS = PACK / "src/models/norddal"
TEX_DIR = HERE / "textures"
sys.path.insert(0, str(PACK.parents[1] / ".agents/skills/etgold-prop-pipeline/scripts"))
import blender_prop_lib as lib


def make_mats():
    mahogany = lib.make_original_material("mahogany", TEX_DIR / "mahogany.png", roughness=0.46, metallic=0.0)
    brass = lib.make_original_material("aged_brass", TEX_DIR / "aged_brass.png", roughness=0.38, metallic=0.82)
    iron = lib.make_original_material("cast_iron", TEX_DIR / "cast_iron.png", roughness=0.60, metallic=0.65)
    copper = lib.make_original_material("copper_coil", TEX_DIR / "copper_coil.png", roughness=0.34, metallic=0.84)
    bakelite = lib.make_original_material("bakelite", TEX_DIR / "bakelite.png", roughness=0.26, metallic=0.05)
    porcelain = lib.make_original_material("porcelain", TEX_DIR / "porcelain.png", roughness=0.22, metallic=0.0)
    paper = lib.make_original_material("paper_tape", TEX_DIR / "paper_tape.png", roughness=0.86, metallic=0.0)
    paper_roll = lib.make_original_material("paper_roll", TEX_DIR / "paper_roll.png", roughness=0.86, metallic=0.0)
    dial = lib.make_original_material("galvo_dial", TEX_DIR / "galvo_dial.png", roughness=0.40, metallic=0.0)

    # Give the enamel galvanometer face a gentle warm legibility glow in the dim hut.
    bsdf = dial.node_tree.nodes.get("Principled BSDF")
    tex = next((n for n in dial.node_tree.nodes if n.type == "TEX_IMAGE"), None)
    if bsdf is not None:
        if tex is not None and "Emission Color" in bsdf.inputs:
            dial.node_tree.links.new(tex.outputs["Color"], bsdf.inputs["Emission Color"])
        if "Emission Strength" in bsdf.inputs:
            bsdf.inputs["Emission Strength"].default_value = 0.55

    return {
        "mahogany": mahogany,
        "brass": brass,
        "iron": iron,
        "copper": copper,
        "bakelite": bakelite,
        "porcelain": porcelain,
        "paper": paper,
        "paper_roll": paper_roll,
        "dial": dial,
    }


def add_box(name, center, size, mat, rot_euler=(0.0, 0.0, 0.0), uv_scale=24.0):
    bm = bmesh.new()
    sx, sy, sz = size
    bmesh.ops.create_cube(bm, size=1.0)
    mat_scale = Matrix.Diagonal((sx, sy, sz, 1.0))
    mat_rot = Matrix.Rotation(rot_euler[2], 4, "Z") @ Matrix.Rotation(rot_euler[1], 4, "Y") @ Matrix.Rotation(rot_euler[0], 4, "X")
    mat_tr = Matrix.Translation(Vector(center))
    bmesh.ops.transform(bm, matrix=mat_tr @ mat_rot @ mat_scale, verts=bm.verts)
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    obj = lib._link_mesh_object(name, bm, mat, recalc_normals=False)
    lib.apply_box_uv(obj, units_per_tile=uv_scale)
    return obj


def add_bevel_box(name, center, size, bevel, mat, uv_scale=24.0):
    bm = bmesh.new()
    sx, sy, sz = size
    bmesh.ops.create_cube(bm, size=1.0)
    bmesh.ops.scale(bm, vec=(sx, sy, sz), verts=bm.verts)
    if bevel > 1e-4:
        bmesh.ops.bevel(
            bm,
            geom=list(bm.edges),
            offset=bevel,
            offset_type="OFFSET",
            segments=1,
            profile=0.5,
            affect="EDGES",
        )
    bmesh.ops.translate(bm, vec=Vector(center), verts=bm.verts)
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    obj = lib._link_mesh_object(name, bm, mat, recalc_normals=False)
    lib.apply_box_uv(obj, units_per_tile=uv_scale)
    return obj


def add_lathe(name, profile, mat, axis="z", segs=16, center=(0, 0, 0), rot_euler=(0.0, 0.0, 0.0), uv_scale=24.0):
    """Revolve [(r, h), ...] around local Z, then orient to axis ('x','y','z') & transform."""
    bm = bmesh.new()
    rings = []
    for r, h in profile:
        if r <= 1e-4:
            rings.append([bm.verts.new((0.0, 0.0, h))])
        else:
            ring = []
            for i in range(segs):
                a = i * tau / segs
                ring.append(bm.verts.new((r * cos(a), r * sin(a), h)))
            rings.append(ring)
    for a, b in zip(rings, rings[1:]):
        if len(a) == 1 and len(b) > 1:
            for i in range(segs):
                bm.faces.new((a[0], b[(i + 1) % segs], b[i]))
        elif len(a) > 1 and len(b) == 1:
            for i in range(segs):
                bm.faces.new((a[i], a[(i + 1) % segs], b[0]))
        elif len(a) > 1 and len(b) > 1:
            for i in range(segs):
                ni = (i + 1) % segs
                bm.faces.new((a[i], a[ni], b[ni], b[i]))
    if axis == "x":
        axis_m = Matrix.Rotation(pi * 0.5, 4, "Y")
    elif axis == "y":
        axis_m = Matrix.Rotation(-pi * 0.5, 4, "X")
    else:
        axis_m = Matrix.Identity(4)
    rot_m = (
        Matrix.Rotation(rot_euler[2], 4, "Z")
        @ Matrix.Rotation(rot_euler[1], 4, "Y")
        @ Matrix.Rotation(rot_euler[0], 4, "X")
    )
    bmesh.ops.transform(bm, matrix=Matrix.Translation(Vector(center)) @ rot_m @ axis_m, verts=bm.verts)
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    obj = lib._link_mesh_object(name, bm, mat, recalc_normals=False)
    lib.apply_box_uv(obj, units_per_tile=uv_scale)
    return obj


def add_cylinder_uv_z(name, radius, height, center, mat, segs=20):
    """Cylinder along Z with clean cylindrical wrap UVs (ideal for copper wire coils)."""
    bm = bmesh.new()
    uv = bm.loops.layers.uv.new("UVMap")
    cx, cy, cz = center
    b_ring = []
    t_ring = []
    for i in range(segs):
        a = i * tau / segs
        x = cx + radius * cos(a)
        y = cy + radius * sin(a)
        b_ring.append(bm.verts.new((x, y, cz)))
        t_ring.append(bm.verts.new((x, y, cz + height)))
    for i in range(segs):
        ni = (i + 1) % segs
        f = bm.faces.new((b_ring[i], b_ring[ni], t_ring[ni], t_ring[i]))
        u0 = i / segs
        u1 = (i + 1) / segs
        for loop, uv_co in zip(f.loops, ((u0, 0.0), (u1, 0.0), (u1, 1.0), (u0, 1.0))):
            loop[uv].uv = uv_co
    # Cap ends
    f_bot = bm.faces.new(list(reversed(b_ring)))
    f_top = bm.faces.new(t_ring)
    for f in (f_bot, f_top):
        for loop in f.loops:
            loop[uv].uv = (0.5, 0.5)
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    return lib._link_mesh_object(name, bm, mat, recalc_normals=False)


def add_tube_along(name, pts, radius, mat, segs=8, uv_scale=16.0):
    """Sweep a closed circular tube along a 3D polyline."""
    bm = bmesh.new()
    rings = []
    for idx, p in enumerate(pts):
        p = Vector(p)
        if idx == 0:
            t = (Vector(pts[1]) - p).normalized()
        elif idx == len(pts) - 1:
            t = (p - Vector(pts[-2])).normalized()
        else:
            t = (Vector(pts[idx + 1]) - Vector(pts[idx - 1])).normalized()
        ref = Vector((0.0, 0.0, 1.0)) if abs(t.z) < 0.9 else Vector((1.0, 0.0, 0.0))
        u = t.cross(ref).normalized()
        v = t.cross(u).normalized()
        ring = []
        for k in range(segs):
            a = k * tau / segs
            ring.append(bm.verts.new(p + (u * cos(a) + v * sin(a)) * radius))
        rings.append(ring)
    for r0, r1 in zip(rings, rings[1:]):
        for k in range(segs):
            nk = (k + 1) % segs
            bm.faces.new((r0[k], r0[nk], r1[nk], r1[k]))
    bm.faces.new(list(reversed(rings[0])))
    bm.faces.new(rings[-1])
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    obj = lib._link_mesh_object(name, bm, mat, recalc_normals=False)
    lib.apply_box_uv(obj, units_per_tile=uv_scale)
    return obj


def add_ribbon(name, pts, width, thickness, mat):
    """Thin solid ticker-tape ribbon along 3D path (pts in Y-Z plane at X=const or general 3D)."""
    bm = bmesh.new()
    uv = bm.loops.layers.uv.new("UVMap")
    # Ribbon width lies along X (matching the vertical paper spool axis X).
    hw = width * 0.5
    ht = thickness * 0.5
    rings = []
    lengths = [0.0]
    for i in range(1, len(pts)):
        lengths.append(lengths[-1] + (Vector(pts[i]) - Vector(pts[i - 1])).length)
    total_len = max(lengths[-1], 1e-4)

    for idx, p in enumerate(pts):
        p = Vector(p)
        if idx == 0:
            t = (Vector(pts[1]) - p).normalized()
        elif idx == len(pts) - 1:
            t = (p - Vector(pts[-2])).normalized()
        else:
            t = (Vector(pts[idx + 1]) - Vector(pts[idx - 1])).normalized()
        side = Vector((1.0, 0.0, 0.0))
        norm = side.cross(t).normalized()
        v0 = bm.verts.new(p - side * hw - norm * ht)
        v1 = bm.verts.new(p + side * hw - norm * ht)
        v2 = bm.verts.new(p + side * hw + norm * ht)
        v3 = bm.verts.new(p - side * hw + norm * ht)
        rings.append((v0, v1, v2, v3))

    for i in range(len(rings) - 1):
        r0, r1 = rings[i], rings[i + 1]
        u0 = lengths[i] / 12.0
        u1 = lengths[i + 1] / 12.0
        for j in range(4):
            nj = (j + 1) % 4
            f = bm.faces.new((r0[j], r0[nj], r1[nj], r1[j]))
            v_a = 0.0 if j in (0, 2) else 1.0
            v_b = 1.0 if j in (0, 2) else 0.0
            for loop, uv_co in zip(f.loops, ((u0, v_a), (u0, v_b), (u1, v_b), (u1, v_a))):
                loop[uv].uv = uv_co
    bm.faces.new(list(reversed(rings[0])))
    bm.faces.new(rings[-1])
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    return lib._link_mesh_object(name, bm, mat, recalc_normals=False)


def add_galvo_dial(name, center, radius, tilt_deg, mat, segs=24):
    """Circular planar UV-mapped dial tilted backward around Y so its face aims +X/+Z toward operator."""
    bm = bmesh.new()
    uv = bm.loops.layers.uv.new("UVMap")
    # Start facing +X at origin, then rotate around Y by -tilt_deg (tilts +X face upward toward +Z).
    rot = Matrix.Rotation(radians(-tilt_deg), 4, "Y")
    tr = Matrix.Translation(Vector(center))
    xform = tr @ rot

    center_v = bm.verts.new(xform @ Vector((0.0, 0.0, 0.0)))
    ring = []
    for i in range(segs):
        a = i * tau / segs
        y = radius * cos(a)
        z = radius * sin(a)
        ring.append((bm.verts.new(xform @ Vector((0.0, y, z))), y, z))
    for i in range(segs):
        v1, y1, z1 = ring[i]
        v2, y2, z2 = ring[(i + 1) % segs]
        face = bm.faces.new((center_v, v1, v2))
        uvs = [
            (0.5, 0.5),
            (0.5 + y1 / (2.0 * radius), 0.5 + z1 / (2.0 * radius)),
            (0.5 + y2 / (2.0 * radius), 0.5 + z2 / (2.0 * radius)),
        ]
        for loop, uv_co in zip(face.loops, uvs):
            loop[uv].uv = uv_co
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    # Ensure normal faces generally toward (+X, 0, +Z).
    want = (rot @ Vector((1.0, 0.0, 0.0))).normalized()
    for f in bm.faces:
        if f.normal.dot(want) < 0:
            f.normal_flip()
    return lib._link_mesh_object(name, bm, mat, recalc_normals=False)


def add_gear_wheel(name, center, radius, thickness, teeth, mat, far=False):
    """Spur brass gear oriented in the Y-Z plane (axle along X)."""
    bm = bmesh.new()
    cx, cy, cz = center
    hx = thickness * 0.5
    n_pts = 16 if far else teeth * 2
    front = []
    back = []
    for i in range(n_pts):
        a = i * tau / n_pts
        r = radius if far else (radius + 0.35 if i % 2 == 0 else radius - 0.30)
        y = cy + r * cos(a)
        z = cz + r * sin(a)
        front.append(bm.verts.new((cx + hx, y, z)))
        back.append(bm.verts.new((cx - hx, y, z)))
    bm.faces.new(front)
    bm.faces.new(list(reversed(back)))
    for i in range(n_pts):
        ni = (i + 1) % n_pts
        bm.faces.new((back[i], back[ni], front[ni], front[i]))
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    obj = lib._link_mesh_object(name, bm, mat, recalc_normals=False)
    lib.apply_box_uv(obj, units_per_tile=16.0)
    return obj


def build_telegraph(far=False):
    lib.reset_scene()
    mats = make_mats()
    segs = 10 if far else 20

    # =========================================================================
    # 1. Stepped Dark Mahogany Plinth Base & Brass Corner Feet (Z = 0..3.8)
    # =========================================================================
    # Four flat brass corner pads resting at Z = 0.0..0.5.
    for sx in (-1, 1):
        for sy in (-1, 1):
            add_box(
                f"foot_{sx}_{sy}",
                (sx * 9.2, sy * 19.0, 0.25),
                (3.2, 3.6, 0.5),
                mats["brass"],
            )
    # Bottom wide plinth tier, mid bevel molding, top deck (overlapped 0.12 u to avoid coplanar joins).
    add_bevel_box("plinth_lower", (0.0, 0.0, 1.15), (21.6, 41.2, 1.38), 0.18 if not far else 0.0, mats["mahogany"], uv_scale=32.0)
    add_bevel_box("plinth_mid", (0.0, 0.0, 2.20), (20.4, 39.8, 0.92), 0.15 if not far else 0.0, mats["mahogany"], uv_scale=32.0)
    add_bevel_box("plinth_top", (0.0, 0.0, 3.20), (19.0, 38.4, 1.28), 0.15 if not far else 0.0, mats["mahogany"], uv_scale=32.0)

    # =========================================================================
    # 2. Center-Left Morse Paper-Tape Register / Inker (Y = -9.5..+2.8, Z = 3.8..15.2)
    # =========================================================================
    reg_x = -0.8
    reg_y = -2.2
    # Heavy cast-iron mounting baseplate on plinth.
    add_bevel_box("reg_baseplate", (reg_x + 0.6, reg_y, 4.30), (10.6, 12.6, 1.2), 0.12 if not far else 0.0, mats["iron"])

    # Two parallel vertical brass clockwork side-plates (front X = reg_x+1.4, rear X = reg_x-3.8).
    for label, px in (("front", reg_x + 1.1), ("rear", reg_x - 3.6)):
        add_box(f"reg_plate_{label}", (px, reg_y, 9.6), (0.65, 11.4, 9.8), mats["brass"], uv_scale=18.0)

    # Four horizontal brass spacer pillars tying front & rear clockwork plates together.
    if not far:
        for py in (reg_y - 4.9, reg_y + 4.9):
            for pz in (5.8, 13.5):
                add_lathe(
                    f"reg_pillar_{py:.0f}_{pz:.0f}",
                    [(0.0, -2.5), (0.55, -2.5), (0.55, 2.5), (0.0, 2.5)],
                    mats["brass"],
                    axis="x",
                    segs=8,
                    center=(reg_x - 1.25, py, pz),
                )

    # Internal brass mainspring drum & exposed gear train between plates.
    add_lathe(
        "mainspring_drum",
        [(0.0, -1.9), (3.1, -1.9), (3.1, 1.9), (0.0, 1.9)],
        mats["brass"],
        axis="x",
        segs=segs,
        center=(reg_x - 1.25, reg_y - 2.3, 8.6),
    )
    add_gear_wheel("gear_main", (reg_x - 0.1, reg_y - 4.3, 8.2), 2.8, 0.7, 22, mats["brass"], far=far)
    add_gear_wheel("gear_mid", (reg_x - 1.1, reg_y + 0.9, 9.8), 2.1, 0.65, 16, mats["brass"], far=far)
    add_gear_wheel("gear_drive", (reg_x - 0.4, reg_y + 3.0, 12.2), 1.5, 0.6, 14, mats["brass"], far=far)
    if not far:
        # Clockwork winding key / axle protruding on the rear-left.
        add_lathe(
            "wind_axle",
            [(0.0, -2.8), (0.65, -2.8), (0.65, 2.2), (1.3, 2.4), (1.3, 3.1), (0.0, 3.1)],
            mats["iron"],
            axis="x",
            segs=10,
            center=(reg_x - 1.25, reg_y - 4.3, 8.2),
        )
        # Ink wheel & brass paper-feed guide rollers along top of register.
        for idx, (ry, rz, rad) in enumerate(((reg_y - 2.8, 13.4, 0.75), (reg_y + 0.5, 13.7, 0.9), (reg_y + 3.7, 13.3, 0.85))):
            add_lathe(
                f"roller_{idx}",
                [(0.0, -2.2), (rad, -2.2), (rad, 2.2), (0.0, 2.2)],
                mats["brass"] if idx != 1 else mats["iron"],
                axis="x",
                segs=12,
                center=(reg_x - 1.25, ry, rz),
            )

    # Twin vertical lacquered-copper electromagnet coils mounted in front of the register (+X side).
    coil_x = reg_x + 3.4
    coil_ys = (reg_y - 1.9, reg_y + 1.5)
    # Cast-iron U-yoke saddle beneath & flanking the twin coils.
    add_box("coil_yoke_base", (coil_x, reg_y - 0.2, 5.25), (3.4, 7.6, 0.8), mats["iron"])
    for side_y in (reg_y - 4.3, reg_y + 3.9):
        add_box(f"coil_frame_{side_y:.0f}", (coil_x - 0.4, side_y, 7.6), (2.2, 0.65, 5.2), mats["iron"])
    for idx, cy in enumerate(coil_ys):
        # Bottom brass flange (seated slightly into yoke to avoid coplanar face)
        add_lathe(
            f"coil_bot_{idx}",
            [(0.0, 0.0), (1.55, 0.0), (1.55, 0.65), (0.0, 0.65)],
            mats["brass"],
            axis="z",
            segs=segs,
            center=(coil_x, cy, 5.55),
        )
        # Copper wire winding spool (dedicated cylindrical wrap UV)
        add_cylinder_uv_z(f"coil_copper_{idx}", 1.32, 4.6, (coil_x, cy, 6.1), mats["copper"], segs=segs)
        # Top brass flange + dark iron pole core boss
        add_lathe(
            f"coil_top_{idx}",
            [(0.0, 0.0), (1.55, 0.0), (1.55, 0.55), (0.72, 0.55), (0.72, 1.05), (0.0, 1.05)],
            mats["brass"],
            axis="z",
            segs=segs,
            center=(coil_x, cy, 10.6),
        )
    # Pivoted horizontal iron/brass sounder armature bar above the twin coils.
    add_box("coil_armature", (coil_x, reg_y + 0.1, 12.1), (1.1, 7.2, 0.65), mats["iron"])

    # Brass sounder / striker linkage tower on the right flank of register (Y = +4.2..+7.6).
    add_box("sounder_base", (reg_x + 0.2, reg_y + 7.6, 4.3), (4.6, 3.8, 1.0), mats["brass"])
    for idx, (sx, sy, h) in enumerate(((reg_x - 0.8, reg_y + 6.5, 8.2), (reg_x + 1.2, reg_y + 8.6, 7.4))):
        add_lathe(
            f"sounder_post_{idx}",
            [(0.0, 0.0), (0.55, 0.0), (0.45, h), (0.85, h + 0.2), (0.85, h + 0.7), (0.0, h + 0.7)],
            mats["brass"],
            axis="z",
            segs=10,
            center=(sx, sy, 4.8),
        )
    add_box("sounder_arm", (reg_x + 0.2, reg_y + 6.4, 10.8), (1.2, 5.6, 0.6), mats["brass"])
    add_box("sounder_arm_top", (reg_x + 0.2, reg_y + 6.8, 12.3), (0.9, 4.4, 0.5), mats["brass"])

    # =========================================================================
    # 3. Curved Support Arm, Iconic Spoked Brass Paper-Tape Reel & Ticker Ribbon
    # =========================================================================
    reel_x = reg_x - 1.1
    reel_y = reg_y + 2.8
    reel_z = 22.8
    reel_r = 6.7

    # Swept curved brass goose-neck arm rising from top-rear of register to reel hub.
    arm_pts = [
        (reel_x - 1.7, reg_y - 1.6, 13.6),
        (reel_x - 1.9, reg_y - 2.4, 16.4),
        (reel_x - 2.1, reg_y - 1.2, 19.3),
        (reel_x - 2.1, reel_y - 1.4, 21.6),
        (reel_x - 1.9, reel_y, reel_z),
    ]
    add_tube_along("reel_arm", arm_pts, 0.82, mats["brass"], segs=8 if not far else 6)
    # Hub bracket collar connecting arm to reel axle.
    add_lathe(
        "reel_axle",
        [
            (0.0, -2.4),
            (1.35, -2.4),
            (1.35, -1.6),
            (1.15, -1.5),
            (1.15, 1.7),
            (1.55, 1.8),
            (1.55, 2.3),
            (0.85, 2.4),
            (0.85, 2.8),
            (0.0, 2.8),
        ],
        mats["brass"],
        axis="x",
        segs=segs,
        center=(reel_x, reel_y, reel_z),
    )

    # Double flanged spoked brass reel rims (front & rear faces separated by 1.8 u for paper spool).
    rim_segs = 18 if far else 32
    for label, fx in (("front", reel_x + 1.05), ("rear", reel_x - 1.05)):
        bm = bmesh.new()
        r_in = reel_r - 1.05
        r_out = reel_r
        half_t = 0.24
        r0_in, r0_out, r1_in, r1_out = [], [], [], []
        for i in range(rim_segs):
            a = i * tau / rim_segs
            ca, sa = cos(a), sin(a)
            r0_in.append(bm.verts.new((fx - half_t, reel_y + r_in * ca, reel_z + r_in * sa)))
            r0_out.append(bm.verts.new((fx - half_t, reel_y + r_out * ca, reel_z + r_out * sa)))
            r1_in.append(bm.verts.new((fx + half_t, reel_y + r_in * ca, reel_z + r_in * sa)))
            r1_out.append(bm.verts.new((fx + half_t, reel_y + r_out * ca, reel_z + r_out * sa)))
        for i in range(rim_segs):
            ni = (i + 1) % rim_segs
            bm.faces.new((r1_in[i], r1_out[i], r1_out[ni], r1_in[ni]))
            bm.faces.new((r0_in[i], r0_in[ni], r0_out[ni], r0_out[i]))
            bm.faces.new((r0_out[i], r1_out[i], r1_out[ni], r0_out[ni]))
            bm.faces.new((r0_in[i], r0_in[ni], r1_in[ni], r1_in[i]))
        bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
        rim_obj = lib._link_mesh_object(f"reel_rim_{label}", bm, mats["brass"], recalc_normals=False)
        lib.apply_box_uv(rim_obj, units_per_tile=24.0)

        # 5 tapered spokes per flange (matches reference turnaround!).
        n_spokes = 5
        for k in range(n_spokes):
            ang = pi * 0.5 + k * tau / n_spokes
            mid_r = (1.1 + r_in + 0.2) * 0.5
            sp_len = r_in - 0.8
            cy = reel_y + mid_r * cos(ang)
            cz = reel_z + mid_r * sin(ang)
            add_box(
                f"reel_spoke_{label}_{k}",
                (fx, cy, cz),
                (0.42, sp_len, 0.78),
                mats["brass"],
                rot_euler=(ang, 0.0, 0.0),
                uv_scale=18.0,
            )

    # Cream paper ticker-tape roll coiled inside the brass reel (width 1.6 u along X).
    # Planar radial UV on side faces so concentric wound paper layers show cleanly.
    bm = bmesh.new()
    uv = bm.loops.layers.uv.new("UVMap")
    r_in_p = 1.3
    r_out_p = reel_r - 1.25
    hx_p = 0.76
    f_in, f_out, b_in, b_out = [], [], [], []
    for i in range(rim_segs):
        a = i * tau / rim_segs
        ca, sa = cos(a), sin(a)
        f_in.append((bm.verts.new((reel_x + hx_p, reel_y + r_in_p * ca, reel_z + r_in_p * sa)), ca, sa))
        f_out.append((bm.verts.new((reel_x + hx_p, reel_y + r_out_p * ca, reel_z + r_out_p * sa)), ca, sa))
        b_in.append((bm.verts.new((reel_x - hx_p, reel_y + r_in_p * ca, reel_z + r_in_p * sa)), ca, sa))
        b_out.append((bm.verts.new((reel_x - hx_p, reel_y + r_out_p * ca, reel_z + r_out_p * sa)), ca, sa))
    for i in range(rim_segs):
        ni = (i + 1) % rim_segs
        for verts, rads in (
            ((f_in[i][0], f_out[i][0], f_out[ni][0], f_in[ni][0]), (r_in_p, r_out_p, r_out_p, r_in_p)),
            ((b_in[i][0], b_in[ni][0], b_out[ni][0], b_out[i][0]), (r_in_p, r_in_p, r_out_p, r_out_p)),
        ):
            f = bm.faces.new(verts)
            for loop in f.loops:
                dy = (loop.vert.co.y - reel_y) / (2.0 * r_out_p)
                dz = (loop.vert.co.z - reel_z) / (2.0 * r_out_p)
                loop[uv].uv = (0.5 + dy, 0.5 + dz)
        f_o = bm.faces.new((b_out[i][0], f_out[i][0], f_out[ni][0], b_out[ni][0]))
        f_i = bm.faces.new((b_in[i][0], b_in[ni][0], f_in[ni][0], f_in[i][0]))
        for f in (f_o, f_i):
            for loop in f.loops:
                loop[uv].uv = (0.5, 0.5)
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    lib._link_mesh_object("paper_spool", bm, mats["paper_roll"], recalc_normals=False)

    # Flowing inked Morse paper-tape ribbon feeding from reel down into register rollers & out front.
    if not far:
        tape_pts = [
            (reel_x, reel_y + 3.8, reel_z - 3.9),
            (reel_x, reel_y + 3.6, 17.4),
            (reel_x, reel_y + 2.5, 15.6),
            (reel_x, reel_y + 1.1, 14.7),
            (reel_x, reg_y + 0.5, 14.6),
            (reel_x, reg_y - 2.2, 14.3),
        ]
        add_ribbon("paper_ribbon", tape_pts, width=1.45, thickness=0.14, mat=mats["paper"])

    # =========================================================================
    # 4. Front-Right Classic Brass Straight Morse Key (Y = +6.5..+18.5, X = +0.5..+7.5)
    # =========================================================================
    key_x = 3.6
    key_y = 12.2
    # Raised mahogany sub-plinth for the telegraph key.
    add_bevel_box("key_subbase", (key_x, key_y, 4.65), (7.6, 12.4, 1.7), 0.14 if not far else 0.0, mats["mahogany"], uv_scale=20.0)
    # Brass key baseplate on sub-plinth.
    add_box("key_brass_plate", (key_x, key_y, 5.72), (5.8, 10.6, 0.45), mats["brass"], uv_scale=16.0)
    # Twin brass trunnion pivot blocks & horizontal brass key lever bar pointing toward +Y (right) & slightly raised.
    for sx in (-1.2, 1.2):
        add_box(f"key_trunnion_{sx:.1f}", (key_x + sx, key_y - 0.6, 7.1), (0.65, 1.6, 2.4), mats["brass"])
    # Lever bar (angled gently upward toward the finger knob at +Y/+X).
    add_box("key_lever", (key_x, key_y + 0.8, 7.65), (1.05, 9.6, 0.75), mats["brass"], rot_euler=(radians(4.0), 0.0, 0.0))
    # Rear tension adjustment screw & front anvil contact screw.
    add_lathe(
        "key_rear_screw",
        [(0.0, 0.0), (0.35, 0.0), (0.35, 2.2), (0.85, 2.3), (0.85, 2.8), (0.0, 2.8)],
        mats["brass"],
        axis="z",
        segs=10,
        center=(key_x, key_y - 3.3, 5.95),
    )
    add_lathe(
        "key_mid_screw",
        [(0.0, 0.0), (0.4, 0.0), (0.4, 1.6), (0.95, 1.7), (0.95, 2.2), (0.0, 2.2)],
        mats["brass"],
        axis="z",
        segs=10,
        center=(key_x, key_y + 1.4, 5.95),
    )
    # Classic flared black bakelite finger knob at operator end of key lever.
    add_lathe(
        "key_bakelite_knob",
        [
            (0.0, 0.0),
            (0.55, 0.0),
            (0.55, 1.1),
            (1.15, 1.3),
            (1.95, 1.85),
            (2.15, 2.25),
            (1.85, 2.65),
            (0.95, 2.85),
            (0.0, 2.90),
        ],
        mats["bakelite"],
        axis="z",
        segs=segs,
        center=(key_x, key_y + 5.1, 7.85),
    )
    # Twin knurled brass binding posts on front/back of key sub-base.
    if not far:
        for idx, (bx, by) in enumerate(((key_x - 2.1, key_y - 4.3), (key_x + 2.1, key_y - 4.3))):
            add_lathe(
                f"key_binding_{idx}",
                [(0.0, 0.0), (0.55, 0.0), (0.45, 0.9), (0.82, 1.0), (0.82, 1.5), (0.0, 1.5)],
                mats["brass"],
                axis="z",
                segs=10,
                center=(bx, by, 5.95),
            )

    # =========================================================================
    # 5. Left Instrument Group: Tilted NSB Galvanometer, Knife Switch & Porcelain Insulators
    # =========================================================================
    # 5a. Tilted brass-bezel galvanometer on rear-left (-Y, slightly behind center) facing +X/+Z.
    galvo_x = -2.2
    galvo_y = -13.6
    galvo_z = 8.0
    tilt = 32.0
    # Wooden cradle block under galvanometer.
    add_box("galvo_stand", (galvo_x - 0.6, galvo_y, 4.95), (5.2, 6.2, 2.5), mats["mahogany"])
    # Brass drum body & beveled bezel ring tilted upward by 32 deg toward operator (+X).
    add_lathe(
        "galvo_case",
        [
            (0.0, -2.4),
            (3.15, -2.4),
            (3.35, -2.0),
            (3.35, 1.0),
            (3.65, 1.3),
            (3.55, 2.0),
            (3.05, 2.0),
            (3.05, 1.25),
            (0.0, 1.25),
        ],
        mats["brass"],
        axis="x",
        segs=segs,
        center=(galvo_x, galvo_y, galvo_z),
        rot_euler=(0.0, radians(-tilt), 0.0),
    )
    # Crisp planar UV-mapped ivory enamel dial cleanly proud of inner backing (+1.45 along local tilted +X).
    dial_off = Matrix.Rotation(radians(-tilt), 4, "Y") @ Vector((1.45, 0.0, 0.0))
    add_galvo_dial(
        "galvo_dial_face",
        (galvo_x + dial_off.x, galvo_y + dial_off.y, galvo_z + dial_off.z),
        3.02,
        tilt,
        mats["dial"],
        segs=segs,
    )

    # 5b. Brass single-throw knife switch with black bakelite teardrop handle (front-left, Y = -11.4).
    sw_x = 4.2
    sw_y = -11.4
    add_box("switch_base", (sw_x, sw_y, 4.10), (5.8, 3.0, 0.8), mats["brass"])
    add_box("switch_jaw_a", (sw_x - 1.9, sw_y, 5.15), (0.9, 1.1, 1.3), mats["brass"])
    add_box("switch_jaw_b", (sw_x + 1.9, sw_y, 5.15), (0.9, 1.1, 1.3), mats["brass"])
    # Angled brass knife blade & black handle.
    add_box("switch_blade", (sw_x - 0.1, sw_y, 6.25), (4.6, 0.35, 0.65), mats["brass"], rot_euler=(0.0, radians(-28.0), 0.0))
    add_lathe(
        "switch_handle",
        [(0.0, 0.0), (0.45, 0.0), (0.72, 1.5), (0.65, 2.4), (0.0, 2.7)],
        mats["bakelite"],
        axis="x",
        segs=10,
        center=(sw_x + 1.8, sw_y, 7.25),
        rot_euler=(0.0, radians(-28.0), 0.0),
    )

    # 5c. Two ribbed white ceramic porcelain wire insulators & draped cloth-covered copper leads.
    for idx, (ix, iy) in enumerate(((4.5, -16.8), (6.4, -15.2))):
        add_lathe(
            f"insulator_{idx}",
            [
                (0.0, 0.0),
                (1.15, 0.0),
                (1.15, 0.45),
                (0.82, 0.65),
                (1.18, 1.05),
                (0.76, 1.45),
                (1.12, 1.85),
                (0.88, 2.35),
                (0.0, 2.45),
            ],
            mats["porcelain"],
            axis="z",
            segs=12 if not far else 8,
            center=(ix, iy, 3.8),
        )
        # Brass screw terminal cap on top of insulator.
        add_lathe(
            f"insulator_cap_{idx}",
            [(0.0, 0.0), (0.42, 0.0), (0.42, 0.55), (0.0, 0.55)],
            mats["brass"],
            axis="z",
            segs=8,
            center=(ix, iy, 6.2),
        )
        if not far:
            # Braided cloth-covered lead wire draping neatly over the front-left plinth bevel.
            wire_pts = [
                (ix, iy, 5.2),
                (ix + 1.5, iy - 0.7, 4.9),
                (ix + 3.0, iy - 1.3, 4.0),
                (ix + 4.1, iy - 1.8, 2.2),
                (ix + 4.7, iy - 2.0, 0.25),
            ]
            add_tube_along(f"lead_wire_{idx}", wire_pts, 0.24, mats["bakelite"], segs=6)

    # =========================================================================
    # 6. Convex Collision Hulls (LOD0 only, tightly hugging visible geometry)
    # =========================================================================
    if not far:
        lib.add_col_box("plinth_hull", (0.0, 0.0, 3.6), (21.6, 41.2, 7.2), surface="wood")
        lib.add_col_box("register_hull", (-0.4, -1.6, 10.6), (10.8, 14.0, 8.2), surface="metal")
        lib.add_col_box("reel_hull", (reel_x, reel_y, reel_z), (4.0, 13.4, 13.4), surface="metal")

    suffix = "_lod1" if far else ""
    lib.render_preview_sheet(
        HERE / f"preview_telegraph_set{suffix}.png",
        panel_size=360,
        samples=10,
        show_collision_panel=not far,
    )
    lib.export_glb(OUT_MODELS / f"telegraph_set{suffix}.glb", include_collision=not far)


def main():
    OUT_MODELS.mkdir(parents=True, exist_ok=True)
    for far in (False, True):
        build_telegraph(far=far)


if __name__ == "__main__":
    main()
