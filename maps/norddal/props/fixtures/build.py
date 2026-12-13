"""Generate original textures and Blender GLB props for Norddal's railway fixtures:
- station_clock (+ lod1): 1940 NSB circular cast-iron & brass station clock with dial & hands
- bridge_lamp (+ lod1): Riveted iron trestle lamp standard with octagonal lantern cage & hood
- wall_lamp (+ lod1): Gooseneck wrought-iron exterior bulkhead sconce with enamel shade & globe
"""

from math import cos, pi, radians, sin, tau
from pathlib import Path
import sys

import bmesh
from mathutils import Vector

HERE = Path(__file__).resolve().parent
PACK = HERE.parents[1]
OUT_MODELS = PACK / "src/models/norddal"
TEX_DIR = HERE / "textures"
sys.path.insert(0, str(PACK.parents[1] / ".agents/skills/etgold-prop-pipeline/scripts"))
import blender_prop_lib as lib


def make_mats():
    iron = lib.make_original_material("cast_iron", TEX_DIR / "cast_iron.png", roughness=0.58, metallic=0.65)
    brass = lib.make_original_material("aged_brass", TEX_DIR / "aged_brass.png", roughness=0.42, metallic=0.78)
    enamel = lib.make_original_material("enamel_green", TEX_DIR / "enamel_green.png", roughness=0.36, metallic=0.25)
    snow = lib.make_original_material("snow_dust", TEX_DIR / "snow_dust.png", roughness=0.88, metallic=0.0)
    # Warm self-lit glass & illuminated station clock face.
    dial = lib.make_original_material("clock_dial", TEX_DIR / "clock_dial.png", roughness=0.45, metallic=0.0)
    glass = lib.make_original_material("lantern_glass", TEX_DIR / "lantern_glass.png", roughness=0.28, metallic=0.0)
    for mat, strength, tint in (
        (dial, 0.85, (1.0, 0.90, 0.72, 1.0)),
        (glass, 2.4, (1.0, 0.72, 0.36, 1.0)),
    ):
        bsdf = mat.node_tree.nodes.get("Principled BSDF")
        tex = next((n for n in mat.node_tree.nodes if n.type == "TEX_IMAGE"), None)
        if bsdf is not None:
            if tex is not None and "Emission Color" in bsdf.inputs:
                mat.node_tree.links.new(tex.outputs["Color"], bsdf.inputs["Emission Color"])
            elif "Emission Color" in bsdf.inputs:
                bsdf.inputs["Emission Color"].default_value = tint
            if "Emission Strength" in bsdf.inputs:
                bsdf.inputs["Emission Strength"].default_value = strength
    return {"iron": iron, "brass": brass, "enamel": enamel, "snow": snow, "dial": dial, "glass": glass}


def add_lathe_z(name, profile, mat, segs=16, center=(0, 0, 0)):
    """Revolve [(r, z), ...] around Z into a closed manifold mesh."""
    bm = bmesh.new()
    cx, cy, cz = center
    rings = []
    for r, z in profile:
        if r <= 1e-4:
            rings.append([bm.verts.new((cx, cy, cz + z))])
        else:
            ring = []
            for i in range(segs):
                a = i * tau / segs
                ring.append(bm.verts.new((cx + r * cos(a), cy + r * sin(a), cz + z)))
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
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    obj = lib._link_mesh_object(name, bm, mat, recalc_normals=False)
    lib.apply_box_uv(obj, units_per_tile=48.0)
    return obj


def add_lathe_x(name, profile, mat, segs=24, center=(0, 0, 0)):
    """Revolve [(r, x), ...] around +X (for wall-mounted clock housing/bezel)."""
    bm = bmesh.new()
    cx, cy, cz = center
    rings = []
    for r, x in profile:
        if r <= 1e-4:
            rings.append([bm.verts.new((cx + x, cy, cz))])
        else:
            ring = []
            for i in range(segs):
                a = i * tau / segs
                ring.append(bm.verts.new((cx + x, cy + r * cos(a), cz + r * sin(a))))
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
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    obj = lib._link_mesh_object(name, bm, mat, recalc_normals=False)
    lib.apply_box_uv(obj, units_per_tile=48.0)
    return obj


def add_clock_dial_disc(name, x_pos, radius, mat, segs=24):
    """Circular clock face facing +X with exact planar UV mapping for clock_dial.png."""
    bm = bmesh.new()
    uv_layer = bm.loops.layers.uv.new("UVMap")
    center_v = bm.verts.new((x_pos, 0.0, 0.0))
    ring = []
    for i in range(segs):
        a = i * tau / segs
        # Facing +X: looking at face from +X, right is -Y, up is +Z.
        y = -radius * cos(a)
        z = radius * sin(a)
        ring.append(bm.verts.new((x_pos, y, z)))
    for i in range(segs):
        v0 = center_v
        v1 = ring[i]
        v2 = ring[(i + 1) % segs]
        face = bm.faces.new((v0, v1, v2))
        for loop in face.loops:
            co = loop.vert.co
            # Looking at the +X face from +X with +Z up, +Y is to the right.
            u = 0.5 + co.y / (2.0 * radius)
            v = 0.5 + co.z / (2.0 * radius)
            loop[uv_layer].uv = (u, v)
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    # Ensure normal faces +X.
    for f in bm.faces:
        if f.normal.x < 0:
            f.normal_flip()
    return lib._link_mesh_object(name, bm, mat, recalc_normals=False)


def add_clock_hand(name, x_pos, angle_deg, length, tail, width, thickness, mat):
    """Tapered diamond-spade clock hand facing +X, rotated clockwise from 12 o'clock."""
    bm = bmesh.new()
    rad = radians(angle_deg)
    # 12 o'clock is +Z, 3 o'clock is +Y (when looking at the +X face from +X).
    fwd = Vector((0.0, sin(rad), cos(rad)))
    side = Vector((0.0, cos(rad), -sin(rad)))
    pts_2d = [
        -fwd * tail,
        side * (width * 0.55),
        fwd * (length * 0.72) + side * (width * 0.72),
        fwd * length,
        fwd * (length * 0.72) - side * (width * 0.72),
        -side * (width * 0.55),
    ]
    front = [bm.verts.new(Vector((x_pos + thickness * 0.5, p.y, p.z))) for p in pts_2d]
    back = [bm.verts.new(Vector((x_pos - thickness * 0.5, p.y, p.z))) for p in pts_2d]
    bm.faces.new(front)
    bm.faces.new(list(reversed(back)))
    n = len(pts_2d)
    for i in range(n):
        ni = (i + 1) % n
        bm.faces.new((back[i], back[ni], front[ni], front[i]))
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    obj = lib._link_mesh_object(name, bm, mat, recalc_normals=False)
    lib.apply_box_uv(obj, units_per_tile=32.0)
    return obj


def build_station_clock(far=False):
    lib.reset_scene()
    mats = make_mats()
    segs = 14 if far else 28

    # Molded cast-iron drum housing mounted flush at X=0, extending to +X.
    add_lathe_x(
        "housing",
        [
            (0.0, 0.0),
            (44.0, 0.0),
            (44.0, 3.0),
            (40.0, 5.0),
            (40.0, 11.0),
            (42.0, 12.5),
            (37.5, 13.0),
            (37.5, 9.5),
            (0.0, 9.5),
        ],
        mats["iron"],
        segs=segs,
    )
    # Weathered brass outer bezel ring.
    add_lathe_x(
        "brass_bezel",
        [
            (36.0, 11.2),
            (39.8, 11.2),
            (40.5, 13.4),
            (38.2, 14.8),
            (35.8, 13.8),
            (35.8, 11.2),
        ],
        mats["brass"],
        segs=segs,
    )
    # Recessed illuminated enamel dial face at X = 11.2 (clearly separated from backing).
    add_clock_dial_disc("dial", 11.2, 36.2, mats["dial"], segs=segs)

    # 3D spade hands (set to 10:12 — classic railway station time, well proud of dial).
    add_clock_hand("hour_hand", 13.2, -55.0, 21.0, 6.0, 3.4, 1.4, mats["iron"])
    add_clock_hand("minute_hand", 14.8, 72.0, 30.5, 8.0, 2.4, 1.2, mats["iron"])
    # Center brass cap boss.
    add_lathe_x(
        "center_boss",
        [(0.0, 11.4), (3.8, 11.4), (3.6, 15.8), (1.8, 16.8), (0.0, 16.8)],
        mats["brass"],
        segs=10,
    )
    if not far:
        # 8 mounting bolts around outer flange + top weather hood & snow crest.
        for i in range(8):
            a = i * tau / 8.0 + pi / 8.0
            add_lathe_x(
                f"bolt_{i}",
                [(0.0, 2.5), (1.6, 2.5), (1.6, 4.4), (0.0, 4.4)],
                mats["brass"],
                segs=6,
                center=(0.0, 41.8 * cos(a), 41.8 * sin(a)),
            )
        # Curved protective snow hood along top 120 deg arc.
        bm = bmesh.new()
        steps = 12
        for k in range(steps + 1):
            a = radians(30.0 + 120.0 * k / steps)
            y0, z0 = 40.5 * cos(a), 40.5 * sin(a)
            y1, z1 = 44.5 * cos(a), 44.5 * sin(a)
            bm.verts.new((1.0, y0, z0))
            bm.verts.new((17.0, y0, z0))
            bm.verts.new((17.0, y1, z1))
            bm.verts.new((1.0, y1, z1))
        bm.verts.ensure_lookup_table()
        for k in range(steps):
            b = k * 4
            n = (k + 1) * 4
            for j in range(4):
                nj = (j + 1) % 4
                bm.faces.new((bm.verts[b + j], bm.verts[b + nj], bm.verts[n + nj], bm.verts[n + j]))
        bm.faces.new((bm.verts[0], bm.verts[3], bm.verts[2], bm.verts[1]))
        end = steps * 4
        bm.faces.new((bm.verts[end], bm.verts[end + 1], bm.verts[end + 2], bm.verts[end + 3]))
        bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
        hood = lib._link_mesh_object("hood", bm, mats["iron"], recalc_normals=False)
        lib.apply_box_uv(hood, units_per_tile=48.0)

        lib.add_col_box("clock_hull", (7.5, 0.0, 0.0), (15.0, 82.0, 82.0), surface="metal")

    suffix = "_lod1" if far else ""
    lib.render_preview_sheet(
        HERE / f"preview_station_clock{suffix}.png",
        panel_size=320,
        samples=8,
        show_collision_panel=not far,
    )
    lib.export_glb(OUT_MODELS / f"station_clock{suffix}.glb", include_collision=not far)


def build_bridge_lamp(far=False):
    """Authentic 1940 Nordic riveted cast-iron bridge railing lamp standard (origin at base Z=0)."""
    lib.reset_scene()
    mats = make_mats()
    segs = 8 if far else 16

    # Cast-iron bolted mounting base + fluted tapered column + lantern collar.
    add_lathe_z(
        "post",
        [
            (0.0, 0.0),
            (9.5, 0.0),
            (9.5, 3.0),
            (7.2, 5.5),
            (6.0, 14.0),
            (4.8, 16.0),
            (3.6, 56.0),
            (5.4, 58.5),
            (4.2, 61.5),
            (7.8, 63.0),
            (8.6, 65.5),
            (0.0, 65.5),
        ],
        mats["iron"],
        segs=segs,
    )
    # Octagonal lantern glass core (Z = 65.5..85.5).
    add_lathe_z(
        "lantern_glass",
        [
            (0.0, 65.5),
            (6.4, 65.5),
            (8.2, 85.0),
            (0.0, 85.0),
        ],
        mats["glass"],
        segs=8,
    )
    # Brass base ring & top crown collar.
    add_lathe_z(
        "brass_collar",
        [
            (6.8, 64.5),
            (8.4, 64.5),
            (8.6, 66.8),
            (6.8, 66.8),
        ],
        mats["brass"],
        segs=8,
    )
    # Stepped weather hood, ventilator cap & finial spire.
    add_lathe_z(
        "hood",
        [
            (0.0, 84.5),
            (13.8, 84.5),
            (13.2, 86.2),
            (8.6, 91.5),
            (4.2, 94.0),
            (4.8, 96.5),
            (2.2, 99.0),
            (1.1, 104.5),
            (0.0, 106.0),
        ],
        mats["enamel"],
        segs=8,
    )
    # Subtle snow dust cap on hood bevel.
    add_lathe_z(
        "hood_snow",
        [
            (4.4, 94.3),
            (9.2, 91.8),
            (13.2, 86.8),
            (12.2, 86.6),
            (8.4, 91.2),
            (4.2, 93.6),
        ],
        mats["snow"],
        segs=8,
    )
    # 4 heavy corner mullions & 4 decorative scroll brackets around lantern cage.
    if not far:
        for i in range(4):
            a = i * tau / 4.0 + pi / 4.0
            ca, sa = cos(a), sin(a)
            bm = bmesh.new()
            p0 = Vector((7.3 * ca, 7.3 * sa, 65.0))
            p1 = Vector((9.2 * ca, 9.2 * sa, 85.5))
            d = (p1 - p0).normalized()
            u = Vector((-sa, ca, 0.0)) * 0.9
            v = d.cross(u).normalized() * 0.9
            r0 = [bm.verts.new(p0 + s) for s in (u + v, -u + v, -u - v, u - v)]
            r1 = [bm.verts.new(p1 + s) for s in (u + v, -u + v, -u - v, u - v)]
            bm.faces.new(list(reversed(r0)))
            bm.faces.new(r1)
            for j in range(4):
                nj = (j + 1) % 4
                bm.faces.new((r0[j], r0[nj], r1[nj], r1[j]))
            bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
            rib = lib._link_mesh_object(f"mullion_{i}", bm, mats["iron"], recalc_normals=False)
            lib.apply_box_uv(rib, units_per_tile=32.0)

        # Diagonal scroll braces on Y sides below lantern.
        for sign in (-1.0, 1.0):
            bm = bmesh.new()
            p0 = Vector((0.0, sign * 3.8, 44.0))
            p1 = Vector((0.0, sign * 9.0, 63.5))
            u = Vector((1.1, 0.0, 0.0))
            v = Vector((0.0, -sign * 0.8, 0.6)).normalized() * 1.1
            r0 = [bm.verts.new(p0 + s) for s in (u + v, -u + v, -u - v, u - v)]
            r1 = [bm.verts.new(p1 + s) for s in (u + v, -u + v, -u - v, u - v)]
            bm.faces.new(list(reversed(r0)))
            bm.faces.new(r1)
            for j in range(4):
                nj = (j + 1) % 4
                bm.faces.new((r0[j], r0[nj], r1[nj], r1[j]))
            bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
            br = lib._link_mesh_object(f"brace_{int(sign+1)}", bm, mats["iron"], recalc_normals=False)
            lib.apply_box_uv(br, units_per_tile=32.0)

        lib.add_col_box("post_hull", (0.0, 0.0, 50.0), (14.0, 14.0, 100.0), surface="metal")

    suffix = "_lod1" if far else ""
    lib.render_preview_sheet(
        HERE / f"preview_bridge_lamp{suffix}.png",
        panel_size=320,
        samples=8,
        show_collision_panel=not far,
    )
    lib.export_glb(OUT_MODELS / f"bridge_lamp{suffix}.glb", include_collision=not far)


def build_wall_lamp(far=False):
    """Authentic 1940 Nordic gooseneck exterior wall sconce (mounted at X=0, extends to +X)."""
    lib.reset_scene()
    mats = make_mats()
    segs = 8 if far else 14

    # Cast-iron wall mounting rosette plate at X=0.
    add_lathe_x(
        "wall_plate",
        [
            (0.0, 0.0),
            (7.5, 0.0),
            (7.5, 1.5),
            (5.5, 2.5),
            (3.4, 4.0),
            (0.0, 4.0),
        ],
        mats["iron"],
        segs=segs,
    )

    # Curved gooseneck pipe sweeping from (3, 0, 0) up and out to (18, 0, 4).
    pts = [
        Vector((2.5, 0.0, 0.0)),
        Vector((7.5, 0.0, 1.2)),
        Vector((12.5, 0.0, 4.8)),
        Vector((16.8, 0.0, 6.2)),
        Vector((19.8, 0.0, 4.5)),
        Vector((20.5, 0.0, 1.0)),
    ]
    bm = bmesh.new()
    rings = []
    pipe_segs = 6 if far else 10
    rad = 1.45
    for idx, p in enumerate(pts):
        if idx == 0:
            t = (pts[1] - pts[0]).normalized()
        elif idx == len(pts) - 1:
            t = (pts[-1] - pts[-2]).normalized()
        else:
            t = (pts[idx + 1] - pts[idx - 1]).normalized()
        side = Vector((0.0, 1.0, 0.0))
        up = side.cross(t).normalized()
        ring = []
        for k in range(pipe_segs):
            a = k * tau / pipe_segs
            ring.append(bm.verts.new(p + (side * cos(a) + up * sin(a)) * rad))
        rings.append(ring)
    for r0, r1 in zip(rings, rings[1:]):
        for k in range(pipe_segs):
            nk = (k + 1) % pipe_segs
            bm.faces.new((r0[k], r0[nk], r1[nk], r1[k]))
    bm.faces.new(list(reversed(rings[0])))
    bm.faces.new(rings[-1])
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    arm = lib._link_mesh_object("gooseneck", bm, mats["iron"], recalc_normals=False)
    lib.apply_box_uv(arm, units_per_tile=32.0)

    cx = 20.5
    # Flared dark-green enamel reflector hood centered at (20.5, 0, -2..+2).
    add_lathe_z(
        "shade",
        [
            (0.0, 1.8),
            (2.8, 1.8),
            (4.0, -0.4),
            (11.6, -4.6),
            (11.6, -5.6),
            (3.6, -1.6),
            (0.0, -1.6),
        ],
        mats["enamel"],
        segs=segs,
        center=(cx, 0.0, 0.0),
    )
    # Brass socket collar.
    add_lathe_z(
        "socket",
        [(0.0, -1.5), (3.4, -1.5), (3.4, -4.8), (0.0, -4.8)],
        mats["brass"],
        segs=segs,
        center=(cx, 0.0, 0.0),
    )
    # Warm frosted glass storm globe hanging beneath the shade.
    add_lathe_z(
        "globe",
        [
            (0.0, -4.5),
            (3.6, -4.5),
            (5.2, -7.2),
            (5.4, -11.5),
            (4.0, -14.8),
            (1.8, -16.2),
            (0.0, -16.6),
        ],
        mats["glass"],
        segs=segs,
        center=(cx, 0.0, 0.0),
    )
    # Protective wire cage ring & bottom finial on LOD0.
    if not far:
        add_lathe_z(
            "cage_band",
            [(5.7, -9.8), (6.3, -9.8), (6.3, -10.8), (5.7, -10.8)],
            mats["iron"],
            segs=12,
            center=(cx, 0.0, 0.0),
        )
        add_lathe_z(
            "bottom_tip",
            [(0.0, -16.2), (1.6, -16.2), (0.8, -18.5), (0.0, -19.2)],
            mats["brass"],
            segs=8,
            center=(cx, 0.0, 0.0),
        )
        lib.add_col_box("lamp_hull", (12.0, 0.0, -5.0), (24.0, 22.0, 26.0), surface="metal")

    suffix = "_lod1" if far else ""
    lib.render_preview_sheet(
        HERE / f"preview_wall_lamp{suffix}.png",
        panel_size=320,
        samples=8,
        show_collision_panel=not far,
    )
    lib.export_glb(OUT_MODELS / f"wall_lamp{suffix}.glb", include_collision=not far)


def main():
    OUT_MODELS.mkdir(parents=True, exist_ok=True)
    for far in (False, True):
        build_station_clock(far=far)
        build_bridge_lamp(far=far)
        build_wall_lamp(far=far)


if __name__ == "__main__":
    main()
