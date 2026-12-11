#!/usr/bin/env python3
"""Blender Python build script for Iron Valley static prop: farmhouse.

Authentic WWII 2-storey enterable European stone-and-timber farmhouse matching
Kesselfeld and Hollow Farm in Iron Valley (id Tech 3 Z-up, 32u = 1 m, ground
at Z = 0, forward axis -Y, ridge along X, plinth sunk to Z = -24u).

Target dimensions: 624 x 432 x 465u above ground (plinth Z = -24..0u):
  - Outer masonry walls: 576 x 384u (X = -288..+288, Y = -192..+192, thickness 16u)
  - Roof eaves overhang: 24u all around -> X = -312..+312 (624u), Y = -216..+216 (432u)
  - Storeys: ground floor Z = 4..160u, upper plank floor Z = 144..160u (with stairwell),
             upper storey Z = 160..304u, 36-deg pitched gable roof ridge Z = 443.5u,
             offset stone chimney at (-200, +50) reaching Z = 465.0u.

Palette (concept art 01 / 09): rubble-stone ground storey (`town_wall/town_c38a`) with dressed
castle_c17 plinth + quoins, cream plaster upper storey (`egypt_walls_sd/stucco02`) with dark
oak Fachwerk (posts, sill/head rails, corner braces), and the shared original red clay-tile roof.

Interior (fightable): ground floor = front parlour (y < 40) | rear stair hall (y > 48) split by a
wall at y = 40..48 (doors x = -194..-106 and -4..84), east kitchen behind a wall at x = 96..104
(doors y = -124..-36 and 76..164) with a stone hearth (x 240..272, y 64..144). Upper floor =
three front bedrooms (walls y = 40..48, x = -120..-112, x = 88..96) off a rear landing, plus a
rear-east room behind x = 112..120 (door y = 68..156).

Usage:
    blender --background --python maps/ironvalley/props/farmhouse/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/farmhouse/textures.json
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
# Shared 100% original Iron Valley textures (pak0 has no red clay-tile roof).
SHARED_TEX = PROP_DIR.parent / "_shared" / "textures"

# ---------------------------------------------------------------------------
# Master architectural dimensions (id Tech 3 Z-up, 32u = 1 m)
# ---------------------------------------------------------------------------
HALF_X = 288.0          # Outer masonry X: -288 .. +288 (576u)
HALF_Y = 192.0          # Outer masonry Y: -192 .. +192 (384u)
WALL_T = 16.0           # Masonry wall thickness
OVERHANG = 24.0         # Roof eaves overhang on all 4 sides -> 624 x 432u

EAVE_X = HALF_X + OVERHANG   # 312.0
EAVE_Y = HALF_Y + OVERHANG   # 216.0

IX0 = -HALF_X + WALL_T       # -272.0
IX1 = HALF_X - WALL_T        # +272.0
IY0 = -HALF_Y + WALL_T       # -176.0
IY1 = HALF_Y - WALL_T        # +176.0

SINK_Z = -24.0          # Sunk plinth foundation underside
FLOOR0_Z = 4.0          # Ground floor plank surface (4u above Z=0 avoids terrain z-fighting)
SLAB_T = 16.0           # Upper floor slab thickness
FLOOR1_Z = 160.0        # Upper floor top surface (slab Z = 144 .. 160)
FLOOR1_BOT_Z = FLOOR1_Z - SLAB_T  # 144.0
WALL_TOP_Z = 304.0      # Wall top plate (upper storey clear height = 144u)
CEIL_BOT_Z = 296.0      # Attic ceiling underside

PITCH_DEG = 36.0
PITCH_RAD = math.radians(PITCH_DEG)
TAN_P = math.tan(PITCH_RAD)
SIN_P = math.sin(PITCH_RAD)
COS_P = math.cos(PITCH_RAD)

RIDGE_Z = WALL_TOP_Z + HALF_Y * TAN_P           # ~443.496u
EAVE_TOP_Z = WALL_TOP_Z - OVERHANG * TAN_P      # ~286.563u
ROOF_THICK = 10.0

# Chimney at (-200, +50), crown reaches exact 465.0u
CHIM_X = -200.0
CHIM_Y = 50.0
CHIM_HALF = 22.0        # 44 x 44u shaft
CHIM_TOP_Z = 465.0

# Door & window vertical openings
DOOR_W = 80.0
DOOR_Z0 = FLOOR0_Z          # 4.0
DOOR_Z1 = FLOOR0_Z + 112.0  # 116.0 (exact 112u clear height)

WIN_W = 64.0
WIN0_Z0 = FLOOR0_Z + 44.0   # 48.0
WIN0_Z1 = FLOOR0_Z + 112.0  # 116.0 (68u clear height)
WIN1_Z0 = FLOOR1_Z + 44.0   # 204.0
WIN1_Z1 = FLOOR1_Z + 112.0  # 272.0 (68u clear height)

# Exact facade openings matching props.rs & brief:
# Each entry: (u_min, u_max, z_min, z_max, is_door)
FRONT_OPENINGS = [
    (-180.0 - WIN_W * 0.5, -180.0 + WIN_W * 0.5, WIN0_Z0, WIN0_Z1, False),
    (-180.0 - WIN_W * 0.5, -180.0 + WIN_W * 0.5, WIN1_Z0, WIN1_Z1, False),
    (-60.0 - DOOR_W * 0.5, -60.0 + DOOR_W * 0.5, DOOR_Z0, DOOR_Z1, True),
    (-60.0 - WIN_W * 0.5, -60.0 + WIN_W * 0.5, WIN1_Z0, WIN1_Z1, False),
    (60.0 - WIN_W * 0.5, 60.0 + WIN_W * 0.5, WIN0_Z0, WIN0_Z1, False),
    (60.0 - WIN_W * 0.5, 60.0 + WIN_W * 0.5, WIN1_Z0, WIN1_Z1, False),
    (180.0 - DOOR_W * 0.5, 180.0 + DOOR_W * 0.5, DOOR_Z0, DOOR_Z1, True),
    (180.0 - WIN_W * 0.5, 180.0 + WIN_W * 0.5, WIN1_Z0, WIN1_Z1, False),
]

REAR_OPENINGS = [
    (40.0 - WIN_W * 0.5, 40.0 + WIN_W * 0.5, WIN0_Z0, WIN0_Z1, False),
    (40.0 - WIN_W * 0.5, 40.0 + WIN_W * 0.5, WIN1_Z0, WIN1_Z1, False),
    (190.0 - DOOR_W * 0.5, 190.0 + DOOR_W * 0.5, DOOR_Z0, DOOR_Z1, True),
    (190.0 - WIN_W * 0.5, 190.0 + WIN_W * 0.5, WIN1_Z0, WIN1_Z1, False),
]

SIDE_OPENINGS = [
    (-WIN_W * 0.5, WIN_W * 0.5, WIN0_Z0, WIN0_Z1, False),
    (-WIN_W * 0.5, WIN_W * 0.5, WIN1_Z0, WIN1_Z1, False),
]

# Interior wooden staircase along rear (+Y) wall (left half, away from rear bays)
STAIR_W = 72.0
STAIR_Y0 = IY1 - STAIR_W     # 104.0
STAIR_Y1 = IY1               # 176.0
STAIR_STEPS = 10
STAIR_RUN = 20.0             # 10 * 20 = 200u total run (slope ~38 deg, walkable)
STAIR_RISE = (FLOOR1_Z - FLOOR0_Z) / STAIR_STEPS  # 15.6u (<= 16u)
STAIR_X0 = -208.0            # Leaves 64u wide bottom landing from IX0 (-272)
STAIR_X1 = STAIR_X0 + STAIR_STEPS * STAIR_RUN     # -8.0 (16u clear of rear win at +8)
WELL_X0 = STAIR_X0 + 16.0    # -192.0 (generous standing headroom under upper slab)
WELL_X1 = STAIR_X1           # -8.0 (flush with top step)
WELL_Y0 = STAIR_Y0 - 4.0     # 100.0


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


class MaterialMeshAccumulator:
    """Accumulates procedural geometry into one BMesh per material to keep render_primitives minimal."""

    def __init__(self, name: str, material: bpy.types.Material) -> None:
        self.name = name
        self.material = material
        self.bm = bmesh.new()
        self.uv_layer = self.bm.loops.layers.uv.verify()

    def _apply_box_uv(
        self,
        faces: list[bmesh.types.BMFace],
        *,
        units_per_tile: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        rot90: bool = False,
        uv_scale: tuple[float, float] = (1.0, 1.0),
    ) -> None:
        inv = 1.0 / max(1e-4, float(units_per_tile))
        ou, ov = uv_offset
        su, sv = uv_scale
        for face in faces:
            face.normal_update()
            n = face.normal
            ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
            for loop in face.loops:
                co = loop.vert.co
                if az >= ax and az >= ay:
                    u, v = co.x * inv, co.y * inv
                elif ax >= ay:
                    u, v = co.y * inv, co.z * inv
                else:
                    u, v = co.x * inv, co.z * inv
                if rot90:
                    u, v = v, u
                loop[self.uv_layer].uv = (u * su + ou, v * sv + ov)

    def _merge_temp(
        self,
        tmp: bmesh.BMesh,
        *,
        units_per_tile: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        rot90: bool = False,
        uv_scale: tuple[float, float] = (1.0, 1.0),
        custom_uv_fn=None,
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
        if custom_uv_fn is not None:
            custom_uv_fn(new_faces, self.uv_layer)
        else:
            self._apply_box_uv(
                new_faces,
                units_per_tile=units_per_tile,
                uv_offset=uv_offset,
                rot90=rot90,
                uv_scale=uv_scale,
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
        uv_scale: tuple[float, float] = (1.0, 1.0),
        rotation_deg: Sequence[float] = (0.0, 0.0, 0.0),
    ) -> None:
        sx = abs(x1 - x0)
        sy = abs(y1 - y0)
        sz = abs(z1 - z0)
        if sx < 1e-3 or sy < 1e-3 or sz < 1e-3:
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
        self._merge_temp(
            tmp,
            units_per_tile=units_per_tile,
            uv_offset=uv_offset,
            rot90=rot90,
            uv_scale=uv_scale,
        )

    def add_oriented_box(
        self,
        center: Sequence[float],
        size: Sequence[float],
        rot_mat_3x3: Matrix,
        *,
        bevel_width: float = 0.0,
        units_per_tile: float = 128.0,
        custom_uv_fn=None,
        rot90: bool = False,
    ) -> None:
        tmp = bmesh.new()
        bmesh.ops.create_cube(tmp, size=1.0)
        bmesh.ops.transform(
            tmp,
            matrix=Matrix.Diagonal((float(size[0]), float(size[1]), float(size[2]), 1.0)),
            verts=tmp.verts,
        )
        if bevel_width > 0.0:
            bmesh.ops.bevel(
                tmp,
                geom=list(tmp.edges),
                offset=float(bevel_width),
                segments=1,
                affect="EDGES",
                clamp_overlap=True,
            )
        xf = Matrix.Translation(Vector(center)) @ rot_mat_3x3.to_4x4()
        bmesh.ops.transform(tmp, matrix=xf, verts=tmp.verts)
        self._merge_temp(tmp, units_per_tile=units_per_tile, custom_uv_fn=custom_uv_fn, rot90=rot90)

    def add_prism(
        self,
        verts_3d: Sequence[Sequence[float]],
        faces_idx: Sequence[Sequence[int]],
        *,
        units_per_tile: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        rot90: bool = False,
        uv_scale: tuple[float, float] = (1.0, 1.0),
        custom_uv_fn=None,
    ) -> None:
        tmp = bmesh.new()
        bverts = [tmp.verts.new((float(v[0]), float(v[1]), float(v[2]))) for v in verts_3d]
        tmp.verts.ensure_lookup_table()
        for fidx in faces_idx:
            tmp.faces.new([bverts[i] for i in fidx])
        self._merge_temp(
            tmp,
            units_per_tile=units_per_tile,
            uv_offset=uv_offset,
            rot90=rot90,
            uv_scale=uv_scale,
            custom_uv_fn=custom_uv_fn,
        )

    def finalize(self) -> bpy.types.Object:
        bmesh.ops.recalc_face_normals(self.bm, faces=self.bm.faces)
        mesh = bpy.data.meshes.new(self.name)
        self.bm.to_mesh(mesh)
        self.bm.free()
        obj = bpy.data.objects.new(self.name, mesh)
        bpy.context.scene.collection.objects.link(obj)
        obj.data.materials.append(self.material)
        return obj


def make_materials(
    preview_manifest: dict[str, dict], *, lod1: bool = False
) -> dict[str, bpy.types.Material]:
    return {
        "plaster": prop_lib.make_vfs_material(
            "textures/egypt_walls_sd/stucco02",
            fallback_srgb=(0.5579, 0.5082, 0.4503),
            roughness=0.92,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        "stone_wall": prop_lib.make_vfs_material(
            "textures/town_wall/town_c38a",
            fallback_srgb=(0.224, 0.2132, 0.1927),
            roughness=0.92,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        "stone_trim": prop_lib.make_vfs_material(
            "textures/castle_wall/castle_c17",
            fallback_srgb=(0.3113, 0.3117, 0.2991),
            roughness=0.90,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        "roof_tile": prop_lib.make_original_material(
            "iv_clay_roof",
            SHARED_TEX / "clay_roof_albedo.jpg",
            normal_path=None if lod1 else SHARED_TEX / "clay_roof_n.jpg",
            roughness=0.82,
        ),
        "timber_frame": prop_lib.make_vfs_material(
            "textures/town_wood/wood_c01",
            fallback_srgb=(0.1924, 0.1764, 0.1767),
            roughness=0.88,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        "wood_plank": prop_lib.make_vfs_material(
            "textures/wood/wood_m02",
            fallback_srgb=(0.1927, 0.1549, 0.1237),
            roughness=0.87,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
    }


def wall_box_coords(
    along_x: bool, u0: float, u1: float, t0: float, t1: float, z0: float, z1: float
) -> tuple[float, float, float, float, float, float]:
    if along_x:
        return (min(u0, u1), max(u0, u1), min(t0, t1), max(t0, t1), min(z0, z1), max(z0, z1))
    return (min(t0, t1), max(t0, t1), min(u0, u1), max(u0, u1), min(z0, z1), max(z0, z1))


# Masonry (rubble stone) below the belt beam, cream plaster above it.
STOREY_SPLIT_Z = 0.5 * (FLOOR1_BOT_Z + FLOOR1_Z)  # 152.0, hidden behind the proud belt beam


def add_storey_wall_box(
    acc: dict[str, MaterialMeshAccumulator],
    x0: float, x1: float, y0: float, y1: float, zb: float, zt: float,
) -> None:
    if zb < STOREY_SPLIT_Z:
        acc["stone_wall"].add_box(x0, x1, y0, y1, zb, min(zt, STOREY_SPLIT_Z), units_per_tile=128.0)
    if zt > STOREY_SPLIT_Z:
        acc["plaster"].add_box(x0, x1, y0, y1, max(zb, STOREY_SPLIT_Z), zt, units_per_tile=128.0)


def add_wall_with_openings(
    acc: dict[str, MaterialMeshAccumulator],
    *,
    wall_name: str,
    along_x: bool,
    out_sign: float,
    u_span: tuple[float, float],
    t_span: tuple[float, float],
    z_span: tuple[float, float],
    openings: Sequence[tuple[float, float, float, float, bool]],
    lod1: bool,
    col_counter: list[int],
) -> None:
    """Build masonry wall segments around openings (solid + col_* in LOD0, closed shell in LOD1),
    plus projecting stone sills, timber lintels, door/window jamb frames, and entrance steps.
    """
    u0, u1 = u_span
    t0, t1 = t_span
    z0, z1 = z_span

    # 1. Masonry wall blocks (solid convex slabs)
    # In LOD0, widen vertical cutouts by 2u above lintels and 2u below sills/door thresholds
    # so projecting timber lintels and stone sills/thresholds never share coplanar faces with masonry.
    active_holes = [] if lod1 else list(openings)
    cuts = [u0, u1]
    for ou0, ou1, _, _, _ in active_holes:
        cuts.append(max(u0, min(u1, ou0)))
        cuts.append(max(u0, min(u1, ou1)))
    cuts.sort()
    uniq_cuts: list[float] = []
    for c in cuts:
        if not uniq_cuts or abs(c - uniq_cuts[-1]) >= 0.5:
            uniq_cuts.append(c)

    for a, b in zip(uniq_cuts[:-1], uniq_cuts[1:]):
        mid = 0.5 * (a + b)
        covering_col = sorted(
            (max(z0, oz0), min(z1, oz1))
            for ou0, ou1, oz0, oz1, _ in active_holes
            if ou0 <= mid <= ou1
        )
        covering_vis = sorted(
            (z0 if is_door else max(z0, oz0 - 2.0), min(z1, oz1 + 2.0))
            for ou0, ou1, oz0, oz1, is_door in active_holes
            if ou0 <= mid <= ou1
        )
        # Visual masonry blocks (recessed 2u behind lintels/sills/thresholds)
        cur_z = z0
        for oz0, oz1 in covering_vis:
            if oz0 - cur_z >= 0.5:
                x0, x1, y0, y1, zb, zt = wall_box_coords(along_x, a, b, t0, t1, cur_z, oz0)
                add_storey_wall_box(acc, x0, x1, y0, y1, zb, zt)
            cur_z = max(cur_z, oz1)
        if z1 - cur_z >= 0.5:
            x0, x1, y0, y1, zb, zt = wall_box_coords(along_x, a, b, t0, t1, cur_z, z1)
            add_storey_wall_box(acc, x0, x1, y0, y1, zb, zt)

        # Collision boxes matching exact gameplay openings
        if not lod1:
            cur_z = z0
            for oz0, oz1 in covering_col:
                if oz0 - cur_z >= 0.5:
                    x0, x1, y0, y1, zb, zt = wall_box_coords(along_x, a, b, t0, t1, cur_z, oz0)
                    col_counter[0] += 1
                    prop_lib.add_col_box(
                        f"{wall_name}_{col_counter[0]:02d}",
                        ((x0 + x1) * 0.5, (y0 + y1) * 0.5, (zb + zt) * 0.5),
                        (x1 - x0, y1 - y0, zt - zb),
                        surface="",
                    )
                cur_z = max(cur_z, oz1)
            if z1 - cur_z >= 0.5:
                x0, x1, y0, y1, zb, zt = wall_box_coords(along_x, a, b, t0, t1, cur_z, z1)
                col_counter[0] += 1
                prop_lib.add_col_box(
                    f"{wall_name}_{col_counter[0]:02d}",
                    ((x0 + x1) * 0.5, (y0 + y1) * 0.5, (zb + zt) * 0.5),
                    (x1 - x0, y1 - y0, zt - zb),
                    surface="",
                )

    # 2. Architectural opening trim (lintels, stone sills, jamb frames, door steps)
    # Outer wall plane coordinate along thickness axis:
    t_out = t0 if out_sign < 0.0 else t1
    t_in = t1 if out_sign < 0.0 else t0
    # wood_c01 grain is vertical (V); rotate 90 deg for horizontal lintels/headers
    for idx, (ou0, ou1, oz0, oz1, is_door) in enumerate(openings):
        if lod1:
            # Closed exterior facade relief for distant silhouette readability
            lint_t0 = t_out
            lint_t1 = t_out + out_sign * 3.5
            x0, x1, y0, y1, zb, zt = wall_box_coords(
                along_x, ou0 - 8.0, ou1 + 8.0, lint_t0, lint_t1, oz1, oz1 + 10.0
            )
            acc["timber_frame"].add_box(x0, x1, y0, y1, zb, zt, units_per_tile=96.0, rot90=True)
            # Dark recessed panel plate just proud of closed wall to keep window/door rhythm at distance
            pan_t0 = t_out
            pan_t1 = t_out + out_sign * 1.5
            x0, x1, y0, y1, zb, zt = wall_box_coords(
                along_x, ou0 + 2.0, ou1 - 2.0, pan_t0, pan_t1, oz0, oz1
            )
            acc["timber_frame"].add_box(x0, x1, y0, y1, zb, zt, units_per_tile=96.0)
            if not is_door:
                sill_t0 = t_out
                sill_t1 = t_out + out_sign * 5.0
                x0, x1, y0, y1, zb, zt = wall_box_coords(
                    along_x, ou0 - 5.0, ou1 + 5.0, sill_t0, sill_t1, oz0 - 7.0, oz0
                )
                acc["stone_trim"].add_box(x0, x1, y0, y1, zb, zt, units_per_tile=96.0)
            continue

        # LOD0 rich detail
        # Heavy oak timber lintel beam above opening (protrudes 4.5u outside, 2u inside)
        lt0 = t_out + out_sign * 4.5
        lt1 = t_in - out_sign * 2.0
        ext = 11.0 if is_door else 9.0
        lh = 11.0 if is_door else 10.0
        x0, x1, y0, y1, zb, zt = wall_box_coords(
            along_x, ou0 - ext, ou1 + ext, lt0, lt1, oz1, oz1 + lh
        )
        acc["timber_frame"].add_box(
            x0, x1, y0, y1, zb, zt, units_per_tile=96.0, rot90=True
        )

        # Recessed timber perimeter casing inside the wall reveal (leaves full sightline/doorway clear)
        frame_t = 3.5
        rev_t0 = t_out - out_sign * 2.5
        rev_t1 = t_in + out_sign * 2.5
        # Left & right vertical jambs (vertical wood grain)
        for ja, jb in ((ou0, ou0 + frame_t), (ou1 - frame_t, ou1)):
            x0, x1, y0, y1, zb, zt = wall_box_coords(along_x, ja, jb, rev_t0, rev_t1, oz0, oz1)
            acc["timber_frame"].add_box(x0, x1, y0, y1, zb, zt, units_per_tile=96.0)
        # Top head casing (horizontal wood grain)
        x0, x1, y0, y1, zb, zt = wall_box_coords(
            along_x, ou0 + frame_t, ou1 - frame_t, rev_t0, rev_t1, oz1 - frame_t, oz1
        )
        acc["timber_frame"].add_box(x0, x1, y0, y1, zb, zt, units_per_tile=96.0, rot90=True)

        if is_door:
            # Dressed stone threshold sill & entry step outside doorway (Z = -23.5..4, 14u deep)
            # Split cleanly into exterior apron (proud of t_out) and doorway threshold (between ou0..ou1)
            # so side wings never share t_in coplanarly with adjacent interior wall piers.
            step_t0 = t_out + out_sign * 14.0
            x0, x1, y0, y1, zb, zt = wall_box_coords(
                along_x, ou0 - 6.0, ou1 + 6.0, step_t0, t_out, SINK_Z + 0.5, FLOOR0_Z
            )
            acc["stone_trim"].add_box(
                x0, x1, y0, y1, zb, zt, units_per_tile=96.0
            )
            x0, x1, y0, y1, zb, zt = wall_box_coords(
                along_x, ou0, ou1, t_out, t_in, SINK_Z + 0.5, FLOOR0_Z
            )
            acc["stone_trim"].add_box(
                x0, x1, y0, y1, zb, zt, units_per_tile=96.0
            )
            # Lower front lip step extending slightly further (top at Z=2.6 avoids Z=0 terrain z-fighting)
            lip_t0 = t_out + out_sign * 21.0
            x0, x1, y0, y1, zb, zt = wall_box_coords(
                along_x, ou0 - 4.0, ou1 + 4.0, lip_t0, step_t0, SINK_Z + 0.5, 2.6
            )
            acc["stone_trim"].add_box(
                x0, x1, y0, y1, zb, zt, units_per_tile=96.0
            )
            # Collision box for threshold step (smooth 4u rise into doorway)
            cx0, cx1, cy0, cy1, cz0, cz1 = wall_box_coords(
                along_x, ou0 - 6.0, ou1 + 6.0, step_t0, t_out, SINK_Z, FLOOR0_Z
            )
            prop_lib.add_col_box(
                f"step_{wall_name}_{idx}",
                ((cx0 + cx1) * 0.5, (cy0 + cy1) * 0.5, (cz0 + cz1) * 0.5),
                (cx1 - cx0, cy1 - cy0, cz1 - cz0),
                surface="",
            )
            # Side dressed stone door jamb blocks flanking exterior opening (strictly proud of t_out)
            for side_u in (ou0 - 6.0, ou1):
                for kz in range(3):
                    jz0 = DOOR_Z0 + kz * 36.0 + 4.0
                    jz1 = min(DOOR_Z1 - 2.0, jz0 + 20.0)
                    jt0 = t_out + out_sign * 2.5
                    jt1 = t_out
                    x0, x1, y0, y1, zb, zt = wall_box_coords(
                        along_x, side_u, side_u + 6.0, jt0, jt1, jz0, jz1
                    )
                    acc["stone_trim"].add_box(
                        x0, x1, y0, y1, zb, zt, units_per_tile=96.0
                    )
        else:
            # Bottom window frame sill bar (horizontal wood grain)
            x0, x1, y0, y1, zb, zt = wall_box_coords(
                along_x, ou0 + frame_t, ou1 - frame_t, rev_t0, rev_t1, oz0, oz0 + frame_t
            )
            acc["timber_frame"].add_box(x0, x1, y0, y1, zb, zt, units_per_tile=96.0, rot90=True)
            # Slender upper transom bar near window top (keeps 52u clear lower opening for shots)
            trans_z0 = oz1 - 15.0
            trans_z1 = oz1 - 12.5
            mid_t0 = 0.5 * (t0 + t1) - 1.5
            mid_t1 = 0.5 * (t0 + t1) + 1.5
            x0, x1, y0, y1, zb, zt = wall_box_coords(
                along_x, ou0 + frame_t, ou1 - frame_t, mid_t0, mid_t1, trans_z0, trans_z1
            )
            acc["timber_frame"].add_box(x0, x1, y0, y1, zb, zt, units_per_tile=96.0, rot90=True)
            # Slender top-pane center stile above transom only
            u_mid = 0.5 * (ou0 + ou1)
            x0, x1, y0, y1, zb, zt = wall_box_coords(
                along_x, u_mid - 1.25, u_mid + 1.25, mid_t0, mid_t1, trans_z1, oz1 - frame_t
            )
            acc["timber_frame"].add_box(x0, x1, y0, y1, zb, zt, units_per_tile=96.0)
            # Heavy dressed stone projecting window sill
            st0 = t_out + out_sign * 6.0
            st1 = t_in - out_sign * 2.0
            x0, x1, y0, y1, zb, zt = wall_box_coords(
                along_x, ou0 - 6.0, ou1 + 6.0, st0, st1, oz0 - 8.0, oz0
            )
            acc["stone_trim"].add_box(
                x0, x1, y0, y1, zb, zt, units_per_tile=96.0
            )
            # Subtle exterior dressed stone side cheek blocks flanking window (strictly proud of t_out)
            # (ground storey only: upper-storey windows sit in the Fachwerk frame)
            for side_u in (ou0 - 5.0, ou1) if oz0 < FLOOR1_Z else ():
                jt0 = t_out + out_sign * 2.0
                jt1 = t_out
                x0, x1, y0, y1, zb, zt = wall_box_coords(
                    along_x, side_u, side_u + 5.0, jt0, jt1, oz0 + 2.0, oz1 - 2.0
                )
                acc["stone_trim"].add_box(
                    x0, x1, y0, y1, zb, zt, units_per_tile=96.0
                )


def add_plinth_and_quoins(acc: dict[str, MaterialMeshAccumulator], *, lod1: bool) -> None:
    """Dressed stone foundation plinth band (interrupted at doorways) + corner stone quoins.
    All corner joints are cleanly abutted with zero coplanar overlap.
    """
    pz0 = SINK_Z + 0.5
    pz1 = 26.0
    proj = 4.0

    # Front (-Y) plinth segments between doorways at x=-60 ([-100,-20]) and x=+180 ([140,220])
    front_segs = [(-HALF_X - proj, -106.0), (-14.0, 134.0), (226.0, HALF_X + proj)]
    for x0, x1 in front_segs:
        acc["stone_trim"].add_box(
            x0, x1, -HALF_Y - proj, -HALF_Y, pz0, pz1, units_per_tile=96.0
        )
        if not lod1:
            c_x0 = x0 - (1.0 if x0 < -HALF_X else 0.0)
            c_x1 = x1 + (1.0 if x1 > HALF_X else 0.0)
            acc["stone_trim"].add_box(
                c_x0, c_x1, -HALF_Y - proj - 1.0, -HALF_Y, pz1, pz1 + 3.0,
                units_per_tile=96.0
            )

    # Rear (+Y) plinth segments around doorway at x=+190 ([150,230])
    rear_segs = [(-HALF_X - proj, 144.0), (236.0, HALF_X + proj)]
    for x0, x1 in rear_segs:
        acc["stone_trim"].add_box(
            x0, x1, HALF_Y, HALF_Y + proj, pz0, pz1, units_per_tile=96.0
        )
        if not lod1:
            c_x0 = x0 - (1.0 if x0 < -HALF_X else 0.0)
            c_x1 = x1 + (1.0 if x1 > HALF_X else 0.0)
            acc["stone_trim"].add_box(
                c_x0, c_x1, HALF_Y, HALF_Y + proj + 1.0, pz1, pz1 + 3.0,
                units_per_tile=96.0
            )

    # Left (-X) & Right (+X) plinth bands cleanly abutted between front & rear plinth faces
    for sx in (-1.0, 1.0):
        x0 = sx * HALF_X - (proj if sx < 0 else 0.0)
        x1 = sx * HALF_X + (0.0 if sx < 0 else proj)
        acc["stone_trim"].add_box(
            x0, x1, -HALF_Y, HALF_Y, pz0, pz1, units_per_tile=96.0
        )
        if not lod1:
            cx0 = sx * HALF_X - (proj + 1.0 if sx < 0 else 0.0)
            cx1 = sx * HALF_X + (0.0 if sx < 0 else proj + 1.0)
            acc["stone_trim"].add_box(
                cx0, cx1, -HALF_Y, HALF_Y, pz1, pz1 + 3.0,
                units_per_tile=96.0
            )

    # Corner stone quoins (alternating long/short dressed blocks matching reference.png)
    if lod1:
        # Simplified continuous corner stone pilasters for LOD1
        for sx in (-1.0, 1.0):
            for sy in (-1.0, 1.0):
                qx0 = sx * HALF_X - (3.0 if sx < 0 else 18.0)
                qx1 = sx * HALF_X + (18.0 if sx < 0 else 3.0)
                qy0 = sy * HALF_Y - (3.0 if sy < 0 else 18.0)
                qy1 = sy * HALF_Y + (18.0 if sy < 0 else 3.0)
                acc["stone_trim"].add_box(qx0, qx1, qy0, qy1, pz1, FLOOR1_BOT_Z, units_per_tile=96.0)
        return

    q_proj = 3.5
    # Two vertical runs separated by the timber belt beam (Z = 144..160)
    runs = [
        (29.0, FLOOR1_BOT_Z - 0.5, 5),           # Ground storey: 5 courses (~22.9u each)
    ]
    for z_start, z_end, n_courses in runs:
        ch = (z_end - z_start) / n_courses
        for i in range(n_courses):
            cz0 = z_start + i * ch + 0.8
            cz1 = z_start + (i + 1) * ch - 0.8
            # Alternate long along X vs long along Y
            lx = 26.0 if (i % 2 == 0) else 15.0
            ly = 15.0 if (i % 2 == 0) else 26.0
            for sx in (-1.0, 1.0):
                for sy in (-1.0, 1.0):
                    # X-leg covers the corner + X face; Y-leg abuts cleanly at y = ±(HALF_Y - 2.0)
                    if sx < 0:
                        x0, x1 = -HALF_X - q_proj, -HALF_X + lx
                        yx0, yx1 = -HALF_X - q_proj, -HALF_X + 2.0
                    else:
                        x0, x1 = HALF_X - lx, HALF_X + q_proj
                        yx0, yx1 = HALF_X - 2.0, HALF_X + q_proj
                    if sy < 0:
                        y0, y1 = -HALF_Y - q_proj, -HALF_Y + 2.0
                        yy0, yy1 = -HALF_Y + 2.0, -HALF_Y + ly
                    else:
                        y0, y1 = HALF_Y - 2.0, HALF_Y + q_proj
                        yy0, yy1 = HALF_Y - ly, HALF_Y - 2.0
                    acc["stone_trim"].add_box(x0, x1, y0, y1, cz0, cz1, units_per_tile=96.0)
                    acc["stone_trim"].add_box(yx0, yx1, yy0, yy1, cz0, cz1, units_per_tile=96.0)


def add_timber_belt_and_plates(acc: dict[str, MaterialMeshAccumulator], *, lod1: bool) -> None:
    """Horizontal dark oak timber belt beam between storeys + eaves wall plates & gable tie beams.
    Corner joints cleanly abutted outside outer wall planes with zero coplanar overlap.
    """
    bp = 4.5  # Belt beam proud projection
    ep = 3.0  # Eaves wall plate projection

    # Front & rear full-span horizontal belt beams (Z = 144 .. 160) & eaves plates (Z = 294 .. 304)
    for sy in (-1.0, 1.0):
        y0 = sy * HALF_Y - (bp if sy < 0 else 0.0)
        y1 = sy * HALF_Y + (0.0 if sy < 0 else bp)
        acc["timber_frame"].add_box(
            -HALF_X - bp, HALF_X + bp, y0, y1, FLOOR1_BOT_Z, FLOOR1_Z,
            units_per_tile=96.0, rot90=True
        )
        ey0 = sy * HALF_Y - (ep if sy < 0 else 0.0)
        ey1 = sy * HALF_Y + (0.0 if sy < 0 else ep)
        acc["timber_frame"].add_box(
            -HALF_X - ep, HALF_X + ep, ey0, ey1, WALL_TOP_Z - 10.0, WALL_TOP_Z,
            units_per_tile=96.0, rot90=True
        )

    # Left & right horizontal belt beams + gable base tie beams cleanly abutted between front & rear
    gp = 4.0
    for sx in (-1.0, 1.0):
        x0 = sx * HALF_X - (bp if sx < 0 else 0.0)
        x1 = sx * HALF_X + (0.0 if sx < 0 else bp)
        acc["timber_frame"].add_box(
            x0, x1, -HALF_Y, HALF_Y, FLOOR1_BOT_Z, FLOOR1_Z,
            units_per_tile=96.0, rot90=True
        )
        gx0 = sx * HALF_X - (gp if sx < 0 else 0.0)
        gx1 = sx * HALF_X + (0.0 if sx < 0 else gp)
        acc["timber_frame"].add_box(
            gx0, gx1, -HALF_Y, HALF_Y, WALL_TOP_Z - 10.0, WALL_TOP_Z + 2.0,
            units_per_tile=96.0, rot90=True
        )


def add_interior_floors_and_stairs(acc: dict[str, MaterialMeshAccumulator]) -> None:
    """LOD0 enterable interior: ground plank floor, upper floor with stairwell hole,
    exposed ceiling joists, walkable wooden staircase with stringers & stairwell guard rail.
    """
    # 1. Ground floor plank slab (Z = -23.5 .. 4) + collision box
    acc["wood_plank"].add_box(IX0, IX1, IY0, IY1, SINK_Z + 0.5, FLOOR0_Z, units_per_tile=128.0)
    prop_lib.add_col_box(
        "floor_ground",
        (0.0, 0.0, 0.5 * (SINK_Z + FLOOR0_Z)),
        (IX1 - IX0, IY1 - IY0, FLOOR0_Z - SINK_Z),
        surface="wood",
    )

    # 2. Upper plank floor around stairwell opening (X = WELL_X0..WELL_X1, Y = WELL_Y0..IY1)
    upper_slabs = [
        ("floor_upper_south", IX0, IX1, IY0, WELL_Y0),
        ("floor_upper_nw", IX0, WELL_X0, WELL_Y0, IY1),
        ("floor_upper_ne", WELL_X1, IX1, WELL_Y0, IY1),
    ]
    for label, x0, x1, y0, y1 in upper_slabs:
        acc["wood_plank"].add_box(x0, x1, y0, y1, FLOOR1_BOT_Z, FLOOR1_Z, units_per_tile=128.0)
        prop_lib.add_col_box(
            label,
            (0.5 * (x0 + x1), 0.5 * (y0 + y1), 0.5 * (FLOOR1_BOT_Z + FLOOR1_Z)),
            (x1 - x0, y1 - y0, SLAB_T),
            surface="wood",
        )

    # Timber stairwell opening rim fascia trim (lines inner edge of stairwell opening, flush at FLOOR1_Z)
    acc["timber_frame"].add_box(
        WELL_X0, WELL_X1, WELL_Y0, WELL_Y0 + 3.0, FLOOR1_BOT_Z - 1.0, FLOOR1_Z,
        units_per_tile=96.0, rot90=True
    )
    acc["timber_frame"].add_box(
        WELL_X0, WELL_X0 + 3.0, WELL_Y0 + 3.0, IY1, FLOOR1_BOT_Z - 1.0, FLOOR1_Z,
        units_per_tile=96.0, rot90=True
    )

    # 3. Exposed dark oak interior ceiling joists (ground ceiling & attic ceiling)
    for bx in (-220.0, -132.0, -44.0, 44.0, 132.0, 220.0):
        # Upper ceiling joists (full span)
        acc["timber_frame"].add_box(
            bx - 5.0, bx + 5.0, IY0, IY1, CEIL_BOT_Z - 9.0, CEIL_BOT_Z,
            units_per_tile=96.0, rot90=True
        )
        # Ground ceiling joists (stop short of stairwell hole)
        jy1 = WELL_Y0 if (WELL_X0 - 6.0 <= bx <= WELL_X1 + 6.0) else IY1
        acc["timber_frame"].add_box(
            bx - 5.0, bx + 5.0, IY0, jy1, FLOOR1_BOT_Z - 9.0, FLOOR1_BOT_Z,
            units_per_tile=96.0, rot90=True
        )

    # Attic plank ceiling deck (Z = 296 .. 304)
    acc["wood_plank"].add_box(IX0, IX1, IY0, IY1, CEIL_BOT_Z, WALL_TOP_Z, units_per_tile=128.0)

    # 4. Walkable interior wooden staircase (10 steps, rise = 15.6u <= 16u, run = 20.0u)
    for i in range(STAIR_STEPS):
        sx0 = STAIR_X0 + i * STAIR_RUN
        sx1 = sx0 + STAIR_RUN
        sz_top = FLOOR0_Z + (i + 1) * STAIR_RISE
        sz_riser_bot = FLOOR0_Z + i * STAIR_RISE
        # Solid timber riser block down to the floor (matches the solid col_wood_stairs ramp hull)
        acc["wood_plank"].add_box(
            sx0 + 1.5, sx1, STAIR_Y0 + 3.0, STAIR_Y1 - 3.0, FLOOR0_Z, sz_top - 3.2,
            units_per_tile=96.0
        )
        # Projecting plank tread with crisp 1.5u bullnose overhang (top tread stops flush at WELL_X1)
        tread_x1 = sx1 if i == STAIR_STEPS - 1 else sx1 + 0.5
        acc["wood_plank"].add_box(
            sx0, tread_x1, STAIR_Y0 + 2.0, STAIR_Y1 - 2.0, sz_top - 3.2, sz_top,
            units_per_tile=96.0
        )

    # Twin sloped timber stair stringers flanking the steps
    dx = STAIR_X1 - STAIR_X0
    dz = FLOOR1_Z - FLOOR0_Z
    slope_len = math.hypot(dx, dz)
    slope_ang = math.atan2(dz, dx)
    rot_y = Euler((0.0, -slope_ang, 0.0), "XYZ").to_matrix()
    mid_x = 0.5 * (STAIR_X0 + STAIR_X1)
    mid_z = 0.5 * (FLOOR0_Z + FLOOR1_Z) + 2.0
    for sy_center in (STAIR_Y0 + 2.0, STAIR_Y1 - 2.6):
        acc["timber_frame"].add_oriented_box(
            (mid_x, sy_center, mid_z),
            (slope_len + 8.0, 4.0, 14.0),
            rot_y,
            units_per_tile=96.0,
            rot90=True,
        )

    # Staircase underside support post near top (inset from STAIR_X1 so zero overlap with top riser)
    acc["timber_frame"].add_box(
        STAIR_X1 - 10.0, STAIR_X1 - 2.0, STAIR_Y0, STAIR_Y0 + 8.0, FLOOR0_Z, FLOOR1_BOT_Z,
        units_per_tile=96.0
    )

    # Walkable smooth convex stair ramp collision hull (`col_wood_stairs`)
    # Profile in X-Z: smooth ramp slope ~36 deg (normal.z = 0.809 >= 0.7 walkable in bg_pmove)
    ramp_profile = [
        (STAIR_X0, FLOOR0_Z),
        (STAIR_X0, FLOOR0_Z + 12.0),
        (STAIR_X1 - STAIR_RUN, FLOOR1_Z),
        (STAIR_X1, FLOOR1_Z),
        (STAIR_X1, FLOOR0_Z),
    ]
    ramp_pts = [(px, py, pz) for py in (STAIR_Y0, STAIR_Y1) for px, pz in ramp_profile]
    prop_lib.add_col_hull("stairs", ramp_pts, surface="wood")

    # 5. Upper-floor stairwell timber guard balustrade (south & west open edges)
    rail_h = 36.0
    # Corner & intermediate newel posts
    newels = (
        (WELL_X0, WELL_Y0),
        (WELL_X1, WELL_Y0),
        (0.5 * (WELL_X0 + WELL_X1), WELL_Y0),
        (WELL_X0, IY1 - 3.0),
    )
    for px, py in newels:
        acc["timber_frame"].add_box(
            px - 3.0, px + 3.0, py - 3.0, py + 3.0, FLOOR1_Z, FLOOR1_Z + rail_h + 3.0,
            units_per_tile=96.0
        )
    # South handrail + mid-rail (cleanly abutted between newel posts)
    acc["timber_frame"].add_box(
        WELL_X0 + 3.0, WELL_X1 - 3.0, WELL_Y0 - 2.5, WELL_Y0 + 2.5, FLOOR1_Z + rail_h - 3.0, FLOOR1_Z + rail_h + 1.0,
        units_per_tile=96.0, rot90=True
    )
    acc["timber_frame"].add_box(
        WELL_X0 + 3.0, WELL_X1 - 3.0, WELL_Y0 - 1.5, WELL_Y0 + 1.5, FLOOR1_Z + 16.0, FLOOR1_Z + 20.0,
        units_per_tile=96.0, rot90=True
    )
    # West handrail + mid-rail (cleanly abutted between newel posts)
    acc["timber_frame"].add_box(
        WELL_X0 - 2.5, WELL_X0 + 2.5, WELL_Y0 + 3.0, IY1 - 6.0, FLOOR1_Z + rail_h - 3.0, FLOOR1_Z + rail_h + 1.0,
        units_per_tile=96.0, rot90=True
    )
    acc["timber_frame"].add_box(
        WELL_X0 - 1.5, WELL_X0 + 1.5, WELL_Y0 + 3.0, IY1 - 6.0, FLOOR1_Z + 16.0, FLOOR1_Z + 20.0,
        units_per_tile=96.0, rot90=True
    )
    # Balustrade collision guards (prevent walking sideways into stairwell drop). The open
    # balustrade is mostly air, so the full-height guards only block movement (col_clip_*);
    # thin solid boxes hug the newel posts, handrails and mid-rails for bullets / sight.
    prop_lib.add_col_box(
        "rail_south",
        (0.5 * (WELL_X0 + WELL_X1), WELL_Y0, FLOOR1_Z + rail_h * 0.5),
        (WELL_X1 - WELL_X0, 5.0, rail_h),
        surface="wood",
        clip=True,
    )
    prop_lib.add_col_box(
        "rail_west",
        (WELL_X0, 0.5 * (WELL_Y0 + IY1), FLOOR1_Z + rail_h * 0.5),
        (5.0, IY1 - WELL_Y0, rail_h),
        surface="wood",
        clip=True,
    )

    def col_minmax(label: str, x0: float, x1: float, y0: float, y1: float, z0: float, z1: float) -> None:
        prop_lib.add_col_box(
            label, (0.5 * (x0 + x1), 0.5 * (y0 + y1), 0.5 * (z0 + z1)), (x1 - x0, y1 - y0, z1 - z0), surface="wood"
        )

    for i, (px, py) in enumerate(newels):
        col_minmax(f"rail_newel{i}", px - 3.0, px + 3.0, py - 3.0, py + 3.0, FLOOR1_Z, FLOOR1_Z + rail_h + 3.0)
    hz0, hz1 = FLOOR1_Z + rail_h - 3.0, FLOOR1_Z + rail_h + 1.0
    mz0, mz1 = FLOOR1_Z + 16.0, FLOOR1_Z + 20.0
    col_minmax("rail_south_hand", WELL_X0 + 3.0, WELL_X1 - 3.0, WELL_Y0 - 2.5, WELL_Y0 + 2.5, hz0, hz1)
    col_minmax("rail_south_mid", WELL_X0 + 3.0, WELL_X1 - 3.0, WELL_Y0 - 1.5, WELL_Y0 + 1.5, mz0, mz1)
    col_minmax("rail_west_hand", WELL_X0 - 2.5, WELL_X0 + 2.5, WELL_Y0 + 3.0, IY1 - 6.0, hz0, hz1)
    col_minmax("rail_west_mid", WELL_X0 - 1.5, WELL_X0 + 1.5, WELL_Y0 + 3.0, IY1 - 6.0, mz0, mz1)


def _roof_tile_uv_fn(side: float, units_per_tile: float = 96.0):
    """Map roof tile texture with U along ridge X and V along roof slope (eaves -> ridge)."""
    inv = 1.0 / units_per_tile

    def apply_uv(faces: list[bmesh.types.BMFace], uv_layer) -> None:
        for face in faces:
            face.normal_update()
            for loop in face.loops:
                co = loop.vert.co
                # Distance along slope from ridge (0, RIDGE_Z) down to eaves
                dy = abs(co.y)
                dz = max(0.0, RIDGE_Z - co.z)
                slope_s = dy * COS_P + dz * SIN_P
                u = co.x * inv
                # Flip V so barrel tile arches overlap downward toward the eaves
                v = -slope_s * inv
                loop[uv_layer].uv = (u, v)

    return apply_uv


def add_gable_roof_and_chimney(acc: dict[str, MaterialMeshAccumulator], *, lod1: bool) -> None:
    """36-deg pitched clay tile gable roof with protruding timber eaves, exposed rafter tails,
    verge bargeboards, vertical-plank timber gable ends, attic collision prism, and stone chimney.
    """
    # 1. Two pitched terracotta clay tile roof slopes with crisp vertical eave cuts at exact Y = ±EAVE_Y
    dz_slab = ROOF_THICK / COS_P  # Vertical thickness matching 10u perpendicular roof thickness
    for side in (-1.0, 1.0):
        y_eave = side * EAVE_Y
        rverts = [
            (-EAVE_X, 0.0, RIDGE_Z),
            (-EAVE_X, y_eave, EAVE_TOP_Z),
            (-EAVE_X, y_eave, EAVE_TOP_Z - dz_slab),
            (-EAVE_X, 0.0, RIDGE_Z - dz_slab),
            (EAVE_X, 0.0, RIDGE_Z),
            (EAVE_X, y_eave, EAVE_TOP_Z),
            (EAVE_X, y_eave, EAVE_TOP_Z - dz_slab),
            (EAVE_X, 0.0, RIDGE_Z - dz_slab),
        ]
        rfaces = [
            (0, 1, 2, 3),
            (4, 7, 6, 5),
            (0, 4, 5, 1),  # top tiled slope
            (1, 5, 6, 2),  # vertical eave edge (exact ±216.0)
            (2, 6, 7, 3),  # roof soffit underside
            (3, 7, 4, 0),  # vertical ridge miter
        ]
        acc["roof_tile"].add_prism(
            rverts,
            rfaces,
            custom_uv_fn=_roof_tile_uv_fn(side, units_per_tile=128.0),
        )

    # Raised clay ridge cap running length along X (inset 0.6u from ±EAVE_X to avoid coplanar end overlap)
    ridge_x = EAVE_X - 0.6
    ridge_verts = [
        (-ridge_x, -8.5, RIDGE_Z - 4.0),
        (-ridge_x, 8.5, RIDGE_Z - 4.0),
        (-ridge_x, 5.0, RIDGE_Z + 4.5),
        (-ridge_x, -5.0, RIDGE_Z + 4.5),
        (ridge_x, -8.5, RIDGE_Z - 4.0),
        (ridge_x, 8.5, RIDGE_Z - 4.0),
        (ridge_x, 5.0, RIDGE_Z + 4.5),
        (ridge_x, -5.0, RIDGE_Z + 4.5),
    ]
    ridge_faces = [
        (0, 3, 2, 1),
        (4, 5, 6, 7),
        (0, 1, 5, 4),
        (1, 2, 6, 5),
        (2, 3, 7, 6),
        (3, 0, 4, 7),
    ]
    acc["roof_tile"].add_prism(ridge_verts, ridge_faces, units_per_tile=96.0)

    # 2. Timber-clad vertical plank gable triangles (matching reference.png!)
    # Starts cleanly at WALL_TOP_Z (304.0) so zero coplanar overlap with masonry side walls below!
    zb = WALL_TOP_Z
    zr = RIDGE_Z - 6.0
    for sx in (-1.0, 1.0):
        gx0 = -HALF_X if sx < 0 else HALF_X - WALL_T
        gx1 = -HALF_X + WALL_T if sx < 0 else HALF_X
        gverts = [
            (gx0, -HALF_Y, zb),
            (gx0, HALF_Y, zb),
            (gx0, 0.0, zr),
            (gx1, -HALF_Y, zb),
            (gx1, HALF_Y, zb),
            (gx1, 0.0, zr),
        ]
        gfaces = [
            (0, 2, 1),
            (3, 4, 5),
            (0, 1, 4, 3),
            (1, 2, 5, 4),
            (2, 0, 3, 5),
        ]
        acc["wood_plank"].add_prism(gverts, gfaces, units_per_tile=128.0, rot90=True)

        # Gable vertical king-post (both LOD0 & LOD1 for consistent distant gable silhouette)
        tx0 = sx * HALF_X - (3.0 if sx < 0 else 0.0)
        tx1 = sx * HALF_X + (0.0 if sx < 0 else 3.0)
        acc["timber_frame"].add_box(
            tx0, tx1, -4.5, 4.5, WALL_TOP_Z + 2.0, zr - 2.0, units_per_tile=96.0
        )
        if not lod1:
            for gy in (-92.0, 92.0):
                top_z = WALL_TOP_Z + (HALF_Y - abs(gy)) * TAN_P - 7.0
                acc["timber_frame"].add_box(
                    tx0, tx1, gy - 3.5, gy + 3.5, WALL_TOP_Z + 2.0, top_z, units_per_tile=96.0
                )
            # Horizontal attic collar beam halfway up the gable (split cleanly around king-post)
            col_z = WALL_TOP_Z + 68.0
            col_half_y = HALF_Y - (col_z - WALL_TOP_Z + 8.0) / TAN_P
            for ya, yb in ((-col_half_y, -4.5), (4.5, col_half_y)):
                acc["timber_frame"].add_box(
                    tx0, tx1, ya, yb, col_z - 4.0, col_z + 4.0,
                    units_per_tile=96.0, rot90=True
                )
            # Small recessed attic louver vent near gable peak (proud of king-post, cleanly abutted corners)
            vz0, vz1 = WALL_TOP_Z + 76.0, WALL_TOP_Z + 102.0
            vx0 = tx0 - 1.0 if sx < 0 else tx0 + 0.6
            vx1 = tx1 - 0.6 if sx < 0 else tx1 + 1.0
            for vy0, vy1 in ((-14.0, -11.0), (11.0, 14.0)):
                acc["timber_frame"].add_box(
                    vx0, vx1,
                    vy0, vy1, vz0 + 3.0, vz1 - 3.0, units_per_tile=96.0
                )
            for vza, vzb in ((vz0, vz0 + 3.0), (vz1 - 3.0, vz1)):
                acc["timber_frame"].add_box(
                    vx0, vx1,
                    -14.0, 14.0, vza, vzb, units_per_tile=96.0, rot90=True
                )

    # 3. Eaves fascia boards & gable verge bargeboards (tucked 1.5u under roof tile overhang for zero Z-fighting!)
    barge_inset = 1.5
    barge_thick = 5.0
    fascia_x = EAVE_X - barge_inset - barge_thick
    fascia_y = EAVE_Y - barge_inset
    for side in (-1.0, 1.0):
        fy0 = side * (fascia_y - 3.5)
        fy1 = side * fascia_y
        acc["timber_frame"].add_box(
            -fascia_x, fascia_x, min(fy0, fy1), max(fy0, fy1),
            EAVE_TOP_Z - dz_slab - 5.0, EAVE_TOP_Z - dz_slab + 1.0,
            units_per_tile=96.0, rot90=True
        )

    for sx in (-1.0, 1.0):
        bx0 = sx * fascia_x if sx > 0 else -(EAVE_X - barge_inset)
        bx1 = (EAVE_X - barge_inset) if sx > 0 else sx * fascia_x
        for side in (-1.0, 1.0):
            y_eave = side * fascia_y
            z_eave_top = EAVE_TOP_Z - dz_slab + 1.0
            z_ridge_top = RIDGE_Z - dz_slab - 0.6
            bv = [
                (bx0, 0.0, z_ridge_top),
                (bx0, y_eave, z_eave_top),
                (bx0, y_eave, z_eave_top - 10.0),
                (bx0, 0.0, z_ridge_top - 10.0),
                (bx1, 0.0, z_ridge_top),
                (bx1, y_eave, z_eave_top),
                (bx1, y_eave, z_eave_top - 10.0),
                (bx1, 0.0, z_ridge_top - 10.0),
            ]
            bf = [
                (0, 1, 2, 3),
                (4, 7, 6, 5),
                (0, 4, 5, 1),
                (1, 5, 6, 2),
                (2, 6, 7, 3),
                (3, 7, 4, 0),
            ]
            acc["timber_frame"].add_prism(bv, bf, units_per_tile=96.0, rot90=True)

    # LOD0-only under-eave exposed rafter tails & protruding gable purlins
    if not lod1:
        for side in (-1.0, 1.0):
            rafter_y_in = side * (HALF_Y - 6.0)
            rafter_y_out = side * (EAVE_Y - 3.5)
            p_in = Vector((0.0, rafter_y_in, WALL_TOP_Z - 7.5))
            p_out = Vector((0.0, rafter_y_out, EAVE_TOP_Z - 11.0))
            down = (p_out - p_in).normalized()
            rlen = (p_out - p_in).length
            normal = Vector((0.0, side * SIN_P, COS_P))
            x_axis = Vector((1.0, 0.0, 0.0)) if side > 0.0 else Vector((-1.0, 0.0, 0.0))
            rot_m = Matrix((
                (x_axis.x, down.x, normal.x),
                (x_axis.y, down.y, normal.y),
                (x_axis.z, down.z, normal.z),
            ))
            mid_yz = 0.5 * (p_in + p_out)
            for rx in (-282, -240, -192, -144, -96, -48, 0, 48, 96, 144, 192, 240, 282):
                acc["timber_frame"].add_oriented_box(
                    (float(rx), mid_yz.y, mid_yz.z),
                    (7.0, rlen, 8.5),
                    rot_m,
                    units_per_tile=96.0,
                    rot90=True,
                )

        # Projecting purlin tails under ±X gable overhangs
        for sx in (-1.0, 1.0):
            px0 = sx * HALF_X - (OVERHANG - 5.0 if sx < 0 else 2.0)
            px1 = sx * HALF_X + (2.0 if sx < 0 else OVERHANG - 5.0)
            # Ridge purlin
            acc["timber_frame"].add_box(
                px0, px1, -5.5, 5.5, RIDGE_Z - 21.0, RIDGE_Z - 9.0,
                units_per_tile=96.0, rot90=True
            )
            # Mid-slope purlins
            for py in (-104.0, 104.0):
                pz = WALL_TOP_Z + (HALF_Y - abs(py)) * TAN_P - 16.0
                acc["timber_frame"].add_box(
                    px0, px1, py - 5.0, py + 5.0, pz - 5.0, pz + 5.0,
                    units_per_tile=96.0, rot90=True
                )

    # 4. Solid attic/roof collision prism (`col_roof_attic`) in LOD0 ONLY
    if not lod1:
        base_z = CEIL_BOT_Z
        y_base = EAVE_Y - max(0.0, base_z - EAVE_TOP_Z) / TAN_P
        attic_pts = []
        for x in (-EAVE_X, EAVE_X):
            attic_pts.append((x, -y_base, base_z))
            attic_pts.append((x, y_base, base_z))
            attic_pts.append((x, 0.0, RIDGE_Z))
        prop_lib.add_col_hull("attic", attic_pts, surface="roof")

    # 5. Offset stone masonry chimney at (-200, +50) reaching exact Z = 465.0u
    cx0, cx1 = CHIM_X - CHIM_HALF, CHIM_X + CHIM_HALF
    cy0, cy1 = CHIM_Y - CHIM_HALF, CHIM_Y + CHIM_HALF
    chim_base_z = WALL_TOP_Z + 32.0  # Starts safely inside the roof volume

    # Main masonry chimney shaft
    acc["stone_trim"].add_box(
        cx0, cx1, cy0, cy1, chim_base_z, CHIM_TOP_Z - 17.0, units_per_tile=96.0
    )
    # Corbeled stone collar band
    acc["stone_trim"].add_box(
        cx0 - 4.0, cx1 + 4.0, cy0 - 4.0, cy1 + 4.0, CHIM_TOP_Z - 17.0, CHIM_TOP_Z - 11.0,
        bevel_width=0.0 if lod1 else 0.9, units_per_tile=96.0
    )
    if lod1:
        # Simplified chimney crown top
        acc["stone_trim"].add_box(
            cx0 - 2.0, cx1 + 2.0, cy0 - 2.0, cy1 + 2.0, CHIM_TOP_Z - 11.0, CHIM_TOP_Z,
            units_per_tile=96.0
        )
    else:
        # Roof-line base stone flashing apron
        roof_z_at_chim = RIDGE_Z - CHIM_Y * TAN_P
        acc["stone_trim"].add_box(
            cx0 - 4.0, cx1 + 4.0, cy0 - 4.0, cy1 + 4.0, roof_z_at_chim - 22.0, roof_z_at_chim + 2.0,
            units_per_tile=96.0
        )
        # Recessed upper flue neck + 4 corner piers + overhanging stone rain cap (exact Z = 465.0)
        acc["stone_wall"].add_box(
            cx0 + 4.0, cx1 - 4.0, cy0 + 4.0, cy1 - 4.0, CHIM_TOP_Z - 10.5, CHIM_TOP_Z - 5.0,
            units_per_tile=96.0
        )
        for px0, px1 in ((cx0 + 1.0, cx0 + 9.0), (cx1 - 9.0, cx1 - 1.0)):
            for py0, py1 in ((cy0 + 1.0, cy0 + 9.0), (cy1 - 9.0, cy1 - 1.0)):
                acc["stone_trim"].add_box(
                    px0, px1, py0, py1, CHIM_TOP_Z - 11.0, CHIM_TOP_Z - 4.0,
                    units_per_tile=96.0
                )
        # Overhanging stone crown cap slab (top = exact CHIM_TOP_Z = 465.0u)
        acc["stone_trim"].add_box(
            cx0 - 3.0, cx1 + 3.0, cy0 - 3.0, cy1 + 3.0, CHIM_TOP_Z - 4.5, CHIM_TOP_Z,
            bevel_width=0.9, units_per_tile=96.0
        )
        # Chimney collision box
        prop_lib.add_col_box(
            "chimney",
            (CHIM_X, CHIM_Y, 0.5 * (chim_base_z + CHIM_TOP_Z)),
            (2.0 * CHIM_HALF, 2.0 * CHIM_HALF, CHIM_TOP_Z - chim_base_z),
            surface="",
        )


# ---------------------------------------------------------------------------
# Upper-storey Fachwerk (half-timbering) on the four outer faces
# ---------------------------------------------------------------------------
FW_Z0 = FLOOR1_Z            # 160 (top of belt beam)
FW_Z1 = WALL_TOP_Z - 10.0   # 294 (underside of eaves plate / gable tie beam)
FW_SILL = (184.0, 192.0)    # Breast rail just below the stone window sills (196)
FW_HEAD = (272.0, 281.0)    # Head rail level with the window lintels (272..282)


def add_fachwerk_face(
    acc: dict[str, MaterialMeshAccumulator],
    *,
    along_x: bool,
    out_sign: float,
    t_out: float,
    u_min: float,
    u_max: float,
    windows: Sequence[tuple[float, float]],
) -> None:
    timber = acc["timber_frame"]
    post_p, rail_p, brace_p = 3.5, 3.0, 3.2

    def box(u0: float, u1: float, proud: float, z0: float, z1: float, *, horiz: bool) -> None:
        x0, x1, y0, y1, zb, zt = wall_box_coords(along_x, u0, u1, t_out, t_out + out_sign * proud, z0, z1)
        timber.add_box(x0, x1, y0, y1, zb, zt, units_per_tile=96.0, rot90=horiz)

    corner = 12.0
    wrap = post_p if along_x else 0.0
    posts = [(u_min - wrap, u_min + corner), (u_max - corner, u_max + wrap)]
    for wu0, wu1 in windows:
        posts.append((wu0 - 19.0, wu0 - 9.0))
        posts.append((wu1 + 9.0, wu1 + 19.0))
    posts.sort()
    merged: list[tuple[float, float]] = []
    for a, b in posts:
        if merged and a <= merged[-1][1] + 2.0:
            merged[-1] = (merged[-1][0], max(merged[-1][1], b))
        else:
            merged.append((a, b))
    win_mid = [(wu0 - 9.0, wu1 + 9.0) for wu0, wu1 in windows]

    def in_window(u: float) -> bool:
        return any(a - 1.0 <= u <= b + 1.0 for a, b in win_mid)

    # Mid posts in wide solid bays
    extra = []
    for (_, a), (b, _) in zip(merged[:-1], merged[1:]):
        if b - a > 110.0 and not in_window(0.5 * (a + b)):
            n = int((b - a) // 90.0)
            for k in range(1, n + 1):
                c = a + (b - a) * k / (n + 1)
                extra.append((c - 5.0, c + 5.0))
    allp = sorted(merged + extra)
    for a, b in allp:
        box(a, b, post_p, FW_Z0, FW_Z1, horiz=False)

    # Breast and head rails in the solid bays between posts
    bays = [(a1, b0) for (_, a1), (b0, _) in zip(allp[:-1], allp[1:]) if b0 - a1 > 4.0]
    for a, b in bays:
        if in_window(0.5 * (a + b)):
            continue
        box(a, b, rail_p, FW_SILL[0], FW_SILL[1], horiz=True)
        box(a, b, rail_p, FW_HEAD[0], FW_HEAD[1], horiz=True)

    # Diagonal corner braces (Streben) in the two end bays, leaning toward the corners
    n_hint = Vector((0.0, out_sign, 0.0)) if along_x else Vector((out_sign, 0.0, 0.0))
    t_mid = t_out + out_sign * (0.5 * brace_p)
    for (a, b), toward_low in ((bays[0], True), (bays[-1], False)) if bays else ():
        if in_window(0.5 * (a + b)) or b - a < 24.0:
            continue
        ua, ub = (b - 2.0, a + 2.0) if toward_low else (a + 2.0, b - 2.0)
        p0 = Vector((ua, t_mid, FW_Z0 + 4.0) if along_x else (t_mid, ua, FW_Z0 + 4.0))
        p1 = Vector((ub, t_mid, FW_Z1 - 4.0) if along_x else (t_mid, ub, FW_Z1 - 4.0))
        d = (p1 - p0)
        length = d.length
        dx = d.normalized()
        w = dx.cross(n_hint).normalized()
        rot = Matrix(((dx.x, n_hint.x, w.x), (dx.y, n_hint.y, w.y), (dx.z, n_hint.z, w.z)))
        timber.add_oriented_box(
            tuple(0.5 * (p0 + p1)), (length, brace_p, 9.0), rot, units_per_tile=96.0, rot90=True
        )


def add_upper_fachwerk(acc: dict[str, MaterialMeshAccumulator]) -> None:
    def upper(openings) -> list[tuple[float, float]]:
        return [(u0, u1) for u0, u1, z0, _, _ in openings if z0 >= FLOOR1_Z]

    add_fachwerk_face(acc, along_x=True, out_sign=-1.0, t_out=-HALF_Y, u_min=-HALF_X, u_max=HALF_X,
                      windows=upper(FRONT_OPENINGS))
    add_fachwerk_face(acc, along_x=True, out_sign=1.0, t_out=HALF_Y, u_min=-HALF_X, u_max=HALF_X,
                      windows=upper(REAR_OPENINGS))
    for sx in (-1.0, 1.0):
        add_fachwerk_face(acc, along_x=False, out_sign=sx, t_out=sx * HALF_X, u_min=-HALF_Y,
                          u_max=HALF_Y, windows=upper(SIDE_OPENINGS))


# ---------------------------------------------------------------------------
# Interior partitions (fightable room layout); doors are 88u wide x 112u clear
# (name, along_x, t0, t1, u0, u1, z0, z1, [door clear spans (u0, u1)])
# ---------------------------------------------------------------------------
P_DOOR_H = 112.0
PARTITIONS = [
    ("g_east", False, 96.0, 104.0, IY0, IY1, FLOOR0_Z, FLOOR1_BOT_Z, [(-124.0, -36.0), (76.0, 164.0)]),
    ("g_hall", True, 40.0, 48.0, IX0, 96.0, FLOOR0_Z, FLOOR1_BOT_Z, [(-194.0, -106.0), (-4.0, 84.0)]),
    ("u_front", True, 40.0, 48.0, IX0, IX1, FLOOR1_Z, CEIL_BOT_Z,
     [(-240.0, -152.0), (-44.0, 44.0), (140.0, 228.0)]),
    ("u_west", False, -120.0, -112.0, IY0, 40.0, FLOOR1_Z, CEIL_BOT_Z, [(-124.0, -36.0)]),
    ("u_east", False, 88.0, 96.0, IY0, 40.0, FLOOR1_Z, CEIL_BOT_Z, [(-124.0, -36.0)]),
    ("u_rear", False, 112.0, 120.0, 48.0, IY1, FLOOR1_Z, CEIL_BOT_Z, [(68.0, 156.0)]),
]
HEARTH = (IX1 - 32.0, IX1, 64.0, 144.0, FLOOR0_Z, FLOOR0_Z + 56.0)


def _wall_rects(u0: float, u1: float, z0: float, z1: float, holes) -> list[tuple[float, float, float, float]]:
    cuts = sorted({u0, u1, *[max(u0, min(u1, h)) for a, b in holes for h in (a, b)]})
    out = []
    for a, b in zip(cuts[:-1], cuts[1:]):
        if b - a < 0.5:
            continue
        mid = 0.5 * (a + b)
        if any(ha <= mid <= hb for ha, hb in holes):
            if z1 - (z0 + P_DOOR_H) > 0.5:
                out.append((a, b, z0 + P_DOOR_H, z1))
        else:
            out.append((a, b, z0, z1))
    return out


def add_interior_partitions(acc: dict[str, MaterialMeshAccumulator]) -> None:
    for name, along_x, t0, t1, u0, u1, z0, z1, doors in PARTITIONS:
        for idx, (a, b, za, zb) in enumerate(_wall_rects(u0, u1, z0, z1, doors)):
            x0, x1, y0, y1, zz0, zz1 = wall_box_coords(along_x, a, b, t0, t1, za, zb)
            acc["plaster"].add_box(x0, x1, y0, y1, zz0, zz1, units_per_tile=128.0)
            prop_lib.add_col_box(
                f"part_{name}_{idx:02d}",
                (0.5 * (x0 + x1), 0.5 * (y0 + y1), 0.5 * (zz0 + zz1)),
                (x1 - x0, y1 - y0, zz1 - zz0),
                surface="",
            )
        for a, b in doors:
            for fa, fb in ((t0 - 2.0, t0), (t1, t1 + 2.0)):
                for pa, pb in ((a - 7.0, a), (b, b + 7.0)):
                    x0, x1, y0, y1, zz0, zz1 = wall_box_coords(along_x, pa, pb, fa, fb, z0, z0 + P_DOOR_H)
                    acc["timber_frame"].add_box(x0, x1, y0, y1, zz0, zz1, units_per_tile=96.0)
                x0, x1, y0, y1, zz0, zz1 = wall_box_coords(
                    along_x, a - 7.0, b + 7.0, fa, fb, z0 + P_DOOR_H, z0 + P_DOOR_H + 9.0
                )
                acc["timber_frame"].add_box(x0, x1, y0, y1, zz0, zz1, units_per_tile=96.0, rot90=True)

    # Kitchen hearth (waist-high stone cover) with a timber mantel
    hx0, hx1, hy0, hy1, hz0, hz1 = HEARTH
    acc["stone_trim"].add_box(hx0, hx1, hy0, hy1, hz0, hz1, bevel_width=1.0, units_per_tile=96.0)
    acc["timber_frame"].add_box(hx0 - 4.0, hx1, hy0 - 4.0, hy1 + 4.0, hz1, hz1 + 5.0,
                                units_per_tile=96.0, rot90=True)
    prop_lib.add_col_box(
        "hearth",
        (0.5 * (hx0 - 4.0 + hx1), 0.5 * (hy0 + hy1), 0.5 * (hz0 + hz1 + 5.0)),
        (hx1 - hx0 + 4.0, hy1 - hy0 + 8.0, hz1 + 5.0 - hz0),
        surface="",
    )


def build_farmhouse(preview_manifest: dict[str, dict], *, lod1: bool) -> None:
    prop_lib.reset_scene()
    mats = make_materials(preview_manifest, lod1=lod1)
    acc = {
        slot: MaterialMeshAccumulator(f"farmhouse_{slot}" + ("_lod1" if lod1 else ""), mat)
        for slot, mat in mats.items()
    }

    col_counter = [0]

    # 1. Four perimeter masonry walls (front -Y, rear +Y span full X; sides fit between)
    add_wall_with_openings(
        acc,
        wall_name="wall_front",
        along_x=True,
        out_sign=-1.0,
        u_span=(-HALF_X, HALF_X),
        t_span=(-HALF_Y, -HALF_Y + WALL_T),
        z_span=(SINK_Z, WALL_TOP_Z),
        openings=FRONT_OPENINGS,
        lod1=lod1,
        col_counter=col_counter,
    )
    add_wall_with_openings(
        acc,
        wall_name="wall_rear",
        along_x=True,
        out_sign=1.0,
        u_span=(-HALF_X, HALF_X),
        t_span=(HALF_Y - WALL_T, HALF_Y),
        z_span=(SINK_Z, WALL_TOP_Z),
        openings=REAR_OPENINGS,
        lod1=lod1,
        col_counter=col_counter,
    )
    add_wall_with_openings(
        acc,
        wall_name="wall_left",
        along_x=False,
        out_sign=-1.0,
        u_span=(-HALF_Y + WALL_T, HALF_Y - WALL_T),
        t_span=(-HALF_X, -HALF_X + WALL_T),
        z_span=(SINK_Z, WALL_TOP_Z),
        openings=SIDE_OPENINGS,
        lod1=lod1,
        col_counter=col_counter,
    )
    add_wall_with_openings(
        acc,
        wall_name="wall_right",
        along_x=False,
        out_sign=1.0,
        u_span=(-HALF_Y + WALL_T, HALF_Y - WALL_T),
        t_span=(HALF_X - WALL_T, HALF_X),
        z_span=(SINK_Z, WALL_TOP_Z),
        openings=SIDE_OPENINGS,
        lod1=lod1,
        col_counter=col_counter,
    )

    # 2. Dressed stone plinth foundation & alternating corner quoins
    add_plinth_and_quoins(acc, lod1=lod1)

    # 3. Horizontal dark oak belt beam & eaves/gable wall plates + upper-storey Fachwerk
    add_timber_belt_and_plates(acc, lod1=lod1)
    add_upper_fachwerk(acc)

    # 4. Enterable interior floors, ceiling joists, wooden staircase & guard rails (LOD0 only)
    if not lod1:
        add_interior_floors_and_stairs(acc)
        add_interior_partitions(acc)

    # 5. 36-deg pitched clay tile gable roof, eaves rafters, vertical plank gables & stone chimney
    add_gable_roof_and_chimney(acc, lod1=lod1)

    # Finalize one joined mesh object per material (keeps render_primitives == 5!)
    for a in acc.values():
        if len(a.bm.faces) > 0:
            a.finalize()
        else:
            a.bm.free()


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # --- LOD0: full enterable farmhouse + preview render + GLB with convex col_* hulls ---
    build_farmhouse(preview_manifest, lod1=False)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(
            PROP_DIR / "preview.png",
            panel_size=384,
            samples=16,
            show_collision_panel=True,
        )
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    # --- LOD1: closed exterior shell + pitched roof + chimney, ZERO col_* nodes ---
    build_farmhouse(preview_manifest, lod1=True)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
