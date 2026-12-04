#!/usr/bin/env python3
"""Blender Python build script for Iron Valley static prop: hq_garage.

Roofed flat-concrete 3-bay WWII HQ motor-pool vehicle shelter / garage in
id Tech 3 Z-up coordinates (32 units = 1 m, ground at Z = 0, forward axis -Y,
plinth sunk to Z = -16u so sloped HQ plateaus never gap).

Target dimensions: 512 x 288 x 176u (above ground; plinth Z = -16..0u).
Drive-in bays: 3 wide openings facing -Y (149u / 150u / 149u wide x 144u tall).

Usage:
    blender --background --python maps/iron_valley/props/hq_garage/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/hq_garage/textures.json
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
APRON_HALF_X = 256.0      # X: -256 .. +256 (512u total width)
APRON_HALF_Y = 144.0      # Y: -144 .. +144 (288u total depth)
PLINTH_Z0 = -16.0         # Sunk plinth underside
FLOOR_Z = 4.0             # Concrete bay & apron floor surface

# Main structural envelope (walls recessed 6u inside apron/cornice)
WALL_OUTER_X = 250.0      # Left/right outer wall face
WALL_INNER_X = 238.0      # 12u thick side concrete walls (16u at pilasters)
FRONT_Y = -108.0          # Front facade face (-Y open drive-in)
PIER_BACK_Y = -90.0       # 18u deep front columns
REAR_INNER_Y = 122.0      # Clear bay depth: -108 .. +122 = 230u
REAR_OUTER_Y = 136.0      # 14u thick reinforced concrete rear wall

# Dividing columns -> 3 wide drive-in bays:
#   Left bay:   [-238, -89] = 149u wide
#   Center bay: [ -75, +75] = 150u wide
#   Right bay:  [ +89, +238] = 149u wide
PIER_INNER_X = 75.0
PIER_OUTER_X = 89.0       # 14u wide dividing columns
BAY_CENTERS_X = (-163.5, 0.0, 163.5)

# Vertical elevations
BAY_CLEAR_Z = 148.0       # Clear opening height: Z = 4 .. 148 (144u tall)
LINTEL_TOP_Z = 159.0      # Heavy front header & perimeter upper beam
CORNICE_Z0 = 159.0        # Stepped projecting perimeter cornice (hollow ring!)
CORNICE_Z1 = 163.5
PARAPET_TOP_Z = 173.5     # Concrete parapet wall top
COPING_TOP_Z = 176.0      # Dark metal roof coping cap top (exact 176u)

# Recessed roof deck (slopes front-to-back inside the hollow parapet well)
ROOF_DECK_FRONT_Z = 163.5
ROOF_DECK_REAR_Z = 158.5
CEILING_Z = 155.5


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


class MaterialMeshAccumulator:
    """Accumulates procedural parts into one BMesh per material so render_primitives stays tiny."""

    def __init__(self, name: str, material: bpy.types.Material) -> None:
        self.name = name
        self.material = material
        self.bm = bmesh.new()
        self.uv_layer = self.bm.loops.layers.uv.verify()

    def _apply_uv_to_faces(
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
        sx = abs(x1 - x0)
        sy = abs(y1 - y0)
        sz = abs(z1 - z0)
        if sx < 1e-4 or sy < 1e-4 or sz < 1e-4:
            return
        cx = 0.5 * (x0 + x1)
        cy = 0.5 * (y0 + y1)
        cz = 0.5 * (z0 + z1)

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
        self._merge_temp(tmp, units_per_tile=units_per_tile, uv_offset=uv_offset, rot90=rot90)

    def add_prism(
        self,
        verts_3d: Sequence[Sequence[float]],
        faces_idx: Sequence[Sequence[int]],
        *,
        units_per_tile: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        rot90: bool = False,
    ) -> None:
        tmp = bmesh.new()
        bverts = [tmp.verts.new((float(v[0]), float(v[1]), float(v[2]))) for v in verts_3d]
        tmp.verts.ensure_lookup_table()
        for fidx in faces_idx:
            tmp.faces.new([bverts[i] for i in fidx])
        bmesh.ops.recalc_face_normals(tmp, faces=tmp.faces)
        self._merge_temp(tmp, units_per_tile=units_per_tile, uv_offset=uv_offset, rot90=rot90)

    def add_wedge_y(
        self,
        x0: float,
        x1: float,
        y_front: float,
        y_back: float,
        z_bot: float,
        z_top_front: float,
        z_top_back: float,
        *,
        units_per_tile: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        rot90: bool = False,
    ) -> None:
        """Create a closed 6-face prism whose top face slopes linearly along Y."""
        verts = [
            (x0, y_front, z_bot),
            (x1, y_front, z_bot),
            (x1, y_back, z_bot),
            (x0, y_back, z_bot),
            (x0, y_front, z_top_front),
            (x1, y_front, z_top_front),
            (x1, y_back, z_top_back),
            (x0, y_back, z_top_back),
        ]
        faces = [
            (0, 3, 2, 1),  # bottom
            (4, 5, 6, 7),  # top (sloped)
            (0, 1, 5, 4),  # front (-Y)
            (2, 3, 7, 6),  # back (+Y)
            (0, 4, 7, 3),  # left (-X)
            (1, 2, 6, 5),  # right (+X)
        ]
        self.add_prism(verts, faces, units_per_tile=units_per_tile, uv_offset=uv_offset, rot90=rot90)

    def add_haunch_x(
        self,
        x_wall: float,
        x_tip: float,
        y0: float,
        y1: float,
        z_bot: float,
        z_top: float,
        *,
        units_per_tile: float = 128.0,
    ) -> None:
        """Create a crisp triangular concrete knee-haunch bracket in the X-Z plane extruded along Y."""
        # Triangle vertices in X-Z: (x_wall, z_bot), (x_wall, z_top), (x_tip, z_top)
        verts = [
            (x_wall, y0, z_bot),
            (x_wall, y0, z_top),
            (x_tip, y0, z_top),
            (x_wall, y1, z_bot),
            (x_wall, y1, z_top),
            (x_tip, y1, z_top),
        ]
        faces = [
            (0, 1, 2),     # front (-Y)
            (3, 5, 4),     # back (+Y)
            (0, 3, 4, 1),  # wall side
            (1, 4, 5, 2),  # top (meets lintel)
            (0, 2, 5, 3),  # sloped underside
        ]
        self.add_prism(verts, faces, units_per_tile=units_per_tile)

    def add_trapezoid_curb_x(
        self,
        x0: float,
        x1: float,
        y0: float,
        y1: float,
        z0: float,
        z1: float,
        inset: float = 2.0,
        *,
        units_per_tile: float = 96.0,
    ) -> None:
        """Create a chamfered/trapezoidal concrete wheel-stop bumper aligned along X."""
        verts = [
            (x0, y0, z0),
            (x1, y0, z0),
            (x1, y1, z0),
            (x0, y1, z0),
            (x0 + inset, y0 + inset, z1),
            (x1 - inset, y0 + inset, z1),
            (x1 - inset, y1 - inset, z1),
            (x0 + inset, y1 - inset, z1),
        ]
        faces = [
            (0, 3, 2, 1),
            (4, 5, 6, 7),
            (0, 1, 5, 4),
            (2, 3, 7, 6),
            (0, 4, 7, 3),
            (1, 2, 6, 5),
        ]
        self.add_prism(verts, faces, units_per_tile=units_per_tile)

    def _merge_temp(
        self,
        tmp: bmesh.BMesh,
        *,
        units_per_tile: float,
        uv_offset: tuple[float, float],
        rot90: bool,
    ) -> None:
        bmesh.ops.recalc_face_normals(tmp, faces=tmp.faces)
        vmap: dict[bmesh.types.BMVert, bmesh.types.BMVert] = {}
        for v in tmp.verts:
            vmap[v] = self.bm.verts.new(v.co)
        new_faces: list[bmesh.types.BMFace] = []
        for f in tmp.faces:
            try:
                nf = self.bm.faces.new([vmap[v] for v in f.verts])
                new_faces.append(nf)
            except ValueError:
                pass
        tmp.free()
        self._apply_uv_to_faces(new_faces, units_per_tile=units_per_tile, uv_offset=uv_offset, rot90=rot90)
        return new_faces

    def add_box_unit_uv(
        self,
        x0: float,
        x1: float,
        y0: float,
        y1: float,
        z0: float,
        z1: float,
        *,
        u_tiles: float = 1.0,
        v_tiles: float = 1.0,
    ) -> None:
        """Box whose every face maps the whole texture once (lockers, notice boards)."""
        xa, xb = min(x0, x1), max(x0, x1)
        ya, yb = min(y0, y1), max(y0, y1)
        za, zb = min(z0, z1), max(z0, z1)
        sx, sy, sz = xb - xa, yb - ya, zb - za
        if min(sx, sy, sz) < 1e-4:
            return
        tmp = bmesh.new()
        bmesh.ops.create_cube(tmp, size=1.0)
        bmesh.ops.transform(tmp, matrix=Matrix.Diagonal((sx, sy, sz, 1.0)), verts=tmp.verts)
        bmesh.ops.transform(
            tmp, matrix=Matrix.Translation(((xa + xb) * 0.5, (ya + yb) * 0.5, (za + zb) * 0.5)), verts=tmp.verts
        )
        faces = self._merge_temp(tmp, units_per_tile=128.0, uv_offset=(0.0, 0.0), rot90=False)
        for face in faces:
            n = face.normal
            ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
            for loop in face.loops:
                co = loop.vert.co
                if az >= ax and az >= ay:
                    u, v = (co.x - xa) / sx, (co.y - ya) / sy
                elif ax >= ay:
                    u, v = (co.y - ya) / sy, (co.z - za) / sz
                else:
                    u, v = (co.x - xa) / sx, (co.z - za) / sz
                loop[self.uv_layer].uv = (u * u_tiles, v * v_tiles)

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


def make_materials(preview_manifest: dict[str, dict]) -> dict[str, bpy.types.Material]:
    return {
        # Light weathered board-formed concrete walls ...
        "wall": prop_lib.make_vfs_material(
            "textures/seawall_wall/wall03_mid",
            fallback_srgb=(0.3334, 0.3221, 0.2959),
            roughness=0.90,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        # ... with a darker rain-stained header beam, plinth boots and water table.
        "band": prop_lib.make_vfs_material(
            "textures/miltary_wall/concrete_m01",
            fallback_srgb=(0.1887, 0.1935, 0.2058),
            roughness=0.92,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        "plate": prop_lib.make_vfs_material(
            "textures/metal_misc/diamond_c_01b",
            fallback_srgb=(0.1147, 0.1179, 0.1293),
            roughness=0.55,
            metallic=0.7,
            preview_manifest=preview_manifest,
        ),
        "wood": prop_lib.make_vfs_material(
            "textures/wood/wood_m02",
            fallback_srgb=(0.194, 0.159, 0.1256),
            roughness=0.86,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        "iron": prop_lib.make_vfs_material(
            "textures/metals_sd/detail_b",
            fallback_srgb=(0.1321, 0.1358, 0.1059),
            roughness=0.52,
            metallic=0.7,
            preview_manifest=preview_manifest,
        ),
        "locker": prop_lib.make_vfs_material(
            "textures/props/lockers_c02",
            fallback_srgb=(0.1534, 0.1502, 0.1289),
            roughness=0.6,
            metallic=0.5,
            preview_manifest=preview_manifest,
        ),
        "board": prop_lib.make_vfs_material(
            "textures/props/board_c03",
            fallback_srgb=(0.2608, 0.2139, 0.1763),
            roughness=0.85,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        "trim": prop_lib.make_vfs_material(
            "textures/miltary_wall/concrete_c05",
            fallback_srgb=(0.2537, 0.2587, 0.2487),
            roughness=0.88,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        "roof": prop_lib.make_vfs_material(
            "textures/miltary_wall/mroof_m01a",
            fallback_srgb=(0.1141, 0.1036, 0.1043),
            roughness=0.66,
            metallic=0.42,
            preview_manifest=preview_manifest,
        ),
        "floor": prop_lib.make_vfs_material(
            "textures/town_floor/floor_d01",
            fallback_srgb=(0.2012, 0.2014, 0.1947),
            roughness=0.92,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
    }


# Interior layout (keeps M5's six in-bay spawn spots at x = -163 / 0 / +163, y = -20 / +70 and
# every drive-in bay 150u wide x ~180u deep clear for vehicles).
MID_COLUMN_Y = ((-40.0, -24.0), (38.0, 54.0))   # free-standing columns on the bay divider lines
BENCH_Y0 = 100.0                                # workbenches stand against the rear wall
PIT_COVER = (-28.0, 28.0, -60.0, 40.0)          # centre-bay inspection pit steel cover (x0,x1,y0,y1)


def build_interior(
    acc_trim: "MaterialMeshAccumulator",
    acc_band: "MaterialMeshAccumulator",
    mats: dict[str, bpy.types.Material],
) -> list[tuple[str, str, tuple[float, float, float, float, float, float]]]:
    """Build interior cover dressing; returns `(label, surface, box)` collision boxes."""
    acc_wood = MaterialMeshAccumulator("garage_workbench_wood", mats["wood"])
    acc_iron = MaterialMeshAccumulator("garage_workshop_iron", mats["iron"])
    acc_plate = MaterialMeshAccumulator("garage_pit_cover", mats["plate"])
    acc_locker = MaterialMeshAccumulator("garage_tool_lockers", mats["locker"])
    acc_board = MaterialMeshAccumulator("garage_notice_board", mats["board"])
    cols: list[tuple[str, str, tuple[float, float, float, float, float, float]]] = []

    # 1. Free-standing reinforced columns on both bay divider lines (cover between bays)
    for sx in (-1.0, 1.0):
        x0, x1 = sorted((sx * PIER_INNER_X, sx * PIER_OUTER_X))
        for i, (y0, y1) in enumerate(MID_COLUMN_Y):
            acc_band.add_box(x0 - 1.5, x1 + 1.5, y0 - 1.5, y1 + 1.5, FLOOR_Z, FLOOR_Z + 14.0, bevel_width=0.8)
            acc_trim.add_box(x0, x1, y0, y1, FLOOR_Z + 14.0, BAY_CLEAR_Z, bevel_width=1.0)
            acc_trim.add_box(x0 - 1.0, x1 + 1.0, y0 - 3.0, y1 + 3.0, BAY_CLEAR_Z - 10.0, BAY_CLEAR_Z)
            cols.append((f"column_{'l' if sx < 0 else 'r'}{i}", "", (x0 - 1.5, x1 + 1.5, y0 - 1.5, y1 + 1.5, FLOOR_Z, BAY_CLEAR_Z)))

    # 2. Heavy timber workbenches against the rear wall (left bay full width, right bay half)
    bench_top = FLOOR_Z + 36.0
    for label, bx0, bx1 in (("bench_left", -228.0, -100.0), ("bench_right", 100.0, 196.0)):
        # Solid plank-fronted base cabinet (crouch cover) + overhanging top board
        acc_wood.add_box(bx0 + 2.0, bx1 - 2.0, BENCH_Y0 + 3.0, REAR_INNER_Y - 2.5, FLOOR_Z, bench_top - 4.0, units_per_tile=64.0)
        acc_wood.add_box(bx0, bx1, BENCH_Y0, REAR_INNER_Y - 2.5, bench_top - 4.0, bench_top, bevel_width=0.6, units_per_tile=96.0)
        # Iron vise, toolbox and corner straps
        vx = bx0 + 18.0
        acc_iron.add_box(vx - 5.0, vx + 5.0, BENCH_Y0 - 2.0, BENCH_Y0 + 10.0, bench_top, bench_top + 9.0)
        acc_iron.add_box(bx1 - 40.0, bx1 - 14.0, BENCH_Y0 + 4.0, BENCH_Y0 + 16.0, bench_top, bench_top + 10.0)
        for ex in (bx0 + 2.0, bx1 - 4.0):
            acc_iron.add_box(ex, ex + 2.0, BENCH_Y0 + 2.5, BENCH_Y0 + 3.2, FLOOR_Z + 2.0, bench_top - 5.0)
        cols.append((label, "wood", (bx0, bx1, BENCH_Y0, REAR_INNER_Y, FLOOR_Z, bench_top)))
        # Notice / tool board on the rear wall above the bench
        cx = 0.5 * (bx0 + bx1)
        acc_board.add_box_unit_uv(cx - 30.0, cx + 30.0, REAR_INNER_Y - 3.0, REAR_INNER_Y - 0.5, bench_top + 22.0, bench_top + 72.0)

    # 3. Tall steel tool lockers in the right bay's rear corner (behind the wheel stop line)
    lk_x0, lk_x1 = 200.0, WALL_INNER_X - 2.5
    lk_y0, lk_y1 = BENCH_Y0 + 2.0, REAR_INNER_Y - 2.5
    acc_locker.add_box_unit_uv(lk_x0, lk_x1, lk_y0, lk_y1, FLOOR_Z, FLOOR_Z + 80.0, u_tiles=0.5)
    cols.append(("lockers", "metal", (lk_x0, WALL_INNER_X, lk_y0, REAR_INNER_Y, FLOOR_Z, FLOOR_Z + 80.0)))

    # 4. Centre-bay inspection pit steel cover plate on a concrete kerb (1.5u, step-over)
    px0, px1, py0, py1 = PIT_COVER
    acc_band.add_box(px0 - 3.0, px1 + 3.0, py0 - 3.0, py1 + 3.0, FLOOR_Z, FLOOR_Z + 1.0)
    acc_plate.add_box(px0, px1, py0, py1, FLOOR_Z + 1.0, FLOOR_Z + 2.5, units_per_tile=64.0)
    cols.append(("pit_cover", "metal", (px0 - 3.0, px1 + 3.0, py0 - 3.0, py1 + 3.0, FLOOR_Z, FLOOR_Z + 2.5)))

    for acc in (acc_wood, acc_iron, acc_plate, acc_locker, acc_board):
        acc.finalize()
    return cols


def build_lod0(preview_manifest: dict[str, dict]) -> None:
    prop_lib.reset_scene()
    mats = make_materials(preview_manifest)

    acc_wall = MaterialMeshAccumulator("garage_concrete_wall", mats["wall"])
    acc_trim = MaterialMeshAccumulator("garage_concrete_trim", mats["trim"])
    acc_roof = MaterialMeshAccumulator("garage_roof_metal", mats["roof"])
    acc_floor = MaterialMeshAccumulator("garage_floor_apron", mats["floor"])
    acc_band = MaterialMeshAccumulator("garage_concrete_band", mats["band"])

    # -----------------------------------------------------------------------
    # 1. Grounded Concrete Apron Slab & Sunk Sub-Grade Plinth (Z = -16..4.5u)
    # -----------------------------------------------------------------------
    # Sunk concrete foundation plinth (Z = -16 .. -1.5) so sloped HQ terrain never gaps
    # and no upward horizontal face sits near Z = 0.0!
    plinth_top_z = -1.5
    curb_top_z = FLOOR_Z + 0.5
    acc_band.add_box(
        -APRON_HALF_X, APRON_HALF_X,
        -APRON_HALF_Y, APRON_HALF_Y,
        PLINTH_Z0, plinth_top_z,
        units_per_tile=128.0,
    )
    # Front drive-in ramp apron beveled smoothly from Z = 0.6 at Y = -144 up to Z = 4 at Y = -136
    acc_floor.add_wedge_y(
        -APRON_HALF_X, APRON_HALF_X,
        -APRON_HALF_Y, -APRON_HALF_Y + 8.0,
        plinth_top_z, 0.6, FLOOR_Z,
        units_per_tile=128.0,
    )
    # Main paved concrete floor slab sized strictly INSIDE the perimeter curbs (zero coplanar overlap!)
    acc_floor.add_box(
        -WALL_OUTER_X, WALL_OUTER_X,
        -APRON_HALF_Y + 8.0, REAR_OUTER_Y,
        plinth_top_z, FLOOR_Z,
        units_per_tile=128.0,
    )
    # Crisp lighter concrete perimeter curb edging around sides & rear of apron
    acc_trim.add_box(
        -APRON_HALF_X, -WALL_OUTER_X,
        -APRON_HALF_Y + 8.0, APRON_HALF_Y,
        plinth_top_z, curb_top_z,
        units_per_tile=128.0,
    )
    acc_trim.add_box(
        WALL_OUTER_X, APRON_HALF_X,
        -APRON_HALF_Y + 8.0, APRON_HALF_Y,
        plinth_top_z, curb_top_z,
        units_per_tile=128.0,
    )
    acc_trim.add_box(
        -WALL_OUTER_X, WALL_OUTER_X,
        REAR_OUTER_Y, APRON_HALF_Y,
        plinth_top_z, curb_top_z,
        units_per_tile=128.0,
    )

    # -----------------------------------------------------------------------
    # 2. Thick Reinforced Concrete Side Walls (±X) & Exterior Buttress Ribs
    # -----------------------------------------------------------------------
    boot_top_z = FLOOR_Z + 12.0
    wt_top_z = FLOOR_Z + 10.0
    for sx in (-1.0, 1.0):
        wx0 = -WALL_OUTER_X if sx < 0 else WALL_INNER_X
        wx1 = -WALL_INNER_X if sx < 0 else WALL_OUTER_X
        # Start side wall cleanly behind PIER_BACK_Y so it never overlaps the front outer column!
        acc_wall.add_box(
            wx0, wx1,
            PIER_BACK_Y, REAR_OUTER_Y,
            FLOOR_Z, LINTEL_TOP_Z,
            units_per_tile=128.0,
        )
        # Exterior vertical concrete pilasters / buttress ribs (4 per side -> 3 bays!)
        pilaster_y_spans = [
            (FRONT_Y, PIER_BACK_Y),              # Front corner pier wrap (capped by front lintel)
            (-36.0, -24.0),                      # Intermediate buttress 1
            (42.0, 54.0),                        # Intermediate buttress 2
            (REAR_INNER_Y - 2.0, REAR_OUTER_Y),  # Rear corner pilaster
        ]
        px0 = -(WALL_OUTER_X + 4.0) if sx < 0 else WALL_OUTER_X
        px1 = -WALL_OUTER_X if sx < 0 else (WALL_OUTER_X + 4.0)
        bx0 = -(WALL_OUTER_X + 5.5) if sx < 0 else WALL_OUTER_X
        bx1 = -WALL_OUTER_X if sx < 0 else (WALL_OUTER_X + 5.5)
        boot_y_spans: list[tuple[float, float]] = []
        for idx, (py0, py1) in enumerate(pilaster_y_spans):
            # Stepped base boot seated cleanly ON TOP of perimeter curb (Z = 4.5..16.0)
            by0 = max(FRONT_Y, py0 - 1.0)
            by1 = min(REAR_OUTER_Y, py1 + 1.0)
            boot_y_spans.append((by0, by1))
            acc_band.add_box(
                bx0, bx1,
                by0, by1,
                curb_top_z, boot_top_z,
                units_per_tile=128.0,
            )
            # Pilaster shaft rising cleanly ON TOP of base boot (front corner stops under lintel at BAY_CLEAR_Z)
            pil_top_z = BAY_CLEAR_Z if idx == 0 else LINTEL_TOP_Z
            acc_trim.add_box(
                px0, px1,
                py0, py1,
                boot_top_z, pil_top_z,
                bevel_width=0.8,
                units_per_tile=128.0,
            )
        # Exterior base water-table plinth strip split cleanly BETWEEN pilaster boots
        base_x0 = -(WALL_OUTER_X + 2.0) if sx < 0 else WALL_OUTER_X
        base_x1 = -WALL_OUTER_X if sx < 0 else (WALL_OUTER_X + 2.0)
        for i in range(len(boot_y_spans) - 1):
            wt_y0 = boot_y_spans[i][1]
            wt_y1 = boot_y_spans[i + 1][0]
            if wt_y1 > wt_y0 + 0.5:
                acc_band.add_box(
                    base_x0, base_x1,
                    wt_y0, wt_y1,
                    curb_top_z, wt_top_z,
                    units_per_tile=128.0,
                )
        # Interior concrete bumper / dado ledge along inner side walls (stops cleanly at rear dado face!)
        ix0 = -WALL_INNER_X if sx < 0 else (WALL_INNER_X - 2.5)
        ix1 = (-WALL_INNER_X + 2.5) if sx < 0 else WALL_INNER_X
        acc_trim.add_box(
            ix0, ix1,
            PIER_BACK_Y, REAR_INNER_Y - 2.5,
            FLOOR_Z + 32.0, FLOOR_Z + 38.0,
            units_per_tile=128.0,
        )

    # -----------------------------------------------------------------------
    # 3. Reinforced Concrete Rear Wall (+Y) with 3 High Louvered Vent Slits
    # -----------------------------------------------------------------------
    vent_z0 = 124.0
    vent_z1 = 139.0
    vent_half_w = 38.0  # 76u wide high slit per bay

    # Lower rear wall below vent slits (Z = 4 .. 124)
    acc_wall.add_box(
        -WALL_INNER_X, WALL_INNER_X,
        REAR_INNER_Y, REAR_OUTER_Y,
        FLOOR_Z, vent_z0,
        units_per_tile=128.0,
    )
    # Upper rear wall above vent slits (Z = 139 .. 159)
    acc_wall.add_box(
        -WALL_INNER_X, WALL_INNER_X,
        REAR_INNER_Y, REAR_OUTER_Y,
        vent_z1, LINTEL_TOP_Z,
        units_per_tile=128.0,
    )
    # Rear wall piers between the 3 vent openings (Z = 124 .. 139)
    vent_edges_x = [
        -WALL_INNER_X,
        BAY_CENTERS_X[0] - vent_half_w,
        BAY_CENTERS_X[0] + vent_half_w,
        BAY_CENTERS_X[1] - vent_half_w,
        BAY_CENTERS_X[1] + vent_half_w,
        BAY_CENTERS_X[2] - vent_half_w,
        BAY_CENTERS_X[2] + vent_half_w,
        WALL_INNER_X,
    ]
    for idx in range(0, len(vent_edges_x), 2):
        acc_wall.add_box(
            vent_edges_x[idx], vent_edges_x[idx + 1],
            REAR_INNER_Y, REAR_OUTER_Y,
            vent_z0, vent_z1,
            units_per_tile=128.0,
        )

    # Crisp concrete frames + thin dark metal louver slats inside each rear vent slit
    for cx in BAY_CENTERS_X:
        vx0 = cx - vent_half_w
        vx1 = cx + vent_half_w
        # Concrete sill & lintel frame trim
        acc_trim.add_box(
            vx0 - 2.0, vx1 + 2.0,
            REAR_INNER_Y - 1.0, REAR_OUTER_Y + 1.5,
            vent_z0 - 2.0, vent_z0 + 0.8,
            units_per_tile=96.0,
        )
        acc_trim.add_box(
            vx0 - 2.0, vx1 + 2.0,
            REAR_INNER_Y - 1.0, REAR_OUTER_Y + 1.5,
            vent_z1 - 0.8, vent_z1 + 2.0,
            units_per_tile=96.0,
        )
        # Side jambs (inset 0.8u into opening like sill/lintel so inner face never Z-fights wall piers!)
        acc_trim.add_box(
            vx0 - 2.0, vx0 + 0.8,
            REAR_INNER_Y - 1.0, REAR_OUTER_Y + 1.5,
            vent_z0 + 0.8, vent_z1 - 0.8,
            units_per_tile=96.0,
        )
        acc_trim.add_box(
            vx1 - 0.8, vx1 + 2.0,
            REAR_INNER_Y - 1.0, REAR_OUTER_Y + 1.5,
            vent_z0 + 0.8, vent_z1 - 0.8,
            units_per_tile=96.0,
        )
        # Crisp open-slat dark metal louver bars (lets sky light shine cleanly through slits!)
        for slat_z in (vent_z0 + 4.8, vent_z0 + 10.2):
            acc_roof.add_box(
                vx0 + 0.8, vx1 - 0.8,
                REAR_INNER_Y + 4.8, REAR_OUTER_Y - 4.8,
                slat_z - 0.55, slat_z + 0.55,
                rotation_deg=(-22.0, 0.0, 0.0),
                units_per_tile=64.0,
            )
        for mx in (cx - 18.0, cx + 18.0):
            acc_roof.add_box(
                mx - 0.8, mx + 0.8,
                REAR_INNER_Y + 5.5, REAR_OUTER_Y - 5.5,
                vent_z0 + 0.5, vent_z1 - 0.5,
                units_per_tile=64.0,
            )

    # Rear wall exterior pilasters (aligned with corners & dividing column axes)
    rear_pilaster_spans = [
        (-WALL_OUTER_X, -WALL_INNER_X + 4.0),
        (-PIER_OUTER_X, -PIER_INNER_X),
        (PIER_INNER_X, PIER_OUTER_X),
        (WALL_INNER_X - 4.0, WALL_OUTER_X),
    ]
    rear_boot_x_spans: list[tuple[float, float]] = []
    for rx0, rx1 in rear_pilaster_spans:
        # Stepped base boot seated cleanly ON TOP of rear perimeter curb
        rbx0 = max(-WALL_OUTER_X, rx0 - 1.0)
        rbx1 = min(WALL_OUTER_X, rx1 + 1.0)
        rear_boot_x_spans.append((rbx0, rbx1))
        acc_band.add_box(
            rbx0, rbx1,
            REAR_OUTER_Y, REAR_OUTER_Y + 5.5,
            curb_top_z, boot_top_z,
            units_per_tile=128.0,
        )
        # Pilaster shaft rising cleanly ON TOP of base boot
        acc_trim.add_box(
            rx0, rx1,
            REAR_OUTER_Y, REAR_OUTER_Y + 4.0,
            boot_top_z, LINTEL_TOP_Z,
            bevel_width=0.8,
            units_per_tile=128.0,
        )
    # Rear exterior water-table base band split cleanly BETWEEN rear pilaster boots
    for i in range(len(rear_boot_x_spans) - 1):
        wt_x0 = rear_boot_x_spans[i][1]
        wt_x1 = rear_boot_x_spans[i + 1][0]
        if wt_x1 > wt_x0 + 0.5:
            acc_band.add_box(
                wt_x0, wt_x1,
                REAR_OUTER_Y, REAR_OUTER_Y + 2.0,
                curb_top_z, wt_top_z,
                units_per_tile=128.0,
            )
    # Interior rear concrete pilasters aligned with dividing columns + dado bumper rail split cleanly between them
    for rx0, rx1 in ((-PIER_OUTER_X, -PIER_INNER_X), (PIER_INNER_X, PIER_OUTER_X)):
        acc_trim.add_box(
            rx0, rx1,
            REAR_INNER_Y - 4.0, REAR_INNER_Y,
            FLOOR_Z, BAY_CLEAR_Z,
            units_per_tile=128.0,
        )
    for dx0, dx1 in ((-WALL_INNER_X, -PIER_OUTER_X), (-PIER_INNER_X, PIER_INNER_X), (PIER_OUTER_X, WALL_INNER_X)):
        acc_trim.add_box(
            dx0, dx1,
            REAR_INNER_Y - 2.5, REAR_INNER_Y,
            FLOOR_Z + 32.0, FLOOR_Z + 38.0,
            units_per_tile=128.0,
        )

    # -----------------------------------------------------------------------
    # 4. Front 3-Bay Columns, Plinth Boots, Knee-Haunches & Heavy Lintel Beam
    # -----------------------------------------------------------------------
    # Two interior dividing columns + two outer front facade column casings
    front_columns = [
        (-WALL_OUTER_X, -WALL_INNER_X, True, False),   # Left outer pier (haunch on +X side)
        (-PIER_OUTER_X, -PIER_INNER_X, True, True),    # Left-center dividing pier
        (PIER_INNER_X, PIER_OUTER_X, True, True),      # Right-center dividing pier
        (WALL_INNER_X, WALL_OUTER_X, False, True),     # Right outer pier (haunch on -X side)
    ]
    col_boot_z = FLOOR_Z + 14.0
    col_ring_z0 = BAY_CLEAR_Z - 15.0
    col_ring_z1 = BAY_CLEAR_Z - 12.0
    for cx0, cx1, haunch_pos_x, haunch_neg_x in front_columns:
        is_outer_left = not haunch_neg_x
        is_outer_right = not haunch_pos_x
        is_outer = is_outer_left or is_outer_right

        # Flared concrete plinth boot at column base (Z = 4..18u) — shaft rises cleanly above it
        acc_band.add_box(
            cx0 if is_outer_left else (cx0 - 0.8),
            cx1 if is_outer_right else (cx1 + 0.8),
            FRONT_Y - 4.2,
            PIER_BACK_Y if is_outer else (PIER_BACK_Y + 2.0),
            FLOOR_Z, col_boot_z,
            bevel_width=0.8,
            units_per_tile=128.0,
        )
        # Main lower column shaft (proud 2u on -Y for crisp facade relief, Z = 18..133u)
        acc_trim.add_box(
            cx0, cx1,
            FRONT_Y - 2.0, PIER_BACK_Y,
            col_boot_z, col_ring_z0,
            bevel_width=1.0,
            units_per_tile=128.0,
        )
        # Subtle mid-top collar ring below the knee-haunches (Z = 133..136u)
        acc_trim.add_box(
            cx0 if is_outer_left else (cx0 - 0.5),
            cx1 if is_outer_right else (cx1 + 0.5),
            FRONT_Y - 3.0,
            PIER_BACK_Y if is_outer else (PIER_BACK_Y + 0.5),
            col_ring_z0, col_ring_z1,
            bevel_width=0.4,
            units_per_tile=128.0,
        )
        # Upper column shaft (Z = 136..148u)
        acc_trim.add_box(
            cx0, cx1,
            FRONT_Y - 2.0, PIER_BACK_Y,
            col_ring_z1, BAY_CLEAR_Z,
            bevel_width=1.0,
            units_per_tile=128.0,
        )
        # Chamfered knee-haunches flaring into the heavy front header beam (Z = 136..148u)
        if haunch_pos_x:
            acc_trim.add_haunch_x(
                cx1, cx1 + 5.5,
                FRONT_Y - 1.5, PIER_BACK_Y - 1.0,
                col_ring_z1, BAY_CLEAR_Z,
                units_per_tile=128.0,
            )
            # Dark metal corner wheel-guard armor angle strictly outside bay-facing lower edge
            acc_roof.add_box(
                cx1, cx1 + 0.8,
                FRONT_Y - 2.6, FRONT_Y + 4.5,
                col_boot_z + 0.5, FLOOR_Z + 44.0,
                units_per_tile=64.0,
            )
        if haunch_neg_x:
            acc_trim.add_haunch_x(
                cx0, cx0 - 5.5,
                FRONT_Y - 1.5, PIER_BACK_Y - 1.0,
                col_ring_z1, BAY_CLEAR_Z,
                units_per_tile=128.0,
            )
            acc_roof.add_box(
                cx0 - 0.8, cx0,
                FRONT_Y - 2.6, FRONT_Y + 4.5,
                col_boot_z + 0.5, FLOOR_Z + 44.0,
                units_per_tile=64.0,
            )

    # Heavy reinforced concrete front lintel header beam (Z = 148..159u, caps front corner pilasters cleanly!)
    acc_band.add_box(
        -WALL_OUTER_X - 4.0, WALL_OUTER_X + 4.0,
        FRONT_Y - 3.5, PIER_BACK_Y,
        BAY_CLEAR_Z, LINTEL_TOP_Z,
        bevel_width=1.0,
        units_per_tile=128.0,
    )
    # Recessed horizontal fascia panel strip on front header for authentic architectural layering
    acc_wall.add_box(
        -WALL_INNER_X, WALL_INNER_X,
        FRONT_Y - 4.3, FRONT_Y - 3.5,
        BAY_CLEAR_Z + 3.0, LINTEL_TOP_Z - 2.5,
        units_per_tile=128.0,
    )

    # -----------------------------------------------------------------------
    # 5. Interior Bay Wheel-Stop Curbs & Bay Divider Strips + Ceiling Girders
    # -----------------------------------------------------------------------
    # Concrete wheel-stop curbs near rear of each bay (matches reference.png!)
    for cx in BAY_CENTERS_X:
        acc_trim.add_trapezoid_curb_x(
            cx - 48.0, cx + 48.0,
            84.0, 96.0,
            FLOOR_Z, FLOOR_Z + 7.5,
            inset=2.2,
            units_per_tile=96.0,
        )
    # Low concrete floor guide curbs running back from each dividing pier boot to the rear wall
    for px0, px1 in ((-PIER_OUTER_X, -PIER_INNER_X), (PIER_INNER_X, PIER_OUTER_X)):
        acc_trim.add_box(
            px0 + 1.5, px1 - 1.5,
            PIER_BACK_Y + 2.0, REAR_INNER_Y - 4.0,
            FLOOR_Z, FLOOR_Z + 4.5,
            units_per_tile=96.0,
        )

    # Interior concrete ceiling roof girders (front-to-back behind dividing columns, flush under CEILING_Z)
    for px0, px1 in ((-PIER_OUTER_X, -PIER_INNER_X), (PIER_INNER_X, PIER_OUTER_X)):
        acc_trim.add_box(
            px0 + 1.0, px1 - 1.0,
            PIER_BACK_Y, REAR_INNER_Y,
            BAY_CLEAR_Z, CEILING_Z,
            units_per_tile=128.0,
        )
    # Transverse concrete ceiling purlin joists split cleanly BETWEEN longitudinal girders
    joist_x_spans = (
        (-WALL_INNER_X, -PIER_OUTER_X + 1.0),
        (-PIER_INNER_X - 1.0, PIER_INNER_X + 1.0),
        (PIER_OUTER_X - 1.0, WALL_INNER_X),
    )
    for jy in (-32.0, 46.0):
        for jx0, jx1 in joist_x_spans:
            acc_trim.add_box(
                jx0, jx1,
                jy - 5.0, jy + 5.0,
                BAY_CLEAR_Z + 2.0, CEILING_Z,
                units_per_tile=128.0,
            )
    # Solid watertight concrete ceiling slab sized strictly INSIDE inner walls (zero overlap at ±250 / +136!)
    acc_wall.add_box(
        -WALL_INNER_X, WALL_INNER_X,
        PIER_BACK_Y, REAR_INNER_Y,
        CEILING_Z, CEILING_Z + 3.0,
        units_per_tile=128.0,
    )

    # -----------------------------------------------------------------------
    # 6. Stepped Perimeter Cornice Ring, Concrete Parapet & Corrugated Roof
    # -----------------------------------------------------------------------
    cornice_x = APRON_HALF_X        # ±256u (exact 512u width)
    cornice_y0 = FRONT_Y - 6.0      # -114u (6u front overhang)
    cornice_y1 = REAR_OUTER_Y + 6.0 # +142u (6u rear overhang)

    # Perimeter concrete parapet dimensions (Z = 163.5 .. 173.5u, 10u thick)
    para_ox = WALL_OUTER_X + 2.0    # 252u outer
    para_ix = WALL_OUTER_X - 8.0    # 242u inner
    para_oy0 = FRONT_Y - 2.0        # -110u front outer
    para_iy0 = FRONT_Y + 8.0        # -100u front inner
    para_oy1 = REAR_OUTER_Y + 2.0   # +138u rear outer
    para_iy1 = REAR_OUTER_Y - 8.0   # +128u rear inner

    # HOLLOW 4-sided perimeter cornice ledge (wraps all 4 sides cleanly WITHOUT covering the roof deck!)
    # Front & rear cornice bars
    acc_trim.add_box(
        -cornice_x, cornice_x,
        cornice_y0, para_iy0,
        CORNICE_Z0, CORNICE_Z1,
        bevel_width=0.8,
        units_per_tile=128.0,
    )
    acc_trim.add_box(
        -cornice_x, cornice_x,
        para_iy1, cornice_y1,
        CORNICE_Z0, CORNICE_Z1,
        bevel_width=0.8,
        units_per_tile=128.0,
    )
    # Left & right cornice bars
    acc_trim.add_box(
        -cornice_x, -para_ix,
        para_iy0, para_iy1,
        CORNICE_Z0, CORNICE_Z1,
        bevel_width=0.8,
        units_per_tile=128.0,
    )
    acc_trim.add_box(
        para_ix, cornice_x,
        para_iy0, para_iy1,
        CORNICE_Z0, CORNICE_Z1,
        bevel_width=0.8,
        units_per_tile=128.0,
    )

    # Front parapet wall (-Y)
    acc_wall.add_box(
        -para_ox, para_ox,
        para_oy0, para_iy0,
        CORNICE_Z1, PARAPET_TOP_Z,
        units_per_tile=128.0,
    )
    # Rear parapet wall (+Y)
    acc_wall.add_box(
        -para_ox, para_ox,
        para_iy1, para_oy1,
        CORNICE_Z1, PARAPET_TOP_Z,
        units_per_tile=128.0,
    )
    # Left & Right parapet walls (±X)
    acc_wall.add_box(
        -para_ox, -para_ix,
        para_iy0, para_iy1,
        CORNICE_Z1, PARAPET_TOP_Z,
        units_per_tile=128.0,
    )
    acc_wall.add_box(
        para_ix, para_ox,
        para_iy0, para_iy1,
        CORNICE_Z1, PARAPET_TOP_Z,
        units_per_tile=128.0,
    )

    # Dark metal parapet coping cap around top of all 4 parapet walls (Z = 173.5 .. 176.0u)
    cap_pad = 1.5
    acc_roof.add_box(
        -(para_ox + cap_pad), para_ox + cap_pad,
        para_oy0 - cap_pad, para_iy0 + cap_pad,
        PARAPET_TOP_Z, COPING_TOP_Z,
        bevel_width=0.45,
        units_per_tile=96.0,
    )
    acc_roof.add_box(
        -(para_ox + cap_pad), para_ox + cap_pad,
        para_iy1 - cap_pad, para_oy1 + cap_pad,
        PARAPET_TOP_Z, COPING_TOP_Z,
        bevel_width=0.45,
        units_per_tile=96.0,
    )
    acc_roof.add_box(
        -(para_ox + cap_pad), -(para_ix - cap_pad),
        para_iy0 + cap_pad, para_iy1 - cap_pad,
        PARAPET_TOP_Z, COPING_TOP_Z,
        bevel_width=0.45,
        units_per_tile=96.0,
    )
    acc_roof.add_box(
        para_ix - cap_pad, para_ox + cap_pad,
        para_iy0 + cap_pad, para_iy1 - cap_pad,
        PARAPET_TOP_Z, COPING_TOP_Z,
        bevel_width=0.45,
        units_per_tile=96.0,
    )

    # Recessed slightly-sloped dark corrugated metal roof deck inside parapet
    # Corrugations of mroof_m01a run along V -> with box UV (u=X, v=Y), ribs run front-to-back!
    acc_roof.add_wedge_y(
        -para_ix, para_ix,
        para_iy0, para_iy1,
        CEILING_Z + 2.0, ROOF_DECK_FRONT_Z, ROOF_DECK_REAR_Z,
        units_per_tile=64.0,
    )

    # Raised 3D corrugated roof seam ribs / batten channels along the sloped roof deck
    num_ribs = 15
    for i in range(num_ribs):
        t = (i + 0.5) / num_ribs
        rx = -para_ix + 10.0 + t * (2.0 * para_ix - 20.0)
        acc_roof.add_wedge_y(
            rx - 1.3, rx + 1.3,
            para_iy0 + 2.0, para_iy1 - 2.0,
            CEILING_Z + 2.5, ROOF_DECK_FRONT_Z + 1.8, ROOF_DECK_REAR_Z + 1.8,
            units_per_tile=64.0,
        )

    # Perimeter interior dark metal flashing strips cleanly inset from parapet/roof deck edges
    acc_roof.add_box(
        -para_ix + 0.5, para_ix - 0.5,
        para_iy0 + 0.5, para_iy0 + 3.0,
        ROOF_DECK_FRONT_Z - 0.1, ROOF_DECK_FRONT_Z + 2.5,
        units_per_tile=64.0,
    )
    acc_roof.add_box(
        -para_ix + 0.5, para_ix - 0.5,
        para_iy1 - 3.0, para_iy1 - 0.5,
        ROOF_DECK_REAR_Z - 0.1, ROOF_DECK_REAR_Z + 2.5,
        units_per_tile=64.0,
    )

    # Two rear rainwater roof-drain scupper spouts projecting slightly from rear parapet
    for sx in (-163.5, 163.5):
        acc_roof.add_box(
            sx - 4.0, sx + 4.0,
            REAR_OUTER_Y + 1.5, REAR_OUTER_Y + 7.5,
            CORNICE_Z0 + 0.5, CORNICE_Z1 + 1.0,
            units_per_tile=64.0,
        )

    # -----------------------------------------------------------------------
    # 6b. Fightable interior: mid-bay cover columns, rear workbenches, tool lockers, pit cover
    # -----------------------------------------------------------------------
    interior_cols = build_interior(acc_trim, acc_band, mats)

    # Finalize render meshes
    acc_wall.finalize()
    acc_trim.finalize()
    acc_roof.finalize()
    acc_floor.finalize()
    acc_band.finalize()

    # -----------------------------------------------------------------------
    # 7. Convex Collision Hulls (LOD0 ONLY — Non-overlapping, Fully Drive-in!)
    # -----------------------------------------------------------------------
    # Concrete floor & apron slab (Z = -16 .. 4)
    prop_lib.add_col_box(
        "floor_apron",
        center=(0.0, 0.0, 0.5 * (PLINTH_Z0 + FLOOR_Z)),
        size=(APRON_HALF_X * 2.0, APRON_HALF_Y * 2.0, FLOOR_Z - PLINTH_Z0),
        surface="",
    )
    # Left & Right exterior side walls (Y = -108 .. +122, Z = 4 .. 148)
    side_y_len = REAR_INNER_Y - FRONT_Y
    side_y_mid = 0.5 * (FRONT_Y + REAR_INNER_Y)
    wall_h = BAY_CLEAR_Z - FLOOR_Z
    wall_z_mid = 0.5 * (FLOOR_Z + BAY_CLEAR_Z)
    side_thick = WALL_OUTER_X - WALL_INNER_X
    prop_lib.add_col_box(
        "side_left",
        center=(-(WALL_INNER_X + side_thick * 0.5), side_y_mid, wall_z_mid),
        size=(side_thick, side_y_len, wall_h),
        surface="",
    )
    prop_lib.add_col_box(
        "side_right",
        center=(WALL_INNER_X + side_thick * 0.5, side_y_mid, wall_z_mid),
        size=(side_thick, side_y_len, wall_h),
        surface="",
    )
    # Rear concrete wall (X = -250 .. +250, Y = 122 .. 136, Z = 4 .. 148)
    rear_thick = REAR_OUTER_Y - REAR_INNER_Y
    prop_lib.add_col_box(
        "rear_wall",
        center=(0.0, REAR_INNER_Y + rear_thick * 0.5, wall_z_mid),
        size=(WALL_OUTER_X * 2.0, rear_thick, wall_h),
        surface="",
    )
    # Two interior dividing piers (X = [-89,-75] and [+75,+89], Y = -108..-90, Z = 4..148)
    pier_w = PIER_OUTER_X - PIER_INNER_X
    pier_d = PIER_BACK_Y - FRONT_Y
    pier_y_mid = 0.5 * (FRONT_Y + PIER_BACK_Y)
    prop_lib.add_col_box(
        "pier_left",
        center=(-(PIER_INNER_X + pier_w * 0.5), pier_y_mid, wall_z_mid),
        size=(pier_w, pier_d, wall_h),
        surface="",
    )
    prop_lib.add_col_box(
        "pier_right",
        center=(PIER_INNER_X + pier_w * 0.5, pier_y_mid, wall_z_mid),
        size=(pier_w, pier_d, wall_h),
        surface="",
    )
    # Front lintel header + front parapet wall (X = -252..+252, Y = -110..-88, Z = 148..176)
    header_y0 = FRONT_Y - 2.0
    header_y1 = PIER_BACK_Y + 2.0
    prop_lib.add_col_box(
        "front_header",
        center=(0.0, 0.5 * (header_y0 + header_y1), 0.5 * (BAY_CLEAR_Z + COPING_TOP_Z)),
        size=(para_ox * 2.0, header_y1 - header_y0, COPING_TOP_Z - BAY_CLEAR_Z),
        surface="",
    )
    # Roof slab (named col_roof_slab; covers Y = -88..+138, Z = 148..165)
    roof_col_z1 = CORNICE_Z1
    prop_lib.add_col_box(
        "slab",
        center=(0.0, 0.5 * (header_y1 + para_oy1), 0.5 * (BAY_CLEAR_Z + roof_col_z1)),
        size=(para_ox * 2.0, para_oy1 - header_y1, roof_col_z1 - BAY_CLEAR_Z),
        surface="roof",
    )
    # Roof parapet walls (left, right, rear; Z = 165..176, non-overlapping with header & slab)
    para_col_h = COPING_TOP_Z - roof_col_z1
    para_col_z = 0.5 * (roof_col_z1 + COPING_TOP_Z)
    para_thick = para_ox - para_ix
    prop_lib.add_col_box(
        "parapet_left",
        center=(-(para_ix + para_thick * 0.5), 0.5 * (header_y1 + para_oy1), para_col_z),
        size=(para_thick, para_oy1 - header_y1, para_col_h),
        surface="roof",
    )
    prop_lib.add_col_box(
        "parapet_right",
        center=(para_ix + para_thick * 0.5, 0.5 * (header_y1 + para_oy1), para_col_z),
        size=(para_thick, para_oy1 - header_y1, para_col_h),
        surface="roof",
    )
    prop_lib.add_col_box(
        "parapet_rear",
        center=(0.0, 0.5 * (para_iy1 + para_oy1), para_col_z),
        size=(para_ix * 2.0, para_oy1 - para_iy1, para_col_h),
        surface="roof",
    )
    # Interior cover masses
    for label, surf, (x0, x1, y0, y1, z0, z1) in interior_cols:
        prop_lib.add_col_box(
            label,
            center=(0.5 * (x0 + x1), 0.5 * (y0 + y1), 0.5 * (z0 + z1)),
            size=(x1 - x0, y1 - y0, z1 - z0),
            surface=surf,
        )


def build_lod1(preview_manifest: dict[str, dict]) -> None:
    """Closed 3-bay exterior concrete shell (~25% of LOD0 triangles, ZERO col_* nodes)."""
    prop_lib.reset_scene()
    mats = make_materials(preview_manifest)

    acc_wall = MaterialMeshAccumulator("garage_lod1_wall", mats["wall"])
    acc_trim = MaterialMeshAccumulator("garage_lod1_trim", mats["trim"])
    acc_roof = MaterialMeshAccumulator("garage_lod1_roof", mats["roof"])
    acc_floor = MaterialMeshAccumulator("garage_lod1_floor", mats["floor"])
    acc_band = MaterialMeshAccumulator("garage_lod1_band", mats["band"])

    # Grounded concrete apron slab (Z = -16 .. 4)
    acc_floor.add_box(
        -APRON_HALF_X, APRON_HALF_X,
        -APRON_HALF_Y, APRON_HALF_Y,
        PLINTH_Z0, FLOOR_Z,
        units_per_tile=128.0,
    )

    # Closed main rear mass (starts 42u behind the front facade so the 3 bays stay deeply recessed!)
    bay_recess_y = FRONT_Y + 42.0
    acc_wall.add_box(
        -WALL_OUTER_X, WALL_OUTER_X,
        bay_recess_y, REAR_OUTER_Y,
        FLOOR_Z, LINTEL_TOP_Z,
        units_per_tile=128.0,
    )

    # Front side returns & 2 dividing columns (forming the 3 readable recessed bays)
    col_boot_z = FLOOR_Z + 14.0
    for cx0, cx1, h_pos, h_neg in (
        (-WALL_OUTER_X, -WALL_INNER_X, True, False),
        (-PIER_OUTER_X, -PIER_INNER_X, True, True),
        (PIER_INNER_X, PIER_OUTER_X, True, True),
        (WALL_INNER_X, WALL_OUTER_X, False, True),
    ):
        is_outer_left = not h_neg
        is_outer_right = not h_pos
        # Base plinth boot (Z = 4..18u) — shaft rises cleanly above it without coplanar overlap
        acc_band.add_box(
            cx0 if is_outer_left else (cx0 - 0.8),
            cx1 if is_outer_right else (cx1 + 0.8),
            FRONT_Y - 4.0, PIER_BACK_Y,
            FLOOR_Z, col_boot_z,
            units_per_tile=128.0,
        )
        # Rear lower filler behind boot (PIER_BACK_Y .. bay_recess_y) for Z = 4..18u
        acc_trim.add_box(
            cx0, cx1,
            PIER_BACK_Y, bay_recess_y,
            FLOOR_Z, col_boot_z,
            units_per_tile=128.0,
        )
        # Main column shaft above boot (Z = 18..148u)
        acc_trim.add_box(
            cx0, cx1,
            FRONT_Y - 2.0, bay_recess_y,
            col_boot_z, BAY_CLEAR_Z,
            units_per_tile=128.0,
        )
        if h_pos:
            acc_trim.add_haunch_x(cx1, cx1 + 5.5, FRONT_Y - 1.5, PIER_BACK_Y - 1.0, BAY_CLEAR_Z - 12.0, BAY_CLEAR_Z)
        if h_neg:
            acc_trim.add_haunch_x(cx0, cx0 - 5.5, FRONT_Y - 1.5, PIER_BACK_Y - 1.0, BAY_CLEAR_Z - 12.0, BAY_CLEAR_Z)

    # Front lintel header beam (caps front corner pilasters cleanly at BAY_CLEAR_Z!)
    acc_band.add_box(
        -WALL_OUTER_X - 4.0, WALL_OUTER_X + 4.0,
        FRONT_Y - 3.0, bay_recess_y,
        BAY_CLEAR_Z, LINTEL_TOP_Z,
        units_per_tile=128.0,
    )

    # Stepped perimeter cornice ring (hollow so the corrugated metal roof deck shows cleanly!)
    para_ox = WALL_OUTER_X + 2.0
    para_ix = WALL_OUTER_X - 8.0
    para_oy0 = FRONT_Y - 2.0
    para_iy0 = FRONT_Y + 8.0
    para_oy1 = REAR_OUTER_Y + 2.0
    para_iy1 = REAR_OUTER_Y - 8.0

    # Exterior side & rear buttress pilasters + water-table split cleanly BETWEEN pilasters
    side_pil_y = (
        (FRONT_Y, PIER_BACK_Y),
        (-36.0, -24.0),
        (42.0, 54.0),
        (REAR_INNER_Y - 2.0, REAR_OUTER_Y),
    )
    for sx in (-1.0, 1.0):
        px0 = -(WALL_OUTER_X + 4.0) if sx < 0 else WALL_OUTER_X
        px1 = -WALL_OUTER_X if sx < 0 else (WALL_OUTER_X + 4.0)
        for idx, (py0, py1) in enumerate(side_pil_y):
            pil_top = BAY_CLEAR_Z if idx == 0 else LINTEL_TOP_Z
            acc_trim.add_box(px0, px1, py0, py1, FLOOR_Z, pil_top, units_per_tile=128.0)
        bx0 = -(WALL_OUTER_X + 2.0) if sx < 0 else WALL_OUTER_X
        bx1 = -WALL_OUTER_X if sx < 0 else (WALL_OUTER_X + 2.0)
        for i in range(len(side_pil_y) - 1):
            acc_band.add_box(bx0, bx1, side_pil_y[i][1], side_pil_y[i + 1][0], FLOOR_Z, FLOOR_Z + 10.0, units_per_tile=128.0)
    rear_pil_x = (
        (-WALL_OUTER_X, -WALL_INNER_X + 4.0),
        (-PIER_OUTER_X, -PIER_INNER_X),
        (PIER_INNER_X, PIER_OUTER_X),
        (WALL_INNER_X - 4.0, WALL_OUTER_X),
    )
    for rx0, rx1 in rear_pil_x:
        acc_trim.add_box(rx0, rx1, REAR_OUTER_Y, REAR_OUTER_Y + 4.0, FLOOR_Z, LINTEL_TOP_Z, units_per_tile=128.0)
    for i in range(len(rear_pil_x) - 1):
        acc_band.add_box(rear_pil_x[i][1], rear_pil_x[i + 1][0], REAR_OUTER_Y, REAR_OUTER_Y + 2.0, FLOOR_Z, FLOOR_Z + 10.0, units_per_tile=128.0)

    # Hollow 4-sided cornice ring
    acc_trim.add_box(-APRON_HALF_X, APRON_HALF_X, FRONT_Y - 6.0, para_iy0, CORNICE_Z0, CORNICE_Z1, units_per_tile=128.0)
    acc_trim.add_box(-APRON_HALF_X, APRON_HALF_X, para_iy1, REAR_OUTER_Y + 6.0, CORNICE_Z0, CORNICE_Z1, units_per_tile=128.0)
    acc_trim.add_box(-APRON_HALF_X, -para_ix, para_iy0, para_iy1, CORNICE_Z0, CORNICE_Z1, units_per_tile=128.0)
    acc_trim.add_box(para_ix, APRON_HALF_X, para_iy0, para_iy1, CORNICE_Z0, CORNICE_Z1, units_per_tile=128.0)

    # 4 perimeter parapet walls (Z = 163.5 .. 173.5) + dark metal coping cap (Z = 173.5 .. 176.0)
    acc_wall.add_box(-para_ox, para_ox, para_oy0, para_iy0, CORNICE_Z1, PARAPET_TOP_Z, units_per_tile=128.0)
    acc_wall.add_box(-para_ox, para_ox, para_iy1, para_oy1, CORNICE_Z1, PARAPET_TOP_Z, units_per_tile=128.0)
    acc_wall.add_box(-para_ox, -para_ix, para_iy0, para_iy1, CORNICE_Z1, PARAPET_TOP_Z, units_per_tile=128.0)
    acc_wall.add_box(para_ix, para_ox, para_iy0, para_iy1, CORNICE_Z1, PARAPET_TOP_Z, units_per_tile=128.0)

    cap_pad = 1.5
    acc_roof.add_box(-(para_ox + cap_pad), para_ox + cap_pad, para_oy0 - cap_pad, para_iy0 + cap_pad, PARAPET_TOP_Z, COPING_TOP_Z, units_per_tile=96.0)
    acc_roof.add_box(-(para_ox + cap_pad), para_ox + cap_pad, para_iy1 - cap_pad, para_oy1 + cap_pad, PARAPET_TOP_Z, COPING_TOP_Z, units_per_tile=96.0)
    acc_roof.add_box(-(para_ox + cap_pad), -(para_ix - cap_pad), para_iy0 + cap_pad, para_iy1 - cap_pad, PARAPET_TOP_Z, COPING_TOP_Z, units_per_tile=96.0)
    acc_roof.add_box(para_ix - cap_pad, para_ox + cap_pad, para_iy0 + cap_pad, para_iy1 - cap_pad, PARAPET_TOP_Z, COPING_TOP_Z, units_per_tile=96.0)

    # Sloped corrugated metal roof deck inside parapet + coarse standing-seam ribs
    acc_roof.add_wedge_y(
        -para_ix, para_ix,
        para_iy0, para_iy1,
        CEILING_Z + 2.0, ROOF_DECK_FRONT_Z, ROOF_DECK_REAR_Z,
        units_per_tile=64.0,
    )
    for i in range(7):
        t = (i + 0.5) / 7
        rx = -para_ix + 16.0 + t * (2.0 * para_ix - 32.0)
        acc_roof.add_wedge_y(
            rx - 1.5, rx + 1.5,
            para_iy0 + 2.0, para_iy1 - 2.0,
            CEILING_Z + 2.5, ROOF_DECK_FRONT_Z + 1.8, ROOF_DECK_REAR_Z + 1.8,
            units_per_tile=64.0,
        )

    acc_wall.finalize()
    acc_trim.finalize()
    acc_roof.finalize()
    acc_floor.finalize()
    acc_band.finalize()


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # Build LOD0, render 2x2 verification sheet with preview textures, then export stripped GLB
    build_lod0(preview_manifest)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(PROP_DIR / "preview.png", panel_size=384, samples=16)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    # Build and export LOD1 (closed exterior shell, zero col_* nodes)
    build_lod1(preview_manifest)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
