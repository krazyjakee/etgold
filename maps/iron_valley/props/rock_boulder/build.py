#!/usr/bin/env python3
"""Deterministic Blender Python build script for Iron Valley prop: rock_boulder.

Faceted temperate Central European granite boulder matching the Radar Hill and
rocky slope boulders in Iron Valley concept art (04, 06, 08) and reference.png,
fitting the 192x160x128u footprint (half-extents 96x80, skirt anchored at Z=-8u
so terrain slopes never expose gaps beneath the boulder).

Usage:
    blender --background --python maps/iron_valley/props/rock_boulder/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/rock_boulder/textures.json
"""

from __future__ import annotations

import argparse
import math
import sys
from pathlib import Path
from typing import Sequence

import bmesh
import bpy
from mathutils import Matrix, Vector

PROP_DIR = Path(__file__).resolve().parent
REPO_ROOT = PROP_DIR
for candidate in [PROP_DIR, *PROP_DIR.parents, Path.cwd()]:
    if (candidate / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts").is_dir():
        REPO_ROOT = candidate
        break

sys.path.insert(0, str(REPO_ROOT / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts"))
import blender_prop_lib as prop_lib  # noqa: E402

PROP_NAME = "rock_boulder"

# Target id Tech 3 Z-up dimensions (32u = 1m)
TARGET_LX = 192.0
TARGET_LY = 160.0
TARGET_LZ = 128.0
BASE_Z = -8.0  # Buried skirt so sloped hills never expose gaps beneath the boulder

ROCK_VFS_PATH = "models/mapobjects/rocks_sd/rock_temperate2_big"
ROCK_FALLBACK_SRGB = (0.249, 0.2316, 0.1905)


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


def make_chiseled_lobe(
    name: str,
    center: Sequence[float],
    half_extents: Sequence[float],
    planes: Sequence[tuple[Sequence[float], float]],
    *,
    bottom_z: float = BASE_Z,
) -> bpy.types.Object:
    """Create a watertight, manifold convex granite lobe by half-space cleavage slicing.

    Each plane is `(normal_xyz, offset)` in local lobe coordinates, keeping all points where
    `(p - center) . normalize(normal) <= offset`. A flat horizontal bottom cut at `bottom_z`
    anchors every lobe cleanly to the boulder skirt.
    """
    c = Vector(center)
    hx, hy, hz = half_extents
    pad = max(hx, hy, hz) * 2.6

    bm = bmesh.new()
    bmesh.ops.create_cube(bm, size=2.0)
    bmesh.ops.transform(
        bm,
        matrix=Matrix.Translation(c) @ Matrix.Diagonal((pad, pad, pad, 1.0)),
        verts=bm.verts,
    )

    all_planes: list[tuple[Vector, Vector]] = [
        (c + Vector((hx, 0.0, 0.0)), Vector((1.0, 0.0, 0.0))),
        (c + Vector((-hx, 0.0, 0.0)), Vector((-1.0, 0.0, 0.0))),
        (c + Vector((0.0, hy, 0.0)), Vector((0.0, 1.0, 0.0))),
        (c + Vector((0.0, -hy, 0.0)), Vector((0.0, -1.0, 0.0))),
        (c + Vector((0.0, 0.0, hz)), Vector((0.0, 0.0, 1.0))),
        (Vector((c.x, c.y, bottom_z)), Vector((0.0, 0.0, -1.0))),
    ]
    for normal, dist in planes:
        n = Vector(normal).normalized()
        all_planes.append((c + n * float(dist), n))

    for plane_co, plane_no in all_planes:
        geom = list(bm.verts) + list(bm.edges) + list(bm.faces)
        ret = bmesh.ops.bisect_plane(
            bm,
            geom=geom,
            dist=1e-4,
            plane_co=plane_co,
            plane_no=plane_no,
            use_snap_center=False,
            clear_outer=True,
            clear_inner=False,
        )
        cut_edges = [e for e in ret["geom_cut"] if isinstance(e, bmesh.types.BMEdge)]
        if cut_edges:
            bmesh.ops.contextual_create(bm, geom=cut_edges)
        bmesh.ops.remove_doubles(bm, verts=bm.verts, dist=1e-3)

    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    return obj


def boolean_union(target: bpy.types.Object, operand: bpy.types.Object) -> None:
    """Apply an exact Boolean UNION of `operand` into `target`, then remove `operand`."""
    bpy.context.view_layer.update()
    mod = target.modifiers.new(name=f"Bool_{operand.name}", type="BOOLEAN")
    mod.operation = "UNION"
    mod.object = operand
    mod.solver = "EXACT"
    if hasattr(mod, "use_self"):
        mod.use_self = False

    depsgraph = bpy.context.evaluated_depsgraph_get()
    eval_obj = target.evaluated_get(depsgraph)
    new_mesh = bpy.data.meshes.new_from_object(eval_obj)

    old_mesh = target.data
    target.modifiers.remove(mod)
    target.data = new_mesh
    bpy.data.meshes.remove(old_mesh)

    op_mesh = operand.data
    bpy.data.objects.remove(operand, do_unlink=True)
    bpy.data.meshes.remove(op_mesh)


def define_lobes(*, lod1: bool = False) -> list[bpy.types.Object]:
    """Build interlocking chiseled granite lobes matching reference.png & Radar Hill concept art.

    Geological structure (id Tech 3 Z-up, ground Z = 0, skirt Z = -8):
    - Broad, bold-planed asymmetric granite core centered at (-10, +8, 54) with large flat/sloped
      cleavage facets (NO rounded potato bumpiness, NO pointy peak).
    - Prominent stepped front-left shoulder terrace & lower basal rock bench on (-X, -Y) matching
      the signature rocky terraces in reference.png.
    - Two overlapping diagonal cleavage strata ribs sweeping obliquely across the (+X, -Y) front
      and side flanks, creating crisp geological fracture ridges and stepped ledges.
    - Broad rear-right flank slab and rear-left grounded skirt shelf completing the 192x160u base.
    """
    # 1. Main Core Monolith — large, bold angular granite planes (deliberate 2003 W:ET rock facets)
    core_planes = [
        # Asymmetric broad weathered crown (3 crisp angled plateau facets sloping toward +X, -Y)
        ((0.12, -0.08, 0.99), 56.0),
        ((-0.28, 0.16, 0.95), 57.5),
        ((0.36, -0.22, 0.91), 54.0),
        # Bold upper cleavage bevel planes (large crisp faces)
        ((0.58, 0.18, 0.79), 58.0),
        ((-0.56, -0.18, 0.81), 58.0),
        ((0.10, 0.58, 0.81), 56.0),
        ((-0.12, -0.56, 0.82), 55.0),
        ((0.46, -0.54, 0.70), 55.0),
        ((-0.52, 0.44, 0.73), 58.0),
        # Dramatic chiseled mid-body cliff facets (sweeping diagonal granite planes)
        ((0.82, -0.42, 0.39), 64.0),
        ((0.36, -0.86, 0.36), 59.0),
        ((-0.80, -0.44, 0.40), 65.0),
        ((-0.88, 0.26, 0.40), 68.0),
        ((0.86, 0.30, 0.41), 67.0),
        ((0.24, 0.90, 0.36), 62.0),
        ((-0.36, 0.86, 0.36), 63.0),
        # Steep grounded lower perimeter walls
        ((0.94, -0.24, 0.24), 72.0),
        ((0.16, -0.96, 0.22), 64.0),
        ((-0.44, -0.88, 0.20), 66.0),
        ((-0.96, -0.16, 0.22), 74.0),
        ((-0.74, 0.64, 0.20), 70.0),
        ((0.72, 0.66, 0.20), 71.0),
    ]

    lobe_core = make_chiseled_lobe(
        "lobe_core",
        center=(-10.0, 8.0, 56.0),
        half_extents=(78.0, 68.0, 68.0),
        planes=core_planes,
    )

    # 2. Front-Left Stepped Shoulder Terrace (bold flat-sloped granite shelf jutting to (-X, -Y))
    shoulder_fl_planes = [
        # Prominent flat weathered terrace top (~Z = 48..56u)
        ((-0.14, -0.16, 0.98), 28.0),
        ((0.22, -0.26, 0.94), 27.5),
        # Crisp chiseled vertical/steep cliff facets
        ((-0.90, -0.34, 0.28), 46.0),
        ((-0.46, -0.85, 0.25), 42.0),
        ((-0.96, 0.22, 0.18), 48.0),
        ((0.44, -0.86, 0.26), 41.0),
        ((-0.70, -0.64, 0.32), 43.0),
    ]
    lobe_shoulder_fl = make_chiseled_lobe(
        "lobe_shoulder_fl",
        center=(-56.0, -34.0, 24.0),
        half_extents=(52.0, 48.0, 36.0),
        planes=shoulder_fl_planes,
    )

    # 3. Front-Right Upper Diagonal Cleavage Slab (sweeping oblique rock rib across +X/-Y flank)
    strata_fr_upper_planes = [
        # Dramatic diagonal cleavage top plane tilted ~34 deg toward (+X, -Y)
        ((0.36, -0.44, 0.82), 36.0),
        ((0.62, -0.22, 0.75), 39.0),
        ((-0.16, -0.58, 0.80), 34.0),
        # Bold faceted outer faces
        ((0.88, -0.40, 0.25), 47.0),
        ((0.42, -0.88, 0.22), 42.0),
        ((0.94, 0.24, 0.22), 48.0),
        ((0.70, -0.64, 0.30), 43.0),
    ]
    lobe_strata_fr_upper = make_chiseled_lobe(
        "lobe_strata_fr_upper",
        center=(42.0, -24.0, 36.0),
        half_extents=(54.0, 48.0, 48.0),
        planes=strata_fr_upper_planes,
    )

    # 4. Rear-Right Anchoring Flank Buttress (stepped granite shoulder wrapping +X/+Y flank)
    flank_rr_planes = [
        ((0.26, 0.28, 0.92), 34.0),
        ((0.58, 0.20, 0.79), 38.0),
        ((0.90, 0.36, 0.24), 48.0),
        ((0.38, 0.90, 0.22), 46.0),
        ((0.94, -0.22, 0.24), 48.0),
        ((0.68, 0.66, 0.30), 44.0),
    ]
    lobe_flank_rr = make_chiseled_lobe(
        "lobe_flank_rr",
        center=(52.0, 30.0, 26.0),
        half_extents=(52.0, 50.0, 42.0),
        planes=flank_rr_planes,
    )

    lobes = [lobe_core, lobe_shoulder_fl, lobe_strata_fr_upper, lobe_flank_rr]

    if not lod1:
        # 5. Lower Front-Left Basal Rock Bench (stepped lower shelf in front of Lobe 2, matching ref)
        bench_fl_planes = [
            ((-0.10, -0.22, 0.97), 18.0),
            ((0.26, -0.20, 0.94), 17.5),
            ((-0.76, -0.60, 0.24), 42.0),
            ((-0.20, -0.96, 0.20), 36.0),
            ((0.52, -0.82, 0.24), 36.0),
            ((-0.90, 0.14, 0.32), 40.0),
        ]
        lobe_bench_fl = make_chiseled_lobe(
            "lobe_bench_fl",
            center=(-24.0, -56.0, 12.0),
            half_extents=(48.0, 38.0, 24.0),
            planes=bench_fl_planes,
        )
        lobes.append(lobe_bench_fl)

        # 6. Lower Front-Right Stepped Strata Collar (parallel lower rib beneath Lobe 3, matching ref)
        collar_fr_planes = [
            ((0.40, -0.30, 0.87), 23.0),
            ((0.12, -0.46, 0.88), 22.0),
            ((0.88, -0.40, 0.24), 46.0),
            ((0.44, -0.88, 0.20), 41.0),
            ((0.95, 0.22, 0.22), 46.0),
            ((0.72, -0.62, 0.28), 42.0),
        ]
        lobe_collar_fr = make_chiseled_lobe(
            "lobe_collar_fr",
            center=(58.0, -34.0, 14.0),
            half_extents=(48.0, 44.0, 30.0),
            planes=collar_fr_planes,
        )
        lobes.append(lobe_collar_fr)

        # 7. Rear-Left Stepped Grounded Skirt Ledge (anchors (-X, +Y) rear corner with angular shelf)
        shelf_rl_planes = [
            ((-0.26, 0.22, 0.94), 26.0),
            ((-0.06, 0.48, 0.87), 25.0),
            ((-0.88, 0.42, 0.24), 45.0),
            ((-0.36, 0.90, 0.24), 42.0),
            ((-0.94, -0.22, 0.26), 44.0),
        ]
        lobe_shelf_rl = make_chiseled_lobe(
            "lobe_shelf_rl",
            center=(-56.0, 38.0, 18.0),
            half_extents=(48.0, 46.0, 32.0),
            planes=shelf_rl_planes,
        )
        lobes.append(lobe_shelf_rl)

        # 8. Far-Right Low Grounded Toe Spur (widens the flared +X rocky skirt like reference.png)
        spur_r_planes = [
            ((0.36, 0.08, 0.93), 18.0),
            ((0.64, -0.10, 0.76), 21.0),
            ((0.96, -0.14, 0.24), 34.0),
            ((0.68, 0.70, 0.22), 34.0),
            ((0.68, -0.70, 0.22), 34.0),
        ]
        lobe_spur_r = make_chiseled_lobe(
            "lobe_spur_r",
            center=(74.0, 2.0, 12.0),
            half_extents=(34.0, 42.0, 24.0),
            planes=spur_r_planes,
        )
        lobes.append(lobe_spur_r)

    return lobes


def clean_and_normalize_boulder(
    obj: bpy.types.Object,
    *,
    lod1: bool = False,
) -> None:
    """Clean boolean seam slivers, keep crisp chiseled planes, fit exact 192x160x128u bounds, triangulate."""
    mesh = obj.data
    bm = bmesh.new()
    bm.from_mesh(mesh)

    # 1. Weld micro-vertices from boolean intersections
    merge_dist = 8.5 if lod1 else 2.0
    bmesh.ops.remove_doubles(bm, verts=bm.verts, dist=merge_dist)
    bmesh.ops.dissolve_degenerate(bm, dist=1.2, edges=bm.edges)

    # 2. Merge coplanar boolean fragments into crisp, broad flat granite facets
    dissolve_angle = math.radians(16.0 if lod1 else 4.0)
    bmesh.ops.dissolve_limit(
        bm,
        angle_limit=dissolve_angle,
        use_dissolve_boundaries=False,
        verts=list(bm.verts),
        edges=list(bm.edges),
    )
    bmesh.ops.remove_doubles(bm, verts=bm.verts, dist=7.0 if lod1 else 1.6)
    bmesh.ops.dissolve_degenerate(bm, dist=1.0, edges=bm.edges)

    loose_verts = [v for v in bm.verts if not v.link_faces]
    if loose_verts:
        bmesh.ops.delete(bm, geom=loose_verts, context="VERTS")
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)

    # 3. For LOD0, apply a tight micro-chamfer to sharp (>36 deg) convex granite ridges above the skirt
    #    so flat cleavage planes remain bold and planar while catching authentic weathered edge highlights.
    if not lod1:
        ridge_edges = []
        for e in bm.edges:
            if len(e.link_faces) != 2:
                continue
            if e.verts[0].co.z <= BASE_Z + 2.0 and e.verts[1].co.z <= BASE_Z + 2.0:
                continue
            if e.calc_length() < 9.0:
                continue
            angle = e.calc_face_angle(0.0)
            if angle > math.radians(36.0) and e.is_convex:
                ridge_edges.append(e)
        if ridge_edges:
            bmesh.ops.bevel(
                bm,
                geom=ridge_edges,
                offset=1.5,
                offset_type="OFFSET",
                segments=1,
                profile=0.5,
                affect="EDGES",
                clamp_overlap=True,
            )
            bmesh.ops.remove_doubles(bm, verts=bm.verts, dist=1.1)
            bmesh.ops.dissolve_degenerate(bm, dist=0.6, edges=bm.edges)

    # 4. Normalize exact bounding box to [-96, +96] x [-80, +80] x [-8, +120] (192x160x128u)
    xs = [v.co.x for v in bm.verts]
    ys = [v.co.y for v in bm.verts]
    zs = [v.co.z for v in bm.verts]
    min_x, max_x = min(xs), max(xs)
    min_y, max_y = min(ys), max(ys)
    min_z, max_z = min(zs), max(zs)

    cx = 0.5 * (min_x + max_x)
    cy = 0.5 * (min_y + max_y)
    sx = TARGET_LX / max(1e-3, max_x - min_x)
    sy = TARGET_LY / max(1e-3, max_y - min_y)
    sz = TARGET_LZ / max(1e-3, max_z - min_z)

    for v in bm.verts:
        v.co.x = (v.co.x - cx) * sx
        v.co.y = (v.co.y - cy) * sy
        v.co.z = BASE_Z + (v.co.z - min_z) * sz
        if v.co.z < BASE_Z + 0.75:
            v.co.z = BASE_Z

    # 5. Clean triangulation & outward normals
    bmesh.ops.triangulate(bm, faces=bm.faces, quad_method="BEAUTY", ngon_method="BEAUTY")
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)

    bm.to_mesh(mesh)
    bm.free()

    # For LOD1, collapse cleanly to ~114 tris while preserving the exact grounded footprint
    if lod1:
        tri_count = sum(len(p.vertices) - 2 for p in mesh.polygons)
        if tri_count > 130:
            mod = obj.modifiers.new(name="LOD1_Decimate", type="DECIMATE")
            mod.decimate_type = "COLLAPSE"
            mod.ratio = 114.0 / float(tri_count)
            mod.use_collapse_triangulate = True
            depsgraph = bpy.context.evaluated_depsgraph_get()
            eval_obj = obj.evaluated_get(depsgraph)
            dec_mesh = bpy.data.meshes.new_from_object(eval_obj)
            obj.modifiers.remove(mod)
            old_mesh = obj.data
            obj.data = dec_mesh
            bpy.data.meshes.remove(old_mesh)
            mesh = obj.data
            bm2 = bmesh.new()
            bm2.from_mesh(mesh)
            xs2 = [v.co.x for v in bm2.verts]
            ys2 = [v.co.y for v in bm2.verts]
            zs2 = [v.co.z for v in bm2.verts]
            cx2 = 0.5 * (min(xs2) + max(xs2))
            cy2 = 0.5 * (min(ys2) + max(ys2))
            sx2 = TARGET_LX / max(1e-3, max(xs2) - min(xs2))
            sy2 = TARGET_LY / max(1e-3, max(ys2) - min(ys2))
            sz2 = TARGET_LZ / max(1e-3, max(zs2) - min(zs2))
            min_z2 = min(zs2)
            for v in bm2.verts:
                v.co.x = (v.co.x - cx2) * sx2
                v.co.y = (v.co.y - cy2) * sy2
                v.co.z = BASE_Z + (v.co.z - min_z2) * sz2
                if v.co.z < BASE_Z + 0.75:
                    v.co.z = BASE_Z
            bmesh.ops.recalc_face_normals(bm2, faces=bm2.faces)
            bm2.to_mesh(mesh)
            bm2.free()

    mesh.name = obj.name
    # Crisp flat-shaded granite planes (authentic 2003 W:ET faceted rock readability)
    for poly in mesh.polygons:
        poly.use_smooth = False
    mesh.update()


def circumscribed_hull_points(obj: bpy.types.Object) -> list[tuple[float, float, float]]:
    """Corner points of a k-DOP that circumscribes the boulder mesh.

    Every plane is a support plane of the visible vertices along one of 26 fixed directions, so
    the solid hull touches the rock surface on every side instead of sitting inside it (an
    inscribed hull leaves the visible faces outside the solid: shots and sight then stop on
    "air" behind them). 26 planes keep it under the 40-plane / 64-vertex runtime hull caps.
    """
    verts = [v.co.copy() for v in obj.data.vertices]
    if not verts:
        return []
    planes: list[tuple[Vector, float]] = []
    for dx in (-1.0, 0.0, 1.0):
        for dy in (-1.0, 0.0, 1.0):
            for dz in (-1.0, 0.0, 1.0):
                if dx == 0.0 and dy == 0.0 and dz == 0.0:
                    continue
                n = Vector((dx, dy, dz * 1.1)).normalized()
                planes.append((n, max(p.dot(n) for p in verts)))
    corners: dict[tuple[int, int, int], tuple[float, float, float]] = {}
    for i in range(len(planes)):
        for j in range(i + 1, len(planes)):
            for k in range(j + 1, len(planes)):
                (a, da), (b, db), (c, dc) = planes[i], planes[j], planes[k]
                det = a.dot(b.cross(c))
                if abs(det) < 1e-6:
                    continue
                pt = (b.cross(c) * da + c.cross(a) * db + a.cross(b) * dc) / det
                if any(n.dot(pt) > d + 1e-3 for n, d in planes):
                    continue
                key = (round(pt.x * 64.0), round(pt.y * 64.0), round(pt.z * 64.0))
                corners.setdefault(key, (round(pt.x, 3), round(pt.y, 3), round(pt.z, 3)))
    return list(corners.values())


def build_geometry(preview_manifest: dict[str, dict], *, lod1: bool = False) -> None:
    prop_lib.reset_scene()

    m_rock = prop_lib.make_vfs_material(
        ROCK_VFS_PATH,
        fallback_srgb=ROCK_FALLBACK_SRGB,
        roughness=0.92,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )

    lobes = define_lobes(lod1=lod1)
    boulder = lobes[0]
    boulder.name = "rock_boulder_lod1" if lod1 else "rock_boulder_mesh"
    for other in lobes[1:]:
        boolean_union(boulder, other)

    clean_and_normalize_boulder(boulder, lod1=lod1)

    boulder.data.materials.clear()
    boulder.data.materials.append(m_rock)
    prop_lib.apply_box_uv(boulder, units_per_tile=128.0)

    tri_count = sum(len(p.vertices) - 2 for p in boulder.data.polygons)
    print(f"[{PROP_NAME}] {'LOD1' if lod1 else 'LOD0'} render mesh: {len(boulder.data.vertices)} verts, {tri_count} tris")

    if not lod1:
        hull_pts = circumscribed_hull_points(boulder)
        col_obj = prop_lib.add_col_hull("boulder", hull_pts, surface="rubble")
        print(f"[{PROP_NAME}] collision '{col_obj.name}': {len(col_obj.data.vertices)} hull verts")


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # Build LOD0, render 2x2 verification sheet with preview textures, then export stripped GLB
    build_geometry(preview_manifest, lod1=False)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(PROP_DIR / "preview.png", panel_size=384, samples=16)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    # Build and export LOD1 (zero collision nodes)
    build_geometry(preview_manifest, lod1=True)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
