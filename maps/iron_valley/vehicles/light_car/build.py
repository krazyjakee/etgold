#!/usr/bin/env python3
"""Iron Valley light car: open-top 4-seat WWII German field car (LOD0 + LOD1 `.glb`).

Original design (Kuebelwagen-like in spirit): slab-sided pressed-steel tub with stamped door
ribs, sloping bonnet with a recessed spare wheel, louvred rear engine deck, rounded mudguards,
fold-flat windscreen, folded canvas top, side jerry can, and a readable interior (bucket seats,
rear bench, dashboard gauges, steering wheel) for first-person crew.

Runtime contract (`light_car.vehicle.toml` + `etgold-client` `VehicleGlbModel`):
- id Tech 3 Z-up, +X forward, +Y left, origin on the ground at the hull centre, 32u = 1 m.
- `hull` node (all static body geometry, several materials).
- `wheel_fl` / `wheel_fr` / `wheel_rl` / `wheel_rr` nodes carrying only that wheel's mesh; every
  wheel primitive is radially symmetric about the hub so its bounding-box centre (the client's
  spin/steer pivot) is the hub centre: front (51, +-30, 15), rear (-50, +-30, 15), radius 15.
- `tag_seat_*` empties at each seat's `local_offset`.
- Materials are named with extensionless stock VFS texture paths (`textures/...`,
  `models/...`); the glTF `baseColorFactor` is a linear tint multiplied with that texture.
  Preview-only `/tmp` copies are stripped before export, so no stock pixels enter the `.glb`.

Usage:
    blender --background --python maps/iron_valley/vehicles/light_car/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/light_car/textures.json
"""

from __future__ import annotations

import argparse
import math
import sys
from pathlib import Path

VEH_DIR = Path(__file__).resolve().parent
REPO_ROOT = VEH_DIR
for candidate in [VEH_DIR, *VEH_DIR.parents, Path.cwd()]:
    if (candidate / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts").is_dir():
        REPO_ROOT = candidate
        break
sys.path.insert(0, str(REPO_ROOT / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts"))

import bmesh  # noqa: E402
import bpy  # noqa: E402
import numpy as np  # noqa: E402
from mathutils import Euler, Matrix, Vector  # noqa: E402

import blender_prop_lib as prop_lib  # noqa: E402

NAME = "light_car"

# --- Stock VFS textures (referenced by path only) ------------------------------------------
PAINT_ALBEDO = VEH_DIR / "textures" / "paint_albedo.jpg"  # original (make_textures.py)
PAINT_TILE = 96.0  # world units per paint texture repeat
TEX_DARK = "textures/metal_misc/metal_m04dg"  # dark chassis / trim steel
TEX_BLACK = "textures/metal_misc/ametal_m04a"  # near-black rubber, leather straps
OLIVE_ALBEDO = VEH_DIR / "textures" / "olive_albedo.jpg"  # original: jerry can paint
SEAT_ALBEDO = VEH_DIR / "textures" / "seat_albedo.jpg"  # original: pleated leatherette
TEX_ATLAS = "models/mapobjects/blitz_sd/blitz_sd"  # Opel Blitz atlas: tyre, tread, lamp, louvres, tarp

ATLAS_PX = 512.0
TYRE_C, TYRE_R = (299.5, 57.5), 52.5
TREAD = (4.0, 426.0, 162.0, 452.0)
LENS_C, LENS_R = (269.0, 226.0), 15.5
LOUVRE = (118.0, 15.0, 218.0, 52.0)
CANVAS = (296.0, 200.0, 506.0, 406.0)

# --- Layout (must match light_car.vehicle.toml) ---------------------------------------------
WHEEL_R = 15.0
WHEELS = {
    "wheel_fl": (51.0, 30.0),
    "wheel_fr": (51.0, -30.0),
    "wheel_rl": (-50.0, 30.0),
    "wheel_rr": (-50.0, -30.0),
}
SEAT_TAGS = {
    "tag_seat_driver": (6.0, 15.0, 37.0),
    "tag_seat_pass_1": (6.0, -15.0, 37.0),
    "tag_seat_pass_2": (-36.0, 15.0, 39.0),
    "tag_seat_pass_3": (-36.0, -15.0, 39.0),
}
FLOOR_Z = 18.0
BELT_Z = 44.0
SIDE_Y = 30.0
SIDE_T = 1.5
BONNET_REAR = (34.0, 45.0)  # (x, z) at the windscreen
BONNET_FRONT = (74.0, 38.0)
DECK_FRONT = (-58.0, 44.0)
DECK_REAR = (-74.0, 38.5)


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    p.add_argument("--out-dir", default=str(VEH_DIR))
    return p.parse_args(argv)


# =============================================================================================
# Materials
# =============================================================================================


def srgb_lin(c):
    return tuple(prop_lib.srgb_to_linear(v) for v in c)


class Mats:
    def __init__(self, manifest: dict[str, dict]):
        def mk(path, tint_lin, rough, metal, fallback):
            mat = prop_lib.make_vfs_material(
                path,
                fallback_srgb=fallback,
                roughness=rough,
                metallic=metal,
                preview_manifest=manifest,
            )
            tint = (*tint_lin, 1.0)
            mat["etgold_tint_linear"] = list(tint)
            nt = mat.node_tree
            bsdf = nt.nodes.get("Principled BSDF")
            bsdf.inputs["Base Color"].default_value = tint
            tex = nt.nodes.get("ETGOLD_PREVIEW_ONLY_TEX")
            if tex is not None:
                mul = nt.nodes.new("ShaderNodeMix")
                mul.data_type = "RGBA"
                mul.blend_type = "MULTIPLY"
                mul.name = "ETGOLD_PREVIEW_ONLY_MUL"
                mul[prop_lib.PREVIEW_ONLY_PROP] = True
                mul.inputs[0].default_value = 1.0
                nt.links.new(tex.outputs["Color"], mul.inputs[6])
                mul.inputs[7].default_value = tint
                nt.links.new(mul.outputs[2], bsdf.inputs["Base Color"])
            return mat

        # Original camouflage paint (embedded): the only non-stock texture.
        self.paint = prop_lib.make_original_material("light_car_paint", PAINT_ALBEDO, roughness=0.78)
        self.paint["box_tile"] = PAINT_TILE
        self.dark = mk(TEX_DARK, (1.0, 1.0, 1.0), 0.70, 0.0, (0.12, 0.12, 0.10))
        self.black = mk(TEX_BLACK, (1.0, 1.0, 1.0), 0.82, 0.0, (0.13, 0.13, 0.09))
        self.grey = prop_lib.make_original_material("light_car_olive", OLIVE_ALBEDO, roughness=0.72)
        self.grey["box_tile"] = 24.0
        self.seat = prop_lib.make_original_material("light_car_seat", SEAT_ALBEDO, roughness=0.62)
        self.seat["box_tile"] = 32.0
        self.atlas = mk(TEX_ATLAS, (1.0, 1.0, 1.0), 0.85, 0.0, (0.18, 0.17, 0.15))

        glass = bpy.data.materials.new("light_car_glass")
        glass["etgold_material_source"] = "factor"
        glass.use_backface_culling = False
        _, bsdf = prop_lib._ensure_principled(glass)
        bsdf.inputs["Base Color"].default_value = (0.42, 0.47, 0.46, 1.0)
        bsdf.inputs["Roughness"].default_value = 0.08
        bsdf.inputs["Alpha"].default_value = 0.22
        if hasattr(glass, "surface_render_method"):
            glass.surface_render_method = "BLENDED"
        if hasattr(glass, "blend_method"):
            glass.blend_method = "BLEND"
        self.glass = glass


def strip_preview_nodes() -> None:
    """Drop every preview-only node (stock texture + tint multiply) so the exported material is
    a plain factor material whose name carries the VFS texture path."""
    prop_lib.strip_preview_only_textures()
    for mat in bpy.data.materials:
        nt = getattr(mat, "node_tree", None)
        if nt is None or mat.get("etgold_material_source") != "vfs":
            continue
        for node in list(nt.nodes):
            if node.get(prop_lib.PREVIEW_ONLY_PROP) or node.name.startswith("ETGOLD_PREVIEW"):
                nt.nodes.remove(node)
        bsdf = nt.nodes.get("Principled BSDF")
        if bsdf is not None and "etgold_tint_linear" in mat:
            bsdf.inputs["Base Color"].default_value = tuple(mat["etgold_tint_linear"])


# =============================================================================================
# Geometry accumulator (one BMesh per material, merged into named objects)
# =============================================================================================


def atlas_uv(px: float, py: float) -> tuple[float, float]:
    return (px / ATLAS_PX, 1.0 - py / ATLAS_PX)


class Part:
    """Multi-material BMesh builder. `box_uv` materials get world-space tri-planar UVs at link
    time; atlas faces keep their explicit UVs."""

    def __init__(self, name: str):
        self.name = name
        self.bm = bmesh.new()
        self.uv = self.bm.loops.layers.uv.verify()
        self.mats: list[bpy.types.Material] = []
        self.box_uv_mats: dict[int, float] = {}

    def mat_index(self, mat, box_uv: float | None) -> int:
        if mat not in self.mats:
            self.mats.append(mat)
        idx = self.mats.index(mat)
        if box_uv is not None:
            self.box_uv_mats[idx] = float(mat.get("box_tile", box_uv))
        return idx

    def face(self, pts, mat, uvs=None, *, box_uv: float | None = 48.0, smooth=False):
        verts = [self.bm.verts.new(Vector(p)) for p in pts]
        try:
            f = self.bm.faces.new(verts)
        except ValueError:
            return None
        f.material_index = self.mat_index(mat, None if uvs is not None else box_uv)
        f.smooth = smooth
        if uvs is not None:
            for loop, uv in zip(f.loops, uvs):
                loop[self.uv].uv = uv
        return f

    def add_bmesh(self, src: bmesh.BMesh, matrix: Matrix, mat, *, box_uv: float | None = 48.0, smooth=False):
        bmesh.ops.transform(src, matrix=matrix, verts=src.verts)
        src_uv = src.loops.layers.uv.active
        idx = self.mat_index(mat, box_uv)
        vmap = {v: self.bm.verts.new(v.co) for v in src.verts}
        for f in src.faces:
            try:
                nf = self.bm.faces.new([vmap[v] for v in f.verts])
            except ValueError:
                continue
            nf.material_index = idx
            nf.smooth = smooth or f.smooth
            if src_uv is not None:
                for l_new, l_old in zip(nf.loops, f.loops):
                    l_new[self.uv].uv = l_old[src_uv].uv
        src.free()

    def box(self, lo, hi, mat, *, rot=(0.0, 0.0, 0.0), pivot=None, bevel=0.0, box_uv=48.0):
        size = [abs(b - a) for a, b in zip(lo, hi)]
        c = Vector([(a + b) * 0.5 for a, b in zip(lo, hi)])
        tmp = bmesh.new()
        bmesh.ops.create_cube(tmp, size=1.0)
        bmesh.ops.transform(tmp, matrix=Matrix.Diagonal((*size, 1.0)), verts=tmp.verts)
        if bevel > 0.0:
            bmesh.ops.bevel(tmp, geom=list(tmp.edges), offset=bevel, segments=1, affect="EDGES", clamp_overlap=True)
        r = Euler([math.radians(a) for a in rot], "XYZ").to_matrix().to_4x4()
        pv = Vector(pivot) if pivot is not None else c
        m = Matrix.Translation(pv) @ r @ Matrix.Translation(c - pv)
        self.add_bmesh(tmp, m, mat, box_uv=box_uv)

    def hull(self, pts, mat, *, box_uv=48.0, smooth=False):
        tmp = bmesh.new()
        for p in pts:
            tmp.verts.new(Vector(p))
        res = bmesh.ops.convex_hull(tmp, input=list(tmp.verts))
        junk = list({g for g in list(res.get("geom_interior", [])) + list(res.get("geom_unused", [])) if isinstance(g, bmesh.types.BMVert)})
        if junk:
            bmesh.ops.delete(tmp, geom=junk, context="VERTS")
        bmesh.ops.dissolve_limit(tmp, angle_limit=math.radians(0.5), verts=list(tmp.verts), edges=list(tmp.edges))
        self.add_bmesh(tmp, Matrix.Identity(4), mat, box_uv=box_uv, smooth=smooth)

    def prism(self, p0, p1, w, d, mat, *, up=(0.0, 0.0, 1.0), box_uv=48.0):
        """Box from p0 to p1 with cross-section w (across) x d (along `up`)."""
        p0, p1, up = Vector(p0), Vector(p1), Vector(up).normalized()
        axis = p1 - p0
        length = axis.length
        if length < 1e-4:
            return
        z = axis.normalized()
        x = up.cross(z)
        if x.length < 1e-4:
            x = Vector((1, 0, 0)).cross(z)
        x.normalize()
        y = z.cross(x)
        rot = Matrix((x, y, z)).transposed().to_4x4()
        tmp = bmesh.new()
        bmesh.ops.create_cube(tmp, size=1.0)
        bmesh.ops.transform(tmp, matrix=Matrix.Diagonal((w, d, length, 1.0)), verts=tmp.verts)
        self.add_bmesh(tmp, Matrix.Translation((p0 + p1) * 0.5) @ rot, mat, box_uv=box_uv)

    def cyl(self, p0, p1, r, mat, *, seg=10, r1=None, caps=True, box_uv=48.0, smooth=True):
        p0, p1 = Vector(p0), Vector(p1)
        axis = p1 - p0
        length = axis.length
        if length < 1e-4:
            return
        tmp = bmesh.new()
        bmesh.ops.create_cone(tmp, cap_ends=caps, cap_tris=False, segments=seg, radius1=r, radius2=r if r1 is None else r1, depth=length)
        for f in tmp.faces:
            f.smooth = smooth and len(f.verts) == 4
        q = axis.normalized().to_track_quat("Z", "Y").to_matrix().to_4x4()
        self.add_bmesh(tmp, Matrix.Translation((p0 + p1) * 0.5) @ q, mat, box_uv=box_uv)

    def revolve(self, center, axis, profile, mats, seg, *, uv_fn=None, phase=0.0):
        """Surface of revolution. `profile` = [(r, h), ...] along `axis`; `mats[i]` / `uv_fn(i, ...)`
        style band i between profile[i] and profile[i + 1]. r == 0 points become fans."""
        c, ax = Vector(center), Vector(axis).normalized()
        ref = Vector((0, 0, 1)) if abs(ax.z) < 0.9 else Vector((1, 0, 0))
        u = (ref - ax * ref.dot(ax)).normalized()
        v = ax.cross(u)
        angles = [phase + 2.0 * math.pi * k / seg for k in range(seg)]

        def pt(r, h, a):
            return c + ax * h + (u * math.cos(a) + v * math.sin(a)) * r

        for i in range(len(profile) - 1):
            (r0, h0), (r1, h1) = profile[i], profile[i + 1]
            mat = mats[i]
            for k in range(seg):
                a0, a1 = angles[k], angles[(k + 1) % seg]
                quad = [pt(r0, h0, a0), pt(r0, h0, a1), pt(r1, h1, a1), pt(r1, h1, a0)]
                uvs = uv_fn(i, k, (r0, h0, a0), (r1, h1, a1)) if uv_fn else None
                if r0 < 1e-6:
                    f = self.face([quad[0], quad[2], quad[3]], mat, [uvs[0], uvs[2], uvs[3]] if uvs else None, smooth=True)
                elif r1 < 1e-6:
                    f = self.face(quad[:3], mat, uvs[:3] if uvs else None, smooth=True)
                else:
                    f = self.face(quad, mat, uvs, smooth=True)

    def is_empty(self) -> bool:
        return len(self.bm.faces) == 0

    def link(self, *, location=(0.0, 0.0, 0.0), sharp_deg=32.0) -> bpy.types.Object:
        bm = self.bm
        bmesh.ops.remove_doubles(bm, verts=list(bm.verts), dist=0.002)
        bmesh.ops.recalc_face_normals(bm, faces=list(bm.faces))
        thresh = math.radians(sharp_deg)
        for e in bm.edges:
            e.smooth = len(e.link_faces) == 2 and e.calc_face_angle(math.pi) < thresh and e.link_faces[0].material_index == e.link_faces[1].material_index
        # Tri-planar UVs (world units) for box-UV materials.
        for f in bm.faces:
            tile = self.box_uv_mats.get(f.material_index)
            if tile is None:
                continue
            n = f.normal
            ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
            inv = 1.0 / tile
            for loop in f.loops:
                co = loop.vert.co
                if az >= ax and az >= ay:
                    uv = (co.x * inv, co.y * inv)
                elif ax >= ay:
                    uv = (co.y * inv, co.z * inv)
                else:
                    uv = (co.x * inv, co.z * inv)
                loop[self.uv].uv = uv
        mesh = bpy.data.meshes.new(self.name)
        loc = Vector(location)
        bmesh.ops.translate(bm, vec=-loc, verts=list(bm.verts))
        bm.to_mesh(mesh)
        bm.free()
        for m in self.mats:
            mesh.materials.append(m)
        obj = bpy.data.objects.new(self.name, mesh)
        obj.location = loc
        bpy.context.scene.collection.objects.link(obj)
        return obj


# =============================================================================================
# Components
# =============================================================================================


def tyre_face_uv(r, a):
    k = TYRE_R / WHEEL_R
    return atlas_uv(TYRE_C[0] + math.cos(a) * r * k, TYRE_C[1] - math.sin(a) * r * k)


def build_wheel(part: Part, m: Mats, center, outward, *, lod1=False, radius=WHEEL_R):
    """Chunky cross-country tyre on a painted steel disc rim. `outward` is the axle direction
    pointing away from the car (rim face side). Every material's geometry is radially symmetric
    about `center` and spans the same +-extent along the axle (outer hub cap / inner brake drum),
    so each primitive's bounding-box centre is exactly the hub (the client's spin/steer pivot)."""
    s = radius / WHEEL_R
    if lod1:
        seg = 8
        profile = [(0.0, 3.6), (8.6, 3.4), (15.0, 3.3), (15.0, -3.3), (8.6, -3.4), (0.0, -3.6)]
        kinds = ["rim", "face", "tread", "face", "rim"]
    else:
        seg = 16
        profile = [
            (0.0, 4.3), (2.3, 3.9), (3.0, 2.9), (7.4, 2.3), (8.6, 3.7), (12.7, 4.7),
            (14.4, 4.2), (15.0, 3.2), (15.0, -3.2), (14.4, -4.2), (12.7, -4.7), (8.6, -3.7), (4.0, -3.2),
            (2.3, -3.9), (0.0, -4.3),
        ]
        kinds = ["hub", "rim", "rim", "rim", "face", "face", "shoulder", "tread", "shoulder", "face", "face", "rim", "rim", "hub"]
    profile = [(r * s, h * s) for r, h in profile]
    mats = [m.paint if k in ("hub", "rim") else m.atlas for k in kinds]
    tread_reps = 2

    def uv_fn(i, k, p0, p1):
        kind = kinds[i]
        (r0, h0, a0), (r1, h1, a1) = p0, p1
        if kind in ("hub", "rim"):
            return None
        if kind == "face":
            return [tyre_face_uv(r0, a0), tyre_face_uv(r0, a1), tyre_face_uv(r1, a1), tyre_face_uv(r1, a0)]
        # Tread strip wraps `tread_reps` times around the circumference.
        u0, v0, u1, v1 = TREAD
        t0 = (k * tread_reps / seg) % 1.0
        t1 = t0 + tread_reps / seg
        pu0, pu1 = u0 + (u1 - u0) * t0, u0 + (u1 - u0) * t1
        if kind == "tread":
            pv0, pv1 = v0 + 3.0, v1 - 3.0
        else:  # shoulder: outer rows of the strip
            pv0, pv1 = (v0, v0 + 3.0) if h0 > 0 else (v1 - 3.0, v1)
        return [atlas_uv(pu0, pv0), atlas_uv(pu1, pv0), atlas_uv(pu1, pv1), atlas_uv(pu0, pv1)]

    part.revolve(center, outward, profile, mats, seg, uv_fn=uv_fn, phase=math.pi / seg)


def fender(part: Part, m: Mats, xc, a0, a1, y_in, y_out, side, *, seg=12, base_r=19.5):
    """Rounded pressed-steel mudguard arching over a wheel centred at (xc, 15)."""
    prof = [  # (y fraction-or-abs, radial offset) closed loop: top surface then underside
        (y_in, 0.0),
        (y_in + (y_out - y_in) * 0.55, 1.4),
        (y_out - 1.0, 0.7),
        (y_out, -1.2),
        (y_out - 0.9, -1.8),
        (y_in, -1.3),
    ]
    rings = []
    for i in range(seg + 1):
        a = math.radians(a0 + (a1 - a0) * i / seg)
        ring = []
        for y, dr in prof:
            r = base_r + dr
            ring.append(Vector((xc + r * math.cos(a), side * y, 15.0 + r * math.sin(a))))
        rings.append(ring)
    n = len(prof)
    for i in range(seg):
        for j in range(n):
            q = [rings[i][j], rings[i + 1][j], rings[i + 1][(j + 1) % n], rings[i][(j + 1) % n]]
            part.face(q, m.paint, smooth=True)
    part.face(rings[0], m.paint)
    part.face(list(reversed(rings[-1])), m.paint)


def seat_back(p: Part, m: Mats, xr, yr, zr, chamfer, tilt_deg, pivot):
    """Backrest slab with chamfered top corners and a softly rounded front, tilted about Y."""
    (x0, x1), (y0, y1), (z0, z1) = xr, yr, zr
    rot = Matrix.Rotation(math.radians(tilt_deg), 4, "Y")
    pv = Vector(pivot)
    prof = [(y0, z0), (y1, z0), (y1, z1 - chamfer), (y1 - chamfer, z1), (y0 + chamfer, z1), (y0, z1 - chamfer)]
    pts = []
    for y, z in prof:
        pts.append((x0, y, z))
        pts.append((x1 - 0.8, y, z))
        # Front face pillowed 0.8u in the middle of the slab.
        yi = y + (0.9 if y == y0 else -0.9 if y == y1 else 0.0)
        zi = z + (0.9 if z == z0 else -0.9)
        pts.append((x1, yi, zi))
    pts = [tuple(pv + (rot @ (Vector(q) - pv))) for q in pts]
    p.hull(pts, m.seat, box_uv=32.0)


def lerp(a, b, t):
    return a + (b - a) * t


def bonnet_z(x):
    (x0, z0), (x1, z1) = BONNET_REAR, BONNET_FRONT
    return lerp(z0, z1, (x - x0) / (x1 - x0))


def deck_z(x):
    (x0, z0), (x1, z1) = DECK_FRONT, DECK_REAR
    return lerp(z0, z1, (x - x0) / (x1 - x0))


def side_panel(part: Part, m: Mats, side, *, arch_seg=8):
    """Slab tub side (x -58..34) with the rear wheel-arch cut, extruded SIDE_T inward."""
    xc, r = -50.0, 18.5
    a_start = math.degrees(math.asin(max(-1.0, min(1.0, (14.0 - 15.0) / r))))
    a_end = math.degrees(math.acos((-58.0 - xc) / r))
    pts = [(34.0, 14.0)]
    x_front = xc + r * math.cos(math.radians(a_start))
    pts.append((x_front, 14.0))
    for i in range(1, arch_seg + 1):
        a = math.radians(a_start + (a_end - a_start) * i / arch_seg)
        pts.append((xc + r * math.cos(a), 15.0 + r * math.sin(a)))
    pts += [(-58.0, BELT_Z), (34.0, BELT_Z)]
    y_out, y_in = side * SIDE_Y, side * (SIDE_Y - SIDE_T)
    outer = [Vector((x, y_out, z)) for x, z in pts]
    inner = [Vector((x, y_in, z)) for x, z in pts]
    part.face(outer, m.paint)
    part.face(list(reversed(inner)), m.paint)
    nn = len(pts)
    for i in range(nn):
        j = (i + 1) % nn
        part.face([outer[i], inner[i], inner[j], outer[j]], m.paint)


def build_hull(m: Mats, *, lod1=False) -> Part:
    p = Part("hull")
    detail = not lod1

    # ---- Nose (convex pressed-steel wedge, narrow below the fenders for steering lock) ----
    nose = []
    for y in (1, -1):
        nose += [
            (34.0, 24.0 * y, bonnet_z(34.0)), (34.0, 24.5 * y, 34.0), (34.0, 17.0 * y, 28.0), (34.0, 17.0 * y, 14.0),
            (74.0, 20.0 * y, bonnet_z(74.0)), (74.0, 20.5 * y, 33.5),
            (78.0, 17.5 * y, 32.0), (78.0, 16.0 * y, 28.0), (75.0, 15.0 * y, 17.0), (60.0, 16.5 * y, 14.5),
        ]
    p.hull(nose, m.paint)
    # Cowl sides closing the nose-to-tub step, scuttle top rail.
    for y in (1, -1):
        p.box((32.0, min(23.5 * y, 30.4 * y), 14.0), (36.0, max(23.5 * y, 30.4 * y), 45.5), m.paint)
    p.box((33.0, -30.4, 44.5), (36.5, 30.4, 46.6), m.paint, bevel=0.6 if detail else 0.0)

    # ---- Tub: slab sides, belt rails, floor, rear wheel wells ----
    for side in (1, -1):
        side_panel(p, m, side, arch_seg=8 if detail else 4)
        y0, y1 = sorted((side * (SIDE_Y - 2.0), side * (SIDE_Y + 0.6)))
        p.box((-58.0, y0, BELT_Z - 0.6), (34.0, y1, BELT_Z + 1.2), m.paint, bevel=0.5 if detail else 0.0)
        # Inner rear wheel-well hump (keeps the tyre out of the cabin).
        hump = []
        for a in range(0, 181, 15 if detail else 30):
            ar = math.radians(a)
            x, z = -50.0 + 19.5 * math.cos(ar), 15.0 + 19.5 * math.sin(ar)
            z = max(z, FLOOR_Z - 0.5)
            hump += [(x, side * 22.5, z), (x, side * (SIDE_Y - SIDE_T + 0.1), z)]
        p.hull(hump, m.paint)
    p.box((-31.5, -28.6, 14.0), (34.0, 28.6, FLOOR_Z), m.dark, box_uv=64.0)
    p.box((-58.0, -22.6, 14.0), (-31.5, 22.6, FLOOR_Z), m.dark, box_uv=64.0)
    if detail:
        # Ribbed floor mats (driver / passenger footwells, rear).
        for y in (1, -1):
            for i in range(4):
                x = 14.0 + i * 4.0
                p.box((x, y * 7.0 if y > 0 else -23.0, FLOOR_Z), (x + 1.4, 23.0 if y > 0 else -7.0, FLOOR_Z + 0.5), m.black, box_uv=32.0)
        # Door shut lines, hinges, handles and stamped ribs.
        for side in (1, -1):
            yo = side * (SIDE_Y + 0.15)
            ys = sorted((yo, side * (SIDE_Y - 0.2)))
            for x in (32.6, 0.6, -30.0):
                p.box((x - 0.35, ys[0], 15.0), (x + 0.35, ys[1], BELT_Z - 0.6), m.dark, box_uv=32.0)
            p.box((-30.0, ys[0], 16.6), (32.6, ys[1], 17.3), m.dark, box_uv=32.0)
            yh = sorted((side * SIDE_Y, side * (SIDE_Y + 1.0)))
            for hx in (31.4, -0.6):
                for hz in (22.0, 37.0):
                    p.box((hx - 1.6, yh[0], hz - 1.4), (hx + 1.0, yh[1], hz + 1.4), m.dark, box_uv=16.0)
                    p.cyl((hx + 0.9, side * (SIDE_Y + 1.0), hz - 1.6), (hx + 0.9, side * (SIDE_Y + 1.0), hz + 1.6), 0.55, m.dark, seg=6, box_uv=16.0)
            for x0 in (4.0, -27.5):
                p.box((x0 - 4.0, yh[0], 39.0), (x0, yh[1], 40.2), m.dark, bevel=0.2, box_uv=16.0)
            for xa, xb in ((5.0, 28.5), (-26.0, -3.5)):
                for z in (24.0, 29.5, 35.0):
                    y_r = sorted((side * SIDE_Y, side * (SIDE_Y + 0.7)))
                    p.box((xa, y_r[0], z - 0.8), (xb, y_r[1], z + 0.8), m.paint, box_uv=48.0)
        # Front apron ribs (pressed into the nose face).
        a, b = Vector((78.0, 0.0, 28.0)), Vector((75.0, 0.0, 17.0))
        nrm = Vector((11.0, 0.0, -3.0)).normalized()
        for t in (0.28, 0.52, 0.76):
            c = a.lerp(b, t) + nrm * 0.25
            w = 13.5 - 1.0 * t
            p.prism(c + Vector((0, -w, 0)), c + Vector((0, w, 0)), 1.4, 1.0, m.paint, up=nrm)
        # Bonnet centre seam + handle, tow hooks.
        p.prism((36.0, 0.0, bonnet_z(36.0) + 0.1), (73.0, 0.0, bonnet_z(73.0) + 0.1), 0.9, 0.5, m.paint, up=(0.17, 0, 0.98))
        p.box((75.0, -3.0, 35.5), (77.0, 3.0, 36.6), m.dark, box_uv=16.0)
        for y in (10.0, -10.0):
            p.box((73.0, y - 1.0, 15.0), (78.5, y + 1.0, 17.0), m.dark, box_uv=16.0)

    # ---- Fenders ----
    fseg = 12 if detail else 5
    for side in (1, -1):
        fender(p, m, 51.0, 8.0, 172.0, 16.5, 36.0, side, seg=fseg)
        fender(p, m, -50.0, 6.0, 174.0, 24.0, 36.0, side, seg=fseg)

    # ---- Rear engine block with sloping louvred deck ----
    rear = []
    for y in (1, -1):
        rear += [
            (-58.0, 30.0 * y, DECK_FRONT[1]), (-58.0, 30.0 * y, 33.0), (-58.0, 24.0 * y, 31.0), (-58.0, 24.0 * y, 14.0),
            (-74.0, 29.0 * y, DECK_REAR[1]), (-74.0, 29.0 * y, 33.0), (-74.0, 24.0 * y, 31.0),
            (-78.0, 26.0 * y, 32.0), (-78.0, 23.0 * y, 25.0), (-76.0, 22.0 * y, 17.0), (-66.0, 23.0 * y, 14.5),
        ]
    p.hull(rear, m.paint)
    deck_n = Vector((-(DECK_FRONT[1] - DECK_REAR[1]), 0.0, DECK_FRONT[0] - DECK_REAR[0])).normalized()
    deck_n = Vector((-deck_n.x, 0, abs(deck_n.z))) if deck_n.z < 0 else deck_n
    for yc in (11.5, -11.5):
        x0, x1 = -71.5, -63.0
        z0, z1 = deck_z(x0) + 0.35, deck_z(x1) + 0.35
        lu0, lv0, lu1, lv1 = LOUVRE
        quad = [(x0, yc - 8.0, z0), (x0, yc + 8.0, z0), (x1, yc + 8.0, z1), (x1, yc - 8.0, z1)]
        uvs = [atlas_uv(lu0, lv1), atlas_uv(lu1, lv1), atlas_uv(lu1, lv0), atlas_uv(lu0, lv0)]
        p.face(quad, m.atlas, uvs)
        if detail:
            # Raised frame around the louvre panel.
            p.prism((x0 - 0.6, yc - 8.6, deck_z(x0 - 0.6) + 0.3), (x1 + 0.6, yc - 8.6, deck_z(x1 + 0.6) + 0.3), 1.0, 0.7, m.paint, up=deck_n)
            p.prism((x0 - 0.6, yc + 8.6, deck_z(x0 - 0.6) + 0.3), (x1 + 0.6, yc + 8.6, deck_z(x1 + 0.6) + 0.3), 1.0, 0.7, m.paint, up=deck_n)
    if detail:
        # Tail lamps, exhaust, engine lid handle.
        for y in (19.0, -19.0):
            p.cyl((-77.4, y, 29.0), (-79.0, y, 29.0), 1.6, m.dark, seg=8, box_uv=16.0)
        p.cyl((-74.0, -13.0, 18.0), (-80.5, -13.0, 18.6), 1.3, m.black, seg=8, box_uv=16.0)
        p.box((-79.2, -3.0, 30.5), (-77.6, 3.0, 31.6), m.dark, box_uv=16.0)
        # Axles / torsion tube visible through the arches.
        p.box((48.5, -21.0, 12.5), (53.5, 21.0, 16.5), m.dark, box_uv=32.0)
        for y in (1, -1):
            p.cyl((-50.0, y * 10.0, 15.0), (-50.0, y * 24.5, 15.0), 1.8, m.dark, seg=8, box_uv=32.0)

    # ---- Windscreen ----
    rake = math.radians(12.0)
    base_x, base_z, top_z = 35.0, 46.5, 63.5
    top_x = base_x - (top_z - base_z) * math.tan(rake)
    fw = 1.6
    for y in (1, -1):
        p.prism((base_x, y * 28.6, base_z - 0.5), (top_x, y * 28.6, top_z), fw, fw, m.paint, up=(1, 0, 0))
    p.prism((top_x, -29.4, top_z - 0.6), (top_x, 29.4, top_z - 0.6), fw, fw * 1.2, m.paint, up=(math.cos(rake), 0, math.sin(rake)))
    p.prism((base_x, -28.6, base_z + 0.2), (base_x, 28.6, base_z + 0.2), fw, fw, m.paint, up=(math.cos(rake), 0, math.sin(rake)))
    glass = [(base_x, -27.8, base_z + 0.8), (base_x, 27.8, base_z + 0.8), (top_x + 0.3, 27.8, top_z - 1.3), (top_x + 0.3, -27.8, top_z - 1.3)]
    p.face(glass, m.glass, [(0, 0), (1, 0), (1, 1), (0, 1)])
    if detail:
        # Windscreen hinge knuckles + single wiper.
        for y in (1, -1):
            p.cyl((base_x, y * 30.6, base_z), (base_x, y * 27.0, base_z), 1.0, m.dark, seg=6, box_uv=16.0)
        p.prism((top_x + 0.5, 19.0, top_z - 1.5), (top_x + 2.4, 12.5, top_z - 9.5), 0.45, 0.35, m.black, up=(1, 0, 0))

    # ---- Dashboard, gauges, steering ----
    p.box((29.0, -28.4, 31.0), (34.0, 28.4, 45.0), m.paint)
    p.box((27.8, -28.4, 43.6), (34.0, 28.4, 45.8), m.paint, bevel=0.7 if detail else 0.0)
    if detail:
        for gy in (4.5, -3.5):
            p.cyl((29.1, gy, 39.0), (28.4, gy, 39.0), 2.9, m.black, seg=12, box_uv=16.0)
            ring = []
            uvs = []
            for k in range(12):
                a = 2.0 * math.pi * k / 12.0
                ring.append((28.3, gy + 2.3 * math.cos(a), 39.0 + 2.3 * math.sin(a)))
                uvs.append(atlas_uv(LENS_C[0] + LENS_R * math.cos(a), LENS_C[1] - LENS_R * math.sin(a)))
            p.face(ring, m.atlas, uvs)
        # Switch panel + grab handle on the passenger side.
        p.box((28.6, -6.0, 36.0), (29.1, 2.0, 40.0), m.black, box_uv=16.0)
        p.prism((28.0, -24.0, 42.5), (28.0, -12.0, 42.5), 0.9, 0.9, m.black, up=(1, 0, 0))
        # Pedals, gear and hand-brake levers.
        for py in (11.0, 15.5, 20.0):
            p.box((27.0, py - 1.2, 20.0), (27.8, py + 1.2, 24.5), m.dark, box_uv=16.0)
        p.prism((18.0, 3.0, FLOOR_Z), (14.0, 3.0, 31.0), 0.8, 0.8, m.dark)
        p.cyl((14.0, 3.0, 31.5), (14.0, 3.0, 33.5), 1.2, m.black, seg=8, box_uv=16.0)
        p.prism((12.0, 2.0, FLOOR_Z), (4.0, 2.0, 27.0), 0.8, 0.8, m.dark)
    # Steering column + three-spoke wheel (left-hand drive).
    hub = Vector((23.0, 15.0, 44.5))
    nrm = Vector((-0.78, 0.0, 0.62)).normalized()
    p.cyl((30.0, 15.0, 38.5), hub + nrm * 0.5, 0.85, m.dark, seg=8, box_uv=16.0)
    swr, tube = 6.6, 0.7
    rim_seg, tube_seg = (16, 4) if detail else (8, 3)
    uu = Vector((0.0, 1.0, 0.0))
    vv = nrm.cross(uu).normalized()
    rings = []
    for i in range(rim_seg):
        a = 2.0 * math.pi * i / rim_seg
        dirv = uu * math.cos(a) + vv * math.sin(a)
        ring = []
        for j in range(tube_seg):
            b = 2.0 * math.pi * j / tube_seg
            ring.append(hub + dirv * (swr + tube * math.cos(b)) + nrm * (tube * math.sin(b)))
        rings.append(ring)
    for i in range(rim_seg):
        for j in range(tube_seg):
            i2, j2 = (i + 1) % rim_seg, (j + 1) % tube_seg
            p.face([rings[i][j], rings[i2][j], rings[i2][j2], rings[i][j2]], m.black, smooth=True)
    for a in (90.0, 210.0, 330.0):
        ar = math.radians(a)
        dirv = uu * math.cos(ar) + vv * math.sin(ar)
        p.prism(hub, hub + dirv * swr, 0.7, 0.45, m.dark, up=nrm)
    p.cyl(hub - nrm * 0.4, hub + nrm * 0.9, 1.4, m.black, seg=8, box_uv=16.0)

    # ---- Seats ----
    bev = 1.1 if detail else 0.0
    for y in (15.0, -15.0):
        p.box((-9.0, y - 6.5, FLOOR_Z), (9.0, y + 6.5, 25.0), m.dark, box_uv=32.0)
        p.box((-11.0, y - 8.0, 25.0), (11.0, y + 8.0, 30.5), m.seat, bevel=bev, box_uv=32.0)
        seat_back(p, m, (-13.5, -8.5), (y - 8.0, y + 8.0), (29.5, 49.0), 4.5 if detail else 2.5, -12.0, (-11.0, y, 29.5))
    p.box((-52.0, -21.5, FLOOR_Z), (-33.0, 21.5, 26.5), m.dark, box_uv=32.0)
    p.box((-54.0, -22.4, 26.5), (-31.0, 22.4, 32.5), m.seat, bevel=bev, box_uv=32.0)
    seat_back(p, m, (-57.8, -53.0), (-22.4, 22.4), (31.5, 50.0), 5.0 if detail else 2.5, -10.0, (-55.0, 0.0, 31.5))
    if detail:
        # Seat cushion piping (pleat lines) on the rear bench and front buckets.
        for yy in (-11.2, 0.0, 11.2):
            p.box((-53.6, yy - 0.3, 32.4), (-31.4, yy + 0.3, 32.9), m.black, box_uv=16.0)

    # ---- Folded canvas top, bows ----
    roll_c = Vector((-64.0, 0.0, deck_z(-64.0) + 4.6))
    roll_r, roll_len = 5.6, 27.0
    rseg = 14 if detail else 8
    cu0, cv0, cu1, cv1 = CANVAS
    ring_pts = []
    for k in range(rseg + 1):
        a = 2.0 * math.pi * k / rseg
        ring_pts.append((roll_r * math.cos(a), roll_r * 0.82 * math.sin(a)))
    for k in range(rseg):
        (x0, z0), (x1, z1) = ring_pts[k], ring_pts[k + 1]
        q = [
            roll_c + Vector((x0, -roll_len, z0)), roll_c + Vector((x0, roll_len, z0)),
            roll_c + Vector((x1, roll_len, z1)), roll_c + Vector((x1, -roll_len, z1)),
        ]
        ua, ub = lerp(cu0, cu1, k / rseg), lerp(cu0, cu1, (k + 1) / rseg)
        p.face(q, m.atlas, [atlas_uv(ua, cv0), atlas_uv(ua, cv1), atlas_uv(ub, cv1), atlas_uv(ub, cv0)], smooth=True)
    for sgn in (1, -1):
        cap = [roll_c + Vector((x, sgn * roll_len, z)) for x, z in ring_pts[:-1]]
        p.face(cap if sgn > 0 else list(reversed(cap)), m.atlas, [atlas_uv(lerp(cu0, cu1, 0.5 + 0.08 * x), lerp(cv0, cv1, 0.5 + 0.08 * z)) for x, z in ring_pts[:-1]])
    if detail:
        for ys in (-14.0, 14.0):
            strap = []
            for k in range(rseg):
                a = 2.0 * math.pi * k / rseg
                strap.append(Vector((roll_c.x + (roll_r + 0.25) * math.cos(a), ys, roll_c.z + (roll_r * 0.82 + 0.25) * math.sin(a))))
            for k in range(rseg):
                a0, a1 = strap[k], strap[(k + 1) % rseg]
                p.face([a0 + Vector((0, -0.9, 0)), a1 + Vector((0, -0.9, 0)), a1 + Vector((0, 0.9, 0)), a0 + Vector((0, 0.9, 0))], m.black, smooth=True)
        # Hood bow pivots on the body sides.
        for y in (1, -1):
            p.prism((-57.5, y * 29.2, BELT_Z + 0.5), (-63.0, y * 28.0, roll_c.z + 1.0), 1.1, 0.8, m.dark, up=(0, 1, 0))

    # ---- Spare wheel lying in the bonnet recess ----
    th = math.atan2(BONNET_REAR[1] - BONNET_FRONT[1], BONNET_FRONT[0] - BONNET_REAR[0])
    bn = Vector((math.sin(th), 0.0, math.cos(th)))
    sx = 56.0
    surf = Vector((sx, 0.0, bonnet_z(sx)))
    # Recess pan (dark ring reads as the pressed well around the tyre).
    pan = []
    for k in range(16 if detail else 8):
        a = 2.0 * math.pi * k / (16 if detail else 8)
        along = Vector((math.cos(th), 0.0, -math.sin(th)))
        pan.append(surf + bn * 0.08 + along * 15.8 * math.cos(a) + Vector((0, 15.8 * math.sin(a), 0)))
    p.face(pan, m.black)
    build_wheel(p, m, surf + bn * 2.0, bn, lod1=lod1, radius=14.0)
    if detail:
        p.prism(surf + bn * 6.6 + Vector((0, -2.2, 0)), surf + bn * 6.6 + Vector((0, 2.2, 0)), 1.2, 0.8, m.dark, up=bn)

    # ---- Headlamp (left fender) + Notek convoy lamp (right fender) ----
    a = math.radians(57.0)
    lx, lz = 51.0 + 21.6 * math.cos(a), 15.0 + 21.6 * math.sin(a)
    ly = 28.0
    p.cyl((lx - 5.5, ly, lz + 3.6), (lx - 0.5, ly, lz + 3.6), 1.8, m.paint, r1=3.6, seg=12 if detail else 8, box_uv=16.0)
    p.cyl((lx - 0.5, ly, lz + 3.6), (lx + 1.2, ly, lz + 3.6), 3.7, m.dark, seg=12 if detail else 8, box_uv=16.0)
    lens = []
    luv = []
    lseg = 12 if detail else 8
    for k in range(lseg):
        aa = 2.0 * math.pi * k / lseg
        lens.append((lx + 1.25, ly + 3.2 * math.cos(aa), lz + 3.6 + 3.2 * math.sin(aa)))
        luv.append(atlas_uv(LENS_C[0] + LENS_R * math.cos(aa), LENS_C[1] - LENS_R * math.sin(aa)))
    p.face(lens, m.atlas, luv)
    p.box((lx - 3.5, ly - 0.9, lz - 1.5), (lx - 1.5, ly + 0.9, lz + 1.0), m.dark, box_uv=16.0)
    if detail:
        p.box((lx - 3.0, -ly - 1.6, lz + 0.2), (lx + 0.6, -ly + 1.6, lz + 3.0), m.dark, bevel=0.4, box_uv=16.0)

    # ---- Jerry can in its bracket (left rear quarter) and pioneer shovel (right) ----
    jc_lo, jc_hi = Vector((-55.0, 30.6, 36.2)), Vector((-36.5, 37.0, 50.0))
    p.box(jc_lo, jc_hi, m.grey, bevel=0.8 if detail else 0.0, box_uv=24.0)
    if detail:
        mid = (jc_lo + jc_hi) * 0.5
        yx = jc_hi.y + 0.15
        for s in (1, -1):
            p.prism((mid.x - 7.5, yx, mid.z - 5.5 * s), (mid.x + 7.5, yx, mid.z + 5.5 * s), 1.2, 0.5, m.grey, up=(0, 1, 0))
        for hx in (-3.5, 0.0, 3.5):
            p.box((mid.x + hx - 0.6, 32.6, jc_hi.z), (mid.x + hx + 0.6, 35.0, jc_hi.z + 2.0), m.grey, box_uv=16.0)
        p.cyl((jc_lo.x + 2.0, 31.8, jc_hi.z), (jc_lo.x + 2.0, 31.8, jc_hi.z + 2.2), 1.1, m.grey, seg=6, box_uv=16.0)
        for bx in (jc_lo.x + 3.0, jc_hi.x - 3.0):
            p.box((bx - 0.9, 30.4, jc_lo.z - 0.6), (bx + 0.9, jc_hi.y + 0.5, jc_hi.z - 2.0), m.black, box_uv=16.0)
        p.box((jc_lo.x - 0.6, 30.2, jc_lo.z - 1.2), (jc_hi.x + 0.6, jc_hi.y + 0.7, jc_lo.z), m.dark, box_uv=16.0)
        # Shovel: blade + handle strapped to the right rear quarter.
        p.box((-56.0, -31.2, 33.5), (-47.0, -30.2, 42.0), m.dark, bevel=0.3, box_uv=16.0)
        p.prism((-47.0, -30.9, 37.8), (-30.5, -30.9, 39.5), 1.3, 1.3, m.black, up=(0, 1, 0))
        p.box((-42.0, -31.6, 36.0), (-40.4, -30.0, 41.5), m.black, box_uv=16.0)

    return p


def build_scene(m: Mats, *, lod1: bool) -> list[bpy.types.Object]:
    objs = [build_hull(m, lod1=lod1).link()]
    for name, (x, y) in WHEELS.items():
        w = Part(name)
        build_wheel(w, m, (x, y, WHEEL_R), (0.0, 1.0 if y > 0 else -1.0, 0.0), lod1=lod1)
        objs.append(w.link(location=(x, y, WHEEL_R), sharp_deg=40.0))
    for tag, loc in SEAT_TAGS.items():
        e = bpy.data.objects.new(tag, None)
        e.empty_display_type = "ARROWS"
        e.empty_display_size = 6.0
        e.location = loc
        bpy.context.scene.collection.objects.link(e)
        objs.append(e)
    return objs


# =============================================================================================
# Preview renders & export
# =============================================================================================


def render_detail_sheet(out_png: Path, panel=512, samples=24) -> None:
    """Extra 3x2 sheet: driver POV, rear-passenger POV, top-down, left side, rear 3/4, low front."""
    scene = bpy.context.scene
    scene.render.engine = "CYCLES"
    scene.cycles.device = "CPU"
    scene.cycles.samples = samples
    scene.cycles.use_denoising = False
    scene.render.resolution_x = panel
    scene.render.resolution_y = panel
    scene.render.image_settings.file_format = "PNG"
    world = bpy.data.worlds.new("detail_world")
    world.use_nodes = True
    bg = world.node_tree.nodes.get("Background")
    bg.inputs["Color"].default_value = (0.42, 0.47, 0.55, 1.0)
    bg.inputs["Strength"].default_value = 1.0
    scene.world = world
    sun = bpy.data.objects.new("sun", bpy.data.lights.new("sun", "SUN"))
    sun.data.energy = 4.0
    sun.rotation_euler = Euler((math.radians(50), math.radians(10), math.radians(-35)), "XYZ")
    scene.collection.objects.link(sun)
    bm_g = bmesh.new()
    bmesh.ops.create_grid(bm_g, x_segments=1, y_segments=1, size=600.0)
    gmat = bpy.data.materials.new("_ground")
    _, gb = prop_lib._ensure_principled(gmat)
    gb.inputs["Base Color"].default_value = (0.13, 0.12, 0.09, 1.0)
    ground = prop_lib._link_mesh_object("_ground", bm_g, gmat)
    cam = bpy.data.objects.new("cam", bpy.data.cameras.new("cam"))
    scene.collection.objects.link(cam)
    scene.camera = cam
    views = [
        ((8.0, 15.0, 56.5), (60.0, 15.0, 40.0), 24.0),  # driver eye
        ((-33.0, -15.0, 58.0), (20.0, 0.0, 38.0), 22.0),  # rear passenger eye
        ((0.0, 0.0, 420.0), (0.0, 0.0, 0.0), 40.0),  # top down
        ((0.0, 330.0, 36.0), (0.0, 0.0, 30.0), 40.0),  # left side
        ((-210.0, -190.0, 130.0), (0.0, 0.0, 28.0), 40.0),  # rear 3/4
        ((190.0, 120.0, 22.0), (0.0, 0.0, 30.0), 34.0),  # low front 3/4
    ]
    tiles = []
    import tempfile

    with tempfile.TemporaryDirectory() as td:
        for i, (pos, tgt, lens) in enumerate(views):
            cam.data.lens = lens
            cam.data.clip_start = 0.5
            cam.data.clip_end = 5000.0
            cam.location = Vector(pos)
            d = (Vector(tgt) - Vector(pos)).normalized()
            cam.rotation_euler = d.to_track_quat("-Z", "Y").to_euler()
            fp = Path(td) / f"v{i}.png"
            scene.render.filepath = str(fp)
            bpy.ops.render.render(write_still=True)
            img = bpy.data.images.load(str(fp))
            arr = np.empty(panel * panel * 4, dtype=np.float32)
            img.pixels.foreach_get(arr)
            tiles.append(arr.reshape((panel, panel, 4)))
            bpy.data.images.remove(img)
    grid = np.zeros((panel * 2, panel * 3, 4), dtype=np.float32)
    for i, t in enumerate(tiles):
        r, c = divmod(i, 3)
        grid[(1 - r) * panel : (2 - r) * panel, c * panel : (c + 1) * panel] = t
    out = bpy.data.images.new("_detail", width=panel * 3, height=panel * 2, alpha=True)
    out.pixels.foreach_set(grid.ravel())
    out.filepath_raw = str(out_png)
    out.file_format = "PNG"
    out.save()
    for o in (sun, ground, cam):
        bpy.data.objects.remove(o, do_unlink=True)
    scene.world = None


def export(path: Path) -> None:
    strip_preview_nodes()
    bpy.ops.object.select_all(action="DESELECT")
    for obj in bpy.context.scene.objects:
        if obj.type in ("MESH", "EMPTY") and not obj.name.startswith("_"):
            obj.select_set(True)
    bpy.ops.export_scene.gltf(
        filepath=str(path),
        export_format="GLB",
        use_selection=True,
        export_yup=True,
        export_apply=True,
        export_normals=True,
        export_texcoords=True,
        export_materials="EXPORT",
        export_image_format="AUTO",
        export_vertex_color="NONE",
        export_animations=False,
        export_skins=False,
        export_morph=False,
        export_extras=True,
        export_cameras=False,
        export_lights=False,
    )


def tri_count() -> int:
    n = 0
    for obj in bpy.context.scene.objects:
        if obj.type == "MESH" and not obj.name.startswith("_"):
            for poly in obj.data.polygons:
                n += len(poly.vertices) - 2
    return n


def main() -> None:
    args = parse_args()
    out_dir = Path(args.out_dir).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    for lod1 in (False, True):
        prop_lib.reset_scene()
        mats = Mats(manifest)
        build_scene(mats, lod1=lod1)
        print(f"[light_car] {'LOD1' if lod1 else 'LOD0'} triangles: {tri_count()}")
        if not lod1 and not args.skip_preview:
            prop_lib.render_preview_sheet(out_dir / "preview.png", panel_size=512, samples=24, show_collision_panel=False)
            render_detail_sheet(out_dir / "preview_detail.png")
        export(out_dir / (f"{NAME}_lod1.glb" if lod1 else f"{NAME}.glb"))


if __name__ == "__main__":
    main()
