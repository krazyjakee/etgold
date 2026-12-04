#!/usr/bin/env python3
"""Blender Python build script for Iron Valley static prop: church.

Iconic WWII Central European stone village church with enterable nave,
stepped stone buttresses, tall recessed lancet windows, -Y entry door,
and attached west (-X) square stone bell tower + sharp 4-sided pyramidal
slate spire topped by an iron finial cross.

Coordinate space: id Tech 3 Z-up (32 units = 1 m, ground at Z = 0,
forward axis -Y, plinth sunk to Z = -24u).
Target dimensions: ~840 x 416 x 964u.

Usage:
    blender --background --python maps/iron_valley/props/church/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/church/textures.json
"""

from __future__ import annotations

import argparse
import math
import sys
from pathlib import Path
from typing import Sequence

import bmesh
import bpy
from mathutils import Euler, Matrix, Vector

PROP_DIR = Path(__file__).resolve().parent
REPO_ROOT = PROP_DIR
for candidate in [PROP_DIR, *PROP_DIR.parents, Path.cwd()]:
    if (candidate / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts").is_dir():
        REPO_ROOT = candidate
        break

sys.path.insert(0, str(REPO_ROOT / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts"))
import blender_prop_lib as prop_lib  # noqa: E402

PROP_NAME = PROP_DIR.name

# ---------------------------------------------------------------------------
# Master architectural constants (matching crates/etgold-modkit/src/showcase/props.rs)
# ---------------------------------------------------------------------------
PLINTH_Z0 = -24.0
FLOOR_Z = 4.0  # Raised 4u above Z=0 to prevent ground/terrain Z-fighting

# Nave outer walls: X = -320..+320 (640u), Y = -192..+192 (384u), thickness 24u, top Z = 312u
NAVE_X0 = -320.0
NAVE_X1 = 320.0
NAVE_Y0 = -192.0
NAVE_Y1 = 192.0
WALL_T = 24.0
NAVE_IX0 = NAVE_X0 + WALL_T  # -296.0
NAVE_IX1 = NAVE_X1 - WALL_T  # +296.0
NAVE_IY0 = NAVE_Y0 + WALL_T  # -168.0
NAVE_IY1 = NAVE_Y1 - WALL_T  # +168.0
WALL_TOP_Z = 312.0

# Pitched slate roof: 45 deg pitch, 16u overhang -> Y = -208..+208 (416u)
ROOF_OVERHANG = 16.0
ROOF_Y0 = NAVE_Y0 - ROOF_OVERHANG  # -208.0
ROOF_Y1 = NAVE_Y1 + ROOF_OVERHANG  # +208.0
ROOF_X0 = NAVE_X0 - 12.0           # -332.0 (verge overhang past west nave flanks)
ROOF_X1 = NAVE_X1 + ROOF_OVERHANG  # +336.0
ROOF_EAVE_Z = WALL_TOP_Z - ROOF_OVERHANG  # 296.0 (45-deg plane passes through (192, 312))
ROOF_RIDGE_INNER_Z = WALL_TOP_Z + NAVE_Y1  # 504.0 (inner gable peak)
ROOF_SLAB_DZ = 14.0                # vertical roof thickness -> ridge outer at 518u, cap to 522u

# Nave openings (exact coordinates from props.rs)
WIN_Z0 = 70.0
WIN_Z1 = 230.0
WIN_W = 48.0
WIN_HALF_W = 24.0
EAST_WIN_W = 64.0
EAST_WIN_HALF_W = 32.0

DOOR_X = 220.0
DOOR_W = 80.0
DOOR_HALF_W = 40.0
DOOR_X0 = DOOR_X - DOOR_HALF_W  # 180.0
DOOR_X1 = DOOR_X + DOOR_HALF_W  # 260.0
DOOR_H = FLOOR_Z + 112.0        # 116.0 (exact 112u clear doorway height)

SOUTH_WIN_XS = (-200.0, -60.0, 80.0)
NORTH_WIN_XS = (-200.0, -60.0, 80.0, 220.0)
BUTTRESS_XS = (-310.0, -130.0, 10.0, 150.0, 310.0)

# West bell tower: X = -496..-320 (176u), Y = -88..+88 (176u), Z = -24..640
TOWER_X0 = -496.0
TOWER_X1 = -320.0
TOWER_CX = 0.5 * (TOWER_X0 + TOWER_X1)  # -408.0
TOWER_Y0 = -88.0
TOWER_Y1 = 88.0
TOWER_TOP_Z = 640.0

BELFRY_Z0 = 520.0
BELFRY_Z1 = 600.0

# Pyramidal slate spire: Z = 640..940, +-100u eaves at base, iron finial cross to Z = 968
SPIRE_BASE_HALF = 100.0
SPIRE_KNEE_Z = 672.0
SPIRE_KNEE_HALF = 72.0
SPIRE_TOP_Z = 940.0
FINIAL_TOP_Z = 968.0

# Fightable interior: west organ gallery (reached by a stair along the west wall), pew blocks
# either side of a 120u centre aisle, and a raised chancel step with a solid stone altar.
GALLERY_TOP_Z = 136.0      # Gallery walking surface (window openings 70..230 span it)
GALLERY_T = 8.0
GALLERY_X0, GALLERY_X1 = NAVE_IX0, -160.0
GSTAIR_X0, GSTAIR_X1 = NAVE_IX0, -240.0   # 56u wide flight against the west wall
GSTAIR_Y0 = NAVE_IY0 + 8.0                # bottom tread edge (-160); rises toward +Y
GSTAIR_STEPS = 9
GSTAIR_RUN = 24.0
GSTAIR_Y1 = GSTAIR_Y0 + GSTAIR_STEPS * GSTAIR_RUN   # +56
GSTAIR_RISE = (GALLERY_TOP_Z - FLOOR_Z) / GSTAIR_STEPS  # 14.67u
PEW_XS = (-120.0, -64.0, -8.0, 48.0, 104.0)  # 56u row pitch -> 36u kneeling gaps
PEW_Y_SPANS = ((-132.0, -60.0), (60.0, 132.0))
PEW_COVER_Z = FLOOR_Z + 40.0
CHANCEL_X0 = 216.0
CHANCEL_HALF_Y = 104.0
CHANCEL_Z = FLOOR_Z + 16.0
ALTAR = (256.0, 284.0, -48.0, 48.0, CHANCEL_Z, CHANCEL_Z + 44.0)


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    p.add_argument("--qa-west-out", help="Optional extra QA render path of west facade (e.g. /tmp/...)")
    return p.parse_args(argv)


class MaterialMeshAccumulator:
    """Accumulates procedural parts into a single BMesh per material so render_primitives stays minimal."""

    def __init__(self, name: str, material: bpy.types.Material) -> None:
        self.name = name
        self.material = material
        self.bm = bmesh.new()
        self.uv_layer = self.bm.loops.layers.uv.verify()

    def _apply_box_uv_to_faces(
        self,
        faces: list[bmesh.types.BMFace],
        *,
        units_per_tile: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        rot90: bool = False,
    ) -> None:
        inv = 1.0 / max(1e-4, float(units_per_tile))
        ou, ov = uv_offset
        for face in faces:
            face.normal_update()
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
                if rot90:
                    u, v = v, u
                loop[self.uv_layer].uv = (u, v)

    def _merge_tmp(
        self,
        tmp: bmesh.types.BMesh,
        *,
        units_per_tile: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        rot90: bool = False,
        custom_uv_fn=None,
    ) -> None:
        bmesh.ops.recalc_face_normals(tmp, faces=tmp.faces)
        vmap: dict[int, bmesh.types.BMVert] = {}
        for v in tmp.verts:
            vmap[v.index] = self.bm.verts.new(v.co)
        created_faces: list[bmesh.types.BMFace] = []
        for f in tmp.faces:
            try:
                nf = self.bm.faces.new([vmap[v.index] for v in f.verts])
                nf.smooth = False
                created_faces.append(nf)
            except ValueError:
                pass
        if custom_uv_fn is not None:
            for face in created_faces:
                face.normal_update()
                for loop in face.loops:
                    loop[self.uv_layer].uv = custom_uv_fn(loop.vert.co, face.normal)
        else:
            self._apply_box_uv_to_faces(
                created_faces,
                units_per_tile=units_per_tile,
                uv_offset=uv_offset,
                rot90=rot90,
            )
        tmp.free()

    def add_box(
        self,
        x0: float,
        x1: float,
        y0: float,
        y1: float,
        z0: float,
        z1: float,
        *,
        bevel_width: float = 0.0,
        bevel_segments: int = 1,
        units_per_tile: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        rot90: bool = False,
        rotation_deg: Sequence[float] = (0.0, 0.0, 0.0),
    ) -> None:
        sx, sy, sz = abs(x1 - x0), abs(y1 - y0), abs(z1 - z0)
        if sx < 1e-4 or sy < 1e-4 or sz < 1e-4:
            return
        cx, cy, cz = 0.5 * (x0 + x1), 0.5 * (y0 + y1), 0.5 * (z0 + z1)
        tmp = bmesh.new()
        bmesh.ops.create_cube(tmp, size=1.0)
        bmesh.ops.transform(tmp, matrix=Matrix.Diagonal((sx, sy, sz, 1.0)), verts=tmp.verts)
        if bevel_width > 0.0:
            bmesh.ops.bevel(
                tmp,
                geom=list(tmp.edges),
                offset=float(bevel_width),
                segments=int(bevel_segments),
                affect="EDGES",
                clamp_overlap=True,
            )
        rot_m = Euler([math.radians(a) for a in rotation_deg], "XYZ").to_matrix().to_4x4()
        trans_m = Matrix.Translation(Vector((cx, cy, cz)))
        bmesh.ops.transform(tmp, matrix=trans_m @ rot_m, verts=tmp.verts)
        self._merge_tmp(tmp, units_per_tile=units_per_tile, uv_offset=uv_offset, rot90=rot90)

    def add_beam(
        self,
        p0: Sequence[float],
        p1: Sequence[float],
        width: float,
        height: float,
        *,
        units_per_tile: float = 96.0,
    ) -> None:
        v0 = Vector(p0)
        v1 = Vector(p1)
        delta = v1 - v0
        length = delta.length
        if length < 1e-4:
            return
        mid = (v0 + v1) * 0.5
        axis = delta.normalized()
        up_ref = Vector((0.0, 0.0, 1.0)) if abs(axis.z) < 0.95 else Vector((0.0, 1.0, 0.0))
        side = axis.cross(up_ref).normalized()
        up = side.cross(axis).normalized()
        rot_m = Matrix((
            (axis.x, side.x, up.x, 0.0),
            (axis.y, side.y, up.y, 0.0),
            (axis.z, side.z, up.z, 0.0),
            (0.0, 0.0, 0.0, 1.0),
        ))
        tmp = bmesh.new()
        bmesh.ops.create_cube(tmp, size=1.0)
        bmesh.ops.transform(tmp, matrix=Matrix.Diagonal((length, width, height, 1.0)), verts=tmp.verts)
        bmesh.ops.transform(tmp, matrix=Matrix.Translation(mid) @ rot_m, verts=tmp.verts)
        self._merge_tmp(tmp, units_per_tile=units_per_tile)

    def add_cylinder(
        self,
        center: Sequence[float],
        radius: float,
        height: float,
        *,
        segments: int = 12,
        radius_top: float | None = None,
        rotation_deg: Sequence[float] = (0.0, 0.0, 0.0),
        units_per_tile: float = 96.0,
    ) -> None:
        tmp = bmesh.new()
        bmesh.ops.create_cone(
            tmp,
            cap_ends=True,
            cap_tris=False,
            segments=int(segments),
            radius1=float(radius),
            radius2=float(radius if radius_top is None else radius_top),
            depth=float(height),
        )
        rot_m = Euler([math.radians(a) for a in rotation_deg], "XYZ").to_matrix().to_4x4()
        trans_m = Matrix.Translation(Vector(center))
        bmesh.ops.transform(tmp, matrix=trans_m @ rot_m, verts=tmp.verts)
        self._merge_tmp(tmp, units_per_tile=units_per_tile)

    def add_prism_extrude_x(
        self,
        x0: float,
        x1: float,
        yz_profile: Sequence[tuple[float, float]],
        *,
        units_per_tile: float = 128.0,
        custom_uv_fn=None,
    ) -> None:
        """Extrude a closed 2D (y, z) polygon along X from x0 to x1."""
        n = len(yz_profile)
        if n < 3 or abs(x1 - x0) < 1e-4:
            return
        tmp = bmesh.new()
        v_a = [tmp.verts.new((x0, y, z)) for (y, z) in yz_profile]
        v_b = [tmp.verts.new((x1, y, z)) for (y, z) in yz_profile]
        tmp.faces.new(list(reversed(v_a)))
        tmp.faces.new(v_b)
        for i in range(n):
            j = (i + 1) % n
            tmp.faces.new([v_a[i], v_a[j], v_b[j], v_b[i]])
        self._merge_tmp(tmp, units_per_tile=units_per_tile, custom_uv_fn=custom_uv_fn)

    def add_prism_extrude_y(
        self,
        y0: float,
        y1: float,
        xz_profile: Sequence[tuple[float, float]],
        *,
        units_per_tile: float = 128.0,
        custom_uv_fn=None,
    ) -> None:
        """Extrude a closed 2D (x, z) polygon along Y from y0 to y1."""
        n = len(xz_profile)
        if n < 3 or abs(y1 - y0) < 1e-4:
            return
        tmp = bmesh.new()
        v_a = [tmp.verts.new((x, y0, z)) for (x, z) in xz_profile]
        v_b = [tmp.verts.new((x, y1, z)) for (x, z) in xz_profile]
        tmp.faces.new(v_a)
        tmp.faces.new(list(reversed(v_b)))
        for i in range(n):
            j = (i + 1) % n
            tmp.faces.new([v_a[i], v_b[i], v_b[j], v_a[j]])
        self._merge_tmp(tmp, units_per_tile=units_per_tile, custom_uv_fn=custom_uv_fn)

    def add_quad_frustum(
        self,
        cx: float,
        cy: float,
        z0: float,
        half0: float,
        z1: float,
        half1: float,
        *,
        cap_bottom: bool = True,
        cap_top: bool = True,
        units_per_tile: float = 128.0,
        slope_uv: bool = True,
    ) -> None:
        """Square frustum/pyramid centered at (cx, cy) from z0..z1 with aligned horizontal slate UVs."""
        tmp = bmesh.new()
        b = [
            tmp.verts.new((cx - half0, cy - half0, z0)),
            tmp.verts.new((cx + half0, cy - half0, z0)),
            tmp.verts.new((cx + half0, cy + half0, z0)),
            tmp.verts.new((cx - half0, cy + half0, z0)),
        ]
        if half1 <= 1e-3:
            apex = tmp.verts.new((cx, cy, z1))
            for i in range(4):
                tmp.faces.new([b[i], b[(i + 1) % 4], apex])
            if cap_bottom:
                tmp.faces.new([b[3], b[2], b[1], b[0]])
        else:
            t = [
                tmp.verts.new((cx - half1, cy - half1, z1)),
                tmp.verts.new((cx + half1, cy - half1, z1)),
                tmp.verts.new((cx + half1, cy + half1, z1)),
                tmp.verts.new((cx - half1, cy + half1, z1)),
            ]
            for i in range(4):
                j = (i + 1) % 4
                tmp.faces.new([b[i], b[j], t[j], t[i]])
            if cap_bottom:
                tmp.faces.new([b[3], b[2], b[1], b[0]])
            if cap_top:
                tmp.faces.new(t)

        inv = 1.0 / max(1e-4, float(units_per_tile))
        dz = z1 - z0
        dh = half0 - half1
        slope_len = math.hypot(dz, dh)
        v_scale = (slope_len / max(1e-4, dz)) * inv if slope_uv else inv

        def _spire_uv(co: Vector, n: Vector) -> tuple[float, float]:
            if abs(n.z) > 0.92:
                return ((co.x - cx) * inv, (co.y - cy) * inv)
            if abs(n.x) >= abs(n.y):
                return ((co.y - cy) * inv, (co.z - z0) * v_scale)
            return ((co.x - cx) * inv, (co.z - z0) * v_scale)

        self._merge_tmp(tmp, units_per_tile=units_per_tile, custom_uv_fn=_spire_uv if slope_uv else None)

    def add_ring_x(
        self,
        x0: float,
        x1: float,
        cy: float,
        cz: float,
        r_inner: float,
        r_outer: float,
        *,
        segments: int = 16,
        units_per_tile: float = 96.0,
    ) -> None:
        """Annular stone bezel ring facing +-X (e.g. clock surround / east oculus)."""
        tmp = bmesh.new()
        in0, out0, in1, out1 = [], [], [], []
        for i in range(segments):
            ang = 2.0 * math.pi * i / segments
            ca, sa = math.cos(ang), math.sin(ang)
            in0.append(tmp.verts.new((x0, cy + r_inner * ca, cz + r_inner * sa)))
            out0.append(tmp.verts.new((x0, cy + r_outer * ca, cz + r_outer * sa)))
            in1.append(tmp.verts.new((x1, cy + r_inner * ca, cz + r_inner * sa)))
            out1.append(tmp.verts.new((x1, cy + r_outer * ca, cz + r_outer * sa)))
        for i in range(segments):
            j = (i + 1) % segments
            tmp.faces.new([out0[i], out0[j], out1[j], out1[i]])
            tmp.faces.new([in0[j], in0[i], in1[i], in1[j]])
            tmp.faces.new([in0[i], out0[i], out0[j], in0[j]])
            tmp.faces.new([out1[i], in1[i], in1[j], out1[j]])
        self._merge_tmp(tmp, units_per_tile=units_per_tile)

    def finalize(self) -> bpy.types.Object | None:
        if len(self.bm.faces) == 0:
            self.bm.free()
            return None
        bmesh.ops.recalc_face_normals(self.bm, faces=self.bm.faces)
        mesh = bpy.data.meshes.new(self.name)
        self.bm.to_mesh(mesh)
        self.bm.free()
        obj = bpy.data.objects.new(self.name, mesh)
        bpy.context.scene.collection.objects.link(obj)
        obj.data.materials.append(self.material)
        return obj


def build_materials(preview_manifest: dict[str, dict]) -> dict[str, bpy.types.Material]:
    return {
        # Light grey ashlar nave/tower walls (concept art 01 / 09)
        "wall": prop_lib.make_vfs_material(
            "textures/castle_wall/castle_c17",
            fallback_srgb=(0.3147, 0.3199, 0.3047),
            roughness=0.92,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        # Darker dressed block stone for quoins, buttresses, plinth and window surrounds
        "trim": prop_lib.make_vfs_material(
            "textures/cathedrale_wall/cathedrale_c09",
            fallback_srgb=(0.2128, 0.2191, 0.2125),
            roughness=0.90,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        "roof": prop_lib.make_vfs_material(
            "textures/town_roof/roof_c02",
            fallback_srgb=(0.222, 0.229, 0.2245),
            roughness=0.85,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        "dark": prop_lib.make_vfs_material(
            "textures/town_roof/roof_c03a",
            fallback_srgb=(0.0997, 0.075, 0.0823),
            roughness=0.88,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        "floor": prop_lib.make_vfs_material(
            "textures/town_floor/floor_d01",
            fallback_srgb=(0.2012, 0.2014, 0.1947),
            roughness=0.90,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        "wood": prop_lib.make_vfs_material(
            "textures/wood/wood_m06a",
            fallback_srgb=(0.1479, 0.101, 0.0719),
            roughness=0.86,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
    }


def make_accumulators(mats: dict[str, bpy.types.Material], suffix: str = "") -> dict[str, MaterialMeshAccumulator]:
    return {k: MaterialMeshAccumulator(f"church_{k}{suffix}", m) for k, m in mats.items()}


# ---------------------------------------------------------------------------
# Architectural detail helpers (LOD0)
# ---------------------------------------------------------------------------
def add_stepped_buttress_y(
    trim: MaterialMeshAccumulator,
    cx: float,
    y_wall: float,
    sign: float,
    *,
    width: float = 24.0,
) -> None:
    """3-tier stepped stone buttress projecting outward along `sign` (+1 or -1) from y_wall.
    Each tier rises cleanly from the top of the weather-cap below it (zero coplanar overlap).
    """
    hw = 0.5 * width
    tiers = [
        (PLINTH_Z0 + 1.0, 34.0, 15.0, 8.0),
        (42.0, 152.0, 12.0, 9.0),
        (161.0, 266.0, 8.5, 12.0),
    ]
    for idx, (z0, z1, proj, cap_h) in enumerate(tiers):
        y_a = y_wall
        y_b = y_wall + sign * proj
        y_min, y_max = min(y_a, y_b), max(y_a, y_b)
        tw = hw + (1.5 if idx == 0 else 0.0)
        trim.add_box(cx - tw, cx + tw, y_min, y_max, z0, z1, units_per_tile=96.0)

        next_proj = tiers[idx + 1][2] if idx + 1 < len(tiers) else 0.0
        y_top = y_wall + sign * next_proj
        y_bot = y_wall + sign * (proj + 1.0)
        profile = [
            (y_wall, z1),
            (y_bot, z1),
            (y_bot, z1 + 2.0),
            (y_top, z1 + cap_h),
            (y_wall, z1 + cap_h),
        ]
        if sign < 0:
            profile = list(reversed(profile))
        trim.add_prism_extrude_x(cx - tw - 0.8, cx + tw + 0.8, profile, units_per_tile=96.0)


def add_stepped_buttress_x(
    trim: MaterialMeshAccumulator,
    cy: float,
    x_wall: float,
    sign: float,
    *,
    width: float = 24.0,
    max_z: float = 266.0,
    max_proj: float = 14.0,
) -> None:
    """3-tier stepped stone buttress projecting outward along `sign` (+1 or -1) from x_wall.
    Each tier rises cleanly from the top of the weather-cap below it (zero coplanar overlap).
    """
    hw = 0.5 * width
    mid_z = max_z * 0.56
    tiers = [
        (PLINTH_Z0 + 1.0, 34.0, max_proj, 8.0),
        (42.0, mid_z, max_proj * 0.78, 9.0),
        (mid_z + 9.0, max_z, max_proj * 0.52, 12.0),
    ]
    for idx, (z0, z1, proj, cap_h) in enumerate(tiers):
        x_a = x_wall
        x_b = x_wall + sign * proj
        x_min, x_max = min(x_a, x_b), max(x_a, x_b)
        tw = hw + (1.5 if idx == 0 else 0.0)
        trim.add_box(x_min, x_max, cy - tw, cy + tw, z0, z1, units_per_tile=96.0)

        next_proj = tiers[idx + 1][2] if idx + 1 < len(tiers) else 0.0
        x_top = x_wall + sign * next_proj
        x_bot = x_wall + sign * (proj + 1.0)
        profile = [
            (x_wall, z1),
            (x_bot, z1),
            (x_bot, z1 + 2.0),
            (x_top, z1 + cap_h),
            (x_wall, z1 + cap_h),
        ]
        if sign < 0:
            profile = list(reversed(profile))
        trim.add_prism_extrude_y(cy - tw - 0.8, cy + tw + 0.8, profile, units_per_tile=96.0)


def add_lancet_window_y(
    trim: MaterialMeshAccumulator,
    wood: MaterialMeshAccumulator,
    cx: float,
    y_outer: float,
    y_inner: float,
    sign: float,
    *,
    half_w: float = WIN_HALF_W,
    z0: float = WIN_Z0,
    z1: float = WIN_Z1,
) -> None:
    """Pointed Gothic lancet window surround, stone sill, arch spandrels, and slender wood mullion."""
    y_min, y_max = min(y_outer, y_inner), max(y_outer, y_inner)
    y_ext = y_outer + sign * 5.0
    y_sill = y_outer + sign * 7.0
    y_mid = 0.5 * (y_outer + y_inner)

    # Split stone sill into exterior projecting sill + inner reveal sill (zero interior wall coplanar overlap)
    trim.add_box(
        cx - half_w - 6.0, cx + half_w + 6.0,
        min(y_outer, y_sill), max(y_outer, y_sill),
        z0 - 8.0, z0,
        units_per_tile=96.0,
    )
    trim.add_box(
        cx - half_w, cx + half_w,
        y_min, y_max,
        z0 - 8.0, z0,
        units_per_tile=96.0,
    )

    for sx in (-1.0, 1.0):
        jx0 = cx + sx * half_w
        jx1 = cx + sx * (half_w + 6.0)
        trim.add_box(
            min(jx0, jx1), max(jx0, jx1),
            min(y_outer, y_ext), max(y_outer, y_ext),
            z0, z1 + 4.0,
            units_per_tile=96.0,
        )

    arch_z = z1 - 32.0
    for sx in (-1.0, 1.0):
        x_edge = cx + sx * half_w
        x_mid = cx + sx * (half_w * 0.55)
        x_tip = cx + sx * 2.0
        prof = [
            (x_edge, arch_z),
            (x_edge, z1),
            (x_tip, z1),
            (x_mid, arch_z + 18.0),
        ]
        if sx < 0:
            prof = list(reversed(prof))
        trim.add_prism_extrude_y(y_min, y_max, prof, units_per_tile=96.0)

    # Pointed hood-mould dripstone framing arch (beams stop short of centerline + carved apex keystone)
    for sx in (-1.0, 1.0):
        p0 = (cx + sx * (half_w + 8.0), y_outer + sign * 4.1, arch_z - 2.0)
        p1 = (cx + sx * 3.0, y_outer + sign * 4.1, z1 + 7.0)
        trim.add_beam(p0, p1, 7.0, 6.0, units_per_tile=96.0)
    trim.add_box(
        cx - 3.5, cx + 3.5,
        min(y_outer, y_outer + sign * 8.2), max(y_outer, y_outer + sign * 8.2),
        z1 + 3.5, z1 + 12.5,
        units_per_tile=96.0,
    )

    wood.add_box(cx - 2.0, cx + 2.0, y_mid - 2.5, y_mid + 2.5, z0, z1 - 4.0, units_per_tile=64.0)
    for tz in (z0 + 52.0, z0 + 106.0):
        wood.add_box(cx - half_w + 1.0, cx + half_w - 1.0, y_mid - 2.0, y_mid + 2.0, tz - 1.8, tz + 1.8, units_per_tile=64.0)


def add_lancet_window_x(
    trim: MaterialMeshAccumulator,
    wood: MaterialMeshAccumulator,
    cy: float,
    x_outer: float,
    x_inner: float,
    sign: float,
    *,
    half_w: float = EAST_WIN_HALF_W,
    z0: float = WIN_Z0,
    z1: float = WIN_Z1,
) -> None:
    """East chancel tall pointed lancet window on +X wall."""
    x_min, x_max = min(x_outer, x_inner), max(x_outer, x_inner)
    x_ext = x_outer + sign * 5.0
    x_sill = x_outer + sign * 7.0
    x_mid = 0.5 * (x_outer + x_inner)

    trim.add_box(
        min(x_outer, x_sill), max(x_outer, x_sill),
        cy - half_w - 6.0, cy + half_w + 6.0,
        z0 - 8.0, z0,
        units_per_tile=96.0,
    )
    trim.add_box(
        x_min, x_max,
        cy - half_w, cy + half_w,
        z0 - 8.0, z0,
        units_per_tile=96.0,
    )
    for sy in (-1.0, 1.0):
        jy0 = cy + sy * half_w
        jy1 = cy + sy * (half_w + 6.0)
        trim.add_box(
            min(x_outer, x_ext), max(x_outer, x_ext),
            min(jy0, jy1), max(jy0, jy1),
            z0, z1 + 4.0,
            units_per_tile=96.0,
        )

    arch_z = z1 - 36.0
    for sy in (-1.0, 1.0):
        y_edge = cy + sy * half_w
        y_mid = cy + sy * (half_w * 0.55)
        y_tip = cy + sy * 2.0
        prof = [
            (y_edge, arch_z),
            (y_edge, z1),
            (y_tip, z1),
            (y_mid, arch_z + 20.0),
        ]
        if sy < 0:
            prof = list(reversed(prof))
        trim.add_prism_extrude_x(x_min, x_max, prof, units_per_tile=96.0)

    for sy in (-1.0, 1.0):
        p0 = (x_outer + sign * 4.1, cy + sy * (half_w + 8.0), arch_z - 2.0)
        p1 = (x_outer + sign * 4.1, cy + sy * 3.0, z1 + 9.0)
        trim.add_beam(p0, p1, 7.0, 6.0, units_per_tile=96.0)
    trim.add_box(
        min(x_outer, x_outer + sign * 8.2), max(x_outer, x_outer + sign * 8.2),
        cy - 3.5, cy + 3.5,
        z1 + 5.5, z1 + 14.5,
        units_per_tile=96.0,
    )

    for my in (-11.0, 11.0):
        wood.add_box(x_mid - 2.5, x_mid + 2.5, cy + my - 1.8, cy + my + 1.8, z0, z1 - 12.0, units_per_tile=64.0)
    for tz in (z0 + 52.0, z0 + 106.0):
        wood.add_box(x_mid - 2.0, x_mid + 2.0, cy - half_w + 1.0, cy + half_w - 1.0, tz - 1.8, tz + 1.8, units_per_tile=64.0)


def add_south_entry_portal(
    trim: MaterialMeshAccumulator,
    wood: MaterialMeshAccumulator,
    dark: MaterialMeshAccumulator,
) -> None:
    """Enterable -Y nave entry portal at x=+220 (keeps full 80w x 112h clearance unobstructed)."""
    # Stepped exterior entry stoop (upper landing top=4.0, lower lip top=2.6 within Y=-208)
    trim.add_box(DOOR_X0 - 10.0, DOOR_X1 + 10.0, NAVE_Y0 - 11.0, NAVE_Y0, PLINTH_Z0 + 0.5, FLOOR_Z, units_per_tile=96.0)
    trim.add_box(DOOR_X0 - 13.0, DOOR_X1 + 13.0, NAVE_Y0 - 16.0, NAVE_Y0 - 11.0, PLINTH_Z0 + 0.5, 2.6, units_per_tile=96.0)

    for sx in (-1.0, 1.0):
        px0 = DOOR_X + sx * DOOR_HALF_W
        px1 = DOOR_X + sx * (DOOR_HALF_W + 10.0)
        trim.add_box(min(px0, px1), max(px0, px1), NAVE_Y0 - 10.0, NAVE_Y0, FLOOR_Z, DOOR_H, units_per_tile=96.0)
        px2 = DOOR_X + sx * (DOOR_HALF_W + 10.0)
        px3 = DOOR_X + sx * (DOOR_HALF_W + 15.5)
        trim.add_box(min(px2, px3), max(px2, px3), NAVE_Y0 - 6.0, NAVE_Y0, 26.0, DOOR_H, units_per_tile=96.0)

    # Cut-stone portal lintel & pointed stone gablet above DOOR_H (strictly proud of NAVE_Y0)
    trim.add_box(DOOR_X0 - 14.0, DOOR_X1 + 14.0, NAVE_Y0 - 11.0, NAVE_Y0, DOOR_H, DOOR_H + 14.0, bevel_width=1.2, units_per_tile=96.0)
    gable_prof = [
        (DOOR_X0 - 10.0, DOOR_H + 14.0),
        (DOOR_X1 + 10.0, DOOR_H + 14.0),
        (DOOR_X, DOOR_H + 46.0),
    ]
    trim.add_prism_extrude_y(NAVE_Y0 - 7.0, NAVE_Y0, gable_prof, units_per_tile=96.0)
    for sx in (-1.0, 1.0):
        trim.add_beam(
            (DOOR_X + sx * (DOOR_HALF_W + 15.0), NAVE_Y0 - 9.0, DOOR_H + 12.0),
            (DOOR_X + sx * 3.0, NAVE_Y0 - 9.0, DOOR_H + 47.0),
            7.0, 6.0, units_per_tile=96.0,
        )
    trim.add_box(DOOR_X - 3.5, DOOR_X + 3.5, NAVE_Y0 - 13.0, NAVE_Y0 - 5.0, DOOR_H + 44.0, DOOR_H + 53.0, units_per_tile=96.0)

    # Interior doorway timber lintel beam (fits cleanly inside doorway opening; masonry header starts at DOOR_H+6)
    wood.add_box(DOOR_X0, DOOR_X1, NAVE_Y0, NAVE_IY0 + 2.0, DOOR_H, DOOR_H + 6.0, units_per_tile=64.0)

    # Recessed blind lancet niche above the portal (Z = 174..234) for facade rhythm
    trim.add_box(DOOR_X - 20.0, DOOR_X + 20.0, NAVE_Y0 - 5.0, NAVE_Y0, 174.0, 180.0, units_per_tile=96.0)
    for sx in (-1.0, 1.0):
        trim.add_box(
            min(DOOR_X + sx * 14.0, DOOR_X + sx * 20.0),
            max(DOOR_X + sx * 14.0, DOOR_X + sx * 20.0),
            NAVE_Y0 - 4.0, NAVE_Y0,
            180.0, 224.0,
            units_per_tile=96.0,
        )
    dark.add_box(DOOR_X - 14.0, DOOR_X + 14.0, NAVE_Y0 - 1.5, NAVE_Y0, 180.0, 222.0, units_per_tile=64.0)
    for sx in (-1.0, 1.0):
        trim.add_beam(
            (DOOR_X + sx * 21.0, NAVE_Y0 - 3.6, 218.0),
            (DOOR_X + sx * 2.5, NAVE_Y0 - 3.6, 234.0),
            6.0, 5.0, units_per_tile=96.0,
        )
    trim.add_box(DOOR_X - 3.0, DOOR_X + 3.0, NAVE_Y0 - 7.0, NAVE_Y0, 231.0, 238.5, units_per_tile=96.0)


def add_nave_interior_trusses(
    wood: MaterialMeshAccumulator,
    trim: MaterialMeshAccumulator,
) -> None:
    """Exposed medieval timber roof trusses and interior pilasters inside the enterable nave."""
    for sy in (-1.0, 1.0):
        y_in = NAVE_IY1 if sy > 0 else NAVE_IY0
        y_p = y_in - sy * 5.0
        trim.add_box(NAVE_IX0, NAVE_IX1, min(y_in, y_p), max(y_in, y_p), 302.0, WALL_TOP_Z, units_per_tile=96.0)

    # Interior wall pilasters stop cleanly under the wall-plate cornice at Z = 302
    for bx in (-130.0, 10.0, 150.0):
        for sy in (-1.0, 1.0):
            y_in = NAVE_IY1 if sy > 0 else NAVE_IY0
            y_p = y_in - sy * 4.0
            trim.add_box(bx - 9.0, bx + 9.0, min(y_in, y_p), max(y_in, y_p), FLOOR_Z, 302.0, units_per_tile=96.0)

    # Timber roof trusses resting cleanly on top of WALL_TOP_Z (312.0), staggered X widths -> zero coplanar overlap!
    for tx in (-268.0, -130.0, 10.0, 150.0, 268.0):
        wood.add_box(tx - 6.0, tx + 6.0, NAVE_IY0, NAVE_IY1, WALL_TOP_Z, WALL_TOP_Z + 12.0, units_per_tile=96.0)
        wood.add_box(tx - 5.0, tx + 5.0, -96.0, 96.0, 396.0, 408.0, units_per_tile=96.0)
        wood.add_box(tx - 4.0, tx + 4.0, -5.0, 5.0, WALL_TOP_Z + 12.0, 496.0, units_per_tile=96.0)
        for sy in (-1.0, 1.0):
            wood.add_beam((tx, sy * NAVE_IY1, WALL_TOP_Z + 12.0), (tx, sy * 5.0, 489.0), 9.0, 10.0, units_per_tile=96.0)
            wood.add_beam((tx, sy * 8.0, 326.0), (tx, sy * 88.0, 404.0), 7.0, 8.0, units_per_tile=96.0)
            wood.add_beam((tx, sy * (NAVE_IY1 - 5.0), 272.0), (tx, sy * (NAVE_IY1 - 36.0), 308.0), 7.0, 8.0, units_per_tile=96.0)

    # Ridge & mid-slope purlins inset 0.5u from interior gable faces (±296) to avoid coplanar overlap with ceiling planks
    wood.add_box(NAVE_IX0 + 0.5, NAVE_IX1 - 0.5, -6.0, 6.0, 488.0, 502.0, units_per_tile=96.0)
    for sy in (-1.0, 1.0):
        wood.add_box(NAVE_IX0 + 0.5, NAVE_IX1 - 0.5, sy * 92.0 - 5.0, sy * 92.0 + 5.0, 404.0, 414.0, units_per_tile=96.0)

    # (The west wall now carries the gallery stair instead of a blind vestry door.)


def add_nave_roof(
    roof: MaterialMeshAccumulator,
    wall: MaterialMeshAccumulator,
    trim: MaterialMeshAccumulator,
    wood: MaterialMeshAccumulator,
    dark: MaterialMeshAccumulator,
    *,
    lod1: bool = False,
) -> None:
    """45-degree pitched slate nave roof with 16u overhang, stone gables, and timber underside."""
    eave_z_bot = ROOF_EAVE_Z
    eave_z_top = ROOF_EAVE_Z + ROOF_SLAB_DZ
    ridge_z_bot = ROOF_RIDGE_INNER_Z
    ridge_z_top = ROOF_RIDGE_INNER_Z + ROOF_SLAB_DZ

    inv = 1.0 / 128.0
    slope_v_factor = math.sqrt(2.0) * inv

    def _roof_uv(co: Vector, n: Vector) -> tuple[float, float]:
        if abs(n.x) > 0.85:
            return (co.y * inv, co.z * inv)
        return (co.x * inv, (co.z - eave_z_bot) * slope_v_factor)

    south_prof = [
        (ROOF_Y0, eave_z_bot),
        (ROOF_Y0, eave_z_top),
        (0.0, ridge_z_top),
        (0.0, ridge_z_bot),
    ]
    north_prof = [
        (0.0, ridge_z_bot),
        (0.0, ridge_z_top),
        (ROOF_Y1, eave_z_top),
        (ROOF_Y1, eave_z_bot),
    ]
    roof.add_prism_extrude_x(ROOF_X0, ROOF_X1, south_prof, custom_uv_fn=_roof_uv)
    roof.add_prism_extrude_x(ROOF_X0, ROOF_X1, north_prof, custom_uv_fn=_roof_uv)

    # Inset ridge cap 0.6u from roof verge ends to eliminate coplanar end-face overlap
    trim.add_box(ROOF_X0 + 0.6, ROOF_X1 - 0.6, -5.0, 5.0, ridge_z_top - 2.0, ridge_z_top + 5.0, bevel_width=1.0 if not lod1 else 0.0, units_per_tile=96.0)

    gable_tri = [
        (NAVE_Y0, WALL_TOP_Z),
        (NAVE_Y1, WALL_TOP_Z),
        (0.0, ROOF_RIDGE_INNER_Z),
    ]
    if lod1:
        wall.add_prism_extrude_x(NAVE_X0, NAVE_X1, gable_tri, units_per_tile=128.0)
        return

    wall.add_prism_extrude_x(NAVE_IX1, NAVE_X1, gable_tri, units_per_tile=128.0)
    wall.add_prism_extrude_x(NAVE_X0, NAVE_IX0, gable_tri, units_per_tile=128.0)

    ceil_s = [
        (NAVE_IY0, WALL_TOP_Z + 12.0),
        (NAVE_IY0, WALL_TOP_Z + 18.0),
        (0.0, ROOF_RIDGE_INNER_Z - 2.0),
        (0.0, ROOF_RIDGE_INNER_Z - 8.0),
    ]
    ceil_n = [
        (0.0, ROOF_RIDGE_INNER_Z - 8.0),
        (0.0, ROOF_RIDGE_INNER_Z - 2.0),
        (NAVE_IY1, WALL_TOP_Z + 18.0),
        (NAVE_IY1, WALL_TOP_Z + 12.0),
    ]
    wood.add_prism_extrude_x(NAVE_IX0, NAVE_IX1, ceil_s, units_per_tile=96.0)
    wood.add_prism_extrude_x(NAVE_IX0, NAVE_IX1, ceil_n, units_per_tile=96.0)

    # Eave fascia tucked 1.5u inside slate eave edge & below roof soffit (zero coplanar Y=±208 overlap!)
    for sy in (-1.0, 1.0):
        ey = sy * (ROOF_Y1 - 1.5)
        wood.add_box(ROOF_X0 + 1.5, ROOF_X1 - 1.5, min(ey, ey - sy * 3.0), max(ey, ey - sy * 3.0), eave_z_bot - 5.0, eave_z_bot + 1.0, units_per_tile=64.0)
        wy = NAVE_Y1 if sy > 0 else NAVE_Y0
        trim.add_box(NAVE_X0 - 2.0, NAVE_X1 + 2.0, min(wy, wy + sy * 6.0), max(wy, wy + sy * 6.0), 302.0, 314.0, units_per_tile=96.0)

    # Stone rake verge coping tucked cleanly within Y = +-208u and abutting ridge cap at y = +-5.0
    for sy in (-1.0, 1.0):
        trim.add_beam(
            (ROOF_X1 - 4.6, sy * (ROOF_Y1 - 4.0), eave_z_top + 4.0),
            (ROOF_X1 - 4.6, sy * 5.0, ridge_z_top - 2.0),
            7.0, 7.0, units_per_tile=96.0,
        )
        trim.add_beam(
            (ROOF_X0 + 4.6, sy * (ROOF_Y1 - 4.0), eave_z_top + 4.0),
            (ROOF_X0 + 4.6, sy * 5.0, ridge_z_top - 2.0),
            7.0, 7.0, units_per_tile=96.0,
        )

    # East gable circular oculus with dark backing and cross tracery (Z = 392, horizontal bar split around vertical)
    trim.add_ring_x(NAVE_X1 - 1.0, NAVE_X1 + 4.0, 0.0, 392.0, 14.0, 21.0, segments=12, units_per_tile=96.0)
    dark.add_cylinder((NAVE_X1 + 1.0, 0.0, 392.0), 14.5, 2.0, segments=12, rotation_deg=(0.0, 90.0, 0.0), units_per_tile=64.0)
    trim.add_box(NAVE_X1 + 1.0, NAVE_X1 + 3.5, -14.0, -1.5, 390.5, 393.5, units_per_tile=64.0)
    trim.add_box(NAVE_X1 + 1.0, NAVE_X1 + 3.5, 1.5, 14.0, 390.5, 393.5, units_per_tile=64.0)
    trim.add_box(NAVE_X1 + 1.0, NAVE_X1 + 3.5, -1.5, 1.5, 378.0, 406.0, units_per_tile=64.0)


def add_bell_tower_and_spire(
    accs: dict[str, MaterialMeshAccumulator],
    *,
    lod1: bool = False,
) -> None:
    """Attached west (-X) square stone bell tower (x=-496..-320, y=-88..+88, z=-24..640) + spire + finial."""
    wall = accs["wall"]
    trim = accs["trim"]
    roof = accs["roof"]
    dark = accs["dark"]
    floor = accs["floor"]
    wood = accs["wood"]

    # Main tower shaft starts cleanly on top of plinth (30.0) and stops cleanly under cornice (622.0)
    # -> zero coplanar overlap at Z = -24 or Z = 640!
    wall.add_box(TOWER_X0, TOWER_X1, TOWER_Y0, TOWER_Y1, 30.0, 622.0, units_per_tile=128.0)

    # Plinth base belt around exposed tower faces (Z = -24..30)
    if lod1:
        trim.add_box(TOWER_X0 - 6.0, TOWER_X1 - 4.0, TOWER_Y0 - 6.0, TOWER_Y1 + 6.0, PLINTH_Z0, 30.0, units_per_tile=96.0)
        trim.add_box(TOWER_X1 - 4.0, TOWER_X1, TOWER_Y0 - 6.0, TOWER_Y1 + 6.0, 26.0, 30.0, units_per_tile=96.0)
    else:
        # Solid core under tower (Z = -24..30)
        wall.add_box(TOWER_X0, TOWER_X1, TOWER_Y0, TOWER_Y1, PLINTH_Z0, 30.0, units_per_tile=128.0)
        # Exterior plinth skirt bands embedded 1u into nave west wall (TOWER_X1+1) & raised 0.5u at Z=30.5 -> zero overlap!
        trim.add_box(TOWER_X0 - 6.0, TOWER_X1 + 1.0, TOWER_Y0 - 6.0, TOWER_Y0 + 1.0, PLINTH_Z0 + 0.5, 30.5, units_per_tile=96.0)
        trim.add_box(TOWER_X0 - 6.0, TOWER_X1 + 1.0, TOWER_Y1 - 1.0, TOWER_Y1 + 6.0, PLINTH_Z0 + 0.5, 30.5, units_per_tile=96.0)
        trim.add_box(TOWER_X0 - 6.0, TOWER_X0 + 1.0, TOWER_Y0 + 1.0, -44.0, PLINTH_Z0 + 0.5, 30.5, units_per_tile=96.0)
        trim.add_box(TOWER_X0 - 6.0, TOWER_X0 + 1.0, 44.0, TOWER_Y1 - 1.0, PLINTH_Z0 + 0.5, 30.5, units_per_tile=96.0)

    # Overhanging stone cornice below spire eaves (Z = 622..640)
    trim.add_box(
        TOWER_X0 - 6.0, TOWER_X1 + 6.0,
        TOWER_Y0 - 6.0, TOWER_Y1 + 6.0,
        622.0, 631.0,
        bevel_width=1.0 if not lod1 else 0.0,
        units_per_tile=96.0,
    )
    trim.add_box(
        TOWER_X0 - 10.0, TOWER_X1 + 10.0,
        TOWER_Y0 - 10.0, TOWER_Y1 + 10.0,
        631.0, TOWER_TOP_Z,
        bevel_width=1.0 if not lod1 else 0.0,
        units_per_tile=96.0,
    )

    if lod1:
        # Clean LOD1 silhouette matching LOD0 (~25% tris overall, zero coplanar overlaps!)
        trim.add_box(TOWER_X0 - 5.5, TOWER_X1 + 5.5, TOWER_Y0 - 5.5, TOWER_Y1 + 5.5, 313.0, 325.0, units_per_tile=96.0)
        trim.add_box(TOWER_X0 - 6.5, TOWER_X1 + 6.5, TOWER_Y0 - 6.5, TOWER_Y1 + 6.5, 490.0, 504.0, units_per_tile=96.0)
        for sy in (-1.0, 1.0):
            # 2-tier corner buttresses on west corners (start at Z=30 cleanly on top of plinth)
            trim.add_box(TOWER_X0 - 9.0, TOWER_X0, sy * 72.0 - 14.0, sy * 72.0 + 14.0, 30.0, 260.0, units_per_tile=96.0)
            trim.add_box(TOWER_X0 - 6.0, TOWER_X0, sy * 74.0 - 12.0, sy * 74.0 + 12.0, 260.0, 464.0, units_per_tile=96.0)
            trim.add_box(TOWER_X0 + 2.0, TOWER_X0 + 30.0, min(sy * 88.0, sy * 100.0), max(sy * 88.0, sy * 100.0), 30.0, 266.0, units_per_tile=96.0)
            # East corner pilasters sit on 325.0, proud +2u at TOWER_X1+2, tuck +0.5u into cornice at 622.5 -> zero overlap!
            trim.add_box(TOWER_X1 - 20.0, TOWER_X1 + 2.0, min(sy * 70.0, sy * 92.0), max(sy * 70.0, sy * 92.0), 325.0, 622.5, units_per_tile=96.0)
        # West portal & clock silhouette blocks (strictly abutting, zero overlap)
        trim.add_box(TOWER_X0 - 9.0, TOWER_X0, -44.0, 44.0, 30.0, 128.0, units_per_tile=96.0)
        trim.add_box(TOWER_X0 - 9.0, TOWER_X0 - 6.0, -44.0, 44.0, PLINTH_Z0 + 0.5, 30.0, units_per_tile=96.0)
        wood.add_box(TOWER_X0 - 10.5, TOWER_X0 - 9.0, -26.0, 26.0, FLOOR_Z, 116.0, units_per_tile=64.0)
        trim.add_cylinder((TOWER_X0 - 3.0, 0.0, 412.0), 34.0, 6.0, segments=12, rotation_deg=(0.0, 90.0, 0.0), units_per_tile=96.0)
        floor.add_cylinder((TOWER_X0 - 7.0, 0.0, 412.0), 25.0, 2.0, segments=12, rotation_deg=(0.0, 90.0, 0.0), units_per_tile=96.0)
        # 3 dark belfry recessed openings with stone frame + central mullion (strictly outside tower faces)
        trim.add_box(TOWER_X0 - 5.0, TOWER_X0, -39.0, 39.0, BELFRY_Z0 - 5.0, BELFRY_Z1 + 6.0, units_per_tile=96.0)
        dark.add_box(TOWER_X0 - 6.5, TOWER_X0 - 5.0, -33.0, -4.0, BELFRY_Z0, BELFRY_Z1, units_per_tile=64.0)
        dark.add_box(TOWER_X0 - 6.5, TOWER_X0 - 5.0, 4.0, 33.0, BELFRY_Z0, BELFRY_Z1, units_per_tile=64.0)
        for sy in (-1.0, 1.0):
            y_a = TOWER_Y1 if sy > 0 else TOWER_Y0
            trim.add_box(TOWER_CX - 39.0, TOWER_CX + 39.0, min(y_a, y_a + sy * 5.0), max(y_a, y_a + sy * 5.0), BELFRY_Z0 - 5.0, BELFRY_Z1 + 6.0, units_per_tile=96.0)
            dark.add_box(TOWER_CX - 33.0, TOWER_CX - 4.0, min(y_a + sy * 5.0, y_a + sy * 6.5), max(y_a + sy * 5.0, y_a + sy * 6.5), BELFRY_Z0, BELFRY_Z1, units_per_tile=64.0)
            dark.add_box(TOWER_CX + 4.0, TOWER_CX + 33.0, min(y_a + sy * 5.0, y_a + sy * 6.5), max(y_a + sy * 5.0, y_a + sy * 6.5), BELFRY_Z0, BELFRY_Z1, units_per_tile=64.0)
        # Bell-cast pyramidal spire (matches LOD0 silhouette cleanly!)
        roof.add_quad_frustum(TOWER_CX, 0.0, TOWER_TOP_Z, SPIRE_BASE_HALF, SPIRE_KNEE_Z, SPIRE_KNEE_HALF, cap_bottom=True, cap_top=False, units_per_tile=128.0)
        roof.add_quad_frustum(TOWER_CX, 0.0, SPIRE_KNEE_Z, SPIRE_KNEE_HALF, SPIRE_TOP_Z, 0.0, cap_bottom=False, cap_top=False, units_per_tile=128.0)
        # Simple iron finial cross (crossbar arms cleanly abutted to vertical shaft -> zero overlap!)
        dark.add_box(TOWER_CX - 2.2, TOWER_CX + 2.2, -2.2, 2.2, SPIRE_TOP_Z - 4.0, FINIAL_TOP_Z, units_per_tile=64.0)
        dark.add_box(TOWER_CX - 2.2, TOWER_CX + 2.2, -13.0, -2.2, FINIAL_TOP_Z - 14.0, FINIAL_TOP_Z - 9.5, units_per_tile=64.0)
        dark.add_box(TOWER_CX - 2.2, TOWER_CX + 2.2, 2.2, 13.0, FINIAL_TOP_Z - 14.0, FINIAL_TOP_Z - 9.5, units_per_tile=64.0)
        return

    # --- LOD0 Rich Bell Tower Details ---

    # Horizontal stone string-course bands wrapping the tower (middle band at 313..325 avoids WALL_TOP_Z=312)
    for sz0, sz1, proj in (
        (184.0, 194.0, 5.0),
        (313.0, 325.0, 6.0),
        (490.0, 504.0, 7.0),
    ):
        trim.add_box(
            TOWER_X0 - proj, TOWER_X1 + proj,
            TOWER_Y0 - proj, TOWER_Y1 + proj,
            sz0, sz1,
            bevel_width=1.0,
            units_per_tile=96.0,
        )

    # Clasping stepped stone corner buttresses on the 2 west tower corners (-496, +-88)
    for sy in (-1.0, 1.0):
        add_stepped_buttress_x(trim, sy * 72.0, TOWER_X0, -1.0, width=28.0, max_z=464.0, max_proj=10.0)
        add_stepped_buttress_y(trim, TOWER_X0 + 16.0, sy * 88.0, sy, width=28.0)
        # East corner pilasters sit on 325.0, proud +2u at TOWER_X1+2, tuck +0.5u into cornice at 622.5 -> zero overlap!
        trim.add_box(
            TOWER_X1 - 20.0, TOWER_X1 + 2.0,
            min(sy * 70.0, sy * 92.0), max(sy * 70.0, sy * 92.0),
            325.0, 622.5,
            units_per_tile=96.0,
        )

    # Rhythmic stone corbel blocks tucked under the top cornice (Z = 612..622, clear of corner pilasters!)
    for k in range(-2, 3):
        off = k * 24.0
        trim.add_box(TOWER_X0 - 6.0, TOWER_X0, off - 4.0, off + 4.0, 612.0, 622.0, units_per_tile=64.0)
        trim.add_box(TOWER_X1, TOWER_X1 + 6.0, off - 4.0, off + 4.0, 612.0, 622.0, units_per_tile=64.0)
        trim.add_box(TOWER_CX + off - 4.0, TOWER_CX + off + 4.0, TOWER_Y0 - 6.0, TOWER_Y0, 612.0, 622.0, units_per_tile=64.0)
        trim.add_box(TOWER_CX + off - 4.0, TOWER_CX + off + 4.0, TOWER_Y1, TOWER_Y1 + 6.0, 612.0, 622.0, units_per_tile=64.0)

    # Narrow stair-slit lancets on mid-tower +-Y faces (Z = 376..436)
    for sy in (-1.0, 1.0):
        y_f = TOWER_Y1 if sy > 0 else TOWER_Y0
        trim.add_box(TOWER_CX - 11.0, TOWER_CX + 11.0, min(y_f, y_f + sy * 4.5), max(y_f, y_f + sy * 4.5), 370.0, 376.0, units_per_tile=96.0)
        trim.add_box(TOWER_CX - 11.0, TOWER_CX + 11.0, min(y_f, y_f + sy * 4.5), max(y_f, y_f + sy * 4.5), 436.0, 442.0, units_per_tile=96.0)
        for sx in (-1.0, 1.0):
            trim.add_box(
                min(TOWER_CX + sx * 6.0, TOWER_CX + sx * 10.5),
                max(TOWER_CX + sx * 6.0, TOWER_CX + sx * 10.5),
                min(y_f, y_f + sy * 3.5), max(y_f, y_f + sy * 3.5),
                376.0, 436.0, units_per_tile=96.0,
            )
        dark.add_box(TOWER_CX - 6.0, TOWER_CX + 6.0, min(y_f, y_f + sy * 1.5), max(y_f, y_f + sy * 1.5), 376.0, 436.0, units_per_tile=64.0)

    # Decorative Recessed West Portal (-X face at x = -496, y = -44..+44, Z = FLOOR_Z..158)
    trim.add_box(TOWER_X0 - 11.0, TOWER_X0, -44.0, 44.0, PLINTH_Z0 + 0.5, FLOOR_Z, units_per_tile=96.0)
    for sy in (-1.0, 1.0):
        trim.add_box(TOWER_X0 - 10.0, TOWER_X0, min(sy * 32.0, sy * 44.0), max(sy * 32.0, sy * 44.0), FLOOR_Z, 116.0, units_per_tile=96.0)
        trim.add_box(TOWER_X0 - 6.0, TOWER_X0, min(sy * 26.0, sy * 32.0), max(sy * 26.0, sy * 32.0), FLOOR_Z, 116.0, units_per_tile=96.0)
    trim.add_box(TOWER_X0 - 10.0, TOWER_X0, -46.0, 46.0, 116.0, 128.0, bevel_width=1.0, units_per_tile=96.0)
    for sy in (-1.0, 1.0):
        trim.add_beam(
            (TOWER_X0 - 8.0, sy * 46.0, 126.0),
            (TOWER_X0 - 8.0, sy * 3.0, 155.0),
            7.0, 6.0, units_per_tile=96.0,
        )
    trim.add_box(TOWER_X0 - 12.0, TOWER_X0 - 4.0, -3.5, 3.5, 152.0, 161.0, units_per_tile=96.0)
    wood.add_box(TOWER_X0 - 3.0, TOWER_X0, -26.0, 26.0, FLOOR_Z, 116.0, units_per_tile=64.0)
    dark.add_box(TOWER_X0 - 4.5, TOWER_X0 - 3.0, -2.0, 2.0, FLOOR_Z, 116.0, units_per_tile=64.0)
    for hz in (26.0, 64.0, 96.0):
        dark.add_box(TOWER_X0 - 4.2, TOWER_X0 - 3.0, -25.0, -6.0, hz - 2.0, hz + 2.0, units_per_tile=64.0)
        dark.add_box(TOWER_X0 - 4.2, TOWER_X0 - 3.0, 6.0, 25.0, hz - 2.0, hz + 2.0, units_per_tile=64.0)

    # Decorative Round Stone Clock Face (-X face, centered at y=0, Z=412)
    clock_z = 412.0
    trim.add_ring_x(TOWER_X0 - 7.0, TOWER_X0, 0.0, clock_z, 26.0, 34.0, segments=16, units_per_tile=96.0)
    floor.add_cylinder((TOWER_X0 - 2.0, 0.0, clock_z), 26.0, 4.0, segments=16, rotation_deg=(0.0, 90.0, 0.0), units_per_tile=96.0)
    for h_idx in range(12):
        ang = 2.0 * math.pi * h_idx / 12.0
        r0, r1 = (18.0 if h_idx % 3 == 0 else 20.5), 24.5
        p0 = (TOWER_X0 - 4.8, r0 * math.cos(ang), clock_z + r0 * math.sin(ang))
        p1 = (TOWER_X0 - 4.8, r1 * math.cos(ang), clock_z + r1 * math.sin(ang))
        dark.add_beam(p0, p1, 2.2 if h_idx % 3 == 0 else 1.4, 1.6, units_per_tile=64.0)
    dark.add_beam((TOWER_X0 - 5.2, -2.8, clock_z + 2.3), (TOWER_X0 - 5.2, -12.0, clock_z + 10.0), 1.6, 2.4, units_per_tile=64.0)
    dark.add_beam((TOWER_X0 - 5.2, 2.8, clock_z + 2.1), (TOWER_X0 - 5.2, 16.0, clock_z + 12.0), 1.6, 2.0, units_per_tile=64.0)
    dark.add_box(TOWER_X0 - 6.8, TOWER_X0 - 4.0, -2.5, 2.5, clock_z - 2.5, clock_z + 2.5, units_per_tile=64.0)

    # Small recessed slit lancet between west portal and clock (Z = 224..288, strictly outside TOWER_X0)
    trim.add_box(TOWER_X0 - 5.0, TOWER_X0, -14.0, 14.0, 218.0, 224.0, units_per_tile=96.0)
    for sy in (-1.0, 1.0):
        trim.add_box(TOWER_X0 - 4.0, TOWER_X0, min(sy * 8.0, sy * 13.0), max(sy * 8.0, sy * 13.0), 224.0, 286.0, units_per_tile=96.0)
    dark.add_box(TOWER_X0 - 1.5, TOWER_X0, -8.0, 8.0, 224.0, 286.0, units_per_tile=64.0)
    trim.add_box(TOWER_X0 - 5.0, TOWER_X0, -14.0, 14.0, 286.0, 293.0, units_per_tile=96.0)

    # 3 Recessed Dark Belfry Louver Openings (Z = 520..600 on -X, -Y, +Y, zero coplanar overlaps!)
    def _add_belfry_face(axis: str, face_coord: float, sign: float) -> None:
        sill_z0, sill_z1 = BELFRY_Z0 - 6.0, BELFRY_Z0
        head_z0, head_z1 = BELFRY_Z1, BELFRY_Z1 + 7.0
        half_span = 34.0
        mullion_hw = 4.5
        arch_z = BELFRY_Z1 - 18.0
        bays = [(-half_span, -mullion_hw), (mullion_hw, half_span)]

        if axis == "X":
            trim.add_box(face_coord - 6.0, face_coord, -half_span - 5.0, half_span + 5.0, sill_z0, sill_z1, units_per_tile=96.0)
            trim.add_box(face_coord - 6.0, face_coord, -half_span - 5.0, half_span + 5.0, head_z0, head_z1, units_per_tile=96.0)
            for sy in (-1.0, 1.0):
                trim.add_box(face_coord - 5.0, face_coord, min(sy * half_span, sy * (half_span + 5.0)), max(sy * half_span, sy * (half_span + 5.0)), BELFRY_Z0, BELFRY_Z1, units_per_tile=96.0)
            trim.add_box(face_coord - 5.0, face_coord, -mullion_hw, mullion_hw, BELFRY_Z0, BELFRY_Z1, units_per_tile=96.0)
            for b0, b1 in bays:
                dark.add_box(face_coord - 1.5, face_coord, b0, b1, BELFRY_Z0, BELFRY_Z1, units_per_tile=64.0)
            # Pointed arch spandrels cleanly abutting dark recess at face_coord - 1.5
            for b0, b1 in bays:
                bm = 0.5 * (b0 + b1)
                for edge in (b0, b1):
                    prof = [(edge, arch_z), (edge, BELFRY_Z1), (bm, BELFRY_Z1)]
                    if edge < bm:
                        prof = list(reversed(prof))
                    trim.add_prism_extrude_x(face_coord - 4.8, face_coord - 1.5, prof, units_per_tile=96.0)
            for lz in range(int(BELFRY_Z0 + 10), int(BELFRY_Z1 - 14), 12):
                for b0, b1 in bays:
                    wood.add_box(
                        face_coord - 4.5, face_coord - 1.8,
                        b0 + 0.6, b1 - 0.6,
                        lz - 2.0, lz + 2.0,
                        rotation_deg=(0.0, 28.0, 0.0),
                        units_per_tile=64.0,
                    )
        else:
            y_ext6 = face_coord + sign * 6.0
            y_ext5 = face_coord + sign * 5.0
            trim.add_box(TOWER_CX - half_span - 5.0, TOWER_CX + half_span + 5.0, min(face_coord, y_ext6), max(face_coord, y_ext6), sill_z0, sill_z1, units_per_tile=96.0)
            trim.add_box(TOWER_CX - half_span - 5.0, TOWER_CX + half_span + 5.0, min(face_coord, y_ext6), max(face_coord, y_ext6), head_z0, head_z1, units_per_tile=96.0)
            for sx in (-1.0, 1.0):
                trim.add_box(
                    min(TOWER_CX + sx * half_span, TOWER_CX + sx * (half_span + 5.0)),
                    max(TOWER_CX + sx * half_span, TOWER_CX + sx * (half_span + 5.0)),
                    min(face_coord, y_ext5), max(face_coord, y_ext5),
                    BELFRY_Z0, BELFRY_Z1, units_per_tile=96.0,
                )
            trim.add_box(TOWER_CX - mullion_hw, TOWER_CX + mullion_hw, min(face_coord, y_ext5), max(face_coord, y_ext5), BELFRY_Z0, BELFRY_Z1, units_per_tile=96.0)
            for b0, b1 in bays:
                dark.add_box(TOWER_CX + b0, TOWER_CX + b1, min(face_coord, face_coord + sign * 1.5), max(face_coord, face_coord + sign * 1.5), BELFRY_Z0, BELFRY_Z1, units_per_tile=64.0)
            y_sp0, y_sp1 = min(face_coord + sign * 1.5, face_coord + sign * 4.8), max(face_coord + sign * 1.5, face_coord + sign * 4.8)
            for b0, b1 in bays:
                x0, x1 = TOWER_CX + b0, TOWER_CX + b1
                xm = 0.5 * (x0 + x1)
                for edge in (x0, x1):
                    prof = [(edge, arch_z), (edge, BELFRY_Z1), (xm, BELFRY_Z1)]
                    if edge < xm:
                        prof = list(reversed(prof))
                    trim.add_prism_extrude_y(y_sp0, y_sp1, prof, units_per_tile=96.0)
            for lz in range(int(BELFRY_Z0 + 10), int(BELFRY_Z1 - 14), 12):
                y_l0, y_l1 = face_coord + sign * 1.8, face_coord + sign * 4.5
                for b0, b1 in bays:
                    wood.add_box(
                        TOWER_CX + b0 + 0.6, TOWER_CX + b1 - 0.6,
                        min(y_l0, y_l1), max(y_l0, y_l1),
                        lz - 2.0, lz + 2.0,
                        rotation_deg=(-sign * 28.0, 0.0, 0.0),
                        units_per_tile=64.0,
                    )

    _add_belfry_face("X", TOWER_X0, -1.0)
    _add_belfry_face("Y", TOWER_Y0, -1.0)
    _add_belfry_face("Y", TOWER_Y1, 1.0)

    # Sharp 4-sided pyramidal slate spire with Central European bell-cast eave skirt
    wood.add_box(
        TOWER_CX - SPIRE_BASE_HALF, TOWER_CX + SPIRE_BASE_HALF,
        -SPIRE_BASE_HALF, SPIRE_BASE_HALF,
        TOWER_TOP_Z - 3.0, TOWER_TOP_Z + 1.5,
        units_per_tile=96.0,
    )
    roof.add_quad_frustum(
        TOWER_CX, 0.0,
        TOWER_TOP_Z, SPIRE_BASE_HALF,
        SPIRE_KNEE_Z, SPIRE_KNEE_HALF,
        cap_bottom=False, cap_top=False, units_per_tile=128.0,
    )
    roof.add_quad_frustum(
        TOWER_CX, 0.0,
        SPIRE_KNEE_Z, SPIRE_KNEE_HALF,
        SPIRE_TOP_Z, 0.0,
        cap_bottom=False, cap_top=False, units_per_tile=128.0,
    )

    # Iron finial collar, orb, and cross (crossbar arms cleanly abutted -> zero overlap!)
    dark.add_cylinder((TOWER_CX, 0.0, 938.0), 6.0, 12.0, segments=8, radius_top=2.8, units_per_tile=64.0)
    dark.add_cylinder((TOWER_CX, 0.0, 946.0), 4.5, 6.5, segments=8, radius_top=4.5, units_per_tile=64.0)
    dark.add_box(TOWER_CX - 2.2, TOWER_CX + 2.2, -2.2, 2.2, 940.0, FINIAL_TOP_Z, units_per_tile=64.0)
    dark.add_box(TOWER_CX - 2.2, TOWER_CX + 2.2, -13.0, -2.2, FINIAL_TOP_Z - 14.0, FINIAL_TOP_Z - 9.6, units_per_tile=64.0)
    dark.add_box(TOWER_CX - 2.2, TOWER_CX + 2.2, 2.2, 13.0, FINIAL_TOP_Z - 14.0, FINIAL_TOP_Z - 9.6, units_per_tile=64.0)


# ---------------------------------------------------------------------------
# Nave Builders (LOD0 Enterable vs LOD1 Closed Shell)
# ---------------------------------------------------------------------------
def add_nave_lod0(accs: dict[str, MaterialMeshAccumulator]) -> None:
    wall = accs["wall"]
    trim = accs["trim"]
    floor = accs["floor"]
    wood = accs["wood"]
    dark = accs["dark"]

    # Stone floor & sunk plinth slab (top at FLOOR_Z = 4.0 -> zero terrain Z=0 z-fighting!)
    floor.add_box(NAVE_X0, NAVE_X1, NAVE_Y0, NAVE_Y1, PLINTH_Z0, FLOOR_Z, units_per_tile=128.0)

    # Exterior stone plinth / water-table wrap around nave walls (Z = -23.5..26, cleanly abutted corners,
    # inner faces embedded 1u into 24u wall so zero coplanar overlap with buttresses!)
    trim.add_box(NAVE_X0 - 5.0, DOOR_X0 - 10.0, NAVE_Y0 - 5.0, NAVE_Y0 + 1.0, PLINTH_Z0 + 0.5, 26.0, units_per_tile=96.0)
    trim.add_box(DOOR_X1 + 10.0, NAVE_X1 + 5.0, NAVE_Y0 - 5.0, NAVE_Y0 + 1.0, PLINTH_Z0 + 0.5, 26.0, units_per_tile=96.0)
    trim.add_box(NAVE_X0 - 5.0, NAVE_X1 + 5.0, NAVE_Y1 - 1.0, NAVE_Y1 + 5.0, PLINTH_Z0 + 0.5, 26.0, units_per_tile=96.0)
    trim.add_box(NAVE_X1 - 1.0, NAVE_X1 + 5.0, NAVE_Y0 + 1.0, NAVE_Y1 - 1.0, PLINTH_Z0 + 0.5, 26.0, units_per_tile=96.0)
    trim.add_box(NAVE_X0 - 5.0, NAVE_X0 + 1.0, NAVE_Y0 + 1.0, TOWER_Y0 - 6.0, PLINTH_Z0 + 0.5, 26.0, units_per_tile=96.0)
    trim.add_box(NAVE_X0 - 5.0, NAVE_X0 + 1.0, TOWER_Y1 + 6.0, NAVE_Y1 - 1.0, PLINTH_Z0 + 0.5, 26.0, units_per_tile=96.0)

    # South (-Y) Nave Wall (y = -192..-168, z = FLOOR_Z..312; sills recessed 2u & door header raised 2u)
    for x0, x1 in (
        (NAVE_X0, -224.0),
        (-176.0, -84.0),
        (-36.0, 56.0),
        (104.0, DOOR_X0),
        (DOOR_X1, NAVE_X1),
    ):
        wall.add_box(x0, x1, NAVE_Y0, NAVE_IY0, FLOOR_Z, WALL_TOP_Z, units_per_tile=128.0)
    for wx in SOUTH_WIN_XS:
        wall.add_box(wx - WIN_HALF_W, wx + WIN_HALF_W, NAVE_Y0, NAVE_IY0, FLOOR_Z, WIN_Z0 - 8.0, units_per_tile=128.0)
        wall.add_box(wx - WIN_HALF_W, wx + WIN_HALF_W, NAVE_Y0, NAVE_IY0, WIN_Z1, WALL_TOP_Z, units_per_tile=128.0)
        add_lancet_window_y(trim, wood, wx, NAVE_Y0, NAVE_IY0, -1.0)
    wall.add_box(DOOR_X0, DOOR_X1, NAVE_Y0, NAVE_IY0, DOOR_H + 6.0, WALL_TOP_Z, units_per_tile=128.0)
    add_south_entry_portal(trim, wood, dark)

    # North (+Y) Nave Wall (y = +168..+192, z = FLOOR_Z..312)
    for x0, x1 in (
        (NAVE_X0, -224.0),
        (-176.0, -84.0),
        (-36.0, 56.0),
        (104.0, 196.0),
        (244.0, NAVE_X1),
    ):
        wall.add_box(x0, x1, NAVE_IY1, NAVE_Y1, FLOOR_Z, WALL_TOP_Z, units_per_tile=128.0)
    for wx in NORTH_WIN_XS:
        wall.add_box(wx - WIN_HALF_W, wx + WIN_HALF_W, NAVE_IY1, NAVE_Y1, FLOOR_Z, WIN_Z0 - 8.0, units_per_tile=128.0)
        wall.add_box(wx - WIN_HALF_W, wx + WIN_HALF_W, NAVE_IY1, NAVE_Y1, WIN_Z1, WALL_TOP_Z, units_per_tile=128.0)
        add_lancet_window_y(trim, wood, wx, NAVE_Y1, NAVE_IY1, 1.0)

    # East (+X) Chancel Wall (x = +296..+320, y = -168..+168, z = FLOOR_Z..312)
    wall.add_box(NAVE_IX1, NAVE_X1, NAVE_IY0, -EAST_WIN_HALF_W, FLOOR_Z, WALL_TOP_Z, units_per_tile=128.0)
    wall.add_box(NAVE_IX1, NAVE_X1, EAST_WIN_HALF_W, NAVE_IY1, FLOOR_Z, WALL_TOP_Z, units_per_tile=128.0)
    wall.add_box(NAVE_IX1, NAVE_X1, -EAST_WIN_HALF_W, EAST_WIN_HALF_W, FLOOR_Z, WIN_Z0 - 8.0, units_per_tile=128.0)
    wall.add_box(NAVE_IX1, NAVE_X1, -EAST_WIN_HALF_W, EAST_WIN_HALF_W, WIN_Z1, WALL_TOP_Z, units_per_tile=128.0)
    add_lancet_window_x(trim, wood, 0.0, NAVE_X1, NAVE_IX1, 1.0)

    # West (-X) Nave Wall (solid)
    wall.add_box(NAVE_X0, NAVE_IX0, NAVE_IY0, NAVE_IY1, FLOOR_Z, WALL_TOP_Z, units_per_tile=128.0)

    # Stepped stone buttresses along +-Y nave facades and +X east chancel
    for bx in BUTTRESS_XS:
        add_stepped_buttress_y(trim, bx, NAVE_Y0, -1.0)
        add_stepped_buttress_y(trim, bx, NAVE_Y1, 1.0)
    for by in (-176.0, -76.0, 76.0, 176.0):
        add_stepped_buttress_x(trim, by, NAVE_X1, 1.0, width=22.0, max_z=266.0, max_proj=14.0)

    add_nave_interior_trusses(wood, trim)
    add_nave_roof(accs["roof"], wall, trim, wood, dark, lod1=False)
    add_church_furnishings(accs)


def church_interior_layout() -> dict[str, list]:
    """Boxes (x0, x1, y0, y1, z0, z1) shared by the interior render meshes and col_* hulls."""
    gd = GALLERY_TOP_Z - GALLERY_T
    gz = GALLERY_TOP_Z
    decks = [
        (GSTAIR_X1, GALLERY_X1, NAVE_IY0, NAVE_IY1, gd, gz),
        (GALLERY_X0, GSTAIR_X1, GSTAIR_Y1, NAVE_IY1, gd, gz),
    ]
    ph = 40.0
    rails = [
        # Gallery front parapet (overlooks the nave)
        (GALLERY_X1 - 6.0, GALLERY_X1, NAVE_IY0, NAVE_IY1, gz, gz + ph),
        # Stairwell rail on the deck edge, open beside the top two treads
        (GSTAIR_X1, GSTAIR_X1 + 4.0, NAVE_IY0, GSTAIR_Y1 - 2.0 * GSTAIR_RUN, gz, gz + ph),
    ]
    posts = [(GALLERY_X1 - 10.0, GALLERY_X1, y - 5.0, y + 5.0, FLOOR_Z, gd) for y in (-120.0, -64.0, 64.0, 120.0)]
    pews = [
        (px - 12.0, px + 8.0, y0, y1, FLOOR_Z, PEW_COVER_Z) for px in PEW_XS for (y0, y1) in PEW_Y_SPANS
    ]
    chancel = [
        (CHANCEL_X0, NAVE_IX1, -CHANCEL_HALF_Y, CHANCEL_HALF_Y, FLOOR_Z, CHANCEL_Z),
        ALTAR,
    ]
    return {"decks": decks, "rails": rails, "posts": posts, "pews": pews, "chancel": chancel}


def add_church_furnishings(accs: dict[str, MaterialMeshAccumulator]) -> None:
    """West organ gallery + stair, pews, chancel step and altar (LOD0 only)."""
    wood = accs["wood"]
    floor = accs["floor"]
    trim = accs["trim"]
    wall = accs["wall"]
    lay = church_interior_layout()
    for x0, x1, y0, y1, z0, z1 in lay["decks"]:
        wood.add_box(x0, x1, y0, y1, z0, z1, units_per_tile=128.0)
    gd = GALLERY_TOP_Z - GALLERY_T
    # Gallery edge beam + joists
    wood.add_box(GALLERY_X1 - 10.0, GALLERY_X1, NAVE_IY0, NAVE_IY1, gd - 12.0, gd - 0.5, units_per_tile=96.0)
    for jy in range(-150, 168, 48):
        wood.add_box(GSTAIR_X1 + 0.5, GALLERY_X1 - 10.5, jy - 3.0, jy + 3.0, gd - 8.0, gd - 0.5, units_per_tile=96.0)
    for x0, x1, y0, y1, z0, z1 in lay["posts"]:
        wood.add_box(x0, x1, y0, y1, z0, z1 - 12.0, units_per_tile=96.0)
    # Front parapet: panelled timber with a moulded top rail; stairwell rail as posts + handrail
    x0, x1, y0, y1, z0, z1 = lay["rails"][0]
    wood.add_box(x0 + 1.0, x1 - 1.0, y0, y1, z0, z1 - 5.0, units_per_tile=64.0)
    wood.add_box(x0 - 1.0, x1 + 1.0, y0, y1, z1 - 5.0, z1, units_per_tile=96.0)
    x0, x1, y0, y1, z0, z1 = lay["rails"][1]
    wood.add_box(x0, x1, y0, y1, z1 - 5.0, z1, units_per_tile=96.0)
    ry = y0
    while ry < y1 - 4.0:
        wood.add_box(x0 + 0.5, x1 - 0.5, ry, ry + 4.0, z0, z1 - 5.0, units_per_tile=64.0)
        ry += 24.0
    # Stair: solid stone-faced steps against the west wall
    for i in range(GSTAIR_STEPS):
        ya = GSTAIR_Y0 + GSTAIR_RUN * i
        floor.add_box(GSTAIR_X0, GSTAIR_X1, ya, ya + GSTAIR_RUN, FLOOR_Z, FLOOR_Z + GSTAIR_RISE * (i + 1), units_per_tile=64.0)
    # Pews: seat, backrest, end panels and kneeler; facing east (+X) toward the altar
    for px in PEW_XS:
        for y0, y1 in PEW_Y_SPANS:
            wood.add_box(px - 8.0, px + 8.0, y0 + 3.0, y1 - 3.0, FLOOR_Z + 18.0, FLOOR_Z + 22.0, units_per_tile=64.0)
            wood.add_box(px - 12.0, px - 8.0, y0 + 3.0, y1 - 3.0, FLOOR_Z + 6.0, PEW_COVER_Z, units_per_tile=64.0)
            for ya, yb in ((y0, y0 + 3.0), (y1 - 3.0, y1)):
                wood.add_box(px - 12.0, px + 8.0, ya, yb, FLOOR_Z, PEW_COVER_Z + 2.0, units_per_tile=64.0)
            wood.add_box(px + 2.0, px + 8.0, y0 + 3.0, y1 - 3.0, FLOOR_Z, FLOOR_Z + 6.0, units_per_tile=64.0)
    # Chancel: stone step, altar block with a slab top, and a timber altar rail stub either side
    x0, x1, y0, y1, z0, z1 = lay["chancel"][0]
    trim.add_box(x0, x1, y0, y1, z0, z1, units_per_tile=96.0)
    x0, x1, y0, y1, z0, z1 = lay["chancel"][1]
    wall.add_box(x0 + 2.0, x1 - 2.0, y0 + 2.0, y1 - 2.0, z0, z1 - 4.0, units_per_tile=64.0)
    trim.add_box(x0, x1, y0, y1, z1 - 4.0, z1, units_per_tile=64.0)
    for sy in (-1.0, 1.0):
        wood.add_box(CHANCEL_X0 - 2.0, CHANCEL_X0 + 4.0, sy * 40.0 if sy > 0 else -CHANCEL_HALF_Y,
                     CHANCEL_HALF_Y if sy > 0 else -40.0, CHANCEL_Z, CHANCEL_Z + 32.0, units_per_tile=64.0)


def add_church_interior_collision() -> None:
    lay = church_interior_layout()
    for key, surface in (("decks", "wood"), ("rails", "wood"), ("posts", "wood"), ("pews", "wood"), ("chancel", "")):
        for i, (x0, x1, y0, y1, z0, z1) in enumerate(lay[key]):
            # The stairwell rail (rails_1) is open balusters: its full volume only blocks movement
            # (col_clip_*); the handrail and balusters get thin solid boxes for bullets / sight.
            add_col_slab(f"{key}_{i}", x0, x1, y0, y1, z0, z1, surface=surface, clip=(key, i) == ("rails", 1))
    x0, x1, y0, y1, z0, z1 = lay["rails"][1]
    add_col_slab("rails_1_handrail", x0, x1, y0, y1, z1 - 5.0, z1, surface="wood")
    ry, n = y0, 0
    while ry < y1 - 4.0:  # mirrors the baluster loop in add_church_furnishings
        add_col_slab(f"rails_1_baluster{n}", x0 + 0.5, x1 - 0.5, ry, ry + 4.0, z0, z1 - 5.0, surface="wood")
        ry += 24.0
        n += 1
    for i, sy in enumerate((-1.0, 1.0)):
        y0, y1 = (-CHANCEL_HALF_Y, -40.0) if sy < 0 else (40.0, CHANCEL_HALF_Y)
        add_col_slab(f"altar_rail_{i}", CHANCEL_X0 - 2.0, CHANCEL_X0 + 4.0, y0, y1, CHANCEL_Z, CHANCEL_Z + 32.0, surface="wood")
    # Walkable stair ramp under the tread nosings
    y_foot = GSTAIR_Y0 - 8.0
    y_top = GSTAIR_Y1 - GSTAIR_RUN
    pts = []
    for x in (GSTAIR_X0, GSTAIR_X1):
        pts += [(x, y_foot, FLOOR_Z), (x, GSTAIR_Y1, FLOOR_Z), (x, GSTAIR_Y1, GALLERY_TOP_Z), (x, y_top, GALLERY_TOP_Z)]
    prop_lib.add_col_hull("stair_ramp", pts, surface="")


def add_nave_lod1(accs: dict[str, MaterialMeshAccumulator]) -> None:
    """Closed exterior nave shell for LOD1 (~25% of LOD0 tris, zero interior clutter, zero coplanar overlaps)."""
    wall = accs["wall"]
    trim = accs["trim"]
    dark = accs["dark"]
    roof = accs["roof"]
    wood = accs["wood"]

    # Main nave shell rests cleanly on top of solid stone plinth box (Z = -24..26) -> zero bottom/plinth overlap!
    trim.add_box(NAVE_X0 - 4.0, NAVE_X1 + 4.0, NAVE_Y0 - 4.0, NAVE_Y1 + 4.0, PLINTH_Z0, 26.0, units_per_tile=96.0)
    wall.add_box(NAVE_X0, NAVE_X1, NAVE_Y0, NAVE_Y1, 26.0, WALL_TOP_Z, units_per_tile=128.0)
    # 2-tier stepped buttresses starting cleanly on top of plinth (Z = 26)
    for bx in BUTTRESS_XS:
        for sy in (-1.0, 1.0):
            wy = NAVE_Y1 if sy > 0 else NAVE_Y0
            trim.add_box(bx - 12.0, bx + 12.0, min(wy, wy + sy * 14.0), max(wy, wy + sy * 14.0), 26.0, 152.0, units_per_tile=96.0)
            trim.add_box(bx - 11.0, bx + 11.0, min(wy, wy + sy * 9.0), max(wy, wy + sy * 9.0), 152.0, 268.0, units_per_tile=96.0)
    for by in (-180.0, -76.0, 76.0, 180.0):
        trim.add_box(NAVE_X1, NAVE_X1 + 12.0, by - 11.0, by + 11.0, 26.0, 266.0, units_per_tile=96.0)

    # Dark recessed window & door openings + stone sills/portal frame strictly proud of outer wall faces
    for wx in SOUTH_WIN_XS:
        trim.add_box(wx - WIN_HALF_W - 5.0, wx + WIN_HALF_W + 5.0, NAVE_Y0 - 6.0, NAVE_Y0, WIN_Z0 - 7.0, WIN_Z0, units_per_tile=96.0)
        dark.add_box(wx - WIN_HALF_W, wx + WIN_HALF_W, NAVE_Y0 - 2.0, NAVE_Y0, WIN_Z0, WIN_Z1, units_per_tile=64.0)
    trim.add_box(DOOR_X0 - 12.0, DOOR_X1 + 12.0, NAVE_Y0 - 10.0, NAVE_Y0, 26.0, DOOR_H + 16.0, units_per_tile=96.0)
    trim.add_box(DOOR_X0 - 12.0, DOOR_X1 + 12.0, NAVE_Y0 - 10.0, NAVE_Y0 - 4.0, PLINTH_Z0 + 0.5, 26.0, units_per_tile=96.0)
    dark.add_box(DOOR_X0, DOOR_X1, NAVE_Y0 - 11.5, NAVE_Y0 - 10.0, FLOOR_Z, DOOR_H, units_per_tile=64.0)
    for wx in NORTH_WIN_XS:
        trim.add_box(wx - WIN_HALF_W - 5.0, wx + WIN_HALF_W + 5.0, NAVE_Y1, NAVE_Y1 + 6.0, WIN_Z0 - 7.0, WIN_Z0, units_per_tile=96.0)
        dark.add_box(wx - WIN_HALF_W, wx + WIN_HALF_W, NAVE_Y1, NAVE_Y1 + 2.0, WIN_Z0, WIN_Z1, units_per_tile=64.0)
    trim.add_box(NAVE_X1, NAVE_X1 + 6.0, -EAST_WIN_HALF_W - 5.0, EAST_WIN_HALF_W + 5.0, WIN_Z0 - 7.0, WIN_Z0, units_per_tile=96.0)
    dark.add_box(NAVE_X1, NAVE_X1 + 2.0, -EAST_WIN_HALF_W, EAST_WIN_HALF_W, WIN_Z0, WIN_Z1, units_per_tile=64.0)

    add_nave_roof(roof, wall, trim, wood, dark, lod1=True)


# ---------------------------------------------------------------------------
# Convex Collision Hulls (LOD0 ONLY)
# ---------------------------------------------------------------------------
def add_col_slab(
    label: str, x0: float, x1: float, y0: float, y1: float, z0: float, z1: float, *, surface: str = "", clip: bool = False
) -> None:
    prop_lib.add_col_box(
        label,
        center=(0.5 * (x0 + x1), 0.5 * (y0 + y1), 0.5 * (z0 + z1)),
        size=(abs(x1 - x0), abs(y1 - y0), abs(z1 - z0)),
        surface=surface,
        clip=clip,
    )


def build_collision() -> None:
    """Author clean, non-overlapping convex col_* hulls for LOD0."""
    # 1. Nave floor & sunk plinth slab + exterior entry stoop step (top at FLOOR_Z = 4.0)
    add_col_slab("floor_nave", NAVE_X0, NAVE_X1, NAVE_Y0, NAVE_Y1, PLINTH_Z0, FLOOR_Z)
    add_col_slab("step_entry", DOOR_X0 - 10.0, DOOR_X1 + 10.0, NAVE_Y0 - 16.0, NAVE_Y0, PLINTH_Z0, FLOOR_Z)

    # 2. South (-Y) wall split cleanly around 3 windows and entry door (x=180..260, z=0..112)
    south_piers = [
        (NAVE_X0, -224.0),
        (-176.0, -84.0),
        (-36.0, 56.0),
        (104.0, DOOR_X0),
        (DOOR_X1, NAVE_X1),
    ]
    for i, (x0, x1) in enumerate(south_piers):
        add_col_slab(f"wall_s_p{i}", x0, x1, NAVE_Y0, NAVE_IY0, FLOOR_Z, WALL_TOP_Z)
    for i, wx in enumerate(SOUTH_WIN_XS):
        add_col_slab(f"wall_s_sill{i}", wx - WIN_HALF_W, wx + WIN_HALF_W, NAVE_Y0, NAVE_IY0, FLOOR_Z, WIN_Z0)
        add_col_slab(f"wall_s_hdr{i}", wx - WIN_HALF_W, wx + WIN_HALF_W, NAVE_Y0, NAVE_IY0, WIN_Z1, WALL_TOP_Z)
    add_col_slab("wall_s_door_hdr", DOOR_X0, DOOR_X1, NAVE_Y0, NAVE_IY0, DOOR_H, WALL_TOP_Z)

    # 3. North (+Y) wall split cleanly around 4 windows
    north_piers = [
        (NAVE_X0, -224.0),
        (-176.0, -84.0),
        (-36.0, 56.0),
        (104.0, 196.0),
        (244.0, NAVE_X1),
    ]
    for i, (x0, x1) in enumerate(north_piers):
        add_col_slab(f"wall_n_p{i}", x0, x1, NAVE_IY1, NAVE_Y1, FLOOR_Z, WALL_TOP_Z)
    for i, wx in enumerate(NORTH_WIN_XS):
        add_col_slab(f"wall_n_sill{i}", wx - WIN_HALF_W, wx + WIN_HALF_W, NAVE_IY1, NAVE_Y1, FLOOR_Z, WIN_Z0)
        add_col_slab(f"wall_n_hdr{i}", wx - WIN_HALF_W, wx + WIN_HALF_W, NAVE_IY1, NAVE_Y1, WIN_Z1, WALL_TOP_Z)

    # 4. East (+X) chancel wall split cleanly around east window (y=-32..+32, z=70..230)
    add_col_slab("wall_e_s", NAVE_IX1, NAVE_X1, NAVE_IY0, -EAST_WIN_HALF_W, FLOOR_Z, WALL_TOP_Z)
    add_col_slab("wall_e_n", NAVE_IX1, NAVE_X1, EAST_WIN_HALF_W, NAVE_IY1, FLOOR_Z, WALL_TOP_Z)
    add_col_slab("wall_e_sill", NAVE_IX1, NAVE_X1, -EAST_WIN_HALF_W, EAST_WIN_HALF_W, FLOOR_Z, WIN_Z0)
    add_col_slab("wall_e_hdr", NAVE_IX1, NAVE_X1, -EAST_WIN_HALF_W, EAST_WIN_HALF_W, WIN_Z1, WALL_TOP_Z)

    # 5. West (-X) nave wall (solid)
    add_col_slab("wall_w", NAVE_X0, NAVE_IX0, NAVE_IY0, NAVE_IY1, FLOOR_Z, WALL_TOP_Z)

    # 6. Nave roof convex triangular prism (6 vertices)
    nave_roof_pts = [
        (ROOF_X0, ROOF_Y0, WALL_TOP_Z - 8.0),
        (ROOF_X0, ROOF_Y1, WALL_TOP_Z - 8.0),
        (ROOF_X0, 0.0, ROOF_RIDGE_INNER_Z + ROOF_SLAB_DZ + 4.0),
        (ROOF_X1, ROOF_Y0, WALL_TOP_Z - 8.0),
        (ROOF_X1, ROOF_Y1, WALL_TOP_Z - 8.0),
        (ROOF_X1, 0.0, ROOF_RIDGE_INNER_Z + ROOF_SLAB_DZ + 4.0),
    ]
    prop_lib.add_col_hull("nave", nave_roof_pts, surface="roof")

    # 7. Solid bell tower box (8 vertices)
    add_col_slab("tower", TOWER_X0, TOWER_X1, TOWER_Y0, TOWER_Y1, PLINTH_Z0, TOWER_TOP_Z)

    # 8. Pyramidal spire convex hull (5 vertices <= 16 verts)
    spire_pts = [
        (TOWER_CX - SPIRE_BASE_HALF, -SPIRE_BASE_HALF, TOWER_TOP_Z),
        (TOWER_CX + SPIRE_BASE_HALF, -SPIRE_BASE_HALF, TOWER_TOP_Z),
        (TOWER_CX + SPIRE_BASE_HALF, SPIRE_BASE_HALF, TOWER_TOP_Z),
        (TOWER_CX - SPIRE_BASE_HALF, SPIRE_BASE_HALF, TOWER_TOP_Z),
        (TOWER_CX, 0.0, SPIRE_TOP_Z),
    ]
    prop_lib.add_col_hull("spire", spire_pts, surface="roof")

    # 9. Gallery, stair ramp, pews, chancel step, altar and altar rails
    add_church_interior_collision()


def render_west_qa(out_png: str | Path) -> None:
    """Optional extra QA render from southwest/west to verify west portal, clock face, and belfry."""
    scene = bpy.context.scene
    scene.render.engine = "CYCLES"
    scene.cycles.device = "CPU"
    scene.cycles.samples = 16
    scene.cycles.use_denoising = False
    scene.render.resolution_x = 512
    scene.render.resolution_y = 512
    scene.render.image_settings.file_format = "PNG"

    world = bpy.data.worlds.new("_WestQAWorld")
    scene.world = world
    world.use_nodes = True
    bg = world.node_tree.nodes.get("Background")
    if bg:
        bg.inputs["Color"].default_value = (0.26, 0.28, 0.31, 1.0)
        bg.inputs["Strength"].default_value = 1.25

    key_data = bpy.data.lights.new("_QASun", type="SUN")
    key_data.energy = 4.0
    key_obj = bpy.data.objects.new("_QASun", key_data)
    scene.collection.objects.link(key_obj)
    key_obj.rotation_euler = Euler((math.radians(48), math.radians(-20), math.radians(-125)), "XYZ")

    cam_data = bpy.data.cameras.new("_QACam")
    cam_data.lens = 40.0
    cam_data.clip_end = 10000.0
    cam_obj = bpy.data.objects.new("_QACam", cam_data)
    scene.collection.objects.link(cam_obj)
    scene.camera = cam_obj

    for obj in scene.objects:
        if obj.type == "MESH":
            obj.hide_render = prop_lib.is_collision_obj(obj)

    target = Vector((-280.0, 0.0, 380.0))
    pos = Vector((-1350.0, -780.0, 560.0))
    cam_obj.location = pos
    cam_obj.rotation_euler = (target - pos).normalized().to_track_quat("-Z", "Y").to_euler()
    scene.render.filepath = str(Path(out_png).resolve())
    bpy.ops.render.render(write_still=True)

    for obj in (key_obj, cam_obj):
        bpy.data.objects.remove(obj, do_unlink=True)
    for obj in scene.objects:
        if obj.type == "MESH":
            obj.hide_render = False
    scene.world = None
    bpy.data.worlds.remove(world)


# ---------------------------------------------------------------------------
# Main Build Entrypoint
# ---------------------------------------------------------------------------
def build_lod0(preview_manifest: dict[str, dict], skip_preview: bool, qa_west_out: str | None) -> None:
    prop_lib.reset_scene()
    mats = build_materials(preview_manifest)
    accs = make_accumulators(mats)

    add_nave_lod0(accs)
    add_bell_tower_and_spire(accs, lod1=False)
    for acc in accs.values():
        acc.finalize()

    build_collision()

    if not skip_preview:
        prop_lib.render_preview_sheet(
            PROP_DIR / "preview.png",
            panel_size=384,
            samples=16,
            show_collision_panel=True,
        )

    if qa_west_out:
        render_west_qa(qa_west_out)

    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)


def build_lod1(preview_manifest: dict[str, dict]) -> None:
    prop_lib.reset_scene()
    mats = build_materials(preview_manifest)
    accs = make_accumulators(mats, suffix="_lod1")

    add_nave_lod1(accs)
    add_bell_tower_and_spire(accs, lod1=True)
    for acc in accs.values():
        acc.finalize()

    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)
    build_lod0(preview_manifest, skip_preview=args.skip_preview, qa_west_out=args.qa_west_out)
    build_lod1(preview_manifest)


if __name__ == "__main__":
    main()
