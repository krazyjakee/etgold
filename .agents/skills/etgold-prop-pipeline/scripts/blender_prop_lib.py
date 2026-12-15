"""Shared Blender 4.x/5.x Python helper library for ETGold static map props.

Conventions enforced automatically:
- Coordinate space: author in id Tech 3 Z-up (+Z up, 32 units = 1 m, ground at Z = 0).
  `export_glb()` exports with `export_yup=True`, which `etgold-models::gltf_to_id_tech`
  inverts losslessly back to id Tech 3 Z-up.
- Stock / HD texture reuse: `make_vfs_material()` names the material with the normalized
  extensionless VFS path (e.g. `textures/props/box_m01`), sets `mat["etgold_vfs_texture"]`,
  optionally attaches a `/tmp` preview image for local Blender rendering, and ALWAYS strips
  that preview image before `export_glb()` writes the committed `.glb` so zero copyrighted
  W:ET / HD-pack pixels ever enter git.
- Original textures: `make_original_material()` wires sRGB albedo + optional linear OpenGL
  normal + optional linear packed ORM (R=AO, G=Roughness, B=Metallic) so Blender embeds
  100% original textures cleanly in the `.glb`.
- Collision: `add_col_box()` / `add_col_hull()` create convex `col_<surface>_*` mesh nodes
  for LOD0 (compiled to brushes by `etgold-modkit`) and are automatically excluded from LOD1.
"""

from __future__ import annotations

import argparse
import json
import math
import struct
import sys
import tempfile
from pathlib import Path
from typing import Callable, Iterable, Sequence

import bmesh
import bpy
import numpy as np
from mathutils import Euler, Matrix, Vector

VALID_COL_SURFACES = frozenset(
    {
        "",
        "wood",
        "metal",
        "glass",
        "grass",
        "gravel",
        "snow",
        "roof",
        "rubble",
        "ladder",
        "slick",
    }
)

PREVIEW_ONLY_PROP = "_etgold_preview_only_image"
SWAY_COLOR_ATTR = "ETGOLD_SWAY"


def parse_build_args() -> argparse.Namespace:
    """Read prop options after Blender's argument separator."""
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    parser = argparse.ArgumentParser()
    parser.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    parser.add_argument("--skip-preview", action="store_true")
    return parser.parse_args(argv)


def build_static_prop(prop_dir: Path, name: str, build_geometry: Callable[..., None]) -> None:
    """Build both levels of detail, keeping collision and the preview on LOD0."""
    args = parse_build_args()
    manifest = load_preview_manifest(args.preview_manifest)
    build_geometry(manifest, lod1=False)
    if not args.skip_preview:
        render_preview_sheet(prop_dir / "preview.png", panel_size=384, samples=16)
    export_glb(prop_dir / f"{name}.glb", include_collision=True)

    build_geometry(manifest, lod1=True)
    export_glb(prop_dir / f"{name}_lod1.glb", include_collision=False)


def reset_scene() -> None:
    """Clear all objects, meshes, materials, images, and collections for a clean deterministic build."""
    bpy.ops.wm.read_factory_settings(use_empty=True)
    scene = bpy.context.scene
    scene.unit_settings.system = "NONE"
    scene.unit_settings.scale_length = 1.0


def load_preview_manifest(manifest_path: str | Path | None) -> dict[str, dict]:
    """Load the JSON manifest produced by `et_textures.py extract` (returns {} if absent)."""
    if not manifest_path:
        return {}
    p = Path(manifest_path)
    if not p.is_file():
        return {}
    data = json.loads(p.read_text(encoding="utf-8"))
    return dict(data.get("textures", {}))


def srgb_to_linear(c: float) -> float:
    c = max(0.0, min(1.0, float(c)))
    return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4


def _ensure_principled(mat: bpy.types.Material):
    if getattr(mat, "node_tree", None) is None:
        mat.use_nodes = True
    nt = mat.node_tree
    bsdf = nt.nodes.get("Principled BSDF")
    if bsdf is None:
        nt.nodes.clear()
        out = nt.nodes.new("ShaderNodeOutputMaterial")
        bsdf = nt.nodes.new("Principled BSDF")
        nt.links.new(bsdf.outputs["BSDF"], out.inputs["Surface"])
    return nt, bsdf


def _ensure_gltf_ao_group(nt: bpy.types.NodeTree) -> bpy.types.Node:
    """Create the standard Blender glTF 2.0 `glTF Material Output` group node for AO (R channel)."""
    group_name = "glTF Material Output"
    ng = bpy.data.node_groups.get(group_name)
    if ng is None:
        ng = bpy.data.node_groups.new(group_name, "ShaderNodeTree")
        if hasattr(ng, "interface"):
            ng.interface.new_socket(name="Occlusion", in_out="INPUT", socket_type="NodeSocketFloat")
        else:
            ng.inputs.new("NodeSocketFloat", "Occlusion")
    node = nt.nodes.new("ShaderNodeGroup")
    node.node_tree = ng
    node.label = group_name
    node.name = group_name
    return node


def _link_alpha(nt, alpha_out, bsdf, alpha_mode: str) -> None:
    """Wire a texture's alpha into the BSDF.

    MASK goes through a Math ROUND node: Blender 4.2+ ignores the CLIP blend method, and its
    glTF exporter writes `alphaMode: MASK` (cutoff 0.5) only for that node pattern. A direct
    link exports as BLEND, which draws leaf cards unsorted and without depth.
    """
    if alpha_mode == "MASK":
        clip = nt.nodes.new("ShaderNodeMath")
        clip.operation = "ROUND"
        if alpha_out.node.get(PREVIEW_ONLY_PROP):
            # Restore the unlinked fallback alpha when the VFS preview is stripped.
            clip[PREVIEW_ONLY_PROP] = True
        nt.links.new(alpha_out, clip.inputs[0])
        nt.links.new(clip.outputs[0], bsdf.inputs["Alpha"])
    else:
        nt.links.new(alpha_out, bsdf.inputs["Alpha"])


def make_vfs_material(
    vfs_path: str,
    fallback_srgb: Sequence[float] = (0.55, 0.55, 0.55),
    *,
    roughness: float = 0.88,
    metallic: float = 0.0,
    alpha_mode: str = "OPAQUE",
    double_sided: bool = False,
    preview_manifest: dict[str, dict] | None = None,
    preview_image_path: str | Path | None = None,
) -> bpy.types.Material:
    """Create a material referencing a stock/HD W:ET VFS texture without embedding copyrighted pixels.

    `vfs_path` must be a normalized extensionless VFS path (e.g. `textures/props/box_m01`).
    If `preview_manifest` or `preview_image_path` supplies a local `/tmp` image, it is attached
    strictly for Blender preview rendering and automatically stripped before `export_glb()`.
    """
    norm_path = vfs_path.replace("\\", "/").strip("/").lower()
    for ext in (".tga", ".jpg", ".jpeg", ".png", ".dds"):
        if norm_path.endswith(ext):
            norm_path = norm_path[: -len(ext)]
            break

    entry = (preview_manifest or {}).get(norm_path)
    if entry and "avg_srgb" in entry and fallback_srgb == (0.55, 0.55, 0.55):
        fallback_srgb = entry["avg_srgb"]
    if preview_image_path is None and entry and entry.get("local_path"):
        preview_image_path = entry["local_path"]

    mat = bpy.data.materials.new(name=norm_path)
    mat["etgold_vfs_texture"] = norm_path
    mat["etgold_material_source"] = "vfs"
    mat.use_backface_culling = not double_sided

    nt, bsdf = _ensure_principled(mat)
    lin = (
        srgb_to_linear(fallback_srgb[0]),
        srgb_to_linear(fallback_srgb[1]),
        srgb_to_linear(fallback_srgb[2]),
        1.0,
    )
    bsdf.inputs["Base Color"].default_value = lin
    bsdf.inputs["Roughness"].default_value = float(roughness)
    bsdf.inputs["Metallic"].default_value = float(metallic)
    if "Specular IOR Level" in bsdf.inputs:
        bsdf.inputs["Specular IOR Level"].default_value = 0.35

    if preview_image_path and Path(preview_image_path).is_file():
        img = bpy.data.images.load(str(preview_image_path), check_existing=True)
        img.colorspace_settings.name = "sRGB"
        tex = nt.nodes.new("ShaderNodeTexImage")
        tex.image = img
        tex.name = "ETGOLD_PREVIEW_ONLY_TEX"
        tex[PREVIEW_ONLY_PROP] = True
        nt.links.new(tex.outputs["Color"], bsdf.inputs["Base Color"])
        if alpha_mode in ("MASK", "BLEND"):
            tex.extension = "EXTEND"
            _link_alpha(nt, tex.outputs["Alpha"], bsdf, alpha_mode)

    if alpha_mode == "MASK":
        if hasattr(mat, "blend_method"):
            mat.blend_method = "CLIP"
        if hasattr(mat, "alpha_threshold"):
            mat.alpha_threshold = 0.5
    elif alpha_mode == "BLEND":
        if hasattr(mat, "blend_method"):
            mat.blend_method = "BLEND"

    return mat


def make_original_material(
    name: str,
    albedo_path: str | Path,
    *,
    normal_path: str | Path | None = None,
    orm_path: str | Path | None = None,
    roughness: float = 0.85,
    metallic: float = 0.0,
    alpha_mode: str = "OPAQUE",
    double_sided: bool = False,
) -> bpy.types.Material:
    """Create a glTF 2.0 PBR material backed by 100% original textures (embedded into `.glb`)."""
    mat = bpy.data.materials.new(name=name)
    mat["etgold_material_source"] = "original"
    mat.use_backface_culling = not double_sided

    nt, bsdf = _ensure_principled(mat)
    bsdf.inputs["Roughness"].default_value = float(roughness)
    bsdf.inputs["Metallic"].default_value = float(metallic)

    albedo_img = bpy.data.images.load(str(Path(albedo_path).resolve()), check_existing=True)
    albedo_img.colorspace_settings.name = "sRGB"
    tex_albedo = nt.nodes.new("ShaderNodeTexImage")
    tex_albedo.image = albedo_img
    if alpha_mode in ("MASK", "BLEND"):
        # Export glTF CLAMP_TO_EDGE so alpha leaf/foliage cards never wrap opposite-edge pixels
        # across the opposite quad border as stray thin lines.
        tex_albedo.extension = "EXTEND"
    nt.links.new(tex_albedo.outputs["Color"], bsdf.inputs["Base Color"])
    if alpha_mode in ("MASK", "BLEND"):
        _link_alpha(nt, tex_albedo.outputs["Alpha"], bsdf, alpha_mode)

    if orm_path and Path(orm_path).is_file():
        orm_img = bpy.data.images.load(str(Path(orm_path).resolve()), check_existing=True)
        orm_img.colorspace_settings.name = "Non-Color"
        tex_orm = nt.nodes.new("ShaderNodeTexImage")
        tex_orm.image = orm_img
        sep = nt.nodes.new("ShaderNodeSeparateColor")
        nt.links.new(tex_orm.outputs["Color"], sep.inputs["Color"])
        nt.links.new(sep.outputs["Green"], bsdf.inputs["Roughness"])
        nt.links.new(sep.outputs["Blue"], bsdf.inputs["Metallic"])
        ao_node = _ensure_gltf_ao_group(nt)
        nt.links.new(sep.outputs["Red"], ao_node.inputs["Occlusion"])

    if normal_path and Path(normal_path).is_file():
        n_img = bpy.data.images.load(str(Path(normal_path).resolve()), check_existing=True)
        n_img.colorspace_settings.name = "Non-Color"
        tex_n = nt.nodes.new("ShaderNodeTexImage")
        tex_n.image = n_img
        nmap = nt.nodes.new("ShaderNodeNormalMap")
        nmap.inputs["Strength"].default_value = 1.0
        nt.links.new(tex_n.outputs["Color"], nmap.inputs["Color"])
        nt.links.new(nmap.outputs["Normal"], bsdf.inputs["Normal"])

    if alpha_mode == "MASK":
        if hasattr(mat, "blend_method"):
            mat.blend_method = "CLIP"
        if hasattr(mat, "alpha_threshold"):
            mat.alpha_threshold = 0.5
    elif alpha_mode == "BLEND":
        if hasattr(mat, "blend_method"):
            mat.blend_method = "BLEND"

    return mat


def strip_preview_only_textures() -> int:
    """Remove all temporary stock/HD preview Image Texture nodes before exporting committed `.glb`s."""
    removed = 0
    for mat in list(bpy.data.materials):
        if mat.get("etgold_material_source") != "vfs":
            continue
        nt = getattr(mat, "node_tree", None)
        if nt is None:
            continue
        for node in list(nt.nodes):
            if node.get(PREVIEW_ONLY_PROP) or node.name == "ETGOLD_PREVIEW_ONLY_TEX":
                img = getattr(node, "image", None)
                nt.nodes.remove(node)
                removed += 1
                if img is not None and img.users == 0:
                    bpy.data.images.remove(img)
    return removed


def _link_mesh_object(
    name: str,
    bm: bmesh.BMesh,
    material: bpy.types.Material | None = None,
    *,
    recalc_normals: bool = True,
) -> bpy.types.Object:
    if recalc_normals:
        bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    if material is not None:
        obj.data.materials.append(material)
    return obj


def apply_sway_weights(
    obj: bpy.types.Object,
    weight_fn,
    *,
    phase_fn=None,
) -> tuple[float, float]:
    """Bake per-vertex GPU wind-sway weights into the `ETGOLD_SWAY` color attribute (exported as glTF `COLOR_0`).

    Channel convention (matches `etgold-client` `q3_foliage_sway.wgsl` / `ATTRIBUTE_FOLIAGE_SWAY_WEIGHT`):
    - `R`: primary wind sway weight in `[0.0, 1.0]` (`0.0` = anchored base/trunk/pole, `1.0` = free tip)
    - `G`: optional secondary leaf/cloth flutter phase in `[0.0, 1.0]` (defaults to `0.0`)
    - `B`: reserved (`0.0`)
    - `A`: `1.0`

    Call ONLY on LOD0 movable meshes (canopies, bushes, draped netting). Never call on trunks,
    rigid props, collision meshes, or LOD1 meshes. Returns `(min_weight, max_weight)`.
    """
    mesh = obj.data
    attrs = mesh.color_attributes
    attr = attrs.get(SWAY_COLOR_ATTR)
    if attr is None:
        attr = attrs.new(name=SWAY_COLOR_ATTR, type="FLOAT_COLOR", domain="POINT")
    elif attr.domain != "POINT" or attr.data_type != "FLOAT_COLOR":
        attrs.remove(attr)
        attr = attrs.new(name=SWAY_COLOR_ATTR, type="FLOAT_COLOR", domain="POINT")

    w_min = 1.0
    w_max = 0.0
    for idx, v in enumerate(mesh.vertices):
        world_co = obj.matrix_world @ v.co
        w = max(0.0, min(1.0, float(weight_fn(world_co))))
        ph = max(0.0, min(1.0, float(phase_fn(world_co)))) if phase_fn is not None else 0.0
        attr.data[idx].color = (w, ph, 0.0, 1.0)
        w_min = min(w_min, w)
        w_max = max(w_max, w)

    if not mesh.vertices:
        return (0.0, 0.0)
    return (w_min, w_max)


def apply_foliage_sway_weights(
    obj: bpy.types.Object,
    *,
    z_min: float = 0.0,
    z_max: float = 128.0,
    radius_min: float = 0.0,
    radius_max: float = 0.0,
    power: float = 1.5,
    max_weight: float = 1.0,
) -> tuple[float, float]:
    """Convenience sway mask for trees and bushes: anchors vertices at `<= z_min` (and inside
    `radius_min` when `radius_max > radius_min`), ramping smoothly to `max_weight` toward the
    upper crown and outer bough tips."""
    z_span = max(1e-4, float(z_max - z_min))
    r_span = max(0.0, float(radius_max - radius_min))
    p = max(0.25, float(power))
    cap = max(0.0, min(1.0, float(max_weight)))

    def _weight(co: Vector) -> float:
        tz = max(0.0, min(1.0, (co.z - z_min) / z_span))
        if r_span > 1e-4:
            r = math.hypot(co.x, co.y)
            tr = max(0.0, min(1.0, (r - radius_min) / r_span))
            t = max(tz * 0.55 + tr * 0.45, tz * tr)
        else:
            t = tz
        return (t**p) * cap

    def _phase(co: Vector) -> float:
        return (0.5 + 0.5 * math.sin(co.x * 0.07 + co.y * 0.09 + co.z * 0.05))

    return apply_sway_weights(obj, _weight, phase_fn=_phase)


def apply_canopy_sway_weights(
    obj: bpy.types.Object,
    anchor_points: Iterable[Sequence[float]],
    *,
    anchor_radius: float = 14.0,
    falloff_radius: float = 72.0,
    max_weight: float = 0.85,
) -> tuple[float, float]:
    """Convenience sway mask for draped camouflage netting / banners / tarps: pins vertices near
    `anchor_points` (poles, eaves, stakes) to `0.0` and ramps smoothly to `max_weight` across the
    free-hanging center and hem skirts."""
    anchors = [Vector((float(p[0]), float(p[1]), float(p[2]))) for p in anchor_points]
    span = max(1e-4, float(falloff_radius - anchor_radius))
    cap = max(0.0, min(1.0, float(max_weight)))

    def _weight(co: Vector) -> float:
        if not anchors:
            return cap
        d = min((co - a).length for a in anchors)
        t = max(0.0, min(1.0, (d - anchor_radius) / span))
        return (t * t * (3.0 - 2.0 * t)) * cap

    def _phase(co: Vector) -> float:
        return 0.5 + 0.5 * math.sin(co.x * 0.06 - co.y * 0.08)

    return apply_sway_weights(obj, _weight, phase_fn=_phase)


def apply_box_uv(
    obj: bpy.types.Object,
    *,
    units_per_tile: float = 128.0,
    uv_offset: tuple[float, float] = (0.0, 0.0),
) -> None:
    """Project clean tri-planar box UVs in id Tech 3 world units so texel density matches W:ET."""
    mesh = obj.data
    bm = bmesh.new()
    bm.from_mesh(mesh)
    uv_layer = bm.loops.layers.uv.verify()
    inv = 1.0 / max(1e-4, float(units_per_tile))
    ou, ov = uv_offset
    for face in bm.faces:
        n = face.normal
        ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
        for loop in face.loops:
            co = loop.vert.co
            if az >= ax and az >= ay:
                u, v = co.x * inv + ou, co.y * inv + ov
            elif ax >= ay:
                u, v = co.y * inv + ou, co.z * inv + ov
            else:
                u, v = co.x * inv + ou, co.z * inv + ov
            loop[uv_layer].uv = (u, v)
    bm.to_mesh(mesh)
    bm.free()


def add_box(
    name: str,
    center: Sequence[float],
    size: Sequence[float],
    material: bpy.types.Material | None = None,
    *,
    rotation_deg: Sequence[float] = (0.0, 0.0, 0.0),
    bevel_width: float = 0.0,
    bevel_segments: int = 1,
    units_per_tile: float = 128.0,
) -> bpy.types.Object:
    """Create a box (optionally beveled) in id Tech 3 Z-up units with box UVs."""
    bm = bmesh.new()
    bmesh.ops.create_cube(bm, size=1.0)
    scale_mat = Matrix.Diagonal((size[0], size[1], size[2], 1.0))
    bmesh.ops.transform(bm, matrix=scale_mat, verts=bm.verts)
    if bevel_width > 0.0:
        bmesh.ops.bevel(
            bm,
            geom=list(bm.edges),
            offset=float(bevel_width),
            segments=int(bevel_segments),
            affect="EDGES",
            clamp_overlap=True,
        )
    rot_mat = Euler([math.radians(a) for a in rotation_deg], "XYZ").to_matrix().to_4x4()
    trans_mat = Matrix.Translation(Vector(center))
    bmesh.ops.transform(bm, matrix=trans_mat @ rot_mat, verts=bm.verts)
    obj = _link_mesh_object(name, bm, material)
    apply_box_uv(obj, units_per_tile=units_per_tile)
    return obj


def add_cylinder(
    name: str,
    center: Sequence[float],
    radius: float,
    height: float,
    material: bpy.types.Material | None = None,
    *,
    segments: int = 12,
    radius_top: float | None = None,
    rotation_deg: Sequence[float] = (0.0, 0.0, 0.0),
    units_per_tile: float = 128.0,
) -> bpy.types.Object:
    """Create a cylinder or tapered frustum in id Tech 3 Z-up units."""
    bm = bmesh.new()
    bmesh.ops.create_cone(
        bm,
        cap_ends=True,
        cap_tris=False,
        segments=int(segments),
        radius1=float(radius),
        radius2=float(radius if radius_top is None else radius_top),
        depth=float(height),
    )
    rot_mat = Euler([math.radians(a) for a in rotation_deg], "XYZ").to_matrix().to_4x4()
    trans_mat = Matrix.Translation(Vector(center))
    bmesh.ops.transform(bm, matrix=trans_mat @ rot_mat, verts=bm.verts)
    obj = _link_mesh_object(name, bm, material)
    apply_box_uv(obj, units_per_tile=units_per_tile)
    return obj


def _col_node_name(label: str, surface: str, clip: bool = False) -> str:
    surf = surface.strip().lower()
    if surf not in VALID_COL_SURFACES:
        raise ValueError(f"Invalid collision surface '{surface}'. Allowed: {sorted(VALID_COL_SURFACES)}")
    clean_label = label.strip().lower().replace(" ", "_")
    prefix = "col_clip_" if clip else "col_"
    if surf:
        return f"{prefix}{surf}_{clean_label}"
    return f"{prefix}{clean_label}"


def _collision_material() -> bpy.types.Material:
    mat = bpy.data.materials.get("_col_debug")
    if mat is None:
        mat = bpy.data.materials.new("_col_debug")
        mat["etgold_material_source"] = "collision"
        _, bsdf = _ensure_principled(mat)
        bsdf.inputs["Base Color"].default_value = (0.15, 0.85, 0.25, 1.0)
        bsdf.inputs["Roughness"].default_value = 0.9
    return mat


def add_col_box(
    label: str,
    center: Sequence[float],
    size: Sequence[float],
    *,
    surface: str = "",
    rotation_deg: Sequence[float] = (0.0, 0.0, 0.0),
    clip: bool = False,
) -> bpy.types.Object:
    """Create a convex `col_*` collision box (8 vertices, 6 faces, exact in etgold-modkit).

    Solid (default) boxes stop movement, bullets, impact marks and line of sight, so they must
    hug visible geometry. `clip=True` makes a movement-only `col_clip_*` box (players, vehicles,
    bot navmesh) that shots and sight pass through: use it for the coarse volume of see-through
    parts (railings, ladders, lattices, braces) next to thin solid boxes on the visible members.
    """
    name = _col_node_name(label, surface, clip)
    bm = bmesh.new()
    bmesh.ops.create_cube(bm, size=1.0)
    scale_mat = Matrix.Diagonal((size[0], size[1], size[2], 1.0))
    rot_mat = Euler([math.radians(a) for a in rotation_deg], "XYZ").to_matrix().to_4x4()
    trans_mat = Matrix.Translation(Vector(center))
    bmesh.ops.transform(bm, matrix=trans_mat @ rot_mat @ scale_mat, verts=bm.verts)
    obj = _link_mesh_object(name, bm, _collision_material())
    obj["etgold_collision"] = True
    return obj


def add_col_hull(
    label: str,
    points: Iterable[Sequence[float]],
    *,
    surface: str = "",
    clip: bool = False,
) -> bpy.types.Object:
    """Create a convex hull `col_*` collision mesh from arbitrary 3D points (<= 64 points recommended).

    `clip=True` makes it movement-only (`col_clip_*`, see `add_col_box`).
    """
    name = _col_node_name(label, surface, clip)
    bm = bmesh.new()
    for p in points:
        bm.verts.new((float(p[0]), float(p[1]), float(p[2])))
    bm.verts.ensure_lookup_table()
    bmesh.ops.convex_hull(bm, input=list(bm.verts))
    obj = _link_mesh_object(name, bm, _collision_material())
    obj["etgold_collision"] = True
    return obj


def is_collision_obj(obj: bpy.types.Object) -> bool:
    return obj.name.lower().startswith("col_") or bool(obj.get("etgold_collision"))


def scene_render_bounds() -> tuple[Vector, Vector]:
    lo = Vector((float("inf"), float("inf"), float("inf")))
    hi = Vector((float("-inf"), float("-inf"), float("-inf")))
    for obj in bpy.context.scene.objects:
        if obj.type != "MESH" or is_collision_obj(obj):
            continue
        for corner in obj.bound_box:
            w = obj.matrix_world @ Vector(corner)
            lo.x = min(lo.x, w.x)
            lo.y = min(lo.y, w.y)
            lo.z = min(lo.z, w.z)
            hi.x = max(hi.x, w.x)
            hi.y = max(hi.y, w.y)
            hi.z = max(hi.z, w.z)
    if not math.isfinite(lo.x):
        return Vector((-32, -32, 0)), Vector((32, 32, 64))
    return lo, hi


def _point_camera(cam_obj: bpy.types.Object, pos: Vector, target: Vector) -> None:
    cam_obj.location = pos
    direction = (target - pos).normalized()
    cam_obj.rotation_euler = direction.to_track_quat("-Z", "Y").to_euler()


def render_preview_sheet(
    out_png: str | Path,
    *,
    panel_size: int = 512,
    samples: int = 20,
    show_collision_panel: bool = True,
) -> Path:
    """Render a 3/4 view, matched -Y and +X elevations, and rear or collision view."""
    scene = bpy.context.scene
    scene.render.engine = "CYCLES"
    scene.cycles.device = "CPU"
    scene.cycles.samples = int(samples)
    scene.cycles.use_denoising = False
    scene.render.resolution_x = int(panel_size)
    scene.render.resolution_y = int(panel_size)
    scene.render.resolution_percentage = 100
    scene.render.image_settings.file_format = "PNG"
    scene.render.image_settings.color_mode = "RGBA"

    # Neutral studio world
    world = bpy.data.worlds.new("ETGoldPreviewWorld")
    scene.world = world
    if getattr(world, "node_tree", None) is None:
        world.use_nodes = True
    bg = world.node_tree.nodes.get("Background")
    if bg:
        bg.inputs["Color"].default_value = (0.26, 0.28, 0.31, 1.0)
        bg.inputs["Strength"].default_value = 1.15

    bpy.context.view_layer.update()
    lo, hi = scene_render_bounds()
    center = (lo + hi) * 0.5
    size = hi - lo
    radius = max(1.0, size.length * 0.5)
    dist = radius * 2.55

    # Studio sun + fill light (slightly boosted to match W:ET overbright readability)
    key_data = bpy.data.lights.new("PreviewSun", type="SUN")
    key_data.energy = 3.8
    key_data.color = (1.0, 0.96, 0.90)
    key_obj = bpy.data.objects.new("PreviewSun", key_data)
    scene.collection.objects.link(key_obj)
    key_obj.rotation_euler = Euler((math.radians(52), math.radians(15), math.radians(-38)), "XYZ")

    fill_data = bpy.data.lights.new("PreviewFill", type="SUN")
    fill_data.energy = 1.6
    fill_data.color = (0.82, 0.89, 1.0)
    fill_obj = bpy.data.objects.new("PreviewFill", fill_data)
    scene.collection.objects.link(fill_obj)
    fill_obj.rotation_euler = Euler((math.radians(65), 0.0, math.radians(140)), "XYZ")

    # Ground reference disc
    bm_g = bmesh.new()
    bmesh.ops.create_circle(bm_g, cap_ends=True, radius=radius * 1.8, segments=32)
    bmesh.ops.transform(bm_g, matrix=Matrix.Translation((center.x, center.y, lo.z - 0.2)), verts=bm_g.verts)
    g_mat = bpy.data.materials.new("_preview_ground")
    _, g_bsdf = _ensure_principled(g_mat)
    g_bsdf.inputs["Base Color"].default_value = (0.16, 0.17, 0.16, 1.0)
    g_bsdf.inputs["Roughness"].default_value = 0.95
    ground_obj = _link_mesh_object("_preview_ground", bm_g, g_mat)

    cam_data = bpy.data.cameras.new("PreviewCam")
    cam_data.lens = 42.0
    # Equal-scale elevations expose proportion drift, including across LODs.
    cam_data.ortho_scale = max(2.0, max(size) * 1.12)
    cam_data.clip_start = 1.0
    cam_data.clip_end = max(10000.0, dist * 10.0)
    cam_obj = bpy.data.objects.new("PreviewCam", cam_data)
    scene.collection.objects.link(cam_obj)
    scene.camera = cam_obj

    views = [
        ("hero", center + Vector((dist * 0.72, -dist * 0.72, dist * 0.45)), False),
        ("minus_y", center + Vector((0.0, -dist, 0.0)), False),
        ("plus_x", center + Vector((dist, 0.0, 0.0)), False),
        (
            "top_or_col",
            center + Vector((-dist * 0.65, dist * 0.65, dist * 0.68)),
            show_collision_panel,
        ),
    ]

    # Enforce backface culling on all single-sided materials during preview rendering so inverted
    # normals (e.g. inside-out tree trunks) show up immediately in preview.png instead of hiding
    # behind Blender's default double-sided shading.
    for mat in bpy.data.materials:
        if mat is not None and not getattr(mat, "use_backface_culling", False):
            # Only force culling on opaque single-sided materials (leave alpha-masked/blended
            # double-sided foliage cards alone).
            if getattr(mat, "blend_method", "OPAQUE") == "OPAQUE":
                mat.use_backface_culling = True

    panels: list[np.ndarray] = []
    with tempfile.TemporaryDirectory(prefix="etgold_preview_") as td:
        for idx, (label, cam_pos, show_col) in enumerate(views):
            elevation = label in ("minus_y", "plus_x")
            cam_data.type = "ORTHO" if elevation else "PERSP"
            ground_obj.hide_render = elevation
            for obj in scene.objects:
                if obj.type != "MESH" or obj == ground_obj:
                    continue
                if is_collision_obj(obj):
                    obj.hide_render = not show_col
                else:
                    obj.hide_render = show_col and any(is_collision_obj(o) for o in scene.objects)
            _point_camera(cam_obj, cam_pos, center)
            panel_path = Path(td) / f"panel_{idx}_{label}.png"
            scene.render.filepath = str(panel_path)
            bpy.ops.render.render(write_still=True)
            img = bpy.data.images.load(str(panel_path))
            arr = np.empty(panel_size * panel_size * 4, dtype=np.float32)
            img.pixels.foreach_get(arr)
            panels.append(arr.reshape((panel_size, panel_size, 4)))
            bpy.data.images.remove(img)

    # Restore render visibility and clean up preview helpers
    for obj in list(scene.objects):
        if obj in (key_obj, fill_obj, cam_obj, ground_obj):
            bpy.data.objects.remove(obj, do_unlink=True)
        elif obj.type == "MESH":
            obj.hide_render = False
    scene.world = None
    bpy.data.worlds.remove(world)

    # Compose 2x2 grid (note Blender image origin is bottom-left: row 0 = bottom, row 1 = top)
    grid = np.zeros((panel_size * 2, panel_size * 2, 4), dtype=np.float32)
    grid[panel_size : panel_size * 2, 0:panel_size, :] = panels[0]  # top-left: hero
    grid[panel_size : panel_size * 2, panel_size : panel_size * 2, :] = panels[1]  # top-right: front
    grid[0:panel_size, 0:panel_size, :] = panels[2]  # bottom-left: side
    grid[0:panel_size, panel_size : panel_size * 2, :] = panels[3]  # bottom-right: rear/collision

    out_path = Path(out_png).resolve()
    out_path.parent.mkdir(parents=True, exist_ok=True)
    sheet_img = bpy.data.images.new("_etgold_preview_sheet", width=panel_size * 2, height=panel_size * 2, alpha=True)
    sheet_img.pixels.foreach_set(grid.ravel())
    sheet_img.filepath_raw = str(out_path)
    sheet_img.file_format = "PNG"
    sheet_img.save()
    bpy.data.images.remove(sheet_img)
    return out_path


# Separation (id units) between coplanar faces of different materials after
# `separate_coplanar_faces`: enough for the in-game depth buffer at long view distances.
COPLANAR_SEPARATION = 0.3


def _clip_convex(subject: list[tuple[float, float]], clipper: list[tuple[float, float]]):
    """Sutherland-Hodgman: `subject` polygon clipped by convex counter-clockwise `clipper`."""

    def inside(p, a, b):
        return (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]) >= 0.0

    def cross_point(p, q, a, b):
        x1, y1 = p
        x2, y2 = q
        x3, y3 = a
        x4, y4 = b
        den = (x1 - x2) * (y3 - y4) - (y1 - y2) * (x3 - x4)
        if abs(den) < 1e-12:
            return q
        t = ((x1 - x3) * (y3 - y4) - (y1 - y3) * (x3 - x4)) / den
        return (x1 + t * (x2 - x1), y1 + t * (y2 - y1))

    out = subject
    for i in range(len(clipper)):
        a, b = clipper[i], clipper[(i + 1) % len(clipper)]
        src, out = out, []
        if not src:
            break
        prev = src[-1]
        for cur in src:
            if inside(cur, a, b):
                if not inside(prev, a, b):
                    out.append(cross_point(prev, cur, a, b))
                out.append(cur)
            elif inside(prev, a, b):
                out.append(cross_point(prev, cur, a, b))
            prev = cur
    return out


def _poly_area(poly) -> float:
    n = len(poly)
    if n < 3:
        return 0.0
    return 0.5 * sum(poly[i][0] * poly[(i + 1) % n][1] - poly[(i + 1) % n][0] * poly[i][1] for i in range(n))


def separate_coplanar_faces(min_overlap: float = 0.25, max_gap: float = 0.1) -> int:
    """Push apart coplanar overlapping faces of different materials (z-fighting in game).

    Faces facing the same way, lying within `max_gap` of the same plane and overlapping by more
    than `min_overlap` square units (trim flush with a wall, timber framing flush with plaster,
    a label card on a crate) are separated: the smaller face (the trim / label) moves outward
    along its normal so it sits `COPLANAR_SEPARATION` in front of the larger one. Collision
    nodes are ignored. Returns the number of faces moved.
    """
    faces = []  # (obj, face index, material name, world normal, plane d, world verts, area)
    for obj in bpy.context.scene.objects:
        if obj.type != "MESH" or is_collision_obj(obj) or not obj.data.polygons:
            continue
        mw = obj.matrix_world
        nm = mw.to_3x3().inverted_safe().transposed()
        mats = obj.data.materials
        verts = obj.data.vertices
        for poly in obj.data.polygons:
            n = (nm @ poly.normal)
            if n.length < 1e-6:
                continue
            n.normalize()
            pts = [mw @ verts[i].co for i in poly.vertices]
            area = poly.area
            if area < min_overlap:
                continue
            mat = mats[poly.material_index].name if mats and poly.material_index < len(mats) and mats[poly.material_index] else ""
            faces.append((obj, poly.index, mat, n, n.dot(pts[0]), pts, area))
    # Bucket by direction (and coarse plane offset; neighbours checked too).
    buckets: dict[tuple, list[int]] = {}
    for i, f in enumerate(faces):
        n, d = f[3], f[4]
        key = (round(n.x * 50), round(n.y * 50), round(n.z * 50), round(d / 0.5))
        buckets.setdefault(key, []).append(i)
    moves: dict[int, float] = {}  # face -> outward distance
    for (kx, ky, kz, kd), idxs in buckets.items():
        cand = list(idxs)
        for dd in (-1, 1):
            cand += buckets.get((kx, ky, kz, kd + dd), [])
        for a in idxs:
            fa = faces[a]
            for b in cand:
                if b <= a and b in idxs:
                    continue
                fb = faces[b]
                if fa[2] == fb[2] or abs(fa[4] - fb[4]) > max_gap or fa[3].dot(fb[3]) < 0.999:
                    continue
                n = fa[3]
                u = n.cross((0.0, 0.0, 1.0) if abs(n.z) < 0.9 else (1.0, 0.0, 0.0)).normalized()
                v = n.cross(u)
                pa = [(p.dot(u), p.dot(v)) for p in fa[5]]
                pb = [(p.dot(u), p.dot(v)) for p in fb[5]]
                if _poly_area(pa) < 0:
                    pa.reverse()
                if _poly_area(pb) < 0:
                    pb.reverse()
                if abs(_poly_area(_clip_convex(pa, pb))) < min_overlap:
                    continue
                # Move the smaller face in front of the larger one.
                small, big = (a, b) if fa[6] <= fb[6] else (b, a)
                need = faces[big][4] + COPLANAR_SEPARATION - faces[small][4]
                if need > 0.0:
                    moves[small] = max(moves.get(small, 0.0), need)
    for i, dist in moves.items():
        obj, pidx, _, n_world, _, _, _ = faces[i]
        local = obj.matrix_world.to_3x3().inverted_safe() @ (n_world * dist)
        for vi in obj.data.polygons[pidx].vertices:
            obj.data.vertices[vi].co += local
    for obj in {faces[i][0] for i in moves}:
        obj.data.update()
    return len(moves)


def ensure_glb_foliage_alpha_mask(
    glb_path: Path,
    matches: Callable[[dict], bool],
    cutoff: float,
    *,
    override_cutoff: bool = False,
) -> None:
    """Restore MASK after stripping preview textures disconnects the Blender alpha socket."""
    raw = glb_path.read_bytes()
    magic, version, _ = struct.unpack_from("<4sII", raw)
    if magic != b"glTF" or version != 2 or raw[16:20] != b"JSON":
        return
    size = struct.unpack_from("<I", raw, 12)[0]
    gltf = json.loads(raw[20 : 20 + size].decode("utf-8"))
    changed = False
    for mat in gltf.get("materials", []):
        if not matches(mat):
            continue
        if mat.get("alphaMode") != "MASK" or (
            override_cutoff and mat.get("alphaCutoff") != cutoff
        ):
            mat["alphaMode"] = "MASK"
            mat["alphaCutoff"] = cutoff
            changed = True
        if not mat.get("doubleSided"):
            mat["doubleSided"] = True
            changed = True
    if not changed:
        return

    # Only the first chunk changes. Keep binary data and any extension chunks verbatim.
    payload = json.dumps(gltf, separators=(",", ":")).encode("utf-8")
    payload += b" " * (-len(payload) % 4)
    tail = memoryview(raw)[20 + size :]
    total = 20 + len(payload) + len(tail)
    header = struct.pack("<4sIII4s", magic, version, total, len(payload), b"JSON")
    glb_path.write_bytes(b"".join((header, payload, tail)))


def export_glb(
    filepath: str | Path,
    *,
    include_collision: bool = True,
) -> Path:
    """Strip any temporary stock/HD preview textures and export an ETGold-compliant binary `.glb`."""
    strip_preview_only_textures()
    moved = separate_coplanar_faces()
    if moved:
        print(f"separate_coplanar_faces: moved {moved} coplanar face(s) to stop z-fighting")

    out_path = Path(filepath).resolve()
    out_path.parent.mkdir(parents=True, exist_ok=True)

    # Select only exportable mesh objects
    bpy.ops.object.select_all(action="DESELECT")
    for obj in bpy.context.scene.objects:
        if obj.type != "MESH":
            continue
        if not include_collision and is_collision_obj(obj):
            continue
        obj.hide_viewport = False
        obj.hide_set(False)
        obj.select_set(True)

    # Strip any sway weights on LOD1 / non-collision exports or collision nodes just in case.
    has_sway_attr = False
    for obj in bpy.context.scene.objects:
        if obj.type != "MESH" or not obj.select_get():
            continue
        if is_collision_obj(obj) and SWAY_COLOR_ATTR in obj.data.color_attributes:
            obj.data.color_attributes.remove(obj.data.color_attributes[SWAY_COLOR_ATTR])
        elif SWAY_COLOR_ATTR in obj.data.color_attributes:
            has_sway_attr = True

    export_kwargs = dict(
        filepath=str(out_path),
        export_format="GLB",
        use_selection=True,
        export_yup=True,
        export_apply=True,
        export_normals=True,
        export_texcoords=True,
        export_materials="EXPORT",
        export_image_format="AUTO",
        export_draco_mesh_compression_enable=False,
        export_meshopt_compression_enable=False,
        export_animations=False,
        export_skins=False,
        export_morph=False,
        export_extras=True,
        export_cameras=False,
        export_lights=False,
    )
    if has_sway_attr:
        export_kwargs["export_vertex_color"] = "NAME"
        export_kwargs["export_vertex_color_name"] = SWAY_COLOR_ATTR
        export_kwargs["export_all_vertex_colors"] = False
    else:
        export_kwargs["export_vertex_color"] = "NONE"

    bpy.ops.export_scene.gltf(**export_kwargs)
    return out_path
