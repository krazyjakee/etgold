"""Shared Blender helpers for Dublon Island props, tunnel kit and vehicles.

Imported by the `build.py` / `build_*.py` scripts under maps/dublonisland/props/. Extends the
ETGold prop pipeline (`.agents/skills/etgold-prop-pipeline/scripts/blender_prop_lib.py` and
`blender_mesh_kit.py`) with:

* `Mats`: stock VFS materials (referenced by path only; `/var/tmp` preview copies are stripped
  before export) with optional vehicle tint, and original embedded materials.
* Profile helpers: arch / vault cross-sections, swept ring solids (straight or curved), closed
  prism solids and EXACT booleans for portals and junctions.
* Convex collision helpers that split swept rings into per-segment `col_*` hulls.
* `export_vehicle_glb` (meshes + `tag_*` empties, no collision) and `export_prop_glb`.

Conventions: id Tech 3 Z-up, 1 Blender unit = 1 Quake unit, +X forward, origin on the ground.
"""

from __future__ import annotations

import json
import math
import sys
from pathlib import Path
from typing import Callable, Sequence

KIT_DIR = Path(__file__).resolve().parent
MAP_DIR = KIT_DIR.parent
REPO_ROOT = MAP_DIR
for _cand in [KIT_DIR, *KIT_DIR.parents]:
    if (_cand / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts").is_dir():
        REPO_ROOT = _cand
        break
sys.path.insert(0, str(REPO_ROOT / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts"))

import bmesh  # noqa: E402
import bpy  # noqa: E402
from mathutils import Matrix, Vector  # noqa: E402

import blender_prop_lib as prop_lib  # noqa: E402
from blender_mesh_kit import Acc, frame_from_axis, hash01, rot_deg  # noqa: E402,F401

PREVIEW_MANIFEST = Path("/var/tmp/etgold-prop-cache/dublon/textures.json")
TEX_DIR = KIT_DIR / "textures"

# Stock W:ET textures used across the kit (VFS paths only, never embedded).
TEX_CONCRETE_BOARD = "textures/miltary_wall/concrete_m01"  # horizontal board-formed concrete
TEX_CONCRETE = "textures/miltary_wall/concrete_c05"  # rough cast concrete
TEX_ROCK = "textures/stone/mxrock3_a"  # dark weathered rock (basalt)
TEX_TIMBER = "textures/wood/wood_m13"  # rough sawn timber
TEX_PLANKS = "textures/wood/wood_m02"  # horizontal planking (boat strakes)
TEX_DECK = "textures/town_wood/wood_c01"  # weathered grey planks
TEX_STEEL = "textures/metal_misc/metal_m04g2"  # painted grey-green steel
TEX_RUST = "textures/metal_misc/metal_m06"  # rusty riveted steel
TEX_DARK = "textures/metal_misc/ametal_m04a"  # dark gunmetal / rubber


def load_manifest() -> dict:
    if PREVIEW_MANIFEST.is_file():
        data = json.loads(PREVIEW_MANIFEST.read_text())
        return data.get("textures", data)
    return {}


class Mats:
    """Material factory with caching. `vehicle=True` sets an explicit linear tint as the glTF
    baseColorFactor (vehicle GLBs multiply it with the stock texture)."""

    def __init__(self, vehicle: bool = False):
        self.vehicle = vehicle
        self.manifest = load_manifest()
        self._cache: dict[str, bpy.types.Material] = {}

    def vfs(self, path: str, *, tint=(1.0, 1.0, 1.0), rough=0.85, metal=0.0,
            key: str | None = None, double_sided=False) -> bpy.types.Material:
        # Material names ARE the VFS path, so one material per path (first tint wins); a second
        # tint of the same texture would get a ".001" suffix and no longer resolve in the VFS.
        key = path
        if key in self._cache:
            return self._cache[key]
        mat = prop_lib.make_vfs_material(path, roughness=rough, metallic=metal,
                                         preview_manifest=self.manifest,
                                         double_sided=double_sided)
        if self.vehicle:
            lin = (*tint, 1.0)
            mat["etgold_tint_linear"] = list(lin)
            nt = mat.node_tree
            bsdf = nt.nodes.get("Principled BSDF")
            bsdf.inputs["Base Color"].default_value = lin
            tex = nt.nodes.get("ETGOLD_PREVIEW_ONLY_TEX")
            if tex is not None:
                mul = nt.nodes.new("ShaderNodeMix")
                mul.data_type = "RGBA"
                mul.blend_type = "MULTIPLY"
                mul.name = "ETGOLD_PREVIEW_ONLY_MUL"
                mul[prop_lib.PREVIEW_ONLY_PROP] = True
                mul.inputs[0].default_value = 1.0
                nt.links.new(tex.outputs["Color"], mul.inputs[6])
                mul.inputs[7].default_value = lin
                nt.links.new(mul.outputs[2], bsdf.inputs["Base Color"])
        self._cache[key] = mat
        return mat

    def original(self, name: str, albedo: Path, normal: Path | None = None,
                 orm: Path | None = None, rough=0.85, alpha_mode="OPAQUE",
                 double_sided=False) -> bpy.types.Material:
        if name in self._cache:
            return self._cache[name]
        mat = prop_lib.make_original_material(name, albedo, normal_path=normal, orm_path=orm,
                                              roughness=rough, alpha_mode=alpha_mode,
                                              double_sided=double_sided)
        self._cache[name] = mat
        return mat

    def factor(self, name: str, srgb, rough=0.5, metal=0.0, alpha=1.0, emissive=None):
        if name in self._cache:
            return self._cache[name]
        mat = bpy.data.materials.new(name)
        mat["etgold_material_source"] = "factor"
        _, bsdf = prop_lib._ensure_principled(mat)
        bsdf.inputs["Base Color"].default_value = (*[prop_lib.srgb_to_linear(c) for c in srgb], 1)
        bsdf.inputs["Roughness"].default_value = rough
        bsdf.inputs["Metallic"].default_value = metal
        if emissive is not None and "Emission Color" in bsdf.inputs:
            bsdf.inputs["Emission Color"].default_value = (*emissive, 1.0)
            bsdf.inputs["Emission Strength"].default_value = 1.0
        self._cache[name] = mat
        return mat


# =============================================================================================
# Profiles (YZ cross-sections, listed left-bottom -> crown -> right-bottom)
# =============================================================================================
def vault_profile(half_w: float, spring_z: float, floor_z: float, n_arch: int,
                  rise: float | None = None) -> list[tuple[float, float]]:
    """Vertical walls to the springline, then a circular (rise == half_w) or segmental arch."""
    rise = half_w if rise is None else rise
    pts = [(-half_w, floor_z), (-half_w, spring_z)]
    if abs(rise - half_w) < 1e-6:
        for k in range(1, n_arch):
            a = math.pi - math.pi * k / n_arch
            pts.append((half_w * math.cos(a), spring_z + half_w * math.sin(a)))
    else:
        R = (half_w * half_w + rise * rise) / (2.0 * rise)
        cz = spring_z + rise - R
        a0 = math.atan2(spring_z - cz, -half_w)
        a1 = math.atan2(spring_z - cz, half_w)
        for k in range(1, n_arch):
            a = a0 + (a1 - a0) * k / n_arch
            pts.append((R * math.cos(a), cz + R * math.sin(a)))
    pts += [(half_w, spring_z), (half_w, floor_z)]
    return pts


def arch_z(profile, y):
    """Height of a profile's upper boundary at lateral position y (linear between points)."""
    best = None
    for (y0, z0), (y1, z1) in zip(profile[:-1], profile[1:]):
        if min(y0, y1) - 1e-6 <= y <= max(y0, y1) + 1e-6 and abs(y1 - y0) > 1e-9:
            t = (y - y0) / (y1 - y0)
            z = z0 + (z1 - z0) * t
            best = z if best is None else max(best, z)
    return best


# =============================================================================================
# Frames (local profile plane -> world).  Profile point (y, z) maps to frame @ (0, y, z).
# =============================================================================================
def straight_frames(x0: float, x1: float, steps: int = 1) -> list[Matrix]:
    return [Matrix.Translation((x0 + (x1 - x0) * k / steps, 0.0, 0.0)) for k in range(steps + 1)]


def arc_frames(radius: float, deg: float, steps: int, start=(0.0, 0.0), left=True) -> list[Matrix]:
    """Frames along a horizontal arc starting at `start` heading +X, turning left (+Y)."""
    sgn = 1.0 if left else -1.0
    cx, cy = start[0], start[1] + sgn * radius
    out = []
    for k in range(steps + 1):
        th = math.radians(deg) * k / steps
        px = cx + radius * math.sin(th)
        py = cy - sgn * radius * math.cos(th)
        out.append(Matrix.Translation((px, py, 0.0)) @ Matrix.Rotation(sgn * th, 4, "Z"))
    return out


def yaw_frames(frames: list[Matrix], deg: float, offset=(0.0, 0.0, 0.0)) -> list[Matrix]:
    m = Matrix.Translation(offset) @ Matrix.Rotation(math.radians(deg), 4, "Z")
    return [m @ f for f in frames]


def _pt(frame: Matrix, yz) -> Vector:
    return frame @ Vector((0.0, yz[0], yz[1]))


def sweep_ring(acc: Acc, inner, outer, frames: list[Matrix], *, cap0=True, cap1=True,
               close_bottom=True) -> None:
    """Closed solid between `inner` and `outer` profiles swept through `frames`."""
    n = len(inner)
    assert n == len(outer)
    for f0, f1 in zip(frames[:-1], frames[1:]):
        for k in range(n - 1):
            # inner surface (faces the tunnel axis), outer surface (faces away)
            acc.poly([_pt(f0, inner[k]), _pt(f0, inner[k + 1]), _pt(f1, inner[k + 1]), _pt(f1, inner[k])])
            acc.poly([_pt(f0, outer[k]), _pt(f1, outer[k]), _pt(f1, outer[k + 1]), _pt(f0, outer[k + 1])])
        if close_bottom:
            for k in (0, n - 1):
                acc.poly([_pt(f0, inner[k]), _pt(f1, inner[k]), _pt(f1, outer[k]), _pt(f0, outer[k])])
    for f, on in ((frames[0], cap0), (frames[-1], cap1)):
        if not on:
            continue
        for k in range(n - 1):
            acc.poly([_pt(f, inner[k]), _pt(f, outer[k]), _pt(f, outer[k + 1]), _pt(f, inner[k + 1])])


def sweep_slab(acc: Acc, half_w: float, z0: float, z1: float, frames: list[Matrix]) -> None:
    inner = [(-half_w, z1), (half_w, z1)]
    outer = [(-half_w, z0), (half_w, z0)]
    sweep_ring(acc, inner, outer, frames)


def col_sweep_ring(label: str, inner, outer, frames: list[Matrix], *, group: int = 1,
                   surface: str = "", frame_stride: int = 1, clip=False) -> int:
    """Convex collision hulls covering a swept ring: one per (profile segment group, frame
    interval). Returns the number of hulls created."""
    n = len(inner)
    count = 0
    fr = frames[::frame_stride]
    if fr[-1] is not frames[-1]:
        fr.append(frames[-1])
    for fi, (f0, f1) in enumerate(zip(fr[:-1], fr[1:])):
        k = 0
        while k < n - 1:
            k1 = min(k + group, n - 1)
            pts = []
            for f in (f0, f1):
                for j in range(k, k1 + 1):
                    pts.append(_pt(f, inner[j]))
                    pts.append(_pt(f, outer[j]))
            prop_lib.add_col_hull(f"{label}_{fi}_{k}", pts, surface=surface, clip=clip)
            count += 1
            k = k1
    return count


# =============================================================================================
# Closed prisms + booleans
# =============================================================================================
def prism_object(name: str, poly_yz, frames: list[Matrix], material) -> bpy.types.Object:
    """Closed solid from a convex (or simple) YZ polygon swept through frames (caps included)."""
    bm = bmesh.new()
    rings = [[bm.verts.new(_pt(f, p)) for p in poly_yz] for f in frames]
    n = len(poly_yz)
    for r0, r1 in zip(rings[:-1], rings[1:]):
        for k in range(n):
            a, b = k, (k + 1) % n
            bm.faces.new([r0[a], r1[a], r1[b], r0[b]])
    bm.faces.new(list(reversed(rings[0])))
    bm.faces.new(rings[-1])
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    return prop_lib._link_mesh_object(name, bm, material)


def box_object(name, lo, hi, material) -> bpy.types.Object:
    bm = bmesh.new()
    bmesh.ops.create_cube(bm, size=1.0)
    c = [(a + b) / 2 for a, b in zip(lo, hi)]
    s = [abs(b - a) for a, b in zip(lo, hi)]
    bmesh.ops.transform(bm, matrix=Matrix.Translation(c) @ Matrix.Diagonal((*s, 1.0)), verts=bm.verts)
    return prop_lib._link_mesh_object(name, bm, material)


def boolean(base: bpy.types.Object, cutters: Sequence[bpy.types.Object], op: str) -> bpy.types.Object:
    """Apply EXACT booleans (UNION / DIFFERENCE / INTERSECT) one cutter at a time (coplanar
    cutters evaluated together can collapse the result) and delete the cutter objects."""
    for c in cutters:
        mod = base.modifiers.new(name=f"b_{c.name}", type="BOOLEAN")
        mod.operation = op
        mod.solver = "EXACT"
        mod.object = c
        bpy.context.view_layer.update()
        dg = bpy.context.evaluated_depsgraph_get()
        dg.update()
        mesh = bpy.data.meshes.new_from_object(base.evaluated_get(dg))
        if len(mesh.polygons) == 0:
            raise RuntimeError(f"boolean {op} of {base.name} with {c.name} produced an empty mesh")
        old = base.data
        base.modifiers.clear()
        base.data = mesh
        bpy.data.meshes.remove(old)
        bpy.data.objects.remove(c, do_unlink=True)
    return base


def finish_object(obj: bpy.types.Object, units_per_tile=128.0, sharp_deg=35.0) -> bpy.types.Object:
    """Box UV + flat/smooth split by angle (sharp edges) for clean W:ET style shading."""
    prop_lib.apply_box_uv(obj, units_per_tile=units_per_tile)
    me = obj.data
    for p in me.polygons:
        p.use_smooth = True
    if hasattr(me, "set_sharp_from_angle"):
        me.set_sharp_from_angle(angle=math.radians(sharp_deg))
    return obj


def orient_outward(bm: bmesh.types.BMesh, *, weld_q: float = 32.0, closed_only: bool = False) -> int:
    """Make every shell in `bm` face OUTWARD, even when its faces share no vertices.

    `Acc.poly()` / `Acc._append()` create unwelded vertices, so `bmesh.ops.recalc_face_normals`
    sees every face as its own region and leaves the authored winding (often inside-out swept
    rings). This welds positions on a 1/`weld_q` u grid (the same weld `validate_prop.py`
    uses), propagates a consistent winding across manifold edges, then flips each patch whose
    signed volume about its own centroid is negative. Closed solids (vault rings, hulls, boxes)
    end up with positive volume, so a tunnel ring's inner wall faces the tunnel axis and its
    outer wall faces the rock. Flat single-face patches (zero volume) are never touched.
    `closed_only=True` restricts flipping to watertight patches. Returns faces flipped."""
    faces = list(bm.faces)
    if not faces:
        return 0

    def q(v):
        c = v.co
        return (round(c.x * weld_q), round(c.y * weld_q), round(c.z * weld_q))

    fverts = [[q(v) for v in f.verts] for f in faces]
    edge_faces: dict = {}
    for fi, vs in enumerate(fverts):
        for a, b in zip(vs, vs[1:] + vs[:1]):
            if a == b:
                continue
            edge_faces.setdefault((a, b) if a <= b else (b, a), []).append((fi, a, b))
    flip = [False] * len(faces)
    patch = [-1] * len(faces)
    patches: list[list[int]] = []
    for seed in range(len(faces)):
        if patch[seed] >= 0:
            continue
        pid = len(patches)
        members = [seed]
        patch[seed] = pid
        stack = [seed]
        while stack:
            cur = stack.pop()
            vs = fverts[cur]
            for a, b in zip(vs, vs[1:] + vs[:1]):
                if a == b:
                    continue
                key = (a, b) if a <= b else (b, a)
                users = edge_faces[key]
                if len(users) != 2:
                    continue  # boundary / non-manifold: no winding constraint
                for (nf, na, nb) in users:
                    if nf == cur or patch[nf] >= 0:
                        continue
                    # cur traverses a->b (after its own flip); a consistent neighbour runs b->a
                    cur_dir = (a, b) if not flip[cur] else (b, a)
                    same = (na, nb) == cur_dir
                    flip[nf] = same
                    patch[nf] = pid
                    members.append(nf)
                    stack.append(nf)
        patches.append(members)

    flipped = 0
    for members in patches:
        pts = [v.co for fi in members for v in faces[fi].verts]
        cen = sum(pts, Vector()) / len(pts)
        vol = 0.0
        scale = 0.0
        closed = True
        for fi in members:
            vs = [v.co - cen for v in faces[fi].verts]
            if flip[fi]:
                vs = vs[::-1]
            for k in range(1, len(vs) - 1):
                t = vs[0].dot(vs[k].cross(vs[k + 1]))
                vol += t
                scale += abs(t)
        if closed_only:
            for fi in members:
                vs = fverts[fi]
                for a, b in zip(vs, vs[1:] + vs[:1]):
                    if a != b and len(edge_faces[(a, b) if a <= b else (b, a)]) < 2:
                        closed = False
                        break
                if not closed:
                    break
        outward = vol >= -1e-3 * max(scale, 1e-9)
        for fi in members:
            want_flip = flip[fi] != (not outward and closed)
            if want_flip:
                faces[fi].normal_flip()
                flipped += 1
    bm.normal_update()
    return flipped


def orient_object_outward(obj: bpy.types.Object, **kw) -> int:
    """`orient_outward` applied to a linked mesh object (e.g. boolean results, prism solids)."""
    bm = bmesh.new()
    bm.from_mesh(obj.data)
    n = orient_outward(bm, **kw)
    bm.to_mesh(obj.data)
    bm.free()
    obj.data.update()
    return n


def link_acc(acc: Acc, *, recalc=True, sharp_deg=35.0, outward=False) -> bpy.types.Object | None:
    """Link an accumulator as a mesh object. `outward=True` runs `orient_outward` (robust on
    unwelded `Acc.poly` geometry) AFTER linking, because `prop_lib._link_mesh_object` always
    re-runs Blender's region-based `recalc_face_normals`, which scrambles unwelded faces."""
    if acc.is_empty():
        return None
    if recalc and not outward:
        bmesh.ops.recalc_face_normals(acc.bm, faces=acc.bm.faces)
    obj = acc.link()
    if obj is not None and outward:
        orient_object_outward(obj)
    if obj is not None:
        me = obj.data
        if hasattr(me, "set_sharp_from_angle"):
            for p in me.polygons:
                p.use_smooth = True
            me.set_sharp_from_angle(angle=math.radians(sharp_deg))
    return obj


def join(objs: Sequence[bpy.types.Object], name: str) -> bpy.types.Object:
    objs = [o for o in objs if o is not None]
    if len(objs) == 1:
        objs[0].name = name
        if objs[0].data:
            objs[0].data.name = name
        return objs[0]
    with bpy.context.temp_override(active_object=objs[0], selected_editable_objects=objs,
                                   selected_objects=objs, object=objs[0]):
        bpy.ops.object.join()
    objs[0].name = name
    objs[0].data.name = name
    return objs[0]


def set_origin(obj: bpy.types.Object, origin) -> None:
    """Move the object origin to `origin` (world) without moving its geometry."""
    o = Vector(origin)
    obj.data.transform(Matrix.Translation(-o))
    obj.location = o


def empty(name: str, loc, parent: bpy.types.Object | None = None, size=6.0):
    """`tag_*` empty at world position `loc` (optionally parented, world transform kept)."""
    e = bpy.data.objects.new(name, None)
    e.empty_display_type = "ARROWS"
    e.empty_display_size = size
    bpy.context.scene.collection.objects.link(e)
    if parent is not None:
        # parents here are only translated (origin moved to a pivot), so the local offset is
        # simply world - parent origin (matrix_world may be stale before a depsgraph update)
        e.parent = parent
        e.matrix_parent_inverse = Matrix.Identity(4)
        e.location = Vector(loc) - parent.location
    else:
        e.location = Vector(loc)
    return e


# =============================================================================================
# Export / stats
# =============================================================================================
def tri_count(include_collision=False) -> int:
    n = 0
    for obj in bpy.context.scene.objects:
        if obj.type == "MESH" and not obj.name.startswith("_"):
            if not include_collision and prop_lib.is_collision_obj(obj):
                continue
            for poly in obj.data.polygons:
                n += len(poly.vertices) - 2
    return n


def _strip_preview_nodes() -> None:
    prop_lib.strip_preview_only_textures()
    for mat in bpy.data.materials:
        if not mat.use_nodes:
            continue
        nt = mat.node_tree
        for node in list(nt.nodes):
            if node.get(prop_lib.PREVIEW_ONLY_PROP):
                nt.nodes.remove(node)


def export_vehicle_glb(path: Path) -> None:
    _strip_preview_nodes()
    path.parent.mkdir(parents=True, exist_ok=True)
    bpy.ops.object.select_all(action="DESELECT")
    for obj in bpy.context.scene.objects:
        if obj.type in ("MESH", "EMPTY") and not obj.name.startswith("_") \
                and not prop_lib.is_collision_obj(obj):
            obj.select_set(True)
    bpy.ops.export_scene.gltf(
        filepath=str(path), export_format="GLB", use_selection=True, export_yup=True,
        export_apply=True, export_normals=True, export_texcoords=True,
        export_materials="EXPORT", export_image_format="AUTO", export_vertex_color="NONE",
        export_animations=False, export_skins=False, export_morph=False, export_extras=True,
        export_cameras=False, export_lights=False,
    )


def export_prop_glb(path: Path, include_collision: bool) -> None:
    _strip_preview_nodes()
    prop_lib.export_glb(path, include_collision=include_collision)


def render_preview(out_png: Path, samples=16, collision_panel=True) -> None:
    scene = bpy.context.scene
    if hasattr(scene, "cycles"):  # stacked alpha cards need more transparent bounces
        scene.cycles.transparent_max_bounces = 64
        scene.cycles.max_bounces = 16
    prop_lib.render_preview_sheet(out_png, panel_size=480, samples=samples,
                                  show_collision_panel=collision_panel)


def argv_flags() -> set[str]:
    argv = sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else []
    return set(argv)

def engineer_cases(mats: Mats, sites, lod1: bool):
    """Banded timber construction chests. Local X faces both approaching banks."""
    wood = Acc("case_boards", mats.vfs(TEX_PLANKS), units_per_tile=56.0)
    bands = Acc("case_hardware", mats.vfs(TEX_DARK), units_per_tile=32.0)
    paint = Acc("case_chevrons", mats.factor("dublon_ochre", (0.96, 0.71, 0.19), rough=0.86))
    for x, y, z in sites:
        wood.box((x, y, z + 21), (40, 52, 42))
        wood.box((x, y, z + 46), (44, 56, 8))
        for side in (-1, 1):
            by = y + side * 21
            bands.box((x, by, z + 51), (42, 4, 2))
            for face in (-1, 1):
                fx = x + face * 21
                bands.box((fx, by, z + 21), (2, 4, 40))
                paint.prism((fx, y + side * 15, z + 14), (fx, y, z + 29), 4)
            if not lod1:
                bands.box((x, y + side * 27, z + 29), (14, 2, 6))
                bands.box((x + side * 22, y, z + 40), (3, 8, 9))
    for mesh in (wood, bands, paint):
        link_acc(mesh, outward=True)
