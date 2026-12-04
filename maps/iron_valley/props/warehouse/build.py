#!/usr/bin/env python3
"""Blender Python build script for Iron Valley static prop: warehouse.

WWII European industrial brick Rail Depot freight warehouse in id Tech 3 Z-up
coordinates (32 units = 1 m, ground at Z = 0, forward axis -Y, ridge along X,
stone foundation plinth sunk to Z = -24u).

Matches the exact footprint and openings of `warehouse_spec()` in
`crates/etgold-modkit/src/showcase/props.rs`:
- Outer walls: 896 x 512u (`X in [-448, +448]`, `Y in [-256, +256]`, `wall_t = 24u`)
- Roof eaves:  944 x 560u (`X in [-472, +472]`, `Y in [-280, +280]`, 16-deg pitch, ridge cap top Z = 375u)
- Interior floor: Z = 8u (`FLOOR0`), sunk foundation plinth Z = -24u .. +34u
- Exact openings (relative to FLOOR0 = 8u):
  * Front (-Y): personnel door x=-320 (80x112), clerestory x=-160 (96w, Z=184..240),
                wide freight bay x=+64 (256x224, flanked by sliding timber doors on overhead rail),
                clerestory x=+288 (96w, Z=184..240)
  * Rear  (+Y): clerestory x=-288 (96w, Z=184..240), clerestory x=0 (96w, Z=184..240),
                personnel door x=+288 (80x112)
  * Left  (-X): freight bay y=0 (160x176, Z=8..184)
  * Right (+X): clerestory y=-80 (96w, Z=184..240), personnel door y=+120 (80x112)

Usage:
    blender --background --python maps/iron_valley/props/warehouse/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/warehouse/textures.json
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
# Master architectural dimensions (id Tech 3 Z-up, 32u = 1 m)
# ---------------------------------------------------------------------------
WALL_HALF_X = 448.0       # X: -448 .. +448 (896u outer walls)
WALL_HALF_Y = 256.0       # Y: -256 .. +256 (512u outer walls)
WALL_T = 24.0             # 24u solid masonry walls
INNER_X = WALL_HALF_X - WALL_T  # 424.0
INNER_Y = WALL_HALF_Y - WALL_T  # 232.0

PLINTH_Z0 = -24.0         # Sunk foundation underside (matches props.rs SINK)
FLOOR_Z = 8.0             # Interior stone floor surface (matches props.rs FLOOR0)
PLINTH_STONE_TOP = 28.0   # Dark stone plinth top
PLINTH_CAP_TOP = 34.0     # Concrete water-table coping ledge top
WALL_TOP_Z = 288.0        # FLOOR_Z (8) + top_h (280) = 288u

ROOF_PITCH_DEG = 16.0
ROOF_PITCH_RAD = math.radians(ROOF_PITCH_DEG)
ROOF_TAN = math.tan(ROOF_PITCH_RAD)
ROOF_SIN = math.sin(ROOF_PITCH_RAD)
ROOF_COS = math.cos(ROOF_PITCH_RAD)
ROOF_OVERHANG = 24.0
ROOF_HALF_X = WALL_HALF_X + ROOF_OVERHANG  # 472.0 -> 944u
ROOF_HALF_Y = WALL_HALF_Y + ROOF_OVERHANG  # 280.0 -> 560u
ROOF_SLAB_T = 10.0

# Outer roof surface meets wall top at Y = ±WALL_HALF_Y, Z = WALL_TOP_Z
RIDGE_SURFACE_Z = WALL_TOP_Z + WALL_HALF_Y * ROOF_TAN      # ~361.407u
EAVE_SURFACE_Z = RIDGE_SURFACE_Z - ROOF_HALF_Y * ROOF_TAN  # ~281.118u
RIDGE_CAP_TOP_Z = 375.0   # Exact target height 375u above Z=0

# Exact openings per facade: (u_min, u_max, z_min, z_max, kind)
# kind in {"door", "bay", "window"}
FRONT_OPENINGS = [
    (-360.0, -280.0, FLOOR_Z, FLOOR_Z + 112.0, "door"),      # x=-320, 80w x 112h
    (-208.0, -112.0, FLOOR_Z + 176.0, FLOOR_Z + 232.0, "window"),  # x=-160, 96w
    (-64.0, 192.0, FLOOR_Z, FLOOR_Z + 224.0, "bay"),         # x=+64, 256w x 224h
    (240.0, 336.0, FLOOR_Z + 176.0, FLOOR_Z + 232.0, "window"),    # x=+288, 96w
]
REAR_OPENINGS = [
    (-336.0, -240.0, FLOOR_Z + 176.0, FLOOR_Z + 232.0, "window"),  # x=-288, 96w
    (-48.0, 48.0, FLOOR_Z + 176.0, FLOOR_Z + 232.0, "window"),     # x=0, 96w
    (248.0, 328.0, FLOOR_Z, FLOOR_Z + 112.0, "door"),        # x=+288, 80w x 112h
]
LEFT_OPENINGS = [
    (-80.0, 80.0, FLOOR_Z, FLOOR_Z + 176.0, "bay"),           # y=0, 160w x 176h
]
RIGHT_OPENINGS = [
    (-128.0, -32.0, FLOOR_Z + 176.0, FLOOR_Z + 232.0, "window"),   # y=-80, 96w
    (80.0, 160.0, FLOOR_Z, FLOOR_Z + 112.0, "door"),         # y=+120, 80w x 112h
]


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


# ---------------------------------------------------------------------------
# Per-material BMesh accumulator (keeps render_primitives <= 7!)
# ---------------------------------------------------------------------------
class MaterialMeshAccumulator:
    """Accumulates geometry into a single BMesh per material to keep draw calls minimal."""

    def __init__(self, name: str, material: bpy.types.Material) -> None:
        self.name = name
        self.material = material
        self.bm = bmesh.new()
        self.uv_layer = self.bm.loops.layers.uv.verify()

    def _apply_box_uv_faces(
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

    def _apply_roof_uv_faces(
        self,
        faces: list[bmesh.types.BMFace],
        *,
        u_tile: float = 128.0,
        v_tile: float = 128.0,
    ) -> None:
        """Align corrugated metal ribs down the roof slope (U along X ridge, V along slope)."""
        inv_u = 1.0 / max(1e-4, float(u_tile))
        inv_v = 1.0 / max(1e-4, float(v_tile))
        for face in faces:
            face.normal_update()
            n = face.normal
            for loop in face.loops:
                co = loop.vert.co
                if abs(n.x) > 0.7:
                    u = co.y * inv_u
                    v = co.z * inv_v
                else:
                    # Project along down-slope distance from ridge Y=0
                    slope_dist = abs(co.y) / ROOF_COS
                    u = co.x * inv_u
                    v = slope_dist * inv_v
                loop[self.uv_layer].uv = (u, v)

    def add_box_minmax(
        self,
        lo: Sequence[float],
        hi: Sequence[float],
        *,
        bevel_width: float = 0.0,
        bevel_segments: int = 1,
        units_per_tile: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        rot90: bool = False,
    ) -> None:
        sx = hi[0] - lo[0]
        sy = hi[1] - lo[1]
        sz = hi[2] - lo[2]
        if sx <= 1e-4 or sy <= 1e-4 or sz <= 1e-4:
            return
        cx = 0.5 * (lo[0] + hi[0])
        cy = 0.5 * (lo[1] + hi[1])
        cz = 0.5 * (lo[2] + hi[2])
        self.add_box(
            (cx, cy, cz),
            (sx, sy, sz),
            bevel_width=bevel_width,
            bevel_segments=bevel_segments,
            units_per_tile=units_per_tile,
            uv_offset=uv_offset,
            rot90=rot90,
        )

    def add_box(
        self,
        center: Sequence[float],
        size: Sequence[float],
        *,
        rotation_deg: Sequence[float] = (0.0, 0.0, 0.0),
        bevel_width: float = 0.0,
        bevel_segments: int = 1,
        units_per_tile: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        rot90: bool = False,
        roof_uv: bool = False,
    ) -> None:
        tmp = bmesh.new()
        bmesh.ops.create_cube(tmp, size=1.0)
        bmesh.ops.transform(tmp, matrix=Matrix.Diagonal((size[0], size[1], size[2], 1.0)), verts=tmp.verts)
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
        trans_m = Matrix.Translation(Vector(center))
        bmesh.ops.transform(tmp, matrix=trans_m @ rot_m, verts=tmp.verts)
        self._merge_tmp(tmp, units_per_tile=units_per_tile, uv_offset=uv_offset, rot90=rot90, roof_uv=roof_uv)

    def add_cylinder(
        self,
        center: Sequence[float],
        radius: float,
        height: float,
        *,
        segments: int = 8,
        rotation_deg: Sequence[float] = (0.0, 0.0, 0.0),
        units_per_tile: float = 64.0,
    ) -> None:
        tmp = bmesh.new()
        bmesh.ops.create_cone(
            tmp,
            cap_ends=True,
            cap_tris=False,
            segments=int(segments),
            radius1=float(radius),
            radius2=float(radius),
            depth=float(height),
        )
        rot_m = Euler([math.radians(a) for a in rotation_deg], "XYZ").to_matrix().to_4x4()
        trans_m = Matrix.Translation(Vector(center))
        bmesh.ops.transform(tmp, matrix=trans_m @ rot_m, verts=tmp.verts)
        self._merge_tmp(tmp, units_per_tile=units_per_tile)

    def add_beam(
        self,
        p0: Sequence[float],
        p1: Sequence[float],
        width: float,
        height: float,
        *,
        units_per_tile: float = 96.0,
        rot90: bool = False,
    ) -> None:
        """Create a rectangular structural beam spanning from p0 to p1."""
        v0 = Vector(p0)
        v1 = Vector(p1)
        d = v1 - v0
        length = d.length
        if length <= 1e-4:
            return
        x_axis = d.normalized()
        up_ref = Vector((0.0, 0.0, 1.0))
        if abs(x_axis.dot(up_ref)) > 0.98:
            up_ref = Vector((1.0, 0.0, 0.0))
        y_axis = up_ref.cross(x_axis).normalized()
        z_axis = x_axis.cross(y_axis).normalized()
        mid = 0.5 * (v0 + v1)

        rot_mat = Matrix((
            (x_axis.x, y_axis.x, z_axis.x, mid.x),
            (x_axis.y, y_axis.y, z_axis.y, mid.y),
            (x_axis.z, y_axis.z, z_axis.z, mid.z),
            (0.0, 0.0, 0.0, 1.0),
        ))
        tmp = bmesh.new()
        bmesh.ops.create_cube(tmp, size=1.0)
        bmesh.ops.transform(tmp, matrix=Matrix.Diagonal((length, width, height, 1.0)), verts=tmp.verts)
        bmesh.ops.transform(tmp, matrix=rot_mat, verts=tmp.verts)
        self._merge_tmp(tmp, units_per_tile=units_per_tile, rot90=rot90)

    def add_prism_yz_along_x(
        self,
        x0: float,
        x1: float,
        yz_profile: Sequence[tuple[float, float]],
        *,
        units_per_tile: float = 128.0,
        roof_uv: bool = False,
    ) -> None:
        """Extrude a convex/simple 2D (Y, Z) polygon from x0 to x1."""
        tmp = bmesh.new()
        n = len(yz_profile)
        front = [tmp.verts.new((x0, float(y), float(z))) for (y, z) in yz_profile]
        back = [tmp.verts.new((x1, float(y), float(z))) for (y, z) in yz_profile]
        tmp.faces.new(front)
        tmp.faces.new(list(reversed(back)))
        for i in range(n):
            j = (i + 1) % n
            tmp.faces.new((front[i], back[i], back[j], front[j]))
        bmesh.ops.recalc_face_normals(tmp, faces=tmp.faces)
        self._merge_tmp(tmp, units_per_tile=units_per_tile, roof_uv=roof_uv)

    def add_prism_xz_along_y(
        self,
        y0: float,
        y1: float,
        xz_profile: Sequence[tuple[float, float]],
        *,
        units_per_tile: float = 128.0,
    ) -> None:
        """Extrude a 2D (X, Z) polygon from y0 to y1."""
        tmp = bmesh.new()
        n = len(xz_profile)
        front = [tmp.verts.new((float(x), y0, float(z))) for (x, z) in xz_profile]
        back = [tmp.verts.new((float(x), y1, float(z))) for (x, z) in xz_profile]
        tmp.faces.new(front)
        tmp.faces.new(list(reversed(back)))
        for i in range(n):
            j = (i + 1) % n
            tmp.faces.new((front[i], back[i], back[j], front[j]))
        bmesh.ops.recalc_face_normals(tmp, faces=tmp.faces)
        self._merge_tmp(tmp, units_per_tile=units_per_tile)

    def _merge_tmp(
        self,
        tmp: bmesh.BMesh,
        *,
        units_per_tile: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        rot90: bool = False,
        roof_uv: bool = False,
    ) -> None:
        bmesh.ops.recalc_face_normals(tmp, faces=tmp.faces)
        vert_map: dict[int, bmesh.types.BMVert] = {}
        for idx, v in enumerate(tmp.verts):
            vert_map[idx] = self.bm.verts.new(v.co)
        tmp.verts.index_update()
        new_faces: list[bmesh.types.BMFace] = []
        for f in tmp.faces:
            try:
                nf = self.bm.faces.new([vert_map[v.index] for v in f.verts])
                new_faces.append(nf)
            except ValueError:
                pass
        tmp.free()
        if roof_uv:
            self._apply_roof_uv_faces(new_faces, u_tile=units_per_tile, v_tile=units_per_tile)
        else:
            self._apply_box_uv_faces(
                new_faces, units_per_tile=units_per_tile, uv_offset=uv_offset, rot90=rot90
            )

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


# ---------------------------------------------------------------------------
# Material setup
# ---------------------------------------------------------------------------
def build_materials(manifest: dict[str, dict]) -> dict[str, bpy.types.Material]:
    return {
        "brick": prop_lib.make_vfs_material(
            "textures/egypt_walls_sd/roughbrick01",
            fallback_srgb=(0.4203, 0.3403, 0.2444),
            roughness=0.90,
            metallic=0.0,
            preview_manifest=manifest,
        ),
        "concrete": prop_lib.make_vfs_material(
            "textures/miltary_wall/concrete_c05",
            fallback_srgb=(0.2537, 0.2587, 0.2487),
            roughness=0.88,
            metallic=0.0,
            preview_manifest=manifest,
        ),
        "roof": prop_lib.make_vfs_material(
            "textures/miltary_wall/mroof_m01a",
            fallback_srgb=(0.1141, 0.1036, 0.1043),
            roughness=0.68,
            metallic=0.45,
            preview_manifest=manifest,
        ),
        "plinth": prop_lib.make_vfs_material(
            "textures/town_wall/town_c91",
            fallback_srgb=(0.1686, 0.1636, 0.1542),
            roughness=0.92,
            metallic=0.0,
            preview_manifest=manifest,
        ),
        "floor": prop_lib.make_vfs_material(
            "textures/town_floor/floor_d01",
            fallback_srgb=(0.2012, 0.2014, 0.1947),
            roughness=0.90,
            metallic=0.0,
            preview_manifest=manifest,
        ),
        "wood": prop_lib.make_vfs_material(
            "textures/wood/wood_m06a",
            fallback_srgb=(0.1479, 0.1010, 0.0719),
            roughness=0.85,
            metallic=0.0,
            preview_manifest=manifest,
        ),
        "metal": prop_lib.make_vfs_material(
            "textures/metals_sd/detail_b",
            fallback_srgb=(0.1316, 0.1345, 0.1054),
            roughness=0.50,
            metallic=0.82,
            preview_manifest=manifest,
        ),
    }


def wall_minmax(along_x: bool, u0: float, u1: float, t0: float, t1: float, z0: float, z1: float):
    if along_x:
        return (u0, t0, z0), (u1, t1, z1)
    return (t0, u0, z0), (t1, u1, z1)


def add_wall_with_openings(
    acc: dict[str, MaterialMeshAccumulator],
    *,
    tag: str,
    along_x: bool,
    outward_sign: float,
    u_range: tuple[float, float],
    t_range: tuple[float, float],
    z_range: tuple[float, float],
    openings: list[tuple[float, float, float, float, str]],
    add_collision: bool,
) -> None:
    """Decompose a wall cleanly into convex brick segments around openings + concrete lintels/sills."""
    u0, u1 = u_range
    t0, t1 = t_range
    z0, z1 = z_range
    sorted_ops = sorted(openings, key=lambda o: o[0])

    # 1. Brick wall segments + matching convex collision boxes
    cursor = u0
    pier_idx = 0
    for idx, (ou0, ou1, oz0, oz1, kind) in enumerate(sorted_ops):
        if ou0 > cursor + 0.5:
            lo, hi = wall_minmax(along_x, cursor, ou0, t0, t1, z0, z1)
            acc["brick"].add_box_minmax(lo, hi, units_per_tile=112.0)
            if add_collision:
                c = tuple(0.5 * (lo[i] + hi[i]) for i in range(3))
                s = tuple(hi[i] - lo[i] for i in range(3))
                prop_lib.add_col_box(f"{tag}_pier_{pier_idx}", c, s, surface="")
                pier_idx += 1

        # Segment below opening (threshold foundation or wall below window)
        if oz0 > z0 + 0.5:
            lo, hi = wall_minmax(along_x, ou0, ou1, t0, t1, z0, oz0)
            if kind in ("door", "bay"):
                # Stone threshold slab up to FLOOR_Z so floor continues cleanly out of every doorway
                acc["floor"].add_box_minmax(lo, hi, units_per_tile=128.0)
            else:
                acc["brick"].add_box_minmax(lo, hi, units_per_tile=112.0)
            if add_collision:
                c = tuple(0.5 * (lo[i] + hi[i]) for i in range(3))
                s = tuple(hi[i] - lo[i] for i in range(3))
                prop_lib.add_col_box(f"{tag}_sub_{idx}", c, s, surface="")

        # Segment above opening (header wall)
        if z1 > oz1 + 0.5:
            lo, hi = wall_minmax(along_x, ou0, ou1, t0, t1, oz1, z1)
            acc["brick"].add_box_minmax(lo, hi, units_per_tile=112.0)
            if add_collision:
                c = tuple(0.5 * (lo[i] + hi[i]) for i in range(3))
                s = tuple(hi[i] - lo[i] for i in range(3))
                prop_lib.add_col_box(f"{tag}_hdr_{idx}", c, s, surface="")

        cursor = ou1

    if u1 > cursor + 0.5:
        lo, hi = wall_minmax(along_x, cursor, u1, t0, t1, z0, z1)
        acc["brick"].add_box_minmax(lo, hi, units_per_tile=112.0)
        if add_collision:
            c = tuple(0.5 * (lo[i] + hi[i]) for i in range(3))
            s = tuple(hi[i] - lo[i] for i in range(3))
            prop_lib.add_col_box(f"{tag}_pier_{pier_idx}", c, s, surface="")

    # 2. Architectural trim per opening: concrete lintels/sills, timber jambs, industrial window sash
    t_out = t1 if outward_sign > 0 else t0
    t_in = t0 if outward_sign > 0 else t1
    t_ext_lo = min(t_out, t_out + outward_sign * 6.0)
    t_ext_hi = max(t_out, t_out + outward_sign * 6.0)

    for (ou0, ou1, oz0, oz1, kind) in sorted_ops:
        w = ou1 - ou0
        h = oz1 - oz0

        # Projecting weathered concrete lintel above every opening
        lintel_over = 14.0 if kind == "bay" else 10.0
        lintel_h = 16.0 if kind == "bay" else 12.0
        lt0 = min(t_in - outward_sign * 2.0, t_out + outward_sign * 6.0)
        lt1 = max(t_in - outward_sign * 2.0, t_out + outward_sign * 6.0)
        lo, hi = wall_minmax(along_x, ou0 - lintel_over, ou1 + lintel_over, lt0, lt1, oz1, oz1 + lintel_h)
        acc["concrete"].add_box_minmax(lo, hi, bevel_width=1.2, units_per_tile=96.0)

        if kind == "window":
            # Projecting beveled concrete window sill below clerestory window
            st0 = min(t_in - outward_sign * 1.5, t_out + outward_sign * 7.0)
            st1 = max(t_in - outward_sign * 1.5, t_out + outward_sign * 7.0)
            lo, hi = wall_minmax(along_x, ou0 - 8.0, ou1 + 8.0, st0, st1, oz0 - 8.0, oz0)
            acc["concrete"].add_box_minmax(lo, hi, bevel_width=1.0, units_per_tile=96.0)

            # Recessed steel industrial factory window frame & 4x2 muntin grid (open panes for W:ET)
            t_mid = 0.5 * (t0 + t1)
            f_t0, f_t1 = t_mid - 3.0, t_mid + 3.0
            frame_w = 3.5
            # Outer perimeter steel frame
            for (fu0, fu1, fz0, fz1) in [
                (ou0, ou0 + frame_w, oz0, oz1),
                (ou1 - frame_w, ou1, oz0, oz1),
                (ou0, ou1, oz0, oz0 + frame_w),
                (ou0, ou1, oz1 - frame_w, oz1),
            ]:
                lo, hi = wall_minmax(along_x, fu0, fu1, f_t0, f_t1, fz0, fz1)
                acc["metal"].add_box_minmax(lo, hi, units_per_tile=64.0)
            # 3 vertical + 1 horizontal thin steel muntin bars (4x2 panes)
            m_t0, m_t1 = t_mid - 1.5, t_mid + 1.5
            for k in (1, 2, 3):
                mu = ou0 + w * (k / 4.0)
                lo, hi = wall_minmax(along_x, mu - 1.2, mu + 1.2, m_t0, m_t1, oz0 + frame_w, oz1 - frame_w)
                acc["metal"].add_box_minmax(lo, hi, units_per_tile=64.0)
            mz = oz0 + h * 0.5
            lo, hi = wall_minmax(along_x, ou0 + frame_w, ou1 - frame_w, m_t0, m_t1, mz - 1.2, mz + 1.2)
            acc["metal"].add_box_minmax(lo, hi, units_per_tile=64.0)

        elif kind == "door":
            # Heavy exterior timber surround casing (stays OUTSIDE the clear 80x112 opening!)
            casing_w = 6.0
            ct0 = min(t_out, t_out + outward_sign * 4.5)
            ct1 = max(t_out, t_out + outward_sign * 4.5)
            for (cu0, cu1) in [(ou0 - casing_w, ou0), (ou1, ou1 + casing_w)]:
                lo, hi = wall_minmax(along_x, cu0, cu1, ct0, ct1, FLOOR_Z, oz1)
                acc["wood"].add_box_minmax(lo, hi, units_per_tile=96.0, rot90=True)
            # Thin interior jamb liner (1.5u thick, leaving full 80x112 collision passage)
            for (ju0, ju1) in [(ou0, ou0 + 1.5), (ou1 - 1.5, ou1)]:
                lo, hi = wall_minmax(along_x, ju0, ju1, t0 + 1.0, t1 - 1.0, FLOOR_Z, oz1)
                acc["wood"].add_box_minmax(lo, hi, units_per_tile=96.0, rot90=True)
            lo, hi = wall_minmax(along_x, ou0, ou1, t0 + 1.0, t1 - 1.0, oz1 - 2.0, oz1)
            acc["wood"].add_box_minmax(lo, hi, units_per_tile=96.0)

            # Exterior concrete entry threshold landing (tucked inside 24u eave overhang!)
            step_t0 = min(t_out, t_out + outward_sign * 20.0)
            step_t1 = max(t_out, t_out + outward_sign * 20.0)
            lo, hi = wall_minmax(along_x, ou0 - 8.0, ou1 + 8.0, step_t0, step_t1, PLINTH_Z0, FLOOR_Z - 1.5)
            acc["concrete"].add_box_minmax(lo, hi, units_per_tile=96.0)

            # Open wooden personnel door leaf swung flat against interior wall (render detail)
            leaf_w = 74.0
            leaf_h = 108.0
            leaf_t = 4.5
            swing_dir = 1.0 if (ou1 + leaf_w + 12.0) < u1 else -1.0
            if swing_dir > 0:
                du0, du1 = ou1 + 2.0, ou1 + 2.0 + leaf_w
            else:
                du0, du1 = ou0 - 2.0 - leaf_w, ou0 - 2.0
            dt_inner = t_in - outward_sign * 3.0
            dt0 = min(dt_inner, dt_inner - outward_sign * leaf_t)
            dt1 = max(dt_inner, dt_inner - outward_sign * leaf_t)
            lo, hi = wall_minmax(along_x, du0, du1, dt0, dt1, FLOOR_Z + 1.0, FLOOR_Z + 1.0 + leaf_h)
            acc["wood"].add_box_minmax(lo, hi, units_per_tile=96.0, rot90=True)
            # Cross battens on open personnel door
            bt0 = min(dt_inner - outward_sign * leaf_t, dt_inner - outward_sign * (leaf_t + 2.0))
            bt1 = max(dt_inner - outward_sign * leaf_t, dt_inner - outward_sign * (leaf_t + 2.0))
            for bz in (FLOOR_Z + 16.0, FLOOR_Z + 56.0, FLOOR_Z + 94.0):
                lo, hi = wall_minmax(along_x, du0 + 4.0, du1 - 4.0, bt0, bt1, bz - 3.5, bz + 3.5)
                acc["wood"].add_box_minmax(lo, hi, units_per_tile=96.0)

        elif kind == "bay":
            # Heavy iron corner guard plates at lower freight bay jambs (protects brick from trucks!)
            gt0 = min(t0 - 1.5, t1 + 1.5)
            gt1 = max(t0 - 1.5, t1 + 1.5)
            for (gu0, gu1) in [(ou0 - 2.0, ou0 + 2.0), (ou1 - 2.0, ou1 + 2.0)]:
                lo, hi = wall_minmax(along_x, gu0, gu1, gt0, gt1, FLOOR_Z, FLOOR_Z + 64.0)
                acc["metal"].add_box_minmax(lo, hi, units_per_tile=64.0)

            # Heavy recessed timber jamb & header frame lining the freight bay
            for (ju0, ju1) in [(ou0, ou0 + 3.0), (ou1 - 3.0, ou1)]:
                lo, hi = wall_minmax(along_x, ju0, ju1, t0 + 2.0, t1 - 2.0, FLOOR_Z, oz1)
                acc["wood"].add_box_minmax(lo, hi, units_per_tile=96.0, rot90=True)
            lo, hi = wall_minmax(along_x, ou0, ou1, t0 + 2.0, t1 - 2.0, oz1 - 4.0, oz1)
            acc["wood"].add_box_minmax(lo, hi, units_per_tile=96.0)

            # Sloped concrete truck loading apron ramp (flush with FLOOR_Z at wall, tucked within 24u eaves!)
            if along_x:
                y_wall = t_out
                y_far = t_out + outward_sign * 22.0
                prof = [
                    (y_wall, PLINTH_Z0),
                    (y_far, PLINTH_Z0),
                    (y_far, 0.0),
                    (y_wall, FLOOR_Z),
                ]
                acc["concrete"].add_prism_yz_along_x(ou0 - 4.0, ou1 + 4.0, prof, units_per_tile=96.0)
            else:
                x_wall = t_out
                x_far = t_out + outward_sign * 22.0
                prof = [
                    (x_wall, PLINTH_Z0),
                    (x_far, PLINTH_Z0),
                    (x_far, 0.0),
                    (x_wall, FLOOR_Z),
                ]
                acc["concrete"].add_prism_xz_along_y(ou0 - 4.0, ou1 + 4.0, prof, units_per_tile=96.0)


def add_plinth_segments(
    acc: dict[str, MaterialMeshAccumulator],
    *,
    along_x: bool,
    outward_sign: float,
    u_range: tuple[float, float],
    wall_outer_t: float,
    ground_openings: list[tuple[float, float]],
) -> None:
    """Build dark stone plinth (Z=-24..28) + concrete coping cap (Z=28..34) interrupted at ground openings."""
    u0, u1 = u_range
    ops = sorted(ground_openings, key=lambda pair: pair[0])

    spans: list[tuple[float, float]] = []
    cur = u0
    for ou0, ou1 in ops:
        if ou0 > cur + 0.5:
            spans.append((cur, ou0))
        cur = max(cur, ou1)
    if u1 > cur + 0.5:
        spans.append((cur, u1))

    s_t0 = min(wall_outer_t - outward_sign * 2.0, wall_outer_t + outward_sign * 4.5)
    s_t1 = max(wall_outer_t - outward_sign * 2.0, wall_outer_t + outward_sign * 4.5)
    c_t0 = min(wall_outer_t - outward_sign * 2.0, wall_outer_t + outward_sign * 6.5)
    c_t1 = max(wall_outer_t - outward_sign * 2.0, wall_outer_t + outward_sign * 6.5)

    for su0, su1 in spans:
        lo, hi = wall_minmax(along_x, su0, su1, s_t0, s_t1, PLINTH_Z0, PLINTH_STONE_TOP)
        acc["plinth"].add_box_minmax(lo, hi, units_per_tile=112.0)
        lo, hi = wall_minmax(along_x, su0, su1, c_t0, c_t1, PLINTH_STONE_TOP, PLINTH_CAP_TOP)
        acc["concrete"].add_box_minmax(lo, hi, units_per_tile=96.0)


def add_pilaster(
    acc: dict[str, MaterialMeshAccumulator],
    *,
    along_x_wall: bool,
    outward_sign: float,
    u_center: float,
    width: float,
    wall_outer_t: float,
    top_z: float,
    protrusion: float = 8.0,
) -> None:
    """Exterior vertical brick pilaster with stone/concrete plinth base and concrete capital corbel."""
    u0 = u_center - 0.5 * width
    u1 = u_center + 0.5 * width
    # Plinth base
    bt0 = min(wall_outer_t, wall_outer_t + outward_sign * (protrusion + 3.0))
    bt1 = max(wall_outer_t, wall_outer_t + outward_sign * (protrusion + 3.0))
    lo, hi = wall_minmax(along_x_wall, u0 - 2.0, u1 + 2.0, bt0, bt1, PLINTH_Z0, PLINTH_STONE_TOP)
    acc["plinth"].add_box_minmax(lo, hi, units_per_tile=112.0)
    # Concrete base cap
    ct0 = min(wall_outer_t, wall_outer_t + outward_sign * (protrusion + 4.5))
    ct1 = max(wall_outer_t, wall_outer_t + outward_sign * (protrusion + 4.5))
    lo, hi = wall_minmax(along_x_wall, u0 - 3.0, u1 + 3.0, ct0, ct1, PLINTH_STONE_TOP, PLINTH_CAP_TOP + 1.0)
    acc["concrete"].add_box_minmax(lo, hi, units_per_tile=96.0)
    # Brick pilaster shaft
    pt0 = min(wall_outer_t - outward_sign * 1.0, wall_outer_t + outward_sign * protrusion)
    pt1 = max(wall_outer_t - outward_sign * 1.0, wall_outer_t + outward_sign * protrusion)
    lo, hi = wall_minmax(along_x_wall, u0, u1, pt0, pt1, PLINTH_CAP_TOP, top_z - 10.0)
    acc["brick"].add_box_minmax(lo, hi, units_per_tile=112.0)
    # Concrete pilaster capital
    lo, hi = wall_minmax(along_x_wall, u0 - 2.5, u1 + 2.5, ct0, ct1, top_z - 10.0, top_z)
    acc["concrete"].add_box_minmax(lo, hi, units_per_tile=96.0)


def add_sliding_freight_doors(acc: dict[str, MaterialMeshAccumulator]) -> None:
    """Front (-Y) overhead black iron track rail + twin heavy timber sliding barn doors slid open."""
    bay_top_z = FLOOR_Z + 224.0  # 232.0
    wall_y = -WALL_HALF_Y        # -256.0

    # Overhead heavy steel sliding rail spanning across the bay and both open door pockets
    rail_x0 = -138.0
    rail_x1 = 266.0
    rail_z0 = bay_top_z + 5.0    # 237.0
    rail_z1 = bay_top_z + 12.0   # 244.0
    rail_y0 = wall_y - 12.0      # -268.0
    rail_y1 = wall_y - 9.0       # -265.0

    # Main iron flat-bar track rail + top rain hood flashing
    acc["metal"].add_box_minmax((rail_x0, rail_y0, rail_z0), (rail_x1, rail_y1, rail_z1), units_per_tile=64.0)
    acc["metal"].add_box_minmax(
        (rail_x0 - 2.0, rail_y0 - 3.0, rail_z1 + 1.0),
        (rail_x1 + 2.0, wall_y + 1.0, rail_z1 + 4.0),
        units_per_tile=64.0,
    )
    # Wall-mount iron standoff brackets along the rail
    for bx in (-130.0, -80.0, -32.0, 16.0, 64.0, 112.0, 160.0, 208.0, 258.0):
        acc["metal"].add_box_minmax(
            (bx - 2.5, wall_y - 12.5, rail_z0 - 1.0),
            (bx + 2.5, wall_y + 1.0, rail_z1 + 1.5),
            units_per_tile=64.0,
        )
    # Iron end-stops on rail
    for ex in (rail_x0, rail_x1 - 3.0):
        acc["metal"].add_box_minmax(
            (ex, rail_y0 - 2.0, rail_z0 - 3.0),
            (ex + 3.0, wall_y, rail_z1 + 2.0),
            units_per_tile=64.0,
        )

    # Bottom steel floor-guide channels beside the bay
    for gx0, gx1 in [(-132.0, -64.0), (192.0, 260.0)]:
        acc["metal"].add_box_minmax(
            (gx0, wall_y - 10.0, FLOOR_Z - 2.0),
            (gx1, wall_y - 2.0, FLOOR_Z + 2.5),
            units_per_tile=64.0,
        )

    # Twin heavy weathered timber sliding barn/freight door leaves slid open flanking the bay.
    # Left leaf: X in [-126, -58] (68u wide); Right leaf: X in [+186, +254] (68u wide)
    # Leaves 244u clear bay width while keeping >85% of both adjacent clerestory windows unobstructed!
    door_z0 = FLOOR_Z + 2.0      # 10.0
    door_z1 = bay_top_z + 1.0    # 233.0
    door_y1 = wall_y - 3.5       # -259.5 (3.5u clear of brick wall)
    door_y0 = wall_y - 9.0       # -265.0 (5.5u thick solid timber panel)

    for side, (dx0, dx1) in enumerate([(-126.0, -58.0), (186.0, 254.0)]):
        # Main vertical-plank wooden body (rot90=True makes wood_m06a planks run vertically!)
        acc["wood"].add_box_minmax(
            (dx0, door_y0, door_z0),
            (dx1, door_y1, door_z1),
            units_per_tile=112.0,
            uv_offset=(0.18, 0.0),
            rot90=True,
        )

        # Proud exterior perimeter timber frame stiles & rails
        fy0, fy1 = door_y0 - 2.8, door_y0 + 0.5
        stile_w = 8.5
        acc["wood"].add_box_minmax((dx0, fy0, door_z0), (dx0 + stile_w, fy1, door_z1), units_per_tile=96.0, rot90=True)
        acc["wood"].add_box_minmax((dx1 - stile_w, fy0, door_z0), (dx1, fy1, door_z1), units_per_tile=96.0, rot90=True)
        mid_z = 0.5 * (door_z0 + door_z1)
        for rz0, rz1 in [
            (door_z0, door_z0 + 10.5),
            (mid_z - 5.2, mid_z + 5.2),
            (door_z1 - 10.5, door_z1),
        ]:
            acc["wood"].add_box_minmax((dx0 + stile_w, fy0, rz0), (dx1 - stile_w, fy1, rz1), units_per_tile=96.0)

        # Diagonal Z-bracing beams in upper and lower panels
        by = 0.5 * (fy0 + fy1)
        if side == 0:
            acc["wood"].add_beam((dx0 + stile_w, by, door_z0 + 9.5), (dx1 - stile_w, by, mid_z - 4.0), 2.8, 7.0, units_per_tile=96.0)
            acc["wood"].add_beam((dx0 + stile_w, by, mid_z + 4.0), (dx1 - stile_w, by, door_z1 - 9.5), 2.8, 7.0, units_per_tile=96.0)
        else:
            acc["wood"].add_beam((dx1 - stile_w, by, door_z0 + 9.5), (dx0 + stile_w, by, mid_z - 4.0), 2.8, 7.0, units_per_tile=96.0)
            acc["wood"].add_beam((dx1 - stile_w, by, mid_z + 4.0), (dx0 + stile_w, by, door_z1 - 9.5), 2.8, 7.0, units_per_tile=96.0)

        # Heavy black iron hanger straps + trolley roller wheels riding ON the overhead steel track
        for hx in (dx0 + 13.0, dx1 - 13.0):
            acc["metal"].add_box_minmax(
                (hx - 3.0, fy0 - 1.5, door_z1 - 28.0),
                (hx + 3.0, fy0 + 0.5, rail_z1 + 3.5),
                units_per_tile=64.0,
            )
            acc["metal"].add_box_minmax(
                (hx - 3.5, rail_y0 - 2.0, rail_z1 + 0.5),
                (hx + 3.5, rail_y1 + 2.0, rail_z1 + 4.5),
                units_per_tile=64.0,
            )
            acc["metal"].add_cylinder(
                (hx, 0.5 * (rail_y0 + rail_y1), rail_z1 + 1.0),
                radius=4.5,
                height=3.2,
                segments=8,
                rotation_deg=(90.0, 0.0, 0.0),
                units_per_tile=64.0,
            )

        # Iron corner reinforcement plates & industrial pull handle near bay edge
        for pz in (door_z0 + 4.0, mid_z - 2.5, door_z1 - 9.0):
            for px0, px1 in [(dx0 + 1.0, dx0 + 14.0), (dx1 - 14.0, dx1 - 1.0)]:
                acc["metal"].add_box_minmax((px0, fy0 - 1.0, pz), (px1, fy0 + 0.2, pz + 4.5), units_per_tile=64.0)
        handle_x = dx1 - 6.5 if side == 0 else dx0 + 6.5
        acc["metal"].add_box_minmax(
            (handle_x - 1.5, fy0 - 5.5, mid_z - 16.0),
            (handle_x + 1.5, fy0 - 3.0, mid_z - 4.0),
            units_per_tile=64.0,
        )
        for hz in (mid_z - 16.0, mid_z - 6.0):
            acc["metal"].add_box_minmax(
                (handle_x - 1.5, fy0 - 5.5, hz),
                (handle_x + 1.5, fy0 + 0.2, hz + 2.0),
                units_per_tile=64.0,
            )


def add_roof_and_trusses(
    acc: dict[str, MaterialMeshAccumulator],
    *,
    lod1: bool,
    add_collision: bool,
) -> None:
    """Build 16-deg pitched corrugated metal roof, gable brick ends, eaves fascia, and interior trusses."""
    # 1. Brick gable end triangles at -X and +X (tucked slightly under roof deck)
    for gx0, gx1 in [(-WALL_HALF_X, -INNER_X), (INNER_X, WALL_HALF_X)]:
        z_base = WALL_TOP_Z - 2.0
        z_apex = RIDGE_SURFACE_Z - 4.0
        profile = [
            (-WALL_HALF_Y, z_base),
            (WALL_HALF_Y, z_base),
            (0.0, z_apex),
        ]
        acc["brick"].add_prism_yz_along_x(gx0, gx1, profile, units_per_tile=112.0)

        if not lod1:
            # Recessed industrial louver / gable vent near apex on both gable ends (like concept art 07)
            out_sign = -1.0 if gx0 < 0 else 1.0
            gx_out = -WALL_HALF_X if gx0 < 0 else WALL_HALF_X
            vt0 = min(gx_out - out_sign * 1.0, gx_out + out_sign * 4.5)
            vt1 = max(gx_out - out_sign * 1.0, gx_out + out_sign * 4.5)
            # Concrete surround frame around gable vent
            acc["concrete"].add_box_minmax((vt0, -24.0, 304.0), (vt1, 24.0, 336.0), bevel_width=0.8, units_per_tile=96.0)
            # Dark iron louver slats proud inside surround
            lt0 = min(gx_out + out_sign * 3.5, gx_out + out_sign * 6.0)
            lt1 = max(gx_out + out_sign * 3.5, gx_out + out_sign * 6.0)
            for lz in (310.0, 316.0, 322.0, 328.0):
                acc["metal"].add_box_minmax((lt0, -18.0, lz), (lt1, 18.0, lz + 2.5), units_per_tile=64.0)

        if add_collision:
            # Convex triangular prism sealing each brick gable end cleanly
            pts = []
            for x in (gx0, gx1):
                pts.append((x, -WALL_HALF_Y, WALL_TOP_Z))
                pts.append((x, WALL_HALF_Y, WALL_TOP_Z))
                pts.append((x, 0.0, RIDGE_SURFACE_Z - 4.0))
            label = "gable_west" if gx0 < 0 else "gable_east"
            prop_lib.add_col_hull(label, pts, surface="")

    # 2. Two 16-deg pitched corrugated metal roof slabs (with proper down-slope corrugation UVs!)
    slope_len = ROOF_HALF_Y / ROOF_COS  # ~291.28u from ridge Y=0 to eave Y=±280
    for side in (-1.0, 1.0):
        # Outer roof surface goes from (0, RIDGE_SURFACE_Z) to (side*ROOF_HALF_Y, EAVE_SURFACE_Z)
        eave_pt = Vector((0.0, side * ROOF_HALF_Y, EAVE_SURFACE_Z))
        ridge_pt = Vector((0.0, 0.0, RIDGE_SURFACE_Z))
        normal = Vector((0.0, side * ROOF_SIN, ROOF_COS))
        center = 0.5 * (eave_pt + ridge_pt) - normal * (0.5 * ROOF_SLAB_T)
        rot_x = -side * ROOF_PITCH_DEG
        acc["roof"].add_box(
            center,
            (2.0 * ROOF_HALF_X, slope_len, ROOF_SLAB_T),
            rotation_deg=(rot_x, 0.0, 0.0),
            units_per_tile=128.0,
            roof_uv=True,
        )
        if add_collision:
            col_label = "front_slope" if side < 0 else "rear_slope"
            prop_lib.add_col_box(
                col_label,
                center,
                (2.0 * ROOF_HALF_X, slope_len, ROOF_SLAB_T),
                surface="roof",
                rotation_deg=(rot_x, 0.0, 0.0),
            )

    # 3. Corrugated metal peaked ridge cap (exact top Z = 375.0u!)
    ridge_prof = [
        (-16.0, RIDGE_SURFACE_Z - 4.5),
        (16.0, RIDGE_SURFACE_Z - 4.5),
        (14.0, RIDGE_SURFACE_Z + 6.0),
        (0.0, RIDGE_CAP_TOP_Z),
        (-14.0, RIDGE_SURFACE_Z + 6.0),
    ]
    acc["roof"].add_prism_yz_along_x(-ROOF_HALF_X, ROOF_HALF_X, ridge_prof, units_per_tile=128.0, roof_uv=True)

    if lod1:
        return

    # 4. Metal eaves fascia, gable rake bargeboards, gutters & corner downspouts
    # Eaves fascia + half-round rain gutters along -Y and +Y
    for side in (-1.0, 1.0):
        ey = side * ROOF_HALF_Y
        acc["metal"].add_box_minmax(
            (-ROOF_HALF_X, ey - (3.0 if side > 0 else 0.0), EAVE_SURFACE_Z - ROOF_SLAB_T - 3.0),
            (ROOF_HALF_X, ey + (0.0 if side > 0 else 3.0), EAVE_SURFACE_Z + 1.0),
            units_per_tile=64.0,
        )
        # Gutter trough tucked right at the eave lip (staying within ROOF_HALF_Y = 280!)
        gy_inner = side * (ROOF_HALF_Y - 5.0)
        gy_outer = side * ROOF_HALF_Y
        acc["metal"].add_box_minmax(
            (-ROOF_HALF_X + 2.0, min(gy_inner, gy_outer), EAVE_SURFACE_Z - ROOF_SLAB_T - 6.0),
            (ROOF_HALF_X - 2.0, max(gy_inner, gy_outer), EAVE_SURFACE_Z - ROOF_SLAB_T - 1.5),
            units_per_tile=64.0,
        )

    # Gable rake trim bargeboards along -X and +X roof overhangs
    for x_end in (-ROOF_HALF_X, ROOF_HALF_X - 4.0):
        for side in (-1.0, 1.0):
            p_ridge = (x_end + 2.0, 0.0, RIDGE_SURFACE_Z - 4.0)
            p_eave = (x_end + 2.0, side * ROOF_HALF_Y, EAVE_SURFACE_Z - 4.0)
            acc["metal"].add_beam(p_ridge, p_eave, 4.5, 11.0, units_per_tile=64.0)

    # 4 Vertical steel corner rainwater downspouts (matching reference.png!)
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            px = sx * (WALL_HALF_X - 28.0)
            py = sy * (WALL_HALF_Y + 5.5)
            # Vertical downspout pipe from plinth coping to eave
            acc["metal"].add_cylinder(
                (px, py, 0.5 * (PLINTH_CAP_TOP + EAVE_SURFACE_Z - 10.0)),
                radius=3.2,
                height=(EAVE_SURFACE_Z - 10.0 - PLINTH_CAP_TOP),
                segments=8,
                units_per_tile=64.0,
            )
            # Top goose-neck connecting gutter to downspout
            acc["metal"].add_beam(
                (px, sy * (ROOF_HALF_Y - 3.0), EAVE_SURFACE_Z - ROOF_SLAB_T - 4.0),
                (px, py, EAVE_SURFACE_Z - 12.0),
                5.5,
                5.5,
                units_per_tile=64.0,
            )
            # Bottom splash elbow near ground
            acc["metal"].add_beam(
                (px, py, PLINTH_CAP_TOP + 2.0),
                (px, sy * (WALL_HALF_Y + 13.0), FLOOR_Z + 2.0),
                5.5,
                5.5,
                units_per_tile=64.0,
            )

    # 5. Interior Heavy Timber & Steel Industrial Roof Trusses (visible from inside!)
    # Timber wall-plate beams along top of inner -Y and +Y walls
    for sy in (-1.0, 1.0):
        wy = sy * (INNER_Y - 5.0)
        acc["wood"].add_box_minmax(
            (-INNER_X, wy - 5.0, WALL_TOP_Z - 10.0),
            (INNER_X, wy + 5.0, WALL_TOP_Z),
            units_per_tile=96.0,
        )

    # Longitudinal timber ridge beam + 3 purlins per roof slope
    acc["wood"].add_box_minmax(
        (-INNER_X, -5.0, RIDGE_SURFACE_Z - ROOF_SLAB_T - 13.0),
        (INNER_X, 5.0, RIDGE_SURFACE_Z - ROOF_SLAB_T - 1.0),
        units_per_tile=96.0,
    )
    for side in (-1.0, 1.0):
        for frac in (0.28, 0.56, 0.84):
            py = side * INNER_Y * frac
            pz = RIDGE_SURFACE_Z - abs(py) * ROOF_TAN - ROOF_SLAB_T / ROOF_COS - 4.0
            acc["wood"].add_box(
                (0.0, py, pz),
                (2.0 * INNER_X, 8.0, 8.0),
                rotation_deg=(-side * ROOF_PITCH_DEG, 0.0, 0.0),
                units_per_tile=96.0,
            )

    # 7 Fink/King-post trusses spanning Y = -INNER_Y .. +INNER_Y at X = -384 .. +384
    truss_chord_z = WALL_TOP_Z - 6.0  # 282.0u
    for tx in (-384.0, -256.0, -128.0, 0.0, 128.0, 256.0, 384.0):
        # Bottom horizontal tie-beam
        acc["wood"].add_box_minmax(
            (tx - 5.0, -INNER_Y, truss_chord_z - 5.0),
            (tx + 5.0, INNER_Y, truss_chord_z + 5.0),
            units_per_tile=96.0,
        )
        # Sloped top rafters under roof deck
        apex_z = RIDGE_SURFACE_Z - ROOF_SLAB_T - 9.0
        for side in (-1.0, 1.0):
            eave_in_z = RIDGE_SURFACE_Z - INNER_Y * ROOF_TAN - ROOF_SLAB_T - 6.0
            acc["wood"].add_beam(
                (tx, side * INNER_Y, eave_in_z),
                (tx, 0.0, apex_z),
                9.0,
                10.0,
                units_per_tile=96.0,
            )
            # Diagonal web strut from center bottom chord up to mid-rafter
            mid_y = side * INNER_Y * 0.48
            mid_z = RIDGE_SURFACE_Z - abs(mid_y) * ROOF_TAN - ROOF_SLAB_T - 8.0
            acc["wood"].add_beam(
                (tx, 0.0, truss_chord_z),
                (tx, mid_y, mid_z),
                7.0,
                7.0,
                units_per_tile=96.0,
            )
            # Wall knee-brace brackets tying truss into masonry walls
            acc["wood"].add_beam(
                (tx, side * (INNER_Y - 2.0), truss_chord_z - 42.0),
                (tx, side * (INNER_Y - 46.0), truss_chord_z),
                7.5,
                7.5,
                units_per_tile=96.0,
            )
            # Steel iron gusset plate at mid-span chord joint
            acc["metal"].add_box_minmax(
                (tx - 6.0, side * INNER_Y * 0.48 - 7.0, truss_chord_z - 6.5),
                (tx + 6.0, side * INNER_Y * 0.48 + 7.0, truss_chord_z + 6.5),
                units_per_tile=64.0,
            )
        # Central vertical steel king-rod + apex/center gusset plates
        acc["metal"].add_cylinder(
            (tx, 0.0, 0.5 * (truss_chord_z + apex_z)),
            radius=2.2,
            height=(apex_z - truss_chord_z),
            segments=6,
            units_per_tile=64.0,
        )
        acc["metal"].add_box_minmax(
            (tx - 6.2, -10.0, truss_chord_z - 7.0),
            (tx + 6.2, 10.0, truss_chord_z + 7.0),
            units_per_tile=64.0,
        )


def build_lod0(manifest: dict[str, dict]) -> None:
    prop_lib.reset_scene()
    mats = build_materials(manifest)
    acc = {k: MaterialMeshAccumulator(f"warehouse_{k}", m) for k, m in mats.items()}

    # 1. Interior Stone Flagstone Floor Slab (exact inner footprint; thresholds added by walls)
    acc["floor"].add_box_minmax(
        (-INNER_X, -INNER_Y, PLINTH_Z0),
        (INNER_X, INNER_Y, FLOOR_Z),
        units_per_tile=128.0,
    )
    prop_lib.add_col_box(
        "floor_main",
        (0.0, 0.0, 0.5 * (PLINTH_Z0 + FLOOR_Z)),
        (2.0 * INNER_X, 2.0 * INNER_Y, FLOOR_Z - PLINTH_Z0),
        surface="",
    )

    # 2. Four Perimeter Masonry Walls with exact props.rs openings + convex collision
    add_wall_with_openings(
        acc,
        tag="wall_front",
        along_x=True,
        outward_sign=-1.0,
        u_range=(-WALL_HALF_X, WALL_HALF_X),
        t_range=(-WALL_HALF_Y, -INNER_Y),
        z_range=(PLINTH_Z0, WALL_TOP_Z),
        openings=FRONT_OPENINGS,
        add_collision=True,
    )
    add_wall_with_openings(
        acc,
        tag="wall_rear",
        along_x=True,
        outward_sign=1.0,
        u_range=(-WALL_HALF_X, WALL_HALF_X),
        t_range=(INNER_Y, WALL_HALF_Y),
        z_range=(PLINTH_Z0, WALL_TOP_Z),
        openings=REAR_OPENINGS,
        add_collision=True,
    )
    add_wall_with_openings(
        acc,
        tag="wall_left",
        along_x=False,
        outward_sign=-1.0,
        u_range=(-INNER_Y, INNER_Y),
        t_range=(-WALL_HALF_X, -INNER_X),
        z_range=(PLINTH_Z0, WALL_TOP_Z),
        openings=LEFT_OPENINGS,
        add_collision=True,
    )
    add_wall_with_openings(
        acc,
        tag="wall_right",
        along_x=False,
        outward_sign=1.0,
        u_range=(-INNER_Y, INNER_Y),
        t_range=(INNER_X, WALL_HALF_X),
        z_range=(PLINTH_Z0, WALL_TOP_Z),
        openings=RIGHT_OPENINGS,
        add_collision=True,
    )

    # 3. Dark Stone Plinth + Concrete Coping Ledge around all 4 facades (interrupted at doors/bays)
    add_plinth_segments(
        acc,
        along_x=True,
        outward_sign=-1.0,
        u_range=(-WALL_HALF_X - 4.5, WALL_HALF_X + 4.5),
        wall_outer_t=-WALL_HALF_Y,
        ground_openings=[(o[0], o[1]) for o in FRONT_OPENINGS if o[4] in ("door", "bay")],
    )
    add_plinth_segments(
        acc,
        along_x=True,
        outward_sign=1.0,
        u_range=(-WALL_HALF_X - 4.5, WALL_HALF_X + 4.5),
        wall_outer_t=WALL_HALF_Y,
        ground_openings=[(o[0], o[1]) for o in REAR_OPENINGS if o[4] in ("door", "bay")],
    )
    add_plinth_segments(
        acc,
        along_x=False,
        outward_sign=-1.0,
        u_range=(-WALL_HALF_Y, WALL_HALF_Y),
        wall_outer_t=-WALL_HALF_X,
        ground_openings=[(o[0], o[1]) for o in LEFT_OPENINGS if o[4] in ("door", "bay")],
    )
    add_plinth_segments(
        acc,
        along_x=False,
        outward_sign=1.0,
        u_range=(-WALL_HALF_Y, WALL_HALF_Y),
        wall_outer_t=WALL_HALF_X,
        ground_openings=[(o[0], o[1]) for o in RIGHT_OPENINGS if o[4] in ("door", "bay")],
    )

    # 4. Exterior Vertical Brick Pilasters + Horizontal Cornice / Gable Tie-Beams
    # Corner masonry quoins/pilasters at all 4 corners
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            cx = sx * (WALL_HALF_X - 11.0)
            cy = sy * (WALL_HALF_Y - 11.0)
            # Corner stone plinth block
            acc["plinth"].add_box_minmax(
                (cx - 21.0, cy - 21.0, PLINTH_Z0),
                (cx + 21.0, cy + 21.0, PLINTH_STONE_TOP),
                units_per_tile=112.0,
            )
            acc["concrete"].add_box_minmax(
                (cx - 22.5, cy - 22.5, PLINTH_STONE_TOP),
                (cx + 22.5, cy + 22.5, PLINTH_CAP_TOP + 1.0),
                units_per_tile=96.0,
            )
            acc["brick"].add_box_minmax(
                (cx - 19.0, cy - 19.0, PLINTH_CAP_TOP),
                (cx + 19.0, cy + 19.0, WALL_TOP_Z - 10.0),
                units_per_tile=112.0,
            )
            acc["concrete"].add_box_minmax(
                (cx - 21.0, cy - 21.0, WALL_TOP_Z - 10.0),
                (cx + 21.0, cy + 21.0, WALL_TOP_Z),
                units_per_tile=96.0,
            )

    # Intermediate pilasters along Front (-Y): clear of all doors/windows/sliding doors
    for px in (-244.0, 376.0):
        add_pilaster(
            acc,
            along_x_wall=True,
            outward_sign=-1.0,
            u_center=px,
            width=24.0,
            wall_outer_t=-WALL_HALF_Y,
            top_z=WALL_TOP_Z,
        )
    # Intermediate pilasters along Rear (+Y)
    for px in (-144.0, 148.0):
        add_pilaster(
            acc,
            along_x_wall=True,
            outward_sign=1.0,
            u_center=px,
            width=24.0,
            wall_outer_t=WALL_HALF_Y,
            top_z=WALL_TOP_Z,
        )
    # Gable pilasters on Left (-X) flanking freight bay (matches reference.png side view!)
    for py in (-112.0, 112.0):
        add_pilaster(
            acc,
            along_x_wall=False,
            outward_sign=-1.0,
            u_center=py,
            width=24.0,
            wall_outer_t=-WALL_HALF_X,
            top_z=WALL_TOP_Z,
        )
    # Gable pilasters on Right (+X) framing window & personnel door
    for py in (-168.0, 24.0, 196.0):
        add_pilaster(
            acc,
            along_x_wall=False,
            outward_sign=1.0,
            u_center=py,
            width=22.0,
            wall_outer_t=WALL_HALF_X,
            top_z=WALL_TOP_Z,
        )

    # Continuous stepped concrete eave cornice band along -Y and +Y walls + gable tie-beams along -X and +X
    for sy in (-1.0, 1.0):
        y0 = sy * WALL_HALF_Y if sy > 0 else -WALL_HALF_Y - 6.0
        y1 = WALL_HALF_Y + 6.0 if sy > 0 else sy * WALL_HALF_Y
        acc["concrete"].add_box_minmax(
            (-WALL_HALF_X - 6.0, y0, WALL_TOP_Z - 10.0),
            (WALL_HALF_X + 6.0, y1, WALL_TOP_Z),
            bevel_width=0.8,
            units_per_tile=96.0,
        )
    for sx in (-1.0, 1.0):
        x0 = sx * WALL_HALF_X if sx > 0 else -WALL_HALF_X - 6.0
        x1 = WALL_HALF_X + 6.0 if sx > 0 else sx * WALL_HALF_X
        acc["concrete"].add_box_minmax(
            (x0, -WALL_HALF_Y - 6.0, WALL_TOP_Z - 10.0),
            (x1, WALL_HALF_Y + 6.0, WALL_TOP_Z),
            bevel_width=0.8,
            units_per_tile=96.0,
        )

    # 5. Front (-Y) Heavy Timber Sliding Barn/Freight Doors + Overhead Steel Track Rail
    add_sliding_freight_doors(acc)

    # 6. Pitched Corrugated Metal Roof, Gable Ends, Gutters/Downspouts & Interior Timber/Steel Trusses
    add_roof_and_trusses(acc, lod1=False, add_collision=True)

    # Finalize one render mesh object per material (7 render primitives total!)
    for a in acc.values():
        a.finalize()


def build_lod1(manifest: dict[str, dict]) -> None:
    """Simplified closed exterior brick shell + pitched corrugated metal roof (~20-35% tris, ZERO col_*)."""
    prop_lib.reset_scene()
    mats = build_materials(manifest)
    acc = {k: MaterialMeshAccumulator(f"warehouse_lod1_{k}", m) for k, m in mats.items()}

    # Closed stone plinth + concrete coping ledge
    acc["plinth"].add_box_minmax(
        (-WALL_HALF_X - 4.5, -WALL_HALF_Y - 4.5, PLINTH_Z0),
        (WALL_HALF_X + 4.5, WALL_HALF_Y + 4.5, PLINTH_STONE_TOP),
        units_per_tile=112.0,
    )
    acc["concrete"].add_box_minmax(
        (-WALL_HALF_X - 6.0, -WALL_HALF_Y - 6.0, PLINTH_STONE_TOP),
        (WALL_HALF_X + 6.0, WALL_HALF_Y + 6.0, PLINTH_CAP_TOP),
        units_per_tile=96.0,
    )
    # Closed outer brick shell
    acc["brick"].add_box_minmax(
        (-WALL_HALF_X, -WALL_HALF_Y, PLINTH_CAP_TOP),
        (WALL_HALF_X, WALL_HALF_Y, WALL_TOP_Z),
        units_per_tile=112.0,
    )
    # Continuous concrete cornice band under eaves
    acc["concrete"].add_box_minmax(
        (-WALL_HALF_X - 6.0, -WALL_HALF_Y - 6.0, WALL_TOP_Z - 10.0),
        (WALL_HALF_X + 6.0, WALL_HALF_Y + 6.0, WALL_TOP_Z),
        units_per_tile=96.0,
    )
    # Exterior vertical pilasters (preserves full silhouette from distance)
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            cx = sx * (WALL_HALF_X - 11.0)
            cy = sy * (WALL_HALF_Y - 11.0)
            acc["brick"].add_box_minmax((cx - 19.0, cy - 19.0, PLINTH_CAP_TOP), (cx + 19.0, cy + 19.0, WALL_TOP_Z - 10.0), units_per_tile=112.0)
    for px in (-244.0, 376.0):
        acc["brick"].add_box_minmax((px - 12.0, -WALL_HALF_Y - 8.0, PLINTH_CAP_TOP), (px + 12.0, -WALL_HALF_Y + 1.0, WALL_TOP_Z - 10.0), units_per_tile=112.0)
    for px in (-144.0, 148.0):
        acc["brick"].add_box_minmax((px - 12.0, WALL_HALF_Y - 1.0, PLINTH_CAP_TOP), (px + 12.0, WALL_HALF_Y + 8.0, WALL_TOP_Z - 10.0), units_per_tile=112.0)
    for py in (-112.0, 112.0):
        acc["brick"].add_box_minmax((-WALL_HALF_X - 8.0, py - 12.0, PLINTH_CAP_TOP), (-WALL_HALF_X + 1.0, py + 12.0, WALL_TOP_Z - 10.0), units_per_tile=112.0)
    for py in (-168.0, 24.0, 196.0):
        acc["brick"].add_box_minmax((WALL_HALF_X - 1.0, py - 11.0, PLINTH_CAP_TOP), (WALL_HALF_X + 8.0, py + 11.0, WALL_TOP_Z - 10.0), units_per_tile=112.0)

    # Dark recessed opening cards + concrete lintels/sills so bays & windows read crisply at LOD1 distance
    for (ou0, ou1, oz0, oz1, kind) in FRONT_OPENINGS:
        acc["metal"].add_box_minmax((ou0, -WALL_HALF_Y - 2.0, oz0), (ou1, -WALL_HALF_Y + 0.5, oz1), units_per_tile=64.0)
        acc["concrete"].add_box_minmax((ou0 - 10.0, -WALL_HALF_Y - 5.5, oz1), (ou1 + 10.0, -WALL_HALF_Y + 0.5, oz1 + 13.0), units_per_tile=96.0)
        if kind == "window":
            acc["concrete"].add_box_minmax((ou0 - 8.0, -WALL_HALF_Y - 6.0, oz0 - 8.0), (ou1 + 8.0, -WALL_HALF_Y + 0.5, oz0), units_per_tile=96.0)
    for (ou0, ou1, oz0, oz1, kind) in REAR_OPENINGS:
        acc["metal"].add_box_minmax((ou0, WALL_HALF_Y - 0.5, oz0), (ou1, WALL_HALF_Y + 2.0, oz1), units_per_tile=64.0)
        acc["concrete"].add_box_minmax((ou0 - 10.0, WALL_HALF_Y - 0.5, oz1), (ou1 + 10.0, WALL_HALF_Y + 5.5, oz1 + 13.0), units_per_tile=96.0)
        if kind == "window":
            acc["concrete"].add_box_minmax((ou0 - 8.0, WALL_HALF_Y - 0.5, oz0 - 8.0), (ou1 + 8.0, WALL_HALF_Y + 6.0, oz0), units_per_tile=96.0)
    for (ou0, ou1, oz0, oz1, kind) in LEFT_OPENINGS:
        acc["metal"].add_box_minmax((-WALL_HALF_X - 2.0, ou0, oz0), (-WALL_HALF_X + 0.5, ou1, oz1), units_per_tile=64.0)
        acc["concrete"].add_box_minmax((-WALL_HALF_X - 5.5, ou0 - 12.0, oz1), (-WALL_HALF_X + 0.5, ou1 + 12.0, oz1 + 15.0), units_per_tile=96.0)
    for (ou0, ou1, oz0, oz1, kind) in RIGHT_OPENINGS:
        acc["metal"].add_box_minmax((WALL_HALF_X - 0.5, ou0, oz0), (WALL_HALF_X + 2.0, ou1, oz1), units_per_tile=64.0)
        acc["concrete"].add_box_minmax((WALL_HALF_X - 0.5, ou0 - 10.0, oz1), (WALL_HALF_X + 5.5, ou1 + 10.0, oz1 + 13.0), units_per_tile=96.0)
        if kind == "window":
            acc["concrete"].add_box_minmax((WALL_HALF_X - 0.5, ou0 - 8.0, oz0 - 8.0), (WALL_HALF_X + 6.0, ou1 + 8.0, oz0), units_per_tile=96.0)

    # Simplified sliding timber door slabs + overhead rail + low aprons on front (-Y)
    for (dx0, dx1) in [(-126.0, -58.0), (186.0, 254.0)]:
        acc["wood"].add_box_minmax(
            (dx0, -WALL_HALF_Y - 9.0, FLOOR_Z + 2.0),
            (dx1, -WALL_HALF_Y - 3.0, FLOOR_Z + 225.0),
            units_per_tile=112.0,
            rot90=True,
        )
    acc["metal"].add_box_minmax(
        (-138.0, -WALL_HALF_Y - 12.0, FLOOR_Z + 229.0),
        (266.0, -WALL_HALF_Y - 8.0, FLOOR_Z + 236.0),
        units_per_tile=64.0,
    )
    # Simplified bay apron slabs (within 24u overhang)
    acc["concrete"].add_box_minmax((-68.0, -WALL_HALF_Y - 22.0, PLINTH_Z0), (196.0, -WALL_HALF_Y, FLOOR_Z), units_per_tile=96.0)
    acc["concrete"].add_box_minmax((-WALL_HALF_X - 22.0, -84.0, PLINTH_Z0), (-WALL_HALF_X, 84.0, FLOOR_Z), units_per_tile=96.0)

    # Simplified pitched roof + gable triangles (zero collision, zero trusses/gutters)
    add_roof_and_trusses(acc, lod1=True, add_collision=False)

    for a in acc.values():
        a.finalize()


def main() -> None:
    args = parse_args()
    manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # 1. Build LOD0, render preview while preview textures are active, then export LOD0 GLB
    build_lod0(manifest)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(
            PROP_DIR / "preview.png",
            panel_size=384,
            samples=16,
            show_collision_panel=True,
        )
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    # 2. Build LOD1 (closed exterior shell, zero col_*) and export LOD1 GLB
    build_lod1(manifest)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)
    print(f"Exported {PROP_NAME}.glb and {PROP_NAME}_lod1.glb successfully.")


if __name__ == "__main__":
    main()
